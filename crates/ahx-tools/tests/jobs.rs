//! 后台命令的登记处：启动、停下、送结果，以及 `bash` 等到一半交过来的。进程都是真的。

use ahx_core::{
    AgentQueue, CancellationToken, CustomMessage, SessionId, Tool, ToolContext, ToolError,
    ToolOutput, now_unix_ms,
};
use ahx_tools::{
    Shell,
    jobs::{Ending, Job, Jobs, Report, Stopper, Wording},
};
use serde_json::json;
use std::{
    collections::HashSet,
    fs,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const WORDING: Wording = Wording {
    moved: |job| ToolOutput {
        content: format!("moved {}", job.label),
        images: Vec::new(),
        details: Some(json!({ "job": job.id })),
    },
    notice: |report| CustomMessage {
        custom_type: "job".into(),
        content: report.label.clone(),
        display: true,
        details: None,
    },
};

struct Rig {
    jobs: Jobs,
    parent: AgentQueue,
    root: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let (jobs, parent) = (Jobs::default(), AgentQueue::default());
        jobs.report_to(parent.clone(), WORDING);
        let root = tempfile::tempdir().unwrap();
        Self { jobs, parent, root }
    }

    fn start(&self, label: &str, command: &str) -> Job {
        self.start_within(label, command, None)
    }

    fn start_within(&self, label: &str, command: &str, timeout: Option<f64>) -> Job {
        let (shell, root) = (Shell::default(), self.root.path());
        let started = self
            .jobs
            .start(&shell, root, command, label.into(), timeout);
        started.unwrap()
    }

    /// 等到有结果，取回还没读到的那一份。
    async fn report(&self) -> Report {
        until("有结果", || !self.jobs.reported().is_empty()).await;
        Report::clone(&self.jobs.reported()[0])
    }

    fn bash(&self) -> Box<dyn Tool> {
        let shell = Shell::default().with_jobs(self.jobs.clone());
        shell.tools().remove(0)
    }

    fn context(&self) -> ToolContext {
        let (id, root) = (SessionId::new_v4(), self.root.path().to_path_buf());
        ToolContext::with_cancellation(id, root, CancellationToken::new())
    }

    fn last_line(&self, id: &str) -> String {
        let jobs = self.jobs.list();
        let job = jobs.iter().find(|job| job.id == id);
        job.map(|job| job.last_line.clone()).unwrap_or_default()
    }
}

/// 有的测试把时钟停住了，所以真的睡一会儿再让出去。
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
        tokio::task::yield_now().await;
    }
    panic!("一直没有等到：{what}");
}

fn alive(group: &str) -> bool {
    let mut check = Command::new("kill");
    check.args(["-0", "--", &format!("-{group}")]);
    check.stderr(Stdio::null()).status().unwrap().success()
}

fn ids<'a>(ids: impl IntoIterator<Item = &'a Job>) -> HashSet<String> {
    ids.into_iter().map(|job| job.id.clone()).collect()
}

fn forget(file: &Result<std::path::PathBuf, String>) {
    fs::remove_file(file.as_deref().unwrap()).unwrap();
}

#[tokio::test]
async fn the_result_arrives_when_it_exits() {
    let rig = Rig::new();
    let job = rig.start("say", "echo out; echo err >&2; exit 3");
    let file = job.file.clone().unwrap();
    let report = rig.report().await;
    assert_eq!(
        (report.id.as_str(), report.label.as_str()),
        (job.id.as_str(), "say")
    );
    assert_eq!(report.ending, Ending::Exited(3));
    let mut lines: Vec<&str> = report.output.lines().collect();
    lines.sort_unstable();
    assert_eq!((lines, report.size), (vec!["err", "out"], 8));
    assert_eq!(fs::read_to_string(&file).unwrap(), report.output);
    assert!(rig.jobs.list().is_empty() && rig.parent.has_notices());

    // 读到之后还查得到，输出从文件里读；文件没了就只剩怎么结束的。
    assert_eq!(rig.jobs.past(&job.id).unwrap().output, report.output);
    forget(&report.file);
    let past = rig.jobs.past(&job.id).unwrap();
    assert_eq!((past.output.as_str(), past.ending), ("", Ending::Exited(3)));
    assert!(rig.jobs.past("ffffffff").is_none());
}

#[tokio::test]
async fn its_progress_can_be_followed() {
    let rig = Rig::new();
    let job = rig.start("build", "echo compiling; echo linking; sleep 60");
    until("有输出", || rig.last_line(&job.id) == "linking").await;
    let file = job.file.clone().unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "compiling\nlinking\n");

    // 停下时把结果取走，就不另送通知。
    let report = rig.jobs.take(&job.id, Stopper::Model).await.unwrap();
    assert_eq!(report.ending, Ending::Stopped(Stopper::Model));
    assert_eq!(report.output, "compiling\nlinking\n");
    assert!(!rig.parent.has_notices() && rig.jobs.reported().is_empty());
    assert!(rig.jobs.take(&job.id, Stopper::Model).await.is_none());
    forget(&report.file);
}

/// 执行的什么、几点到几点、时限多长，结束之后还查得到；输出从头到尾都读得到。
#[tokio::test]
async fn it_can_be_looked_at_while_it_runs_and_afterwards() {
    let rig = Rig::new();
    let gate = rig.root.path().join("gate");
    let command = format!(
        "echo one\nuntil [ -e {} ]; do sleep 0.01; done; echo two",
        gate.display()
    );
    let before = now_unix_ms();
    let job = rig.start_within("steps", &command, Some(90.0));
    let mut follow = rig.jobs.follow(&job.id).unwrap();
    until("有输出", || rig.last_line(&job.id) == "one").await;
    assert_eq!(follow.read(99).unwrap(), "one\n");
    assert_eq!(follow.read(99).unwrap(), "");

    fs::write(&gate, "").unwrap();
    let report = rig.report().await;
    assert_eq!(follow.read(99).unwrap(), "two\n");
    assert_eq!(report.launch, job.launch);
    let launch = &report.launch;
    assert_eq!((&launch.command, launch.timeout), (&command, Some(90.0)));
    assert!((before..=report.ended_ms).contains(&launch.at_ms));
    assert!(report.ended_ms <= now_unix_ms());

    let mut again = rig.jobs.follow(&job.id).unwrap();
    assert_eq!(again.read(99).unwrap(), "one\ntwo\n");
    forget(&report.file);
    let gone = rig.jobs.follow(&job.id).err().unwrap();
    assert!(gone.contains("No such file"), "{gone}");
    assert!(rig.jobs.follow("ffffffff").is_err());
}

/// 用户自己停掉的不必马上告诉模型；停下的是整个进程组。
#[tokio::test]
async fn stopping_ends_the_group_and_does_not_wake() {
    let rig = Rig::new();
    let job = rig.start("serve", "sleep 60 & echo $$; wait");
    until("有输出", || !rig.last_line(&job.id).is_empty()).await;
    let group = rig.last_line(&job.id);
    assert!(alive(&group));
    assert!(rig.jobs.stop(&job.id, Stopper::User));
    let report = rig.report().await;
    assert_eq!(report.ending, Ending::Stopped(Stopper::User));
    assert!(!alive(&group));
    assert!(rig.parent.has_only_left());
    assert!(!rig.jobs.stop(&job.id, Stopper::User));
    forget(&report.file);
}

#[tokio::test]
async fn a_time_limit_ends_it() {
    let rig = Rig::new();
    rig.start_within("slow", "echo begin; sleep 60", Some(0.2));
    let report = rig.report().await;
    assert_eq!(report.ending, Ending::TimedOut(0.2));
    assert_eq!(report.output, "begin\n");
    forget(&report.file);
}

#[tokio::test]
async fn what_cannot_start_is_an_error() {
    let jobs = Jobs::default();
    let shell = Shell::default();
    let start = |root: &str, timeout| {
        let started = jobs.start(&shell, Path::new(root), "true", "x".into(), timeout);
        started.unwrap_err()
    };
    assert!(start("/nonexistent", None).starts_with("Working directory does not exist"));
    assert!(start("/", Some(-1.0)).starts_with("Invalid timeout"));
    assert!(jobs.list().is_empty());
}

/// 换了分支：不在上面的停下，还没读到的收回；在上面的接着跑，结果以后照样送来。
#[tokio::test]
async fn changing_branches_keeps_only_what_belongs() {
    let rig = Rig::new();
    let done = rig.start("done", "true");
    rig.report().await;
    let gate = rig.root.path().join("gate");
    let wait = format!("until [ -e {} ]; do sleep 0.01; done", gate.display());
    let [stays, goes] = ["stays", "goes"].map(|label| rig.start(label, &wait));

    let running = rig.jobs.keep(&ids([&done, &stays]));
    assert_eq!(running, ids([&stays]));
    assert!(!rig.parent.has_notices() && rig.jobs.reported().is_empty());
    until("停下一个", || rig.jobs.list().len() == 1).await;
    let left = rig.jobs.past(&goes.id).unwrap();
    assert_eq!(left.ending, Ending::Stopped(Stopper::Leaving));

    fs::write(&gate, "").unwrap();
    assert_eq!(rig.report().await.id, stays.id);
    assert_eq!(rig.jobs.reported().len(), 1);
    for job in [&done, &stays, &goes] {
        forget(&job.file);
    }
}

#[tokio::test]
async fn leaving_waits_for_all_of_them() {
    let rig = Rig::new();
    let jobs = ["a", "b"].map(|label| rig.start(label, "sleep 60 & echo $$; wait"));
    let started = || jobs.iter().all(|job| !rig.last_line(&job.id).is_empty());
    until("都有输出", started).await;
    let groups = jobs.each_ref().map(|job| rig.last_line(&job.id));
    rig.jobs.shutdown().await;
    assert!(groups.iter().all(|group| !alive(group)));
    assert!(rig.jobs.list().is_empty() && rig.jobs.reported().is_empty());
    jobs.iter().for_each(|job| forget(&job.file));
}

/// 模型在等一条长命令时用户插了话：命令接着跑，先回应用户，结果以后再送。
/// 时钟停住后，没有别的事时马上跳到下一个定时，不用真的等五秒。
#[tokio::test(start_paused = true)]
async fn a_long_command_moves_aside_for_the_user() {
    let rig = Rig::new();
    let gate = rig.root.path().join("gate");
    let command = format!(
        "echo one\nuntil [ -e {} ]; do sleep 0.01; done; echo two",
        gate.display()
    );
    let (bash, context) = (rig.bash(), rig.context());
    let input = json!({ "command": command, "timeout": 600 });
    let call = tokio::spawn(async move { bash.execute(input, context).await });
    for _ in 0..9 {
        tokio::task::yield_now().await;
    }
    std::thread::sleep(Duration::from_millis(60));
    let steered = now_unix_ms();
    rig.parent.steer("wait");
    let moved = call.await.unwrap();
    assert_eq!(moved.unwrap().content, "moved echo one …");
    let running = rig.jobs.list();
    assert_eq!(running.len(), 1);
    assert!(rig.jobs.reported().is_empty());
    let launch = &running[0].launch;
    assert_eq!((&launch.command, launch.timeout), (&command, Some(600.0)));
    // 从 `bash` 启动时算起，不是转过来的时候。
    assert!(launch.at_ms + 50 <= steered);

    fs::write(&gate, "").unwrap();
    let report = rig.report().await;
    // 交过来之前的输出也在。
    assert_eq!(report.output, "one\ntwo\n");
    let saved = fs::read_to_string(report.file.as_deref().unwrap()).unwrap();
    assert_eq!((saved, report.id), (report.output, running[0].id.clone()));
    forget(&report.file);
}

/// 马上就好的不转；收回了的话不算插话。
#[tokio::test]
async fn short_commands_and_withdrawn_words_change_nothing() {
    let rig = Rig::new();
    let (bash, context) = (rig.bash(), rig.context());
    rig.parent.steer("wait");
    let output = bash.execute(json!({ "command": "echo hi" }), context).await;
    assert_eq!(output.unwrap().content, "hi\n");
    rig.parent.clear();

    tokio::time::pause();
    let gate = rig.root.path().join("gate");
    let command = format!(
        "until [ -e {} ]; do sleep 0.01; done; exit 4",
        gate.display()
    );
    let (bash, context) = (rig.bash(), rig.context());
    let call =
        tokio::spawn(async move { bash.execute(json!({ "command": command }), context).await });
    rig.parent.steer("wait");
    // 让它开始计时，再把话收回。
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    rig.parent.clear();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    assert!(rig.jobs.list().is_empty() && !call.is_finished());
    fs::write(&gate, "").unwrap();
    until("命令结束", || call.is_finished()).await;
    let ended = call.await.unwrap().unwrap_err();
    assert!(matches!(ended, ToolError::Direct(text) if text.ends_with("exited with code 4")));
}
