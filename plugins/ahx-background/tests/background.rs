//! 启动、停下、给模型的措辞、对话流里怎么写，以及换分支或续接之后补上没送到的结果。

use ahx_background::{BackgroundPlugin, WORDING, tool_view};
use ahx_core::{
    AgentQueue, Boundary, CustomMessage, Entry, EntryPayload, History, Message, Plugin, SessionId,
    Tool, ToolContext, ToolOutput, ToolResultMessage, async_trait,
};
use ahx_tools::{
    CommandRules, Shell,
    jobs::{Ending, Jobs, Launch, Report, Stopper},
};
use ahx_view::{Call, Output, Record, Role, Stage};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, sync::Arc, time::Duration};

struct Rig {
    plugin: BackgroundPlugin,
    jobs: Jobs,
    parent: AgentQueue,
}

fn rig() -> Rig {
    let (jobs, parent) = (Jobs::default(), AgentQueue::default());
    jobs.report_to(parent.clone(), WORDING);
    Rig {
        plugin: BackgroundPlugin::new(jobs.clone(), Shell::default()),
        jobs,
        parent,
    }
}

impl Rig {
    fn tool(&self, name: &str) -> Box<dyn Tool> {
        let mut tools = self.plugin.tools().into_iter();
        tools.find(|tool| tool.definition().name == name).unwrap()
    }

    async fn call(&self, name: &str, input: Value) -> Result<ToolOutput, String> {
        let context = ToolContext::new(SessionId::now_v7(), std::env::temp_dir());
        let result = self.tool(name).execute(input, context).await;
        result.map_err(|error| error.to_string())
    }

    async fn start(&self, command: &str) -> Started {
        let input = json!({ "command": command, "description": "Full test suite" });
        let output = self.call("bash_background", input).await.unwrap();
        let details = output.details.clone().unwrap();
        let text = |key: &str| details[key].as_str().unwrap().to_owned();
        let file = Saved(text("file").into());
        Started {
            id: text("job"),
            file,
            output,
        }
    }

    async fn finished(&self) -> Report {
        self.until(|jobs| !jobs.reported().is_empty()).await;
        Report::clone(&self.jobs.reported()[0])
    }

    async fn until(&self, done: impl Fn(&Jobs) -> bool) {
        let waiting = async {
            while !done(&self.jobs) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let waiting = tokio::time::timeout(Duration::from_secs(10), waiting);
        waiting.await.expect("一直没有等到");
    }

    fn boundary(&self, compacted: bool) -> Vec<CustomMessage> {
        self.plugin.on_boundary(&Boundary::Request {
            round: 1,
            output_tokens: 0,
            compacted,
        })
    }

    fn load(&self, context: &[Entry]) {
        self.plugin.load_branch(History {
            context,
            ..History::default()
        });
    }
}

struct Started {
    id: String,
    file: Saved,
    output: ToolOutput,
}

/// 用完删掉。
struct Saved(PathBuf);

impl Drop for Saved {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn entry(payload: EntryPayload) -> Entry {
    Entry {
        id: "e".into(),
        parent_id: None,
        timestamp: String::new(),
        timestamp_ms: 0,
        payload,
    }
}

fn result(tool: &str, output: &ToolOutput) -> Entry {
    entry(EntryPayload::Message(Message::ToolResult(
        ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: tool.into(),
            content: output.content.clone(),
            details: output.details.clone(),
            is_error: false,
            asked: Vec::new(),
        },
    )))
}

fn told(message: &CustomMessage) -> Entry {
    entry(EntryPayload::Message(Message::Custom(message.clone())))
}

fn report(ending: Ending, output: &str) -> Report {
    Report {
        id: "3fa9c1d2".into(),
        label: "Full test suite".into(),
        launch: Arc::new(Launch {
            command: "make test".into(),
            at_ms: 0,
            timeout: None,
        }),
        ending,
        output: output.into(),
        size: output.len(),
        file: Ok("/tmp/ahx-bash-1.log".into()),
        took: Duration::from_secs(130),
        ended_ms: 130_000,
    }
}

fn written(report: &Report) -> String {
    (WORDING.notice)(report).content
}

#[tokio::test]
async fn it_starts_at_once_and_says_what_to_expect() {
    let rig = rig();
    let started = rig.start("echo hi; exit 3").await;
    let (id, file) = (&started.id, started.file.0.display());
    assert_eq!(
        started.output.content,
        format!(
            "Started command {id} in the background. Its output goes to {file}.\nWhen it exits, its exit code and the end of its output will arrive as a message. Until then never sleep or poll to wait for it: when nothing else is left to do, end your turn, even if your plan is unfinished. You will be called again when it exits."
        )
    );
    let report = rig.finished().await;
    assert!(rig.parent.has_notices());
    assert_eq!(
        written(&report),
        format!(
            "[command {id} \"Full test suite\" exited with code 3 · 0s]\nThis is an automatic notice, not a message from the user.\n\nhi"
        )
    );
}

#[test]
fn every_ending_is_spelled_out() {
    let head = |report: &Report| {
        let text = written(report);
        let (head, body) = text.split_once("\n\n").unwrap();
        let (first, note) = head.split_once('\n').unwrap();
        let first = first.strip_prefix("[command 3fa9c1d2 \"Full test suite\" ");
        let note = note.strip_prefix("This is an automatic notice, not a message from the user.");
        [first.unwrap(), note.unwrap(), body].map(str::to_owned)
    };
    for (ending, first, note) in [
        (Ending::Exited(0), "exited with code 0 · 2m 10s]", ""),
        (
            Ending::TimedOut(90.0),
            "timed out after 90 seconds · 2m 10s]",
            "",
        ),
        (
            Ending::Flooded,
            "was stopped · 2m 10s]",
            " It wrote more than 1 GB of output; reduce that before running it again.",
        ),
        (
            Ending::Stopped(Stopper::User),
            "was stopped by the user · 2m 10s]",
            " Do not start it again unless asked.",
        ),
        (
            Ending::Failed("no such process".into()),
            "failed · 2m 10s]",
            " Error: no such process.",
        ),
    ] {
        assert_eq!(head(&report(ending, "ok\n")), [first, note, "ok"]);
    }
    for blank in ["", "\n \n"] {
        let [_, note, body] = head(&report(Ending::Exited(0), blank));
        assert_eq!((note.as_str(), body.as_str()), ("", "(no output)"));
    }
    // 以后再查时文件已经没了。
    let gone = Report {
        size: 9,
        ..report(Ending::Exited(0), "")
    };
    let [_, note, body] = head(&gone);
    assert_eq!(
        (note.as_str(), body.as_str()),
        ("", "(its output is no longer available)")
    );
}

/// 太长时只带末尾，从一行的开头起，写明完整的有多大、在哪里。
#[test]
fn long_output_is_cut_to_its_end() {
    let lines: String = (1..=3000).map(|n| format!("line {n}\n")).collect();
    let text = written(&report(Ending::Exited(1), &lines));
    let (head, body) = text.split_once("\n\n").unwrap();
    assert!(
        head.ends_with(
            " Only the end of its output is shown; all 28.2KB are in /tmp/ahx-bash-1.log."
        ),
        "{head}"
    );
    assert!(body.starts_with("line ") && body.ends_with("line 3000"));
    assert!(
        (7 * 1024..=8 * 1024).contains(&body.len()),
        "{}",
        body.len()
    );

    // 只有一行，或者截断处正好在一个字中间。
    let text = written(&report(Ending::Exited(0), &"字".repeat(9000)));
    let (_, body) = text.split_once("\n\n").unwrap();
    assert_eq!(body.len(), 8 * 1024 / 3 * 3);

    // 没能写进文件的，说明原因。
    let unsaved = Report {
        file: Err("disk full".into()),
        ..report(Ending::Exited(0), &lines)
    };
    let text = written(&unsaved);
    let reason =
        "Only the end of its 28.2KB of output is shown; the rest could not be saved: disk full.";
    assert!(text.contains(reason), "{text}");
}

#[tokio::test]
async fn stopping_returns_the_end_of_its_output() {
    let rig = rig();
    let started = rig.start("echo serving; sleep 60").await;
    rig.until(|jobs| jobs.list()[0].last_line == "serving")
        .await;
    let id = &started.id;
    let missing = rig.call("bash_stop", json!({ "id": "nope" })).await;
    assert_eq!(
        missing.unwrap_err(),
        format!("Command \"nope\" is not running; it may have exited already. Running: {id}.")
    );
    let output = rig.call("bash_stop", json!({ "id": id })).await.unwrap();
    assert_eq!(
        output.content,
        format!("[command {id} \"Full test suite\" was stopped · 0s]\n\nserving")
    );
    assert!(!rig.parent.has_notices());
    let missing = rig.call("bash_stop", json!({ "id": id })).await;
    assert!(
        missing
            .unwrap_err()
            .ends_with("No command is running in the background.")
    );
}

/// 形状不太对的参数能认就认，认不了的说清楚。
#[tokio::test]
async fn odd_arguments_are_understood_or_explained() {
    let rig = rig();
    let start = |input| rig.call("bash_background", input);
    assert_eq!(
        start(json!({ "description": "x" })).await.unwrap_err(),
        "command is required"
    );
    let error = start(json!({ "command": "true", "timeout": -1 })).await;
    assert!(error.unwrap_err().starts_with("Invalid timeout"));

    // 有的模型不限时写成 0，数字写成字符串；没写名字的用命令的第一行。
    let input = json!({ "command": "sleep 60", "timeout": 0 });
    let endless = start(input).await.unwrap().details.unwrap();
    let input = json!({ "command": "sleep 60\ntrue", "timeout": "0.1" });
    let brief = start(input).await.unwrap().details.unwrap();
    assert_eq!(
        (&endless["label"], &brief["label"]),
        (&json!("sleep 60"), &json!("sleep 60 …"))
    );
    let report = rig.finished().await;
    assert_eq!(
        (json!(report.id), report.ending),
        (brief["job"].clone(), Ending::TimedOut(0.1))
    );
    rig.jobs.shutdown().await;
    for details in [endless, brief] {
        drop(Saved(details["file"].as_str().unwrap().into()));
    }
}

/// 续接或换分支之后，这条分支上启动过、没见到结果的补上一次：知道怎么结束的照实说。
#[tokio::test]
async fn missing_results_are_made_up_for_once() {
    let rig = rig();
    let started = rig.start("echo hi").await;
    let report = rig.finished().await;
    let launch = result("bash_background", &started.output);
    rig.load(std::slice::from_ref(&launch));
    assert!(!rig.parent.has_notices());
    let [notice] = &rig.boundary(false)[..] else {
        panic!("应该补上一条");
    };
    assert_eq!(notice.content, written(&report));
    assert!(rig.boundary(false).is_empty());

    // 已经在历史里的不再补。
    rig.load(&[launch.clone(), told(notice)]);
    assert!(rig.boundary(false).is_empty());

    // 重新打开 ahx 之后，不知道它后来怎样了。
    let reopened = self::rig();
    reopened.load(&[launch]);
    let [notice] = &reopened.boundary(false)[..] else {
        panic!("应该说明没有结果");
    };
    let (id, file) = (&started.id, started.file.0.display());
    assert_eq!(
        notice.content,
        format!(
            "[command {id} \"Full test suite\" was stopped before its result arrived]\nThis is an automatic notice, not a message from the user. ahx was closed or moved to another session. Start the command again only if it is still needed. Its output up to then may still be in {file}."
        )
    );
}

/// 压缩之后提醒还有哪些在跑；从 `bash` 转过来的，之后换分支只能从提醒里认出来。
#[tokio::test]
async fn compaction_does_not_make_it_forget() {
    let rig = rig();
    let started = rig.start("sleep 60").await;
    assert!(rig.boundary(false).is_empty());
    let [reminder] = &rig.boundary(true)[..] else {
        panic!("应该提醒一次");
    };
    let (id, file) = (&started.id, started.file.0.display());
    assert_eq!(
        reminder.content,
        format!(
            "These commands are still running in the background. Do not start them again; a message will arrive when each one exits.\n- {id} \"Full test suite\". Its output goes to {file}."
        )
    );
    assert!(!reminder.display);

    rig.load(&[told(reminder)]);
    assert!(!rig.jobs.list()[0].stopping);
    assert!(rig.boundary(false).is_empty());
    rig.load(&[]);
    assert!(rig.jobs.list().iter().all(|job| job.stopping));
    rig.jobs.shutdown().await;
}

/// `bash` 等到一半转过来的，结果的形状和直接启动的一样，认得出来。
#[tokio::test]
async fn a_command_taken_over_from_bash_belongs_to_the_branch_too() {
    let rig = rig();
    let started = rig.start("sleep 60").await;
    let moved = (WORDING.moved)(&rig.jobs.list()[0]);
    let (id, file) = (&started.id, started.file.0.display());
    assert_eq!(
        moved.content,
        format!(
            "The command is still running. It was moved to the background as {id} because the user sent a message; answer the user first. Its output goes to {file}.\nWhen it exits, its exit code and the end of its output will arrive as a message."
        )
    );
    rig.load(&[result("bash", &moved)]);
    assert!(!rig.jobs.list()[0].stopping);
    // 别的工具的结果里碰巧有同样的字段，不算。
    rig.load(&[result("read", &moved)]);
    assert!(rig.jobs.list().iter().all(|job| job.stopping));
    rig.jobs.shutdown().await;
}

fn view(tool: &str, arguments: &Value, output: Option<(&str, &Value)>, expanded: bool) -> Record {
    let call = Call {
        arguments,
        output: output.map(|(text, details)| Output { text, details }),
        failed: false,
        expanded,
    };
    tool_view(tool).unwrap()(&call).unwrap()
}

fn shown(record: &Record) -> Vec<String> {
    let rows = record.rows.iter();
    rows.map(|row| {
        row.text
            .iter()
            .map(|part| part.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    })
    .collect()
}

#[test]
fn starting_counts_as_a_command_and_its_end_stays() {
    let arguments = json!({ "command": "set -eu\nmake", "description": "Full build" });
    let record = view("bash_background", &arguments, None, false);
    assert_eq!(
        (shown(&record), record.stage),
        (vec!["$ Full build".into()], Stage::Command)
    );
    let details = json!({
        "job": "3fa9c1d2", "label": "Full build", "state": "background", "file": "/tmp/a.log"
    });
    let output = Some(("Started command 3fa9c1d2…\nWhen…", &details));
    let record = view("bash_background", &arguments, output, true);
    assert_eq!(record.result.as_ref().unwrap().text, "in background");
    assert_eq!(
        shown(&record),
        ["$ Full build", "set -eu", "make", "Output: /tmp/a.log"]
    );

    for (ending, output, expected, role) in [
        (
            Ending::Exited(0),
            "one\nall good\n\n",
            "all good",
            Role::Muted,
        ),
        (Ending::Exited(0), "", "exit 0", Role::Muted),
        (Ending::Exited(2), "boom", "exit 2 · boom", Role::Error),
        (Ending::TimedOut(9.0), "", "timed out", Role::Error),
        (Ending::Stopped(Stopper::User), "x", "stopped", Role::Muted),
    ] {
        let notice = (WORDING.notice)(&report(ending, output));
        let details = notice.details.unwrap();
        let late = Some((notice.content.as_str(), &details));
        let record = view("bash_background", &Value::Null, late, false);
        assert_eq!(
            (shown(&record), record.stage),
            (vec!["$ Full test suite".into()], Stage::Lasting)
        );
        let result = record.result.unwrap();
        assert_eq!((result.text.as_str(), result.role), (expected, role));
        assert_eq!(record.took, Some(Duration::from_secs(130)));
    }

    // 展开后是输出原文，没成功的写明怎么结束的；没有全列出来时写明在哪里。
    let lines: String = (1..=3000).map(|n| format!("line {n}\n")).collect();
    for (output, last) in [
        ("one\n\ntwo", "two"),
        (&lines, "Output: /tmp/ahx-bash-1.log"),
    ] {
        let notice = (WORDING.notice)(&report(Ending::Exited(0), output));
        let details = notice.details.unwrap();
        let late = Some((notice.content.as_str(), &details));
        let rows = shown(&view("bash_background", &Value::Null, late, true));
        assert!(!rows[1].contains("automatic"), "{}", rows[1]);
        assert_eq!(rows.last().unwrap(), last);
    }
    let notice = (WORDING.notice)(&report(Ending::Exited(2), "boom"));
    let details = notice.details.unwrap();
    let late = Some((notice.content.as_str(), &details));
    let record = view("bash_background", &Value::Null, late, true);
    assert_eq!(shown(&record), ["$ Full test suite", "boom", "exit 2"]);
}

struct Refuses;

#[async_trait]
impl CommandRules for Refuses {
    async fn before_run(&self, command: &str, _: &ToolContext) -> Result<Option<String>, String> {
        Err(format!("not {command}"))
    }
}

/// 和 `bash` 一样先过规矩，不让执行的不启动。
#[tokio::test]
async fn commands_go_through_the_rules_first() {
    let mut rig = rig();
    let shell = Shell::default().with_rules(Some(Arc::new(Refuses)));
    rig.plugin = BackgroundPlugin::new(rig.jobs.clone(), shell);
    let input = json!({ "command": "sleep 60", "description": "Wait" });
    let refused = rig.call("bash_background", input).await;
    assert_eq!(refused.unwrap_err(), "not sleep 60");
    assert!(rig.jobs.list().is_empty());
}
