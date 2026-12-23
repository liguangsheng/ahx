//! 后台命令从启动到结果送达：发出的请求，写下的会话记录，续接之后怎么补。

// 其余的由子代理的测试用。
#[allow(dead_code)]
mod support;

use ahx_core::ToolContext;
use ahx_host::{CancellationToken, PreparedHost, StartupOptions};
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};
use support::{Answer, Rig, said, turn};

fn options(rig: &Rig) -> StartupOptions {
    StartupOptions {
        tools: Some("+bash_background".into()),
        ..rig.options()
    }
}

/// 听到 `go` 就启动 `command`，其余一律答 `ok`。
fn script(command: String) -> impl Fn(&Value) -> Answer + Send + Sync + 'static {
    move |body| match said(body).last() {
        Some((_, text)) if text == "go" => {
            let input = json!({ "command": command, "description": "Full build" });
            Answer::Call(vec![("bash_background", input)])
        }
        _ => Answer::Say("ok".into()),
    }
}

/// 像界面那样，有结果送来时再起一轮。
async fn woken(host: &mut PreparedHost) {
    let queue = host.agent.queue_handle();
    let arrival = async {
        while !queue.has_notices() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let arrival = tokio::time::timeout(Duration::from_secs(10), arrival);
    arrival.await.expect("结果一直没有送来");
    let turn = host.agent.run_queued(CancellationToken::new(), |_| {});
    assert!(turn.await.is_some());
}

fn last_request(rig: &Rig) -> Vec<(String, String)> {
    said(rig.requests().last().unwrap())
}

/// 启动时返回的话里写着输出在哪个文件，用完删掉。
fn forget(started: &str) {
    let mut words = started.split_whitespace();
    let file = words.find(|word| word.contains("ahx-bash-")).unwrap();
    fs::remove_file(file.trim_end_matches('.')).unwrap();
}

#[tokio::test]
async fn the_result_starts_a_turn_of_its_own() {
    // 出现这个文件之前不结束，免得赶上还在进行的那一轮。
    let rig = Rig::new(script(
        "until [ -e gate ]; do sleep 0.01; done; exit 2".into(),
    ));
    let mut host = rig.open(options(&rig)).await;
    turn(&mut host, "go").await;
    let before = last_request(&rig);
    let [_, _, (role, started)] = &before[..] else {
        panic!("应该是用户的话、调用和它的结果：{before:?}");
    };
    assert_eq!(role, "tool");
    assert!(started.starts_with("Started command "), "{started}");
    assert_eq!(host.jobs.list()[0].label, "Full build");

    fs::write(rig.work().join("gate"), "").unwrap();
    woken(&mut host).await;
    let after = last_request(&rig);
    let [(_, reply), (role, notice)] = &after[before.len()..] else {
        panic!("应该只多出上一条回答和通知：{after:?}");
    };
    assert_eq!((reply.as_str(), role.as_str()), ("ok", "user"));
    let (head, body) = notice.split_once("\n\n").unwrap();
    assert!(head.contains("\"Full build\" exited with code 2"), "{head}");
    assert_eq!(body, "(no output)");
    assert!(host.jobs.list().is_empty());
    forget(started);
}

/// 关掉 ahx 时还没有结果的，续接后第一次请求就说明，只说一次。
#[tokio::test]
async fn a_result_that_never_arrived_is_explained_after_resuming() {
    let rig = Rig::new(script("sleep 60".into()));
    let mut host = rig.open(options(&rig)).await;
    turn(&mut host, "go").await;
    let started = last_request(&rig)[2].1.clone();
    let session = host.session_log.path().unwrap().to_owned();
    host.jobs.shutdown().await;
    assert!(!host.agent.queue_handle().has_notices());
    forget(&started);
    drop(host);

    let resume = |session: &Path| StartupOptions {
        session: Some(session.display().to_string()),
        ..options(&rig)
    };
    for _ in 0..2 {
        let mut host = rig.open(resume(&session)).await;
        turn(&mut host, "and?").await;
        let said = last_request(&rig);
        let explained: Vec<_> = said
            .iter()
            .filter(|(_, text)| text.contains("was stopped before its result arrived"))
            .collect();
        assert_eq!(explained.len(), 1, "{said:?}");
        assert_eq!(said.last().unwrap().1, "and?");
    }
}

/// 模型用 `bash` 等一条命令时用户插了话，启用了才转到后台。
/// 时钟停住后，没有别的事时马上跳到下一个定时，不用真的等。
#[tokio::test]
async fn bash_gives_way_to_the_user_only_when_enabled() {
    let rig = Rig::new(|_| Answer::Say("ok".into()));
    for (options, expected) in [(rig.options(), None), (options(&rig), Some("moved"))] {
        let host = rig.open(options).await;
        let agent = &host.agent;
        agent.queue_handle().steer("wait");
        let context = ToolContext::new(agent.session_id(), rig.work());
        let bash = agent.tools().get("bash").unwrap();
        tokio::time::pause();
        let call = bash.execute(json!({ "command": "sleep 60" }), context);
        let ended = tokio::time::timeout(Duration::from_secs(600), call).await;
        tokio::time::resume();
        let moved = ended.ok().map(|output| output.unwrap().content);
        let moved = moved.as_deref();
        assert_eq!(moved.map(|_| "moved"), expected, "{moved:?}");
        host.jobs.shutdown().await;
        moved.map(forget);
    }
}

/// 没启用时请求里没有这两个工具；没有界面时启用了也没有。
#[tokio::test]
async fn nothing_changes_unless_it_is_enabled() {
    let rig = Rig::new(|_| Answer::Say("ok".into()));
    for (options, expected) in [
        (rig.options(), false),
        (options(&rig), true),
        (
            StartupOptions {
                interactive: false,
                ..options(&rig)
            },
            false,
        ),
    ] {
        let mut host = rig.open(options).await;
        turn(&mut host, "hello").await;
        let request = rig.requests().last().unwrap().to_string();
        assert_eq!(request.contains("bash_background"), expected);
        assert_eq!(request.contains("bash_stop"), expected);
    }
}
