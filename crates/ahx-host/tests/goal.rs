//! `/goal` 从设下到达成：评估和复核各发出什么请求，用量记在哪里，压缩和续接之后还在不在。

// 其余的由别的测试用。
#[allow(dead_code)]
mod support;

use ahx_host::{
    CancellationToken, PreparedHost, StartupOptions, TurnEndReason, goals::Outcome, jobs::Stopper,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use support::{Answer, Rig, from_subagent, said, turn};

const REVIEWER: &str = "a separate reviewer of its work";

fn last_said(body: &Value) -> String {
    said(body).pop().unwrap().1
}

/// 主会话答 `work`；评估答 `check`；复核说没有问题。
fn script(
    work: impl Fn(&Value) -> Answer + Send + Sync + 'static,
    check: impl Fn(&Value) -> String + Send + Sync + 'static,
) -> impl Fn(&Value) -> Answer + Send + Sync + 'static {
    move |body| match last_said(body) {
        _ if from_subagent(body) => Answer::Say("Looked around.\nVERDICT: met".into()),
        text if text.contains(REVIEWER) => Answer::Say(check(body)),
        _ => work(body),
    }
}

fn met(_: &Value) -> String {
    json!({"ok": true, "reason": "all green"}).to_string()
}

/// 跑排着的那一轮。
async fn run(host: &mut PreparedHost) {
    let turn = host.agent.run_queued(CancellationToken::new(), |_| {});
    let result = turn.await.unwrap();
    assert_eq!(result.end_reason, TurnEndReason::Completed);
}

fn path(host: &PreparedHost) -> String {
    host.session_log.path().unwrap().display().to_string()
}

fn resume(rig: &Rig, session: String) -> StartupOptions {
    StartupOptions {
        session: Some(session),
        ..rig.options()
    }
}

fn tools(body: &Value) -> Vec<&str> {
    let tools = body["tools"].as_array().unwrap().iter();
    tools
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_goal_is_checked_and_reviewed_before_it_ends() {
    let rig = Rig::new(script(|_| Answer::Say("done".into()), met));
    let mut host = rig.open(rig.options()).await;
    host.goal.set("tests pass");
    run(&mut host).await;
    assert_eq!(host.goal.outcome(), Some(Outcome::Met));

    let requests = rig.requests();
    let [work, check, review] = requests.as_slice() else {
        panic!("{requests:#?}");
    };
    // 评估和平常的请求只差末尾：回复，和问的话。
    let mut expected = work.clone();
    let messages = expected["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "assistant", "content": "done"}));
    messages.push(json!({"role": "user", "content": last_said(check)}));
    assert_eq!(check["messages"], expected["messages"]);
    assert_eq!(check, &expected);

    // 复核的那个只能看，看不到主会话说过什么，只有它最后的话。
    assert!(from_subagent(review));
    assert_eq!(tools(review), ["read", "bash", "grep"]);
    let task = last_said(review);
    assert!(task.contains("\n\n> done\n\n"), "{task}");
    assert!(task.contains("because: all green"), "{task}");

    // 三次请求的用量都算在目标上，也都算进会话的合计。
    let file = fs::read_to_string(path(&host)).unwrap();
    let lines = file
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let mut ended = lines.filter(|line| line["details"]["event"] == "met");
    let ended = ended.next().unwrap();
    assert_eq!(ended["details"]["tokens"], 36);
    assert_eq!(ended["details"]["audit"]["outcome"], "passed");
    let again = rig.open(resume(&rig, path(&host))).await;
    let tokens = again.replies.iter().map(|reply| reply.usage.total_tokens);
    assert_eq!(tokens.collect::<Vec<_>>(), [12, 12, 12]);
    assert_eq!(again.goal.status(), None);

    // 会话列表里用它当标题。
    let sessions = host.session_store.list_current();
    assert_eq!(sessions[0].first_message, "/goal tests pass");
    assert!(sessions[0].search_text.contains("tests pass"));
}

/// 设下目标的那条早就压缩掉了，续接之后目标还在。
#[tokio::test]
async fn a_goal_outlives_compactions() {
    let work = |body: &Value| match last_said(body) {
        text if text.contains("with /goal. It is met when") => {
            // 上下文快满了，工具做完就压缩。
            Answer::CallAt(35_000, vec![("bash", json!({"command": "echo hi"}))])
        }
        _ => Answer::Say("done".into()),
    };
    let rig = Rig::new(script(work, |_| "Looks fine.".into()));
    let mut host = rig.open(rig.options()).await;
    host.goal.set("tests pass");
    run(&mut host).await;
    let status = host.goal.status().unwrap();
    let paused = "the check gave no usable answer";
    assert_eq!(status.paused.as_deref(), Some(paused));

    let told = "was just compacted. The goal the user set with /goal still applies";
    let requests = rig.requests();
    let own = requests
        .iter()
        .filter(|body| !last_said(body).contains(REVIEWER));
    let reminded = own.filter(|body| last_said(body).contains(told)).count();
    assert_eq!(reminded, 1, "压缩后的第一次请求以它结尾");

    turn(&mut host, "more").await;
    let compacted = host.agent.compact(None, CancellationToken::new(), |_| {});
    compacted.await.unwrap();
    let in_context =
        |host: &PreparedHost| format!("{:?}", host.agent.entries()).contains("/goal tests pass");
    assert!(!in_context(&host));

    let mut again = rig.open(resume(&rig, path(&host))).await;
    assert!(!in_context(&again));
    let known = again.goal.status().unwrap();
    assert_eq!(known.condition, "tests pass");
    assert_eq!(known.spent.tokens, host.goal.status().unwrap().spent.tokens);
    turn(&mut again, "go on").await;
    let last = rig.requests().pop().unwrap();
    assert!(said(&last).iter().any(|(_, text)| text.contains(told)));
}

/// 后台在跑的告诉评估；它说在等时这一轮结束，等的东西没有了就不算在等。
#[tokio::test]
async fn background_work_is_something_to_wait_for() {
    let work = |body: &Value| match said(body).pop().unwrap() {
        (role, _) if role == "tool" => Answer::Say("Waiting for it.".into()),
        _ => {
            let input = json!({"command": "sleep 60", "description": "Full build"});
            Answer::Call(vec![("bash_background", input)])
        }
    };
    let check =
        |_: &Value| json!({"ok": false, "waiting": true, "reason": "the build"}).to_string();
    let rig = Rig::new(script(work, check));
    let options = StartupOptions {
        tools: Some("+bash_background".into()),
        ..rig.options()
    };
    let mut host = rig.open(options).await;
    host.goal.set("the build passes");
    run(&mut host).await;
    let question = last_said(rig.requests().last().unwrap());
    assert!(question.contains("- Full build (bash, 0s)"), "{question}");
    assert!(host.goal.status().unwrap().waiting);

    let job = host.jobs.list().remove(0);
    host.jobs.stop(&job.id, Stopper::User);
    // 正在停的也不算。
    assert!(!host.goal.status().unwrap().waiting);
    host.jobs.shutdown().await;
    fs::remove_file(job.file.unwrap()).unwrap();
}

/// 一上来就设下目标的会话，第一次请求之前就写进文件，中途退出也不会丢。
#[tokio::test]
async fn a_session_that_opens_with_a_goal_is_saved_right_away() {
    let file: Arc<OnceLock<PathBuf>> = Arc::default();
    let saved = Arc::new(AtomicBool::new(false));
    let work = {
        let (file, saved) = (Arc::clone(&file), Arc::clone(&saved));
        move |_: &Value| {
            let text = fs::read_to_string(file.get().unwrap()).unwrap_or_default();
            saved.store(text.contains("/goal tests pass"), Ordering::SeqCst);
            Answer::Say("done".into())
        }
    };
    let rig = Rig::new(script(work, met));
    let mut host = rig.open(rig.options()).await;
    file.set(path(&host).into()).unwrap();
    host.goal.set("tests pass");
    run(&mut host).await;
    assert!(saved.load(Ordering::SeqCst), "第一次请求时还没有存");
}

/// 复制出来的会话不带目标，再续接也不会回来。
#[tokio::test]
async fn a_copied_session_has_no_goal() {
    let rig = Rig::new(script(
        |_| Answer::Say("done".into()),
        |_| "Looks fine.".into(),
    ));
    let mut host = rig.open(rig.options()).await;
    host.goal.set("tests pass");
    run(&mut host).await;
    let options = StartupOptions {
        fork_session: Some(path(&host)),
        ..rig.options()
    };
    let mut copy = rig.open(options).await;
    assert_eq!(copy.goal.status(), None);
    let before = rig.requests().len();
    turn(&mut copy, "hello").await;
    assert_eq!(rig.requests().len(), before + 1, "没有目标，不评估");

    let again = rig.open(resume(&rig, path(&copy))).await;
    assert_eq!(again.goal.status(), None);
    let original = rig.open(resume(&rig, path(&host))).await;
    assert!(original.goal.status().is_some());
}
