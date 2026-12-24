//! 派出子代理时发出的请求、写下的会话记录，以及之后怎么从记录里读回来。

mod support;

use ahx_core::{EntryPayload, ToolContext};
use ahx_host::{AgentEvent, Message, StartupOptions, ThinkingLevel};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
use support::{Answer, Rig, all_done, from_subagent, said, system, turn};

fn delegate(role: &str, task: &str, wait: bool) -> (&'static str, Value) {
    let input = json!({
        "description":format!("{role} it"), "prompt":task, "subagent_type":role,
        "run_in_background":!wait
    });
    ("agent", input)
}

fn tools(body: &Value) -> Vec<&str> {
    let tools = body["tools"].as_array().unwrap().iter();
    tools
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect()
}

fn answered(body: &Value) -> bool {
    said(body).last().is_some_and(|(role, _)| role == "tool")
}

fn lines(path: &Path) -> Vec<Value> {
    let text = fs::read_to_string(path).unwrap();
    let lines = text.lines();
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// 主会话派出的各个子代理的记录文件。
fn transcripts(session: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(session.with_extension("agents")).unwrap();
    files.map(|file| file.unwrap().path()).collect()
}

/// 主会话派出 `calls`，之后都答 `ok`；子代理怎么答由 `work` 按任务决定。
fn script(
    calls: Vec<(&'static str, Value)>,
    work: impl Fn(&str, &Value) -> Answer + Send + Sync + 'static,
) -> impl Fn(&Value) -> Answer + Send + Sync + 'static {
    move |body| {
        let said = said(body);
        if from_subagent(body) {
            return work(&said[0].1, body);
        }
        match said.last() {
            Some((_, text)) if text == "go" => Answer::Call(calls.clone()),
            _ => Answer::Say("ok".into()),
        }
    }
}

/// 打开之前一直不答。
#[derive(Clone, Default)]
struct Gate(Arc<AtomicBool>);

impl Gate {
    fn open(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn wait(&self) {
        while !self.0.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// 最后一次请求里，有几条消息提到 `text`。
fn mentions(rig: &Rig, text: &str) -> usize {
    let requests = rig.requests();
    let own = requests.iter().rfind(|body| !from_subagent(body)).unwrap();
    let said = said(own);
    said.iter().filter(|(_, said)| said.contains(text)).count()
}

/// 报告还没送到就换了位置：派出它的调用还在的，照样送到，只送一次；不在的不送。
#[tokio::test]
async fn an_undelivered_report_follows_the_branch() {
    let gate = Gate::default();
    let work = {
        let gate = gate.clone();
        move |_: &str, _: &Value| {
            gate.wait();
            Answer::Say("found it".into())
        }
    };
    let calls = vec![delegate("explore", "look", false)];
    let rig = Rig::new(script(calls, work));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "hello").await;
    let before = host.agent.active_leaf_id().unwrap().to_owned();
    turn(&mut host, "go").await;
    let after = host.agent.active_leaf_id().unwrap().to_owned();
    gate.open();
    all_done(&host).await;

    for (leaf, expected) in [(&after, 1), (&before, 0), (&after, 1)] {
        let plugin_marks = host.agent.tools().plugin_marks();
        let branch = host.session_log.branch(Some(leaf), &plugin_marks).unwrap();
        host.agent.open_branch(branch.entries);
        turn(&mut host, "and?").await;
        assert_eq!(mentions(&rig, "found it"), expected);
    }
}

/// 带上基础提示词、附加段、项目规则和角色；不带技能清单，也没有派活、提问和计划这几个工具。
#[tokio::test]
async fn gets_the_prompt_tools_and_model_of_its_parent() {
    let calls = vec![
        delegate("explore", "look", true),
        delegate("general", "fix", true),
    ];
    let rig = Rig::new(script(calls, |task, _| {
        Answer::Say(format!("{task}: done"))
    }));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;

    let requests = rig.requests();
    let parent = &requests[0];
    assert!(system(parent).contains("shiny"));
    let common = ["read", "bash", "edit", "write", "grep"];
    assert_eq!(tools(parent)[..5], common);
    assert_eq!(
        tools(parent)[5..],
        [
            "todo",
            "ask_user_question",
            "agent",
            "agent_send",
            "agent_stop"
        ]
    );
    assert_eq!(rig.delegated().len(), 2);
    for body in rig.delegated() {
        let prompt = system(&body);
        assert!(prompt.contains("PROJECT-RULE") && prompt.contains("ADDENDUM"));
        assert!(!prompt.contains("shiny"), "{prompt}");
        assert_eq!(body["model"], parent["model"]);
        assert_eq!(body["reasoning_effort"], parent["reasoning_effort"]);

        let explores = said(&body) == [("user".into(), "look".into())];
        assert_eq!(prompt.contains("This task is read-only."), explores);
        if explores {
            assert_eq!(tools(&body), ["read", "bash", "grep"]);
        } else {
            assert_eq!(said(&body), [("user".into(), "fix".into())]);
            assert_eq!(tools(&body), common);
        }
    }
    let results = &said(requests.last().unwrap())[2..];
    assert!(results[0].1.ends_with("\n\nlook: done"), "{results:?}");
    assert!(results[1].1.ends_with("\n\nfix: done"), "{results:?}");

    // 各写各的记录，放在主会话旁边。
    let session = host.session_log.path().unwrap();
    let files = transcripts(session);
    assert_eq!(files.len(), 2);
    for file in files {
        let lines = lines(&file);
        let id = file.file_stem().unwrap().to_str().unwrap();
        assert_eq!(lines[0]["agent"]["id"], id);
        assert_eq!(lines[0]["parentSession"], session.display().to_string());
        assert_eq!(lines.last().unwrap()["outcome"], "Done", "{lines:?}");
    }

    // 不混进会话列表；用量算进主会话的合计。
    assert_eq!(host.session_store.list_all().len(), 1);
    assert_eq!(host.subagents.take_replies().len(), 2);
    let saved = host.session_store.open(session).unwrap();
    assert_eq!(saved.replies().len(), 4);
}

/// 中途换了模型和思考档位，之后派出的跟着换。
#[tokio::test]
async fn follows_the_model_and_thinking_level_in_use() {
    let calls = vec![delegate("explore", "look", true)];
    let rig = Rig::new(script(calls, |_, _| Answer::Say("done".into())));
    let mut host = rig.open(rig.options()).await;
    host.agent.set_thinking_level(ThinkingLevel::High);
    turn(&mut host, "go").await;

    let plain = host.catalog.exact("p/plain-1").unwrap();
    let switch = host.catalog.connect(plain).unwrap();
    host.agent
        .set_model(switch.model, switch.temperature, switch.max_tool_rounds);
    host.catalog.entries()[plain].record(&mut host.agent);
    turn(&mut host, "go").await;

    let bodies = rig.delegated();
    let used = bodies
        .iter()
        .map(|body| (&body["model"], &body["reasoning_effort"]));
    assert_eq!(
        used.collect::<Vec<_>>(),
        [
            (&json!("deep-1"), &json!("high")),
            (&json!("plain-1"), &Value::Null)
        ]
    );
}

/// 几个子代理同时改同一个文件，一处都不丢：它们和主会话共用一套文件工具。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edits_to_one_file_from_many_subagents_are_all_kept() {
    let calls = (0..8).map(|n| delegate("general", &n.to_string(), true));
    let rig = Rig::new(script(calls.collect(), |task, body| {
        if answered(body) {
            return Answer::Say("done".into());
        }
        let edit = |line: usize| {
            let old = format!("line {task}-{line}.");
            let edits = json!([{"oldText":old, "newText":old.to_uppercase()}]);
            ("edit", json!({"path":"shared.txt", "edits":edits}))
        };
        Answer::Call((0..12).map(edit).collect())
    }));
    let file = rig.work().join("shared.txt");
    let all: String = (0..8)
        .flat_map(|n| (0..12).map(move |line| format!("line {n}-{line}.\n")))
        .collect();
    fs::write(&file, &all).unwrap();
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;
    assert_eq!(fs::read_to_string(&file).unwrap(), all.to_uppercase());
}

/// 退出时还在跑的会停掉。续接或复制会话之后，没送到的报告补上，没做完的说明没做完，都只说一次。
#[tokio::test]
async fn unfinished_business_is_settled_after_resuming_or_forking() {
    let gates = [Gate::default(), Gate::default()];
    let work = {
        let gates = gates.clone();
        move |task: &str, _: &Value| {
            gates[usize::from(task == "slow")].wait();
            Answer::Say("found it".into())
        }
    };
    let calls = vec![
        delegate("explore", "quick", false),
        delegate("general", "slow", false),
    ];
    let rig = Rig::new(script(calls, work));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;
    let session = host.session_log.path().unwrap().to_path_buf();
    gates[0].open();
    while host.subagents.running() > 1 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    host.subagents.shutdown().await;
    assert_eq!(host.subagents.running(), 0);
    drop(host);

    let source = Some(session.display().to_string());
    let fork = StartupOptions {
        fork_session: source.clone(),
        ..rig.options()
    };
    let resume = StartupOptions {
        session: source,
        ..rig.options()
    };
    // 复制出来的会话旁边没有它们的记录，要到原来的会话那里找。
    for options in [fork, resume.clone(), resume] {
        let mut host = rig.open(options).await;
        turn(&mut host, "and?").await;
        assert_eq!(mentions(&rig, "\"explore it\" finished"), 1);
        assert_eq!(mentions(&rig, "found it"), 1);
        assert_eq!(
            mentions(&rig, "\"general it\" was stopped before it finished"),
            1
        );
    }
}

/// 压缩时另发的请求，没有角色。
fn asks_for_a_summary(body: &Value) -> bool {
    system(body).starts_with("You are a context summarization assistant.")
}

/// 子代理自己压缩之后，任务原文还在。
#[tokio::test]
async fn the_task_survives_compaction() {
    let calls = vec![delegate("general", "keep every tab", true)];
    let rig = Rig::new(move |body: &Value| {
        let said = said(body);
        match said.last() {
            _ if asks_for_a_summary(body) => Answer::Say("## Goal\nsomething".into()),
            Some((_, text)) if text == "go" => Answer::Call(calls.clone()),
            Some((_, text)) if text == "keep every tab" => {
                Answer::CallAt(35_000, vec![("read", json!({"path":"AGENTS.md"}))])
            }
            _ => Answer::Say("done".into()),
        }
    });
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;

    let last = rig.delegated().pop().unwrap();
    let said = said(&last);
    assert!(
        said.iter().any(|(_, text)| text.contains("<summary>")),
        "{said:?}"
    );
    let repeated = "Your task, word for word:\n\nkeep every tab";
    assert_eq!(said.last().unwrap().1, repeated);
}

/// 不保存会话时，记录留在内存里，换分支时照样找得到。
#[tokio::test]
async fn without_a_session_file_reports_are_kept_in_memory() {
    let gate = Gate::default();
    let work = {
        let gate = gate.clone();
        move |_: &str, _: &Value| {
            gate.wait();
            Answer::Say("found it".into())
        }
    };
    let rig = Rig::new(script(vec![delegate("explore", "look", false)], work));
    let options = StartupOptions {
        no_session: true,
        ..rig.options()
    };
    let mut host = rig.open(options).await;
    turn(&mut host, "go").await;
    gate.open();
    all_done(&host).await;

    let leaf = host.agent.active_leaf_id().unwrap().to_owned();
    let plugin_marks = host.agent.tools().plugin_marks();
    let branch = host.session_log.branch(Some(&leaf), &plugin_marks);
    host.agent.open_branch(branch.unwrap().entries);
    turn(&mut host, "and?").await;
    assert_eq!(mentions(&rig, "found it"), 1);
}

/// 做完的、没做完的、出错的和用户停掉的，从记录里读回来的报告和当时送来的一字不差。
#[tokio::test]
async fn a_report_read_back_is_the_one_that_was_sent() {
    let gate = Gate::default();
    let work = {
        let gate = gate.clone();
        move |task: &str, body: &Value| match task {
            "stop" if answered(body) => {
                thread::sleep(Duration::from_secs(5));
                Answer::Say("too late".into())
            }
            "stop" => Answer::Call(vec![("read", json!({"path":"AGENTS.md"}))]),
            "long" => {
                gate.wait();
                Answer::Call(vec![("read", json!({"path":"AGENTS.md"}))])
            }
            task => {
                gate.wait();
                match task {
                    "fail" => Answer::Refuse,
                    _ => Answer::Say("found it".into()),
                }
            }
        }
    };
    let calls = ["work", "fail", "stop", "long"].map(|task| delegate("general", task, false));
    let rig = Rig::new(script(calls.to_vec(), work));
    let options = StartupOptions {
        max_tool_rounds: Some(3),
        ..rig.options()
    };
    let mut host = rig.open(options).await;
    turn(&mut host, "go").await;
    let leaf = host.agent.active_leaf_id().unwrap().to_owned();
    // 用户直接对它说过的话，报告里也有。
    let id = host.subagents.list()[0].id.clone();
    host.subagents.tell(&id, "mind the tabs").await.unwrap();
    gate.open();
    // 等另两个结束、它读完文件再停。
    let read = |rig: &Rig| rig.delegated().iter().any(answered);
    while host.subagents.running() > 1 || !read(&rig) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    for member in host.subagents.list() {
        assert!(host.subagents.stop(&member.id));
    }
    while host.subagents.reported().len() < 4 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let reports = |rig: &Rig| {
        let said = said(rig.requests().last().unwrap());
        let texts = said.into_iter().map(|(_, text)| text);
        let mut reports: Vec<_> = texts.filter(|text| text.starts_with("[subagent")).collect();
        reports.sort();
        reports
    };
    let cancellation = ahx_host::CancellationToken::new();
    host.agent.run_queued(cancellation, |_| {}).await.unwrap();
    let sent = reports(&rig);
    assert_eq!(sent.len(), 4, "{sent:?}");
    for part in [
        "finished",
        "\nError: ",
        "was stopped by the user",
        "stopped at its tool round limit",
        "The user spoke to it directly:\n> mind the tabs\n\nfound it",
    ] {
        assert!(sent.iter().any(|report| report.contains(part)), "{sent:?}");
    }

    let plugin_marks = host.agent.tools().plugin_marks();
    let branch = host.session_log.branch(Some(&leaf), &plugin_marks);
    host.agent.open_branch(branch.unwrap().entries);
    turn(&mut host, "and?").await;
    assert_eq!(reports(&rig), sent);
}

/// 主会话说 `go` 时派出 `task` 并等着，说 `ask` 时对它说 `follow_up` 并等着。
fn conversation(
    task: &'static str,
    follow_up: &'static str,
    work: impl Fn(&str, &Value) -> Answer + Send + Sync + 'static,
) -> impl Fn(&Value) -> Answer + Send + Sync + 'static {
    move |body| {
        let said = said(body);
        let last = &said.last().unwrap().1;
        if from_subagent(body) {
            return work(last, body);
        }
        match last.as_str() {
            "go" => Answer::Call(vec![delegate("general", task, true)]),
            "ask" => {
                let reports = said.iter().rev();
                let mut ids = reports.filter_map(|(_, text)| text.strip_prefix("[subagent "));
                let id = ids.next().unwrap().split(' ').next();
                let input = json!({
                    "agent":id, "message":follow_up, "run_in_background":false
                });
                Answer::Call(vec![("agent_send", input)])
            }
            _ if asks_for_a_summary(body) => Answer::Say("## Goal\nsomething".into()),
            _ => Answer::Say("ok".into()),
        }
    }
}

/// 接着用同一个：提示词、工具、模型和说过的话都在，写进同一份记录。
#[tokio::test]
async fn a_follow_up_continues_with_everything_it_knows() {
    let rig = Rig::new(conversation("look", "and the tests?", |last, _| {
        Answer::Say(format!("{last}: fine"))
    }));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;
    // 主会话换了模型，它不跟着换。
    let plain = host.catalog.exact("p/plain-1").unwrap();
    let switch = host.catalog.connect(plain).unwrap();
    host.agent
        .set_model(switch.model, switch.temperature, switch.max_tool_rounds);
    host.catalog.entries()[plain].record(&mut host.agent);
    turn(&mut host, "ask").await;

    let [first, second] = rig.delegated().try_into().unwrap();
    assert_eq!(system(&second), system(&first));
    assert_eq!(second["tools"], first["tools"]);
    assert_eq!(second["model"], "deep-1");
    assert_eq!(second["reasoning_effort"], first["reasoning_effort"]);
    let texts: Vec<_> = said(&second).into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, ["look", "look: fine", "and the tests?"]);
    assert_eq!(mentions(&rig, "\"general it\" finished"), 2);
    assert_eq!(mentions(&rig, "\n\nand the tests?: fine"), 1);

    let files = transcripts(host.session_log.path().unwrap());
    assert_eq!(files.len(), 1);
    let lines = lines(&files[0]);
    let endings = lines.iter().filter(|line| line["type"] == "turn_status");
    assert_eq!(endings.count(), 2);
}

/// 从复制出来的会话里接着用，写在自己这边的一份里，原来那份不动；这次运行关掉的工具它也没有。
#[tokio::test]
async fn a_forked_session_continues_its_own_copy() {
    let rig = Rig::new(conversation("look", "and the tests?", |last, _| {
        Answer::Say(format!("{last}: fine"))
    }));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;
    let source = host.session_log.path().unwrap().to_path_buf();
    drop(host);
    let original = &transcripts(&source)[0];
    let before = fs::read(original).unwrap();

    let fork = StartupOptions {
        fork_session: Some(source.display().to_string()),
        exclude_tools: Some("bash".into()),
        ..rig.options()
    };
    let mut host = rig.open(fork).await;
    turn(&mut host, "ask").await;
    let copies = transcripts(host.session_log.path().unwrap());
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].file_name(), original.file_name());
    assert_eq!(fs::read(original).unwrap(), before);
    assert!(fs::read(&copies[0]).unwrap().starts_with(&before));

    let [first, second] = rig.delegated().try_into().unwrap();
    assert_eq!(said(&second).len(), 3);
    assert!(tools(&first).contains(&"bash") && !tools(&second).contains(&"bash"));
}

/// 压缩之后补发的不只是最初的任务，还有后来说的话，用户直接说的也算。
#[tokio::test]
async fn later_messages_survive_compaction_too() {
    let rig = Rig::new(conversation("look", "keep every tab", |last, _| {
        if last == "keep every tab" {
            return Answer::CallAt(35_000, vec![("read", json!({"path":"AGENTS.md"}))]);
        }
        Answer::Say("done".into())
    }));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;
    let records = transcripts(host.session_log.path().unwrap());
    let id = records[0].file_stem().unwrap().to_str().unwrap();
    host.subagents.tell(id, "be quick").await.unwrap();
    all_done(&host).await;
    turn(&mut host, "ask").await;
    let said = said(rig.delegated().last().unwrap());
    assert!(said.iter().any(|(_, text)| text.contains("<summary>")));
    assert_eq!(
        said.last().unwrap().1,
        "Your task, word for word:\n\nlook\n\nWhat the user wrote to you directly, word for word:\n\nbe quick\n\nA later message about it, word for word:\n\nkeep every tab"
    );
}

/// 角色文件里写的模型、工具和要求都用上；项目里的要先信任，没开 `agent` 时不必问。
#[tokio::test]
async fn role_files_and_model_choices_reach_the_request() {
    let call = |input: Value| ("agent", input);
    let calls = vec![
        call(
            json!({"description":"a", "prompt":"a", "subagent_type":"eyes", "run_in_background":false}),
        ),
        call(json!({"description":"b", "prompt":"b", "model":"plain", "run_in_background":false})),
        call(json!({"description":"c", "prompt":"c", "model":"nope", "run_in_background":false})),
        // 写的就是主会话自己的模型。
        call(json!({"description":"d", "prompt":"d", "model":"deep", "run_in_background":false})),
    ];
    let rig = Rig::new(script(calls, |_, _| Answer::Say("done".into())));
    let roles = rig.work().join(".ahx/agents");
    fs::create_dir_all(&roles).unwrap();
    let text = "---\nname: eyes\ndescription: looks at pictures\nmodel: plain\ntools: read\n---\nOnly look.\n";
    fs::write(roles.join("eyes.md"), text).unwrap();
    let options = |trusted: bool| StartupOptions {
        trust_project_files: Some(trusted),
        ..rig.options()
    };

    let mut host = rig.open(options(true)).await;
    assert!(host.file_warnings.is_empty(), "{:?}", host.file_warnings);
    assert_eq!(host.roles, ["eyes"]);
    turn(&mut host, "go").await;
    let parent = &rig.requests()[0];
    let offered = parent["tools"].as_array().unwrap().iter();
    let agent = offered
        .clone()
        .find(|tool| tool["function"]["name"] == "agent");
    let properties = &agent.unwrap()["function"]["parameters"]["properties"];
    let types = &properties["subagent_type"]["enum"];
    assert_eq!(types, &json!(["general", "explore", "eyes"]));
    assert_eq!(properties["model"]["enum"], json!(["deep", "plain"]));
    for body in rig.delegated() {
        let task = &said(&body)[0].1;
        let model = if task == "d" { "deep-1" } else { "plain-1" };
        assert_eq!(body["model"], model);
        let eyes = task == "a";
        assert_eq!(tools(&body).len(), if eyes { 1 } else { 5 });
        assert_eq!(system(&body).contains("Only look.\n</role>"), eyes);
    }
    // 只有和主会话不同时才写出模型。
    let records = transcripts(host.session_log.path().unwrap());
    let mut shown: Vec<_> = records
        .iter()
        .map(|file| lines(file).remove(0)["agent"].take())
        .map(|agent| (agent["label"].clone(), agent["model"].clone()))
        .collect();
    shown.sort_by_key(|(label, _)| label.to_string());
    let plain = json!("plain");
    assert_eq!(
        shown,
        [
            (json!("a"), plain.clone()),
            (json!("b"), plain),
            (json!("d"), Value::Null)
        ]
    );
    let unknown = "Unknown model \"nope\". Available: deep, plain";
    assert_eq!(mentions(&rig, unknown), 1);

    let host = rig.open(options(false)).await;
    assert_eq!(host.skipped_prompt_files, std::slice::from_ref(&roles));
    // 不指定信不信任也不会来问：没有 `agent`，这些文件用不到。
    let plain = StartupOptions {
        tools: Some("read".into()),
        ..rig.options()
    };
    assert!(rig.open(plain).await.skipped_prompt_files.is_empty());
}

/// 编号是模型写的，写成路径也够不到别的会话。
#[tokio::test]
async fn a_made_up_id_cannot_reach_other_files() {
    let rig = Rig::new(script(vec![delegate("explore", "look", true)], |_, _| {
        Answer::Say("done".into())
    }));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;
    let session = host.session_log.path().unwrap();
    let before = fs::read(session).unwrap();

    let name = session.file_stem().unwrap().to_str().unwrap();
    let id = format!("../{name}");
    let reached = session.with_extension("agents").join(format!("{id}.jsonl"));
    assert!(reached.is_file());
    let input = json!({"agent":id, "message":"hello"});
    let context = ToolContext::new(host.agent.session_id(), rig.work());
    let tool = host.agent.tools().get("agent_send").unwrap();
    let error = tool.execute(input, context).await.unwrap_err().to_string();
    assert_eq!(
        error,
        format!("There is no subagent \"{id}\" in this session.")
    );
    assert_eq!(fs::read(session).unwrap(), before);
}

fn spoken(message: &Message) -> Option<String> {
    match message {
        Message::User(user) => Some(format!("task: {}", user.content)),
        Message::Custom(custom) => Some(format!("user: {}", ahx_host::said_by_user(custom)?)),
        Message::Assistant(reply) => Some(reply.text()),
        _ => None,
    }
}

/// 用户进去看，直接对它说话：在跑的读到之后接着做，做完的又跑起来，一直在看的都看得到。
#[tokio::test]
async fn the_user_can_watch_one_and_speak_to_it() {
    let gate = Gate::default();
    let work = {
        let gate = gate.clone();
        move |_: &str, body: &Value| {
            gate.wait();
            let last = said(body).pop().unwrap().1;
            Answer::Say(format!("re: {}", last.rsplit('\n').next().unwrap()))
        }
    };
    let rig = Rig::new(script(vec![delegate("general", "look", false)], work));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;
    let subagents = host.subagents.clone();
    let id = subagents.list()[0].id.clone();
    let mut watch = subagents.watch(&id).unwrap();
    assert_eq!(
        (watch.model.as_str(), watch.context_usage.context_window),
        ("deep", 40_000)
    );
    assert_eq!(watch.thinking_level, ThinkingLevel::Low);

    subagents.tell(&id, "mind the tabs").await.unwrap();
    assert_eq!(subagents.waiting(&id), ["mind the tabs"]);
    gate.open();
    all_done(&host).await;
    let (_, read) = said(rig.delegated().last().unwrap()).pop().unwrap();
    assert!(read.starts_with("The user wrote this to you directly."));
    assert!(read.ends_with("\n\nmind the tabs"), "{read}");
    assert_eq!(subagents.reported()[0].told, ["mind the tabs"]);

    // 说过的话，加上最后那条结局。任务可能还没写进记录，也可能已经写进去了。
    let mut shown = || -> Vec<String> {
        let events = std::iter::from_fn(|| watch.events.try_recv().ok());
        let events = events.filter_map(|(_, event)| match event {
            AgentEvent::MessageAdded { message } => spoken(&message),
            AgentEvent::EntryAppended { .. } => Some("end".into()),
            _ => None,
        });
        let recorded = std::mem::take(&mut watch.entries).into_iter();
        let recorded = recorded.filter_map(|entry| match entry.payload {
            EntryPayload::Message(message) => spoken(&message),
            _ => None,
        });
        recorded.chain(events).collect()
    };
    let first = [
        "task: look",
        "re: look",
        "user: mind the tabs",
        "re: mind the tabs",
        "end",
    ];
    assert_eq!(shown(), first);

    // 主会话还没读到上一份报告，用户又接着问。
    subagents.tell(&id, "and then?").await.unwrap();
    all_done(&host).await;
    assert_eq!(shown(), ["user: and then?", "re: and then?", "end"]);
    assert_eq!(subagents.past(&id).unwrap().told, ["and then?"]);
    let ids: Vec<_> = subagents.reported().iter().map(|r| r.id.clone()).collect();
    assert_eq!(ids, [id.clone(), id.clone()]);
    turn(&mut host, "so?").await;
    assert_eq!(mentions(&rig, "The user spoke to it directly:"), 2);
    assert!(subagents.reported().is_empty());

    // 之后再进去，全在记录里。
    let mut again = subagents.watch(&id).unwrap();
    let recorded = again
        .entries
        .iter()
        .filter_map(|entry| match &entry.payload {
            EntryPayload::Message(message) => spoken(message),
            _ => None,
        });
    assert_eq!(recorded.count(), 6);
    assert!(again.events.try_recv().is_err());
    let error = subagents.watch("abc").err().unwrap();
    assert_eq!(error.to_string(), "Its transcript is missing");
}
