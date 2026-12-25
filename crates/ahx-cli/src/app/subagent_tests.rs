//! 后台的报告什么时候送达，换会话、换分支和 `/stop` 时停下哪些。

use super::*;
use crate::test_support::{self, Screen, ctrl, last_notice, outline, press, reply, submit, user};
use crate::theme::Token;
use ahx_core::{ToolContext, ToolResultMessage};
use ahx_host::{CustomMessage, StartupOptions, TrustDecider, TrustDecision, TrustPrompt, prepare};
use crossterm::event::KeyCode;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};
use tempfile::TempDir;

struct NoTrust;

#[ahx_host::async_trait]
impl TrustDecider for NoTrust {
    async fn decide(&mut self, _: TrustPrompt) -> anyhow::Result<TrustDecision> {
        panic!("没有要信任的项目文件")
    }
}

/// 开着 `agent` 和 `bash_background` 的界面。服务端答一句 `done`；`answers` 为假时一直不答，
/// 派出去的就一直在跑。
pub(super) async fn app(answers: bool) -> (App, TempDir) {
    app_with(move |_| answers.then(|| "done".into())).await
}

/// 服务端看过请求体再决定怎么答；返回 None 时一直不答。
pub(super) async fn app_with(
    answer: impl Fn(&str) -> Option<String> + Send + 'static,
) -> (App, TempDir) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    thread::spawn(move || {
        let mut held = Vec::new();
        for mut stream in listener.incoming().flatten() {
            if let Some(answer) = answer(&request_body(&mut stream)) {
                let event = json!({
                    "choices":[{"index":0, "delta":{"content":answer}, "finish_reason":"stop"}],
                    "usage":{"prompt_tokens":900, "completion_tokens":100, "total_tokens":1000}
                });
                let body = format!("data: {event}\n\ndata: [DONE]\n\n");
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
            held.push(stream);
        }
    });

    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("settings.json");
    let settings = json!({
        "defaultTools":["+agent", "+bash_background"], "autoName":{"enabled":false}
    });
    std::fs::write(&config, settings.to_string()).unwrap();
    let options = StartupOptions {
        config_path: Some(config),
        workspace: Some(root.path().to_path_buf()),
        session_dir: Some(root.path().join("sessions")),
        base_url: Some(url),
        model: Some("m".into()),
        api_key: Some("x".into()),
        no_skills: true,
        no_context_files: true,
        interactive: true,
        ..StartupOptions::default()
    };
    let host = prepare(options, &mut NoTrust).await.unwrap().unwrap();
    let mut app = App::new(host.agent, host.session_log, host.workspace, true);
    app.session_store = Some(host.session_store);
    app.set_live_views(host.live_views);
    app.set_subagents(host.subagents);
    app.jobs = host.jobs;
    app.goal = Some(host.goal);
    app.rename = Some(host.rename);
    (app, root)
}

fn request_body(stream: &mut TcpStream) -> String {
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    let mut line = String::new();
    while reader
        .read_line(&mut line)
        .is_ok_and(|_| !line.trim().is_empty())
    {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
        line.clear();
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    String::from_utf8(body).unwrap()
}

/// 模型派出一个到后台，调用和结果都在会话里。
pub(super) async fn launch(app: &App) {
    call(
        app,
        "agent",
        json!({"description":"Map it", "prompt":"map"}),
    )
    .await;
}

/// 调用一个工具，结果记进会话，返回它的 `details`。
pub(super) async fn call(app: &App, name: &str, input: Value) -> Value {
    let mut agent = app.agent.lock().await;
    let context = ToolContext::new(agent.session_id(), "/".into());
    let tool = agent.tools().get(name).unwrap();
    let output = tool.execute(input, context).await.unwrap();
    let details = output.details.clone();
    agent.record_message(Message::ToolResult(ToolResultMessage {
        tool_call_id: "c".into(),
        tool_name: name.into(),
        content: output.content,
        details: output.details,
        is_error: false,
        asked: Vec::new(),
    }));
    details.unwrap()
}

fn report(details: Value) -> CustomMessage {
    CustomMessage {
        custom_type: "agent".into(),
        content: "[subagent a1 \"Map it\" finished]\nThis is…\n\nOne entry point.".into(),
        display: true,
        details: Some(details),
    }
}

fn finished() -> CustomMessage {
    report(json!({
        "agent":"a1", "role":"explore", "label":"Map it", "state":"finished",
        "tools":12, "tokens":45_200, "tookMs":80_000
    }))
}

/// 在会话树里跳到写着 `text` 的那一行。
pub(super) async fn jump(app: &mut App, text: &str) {
    submit(app, "/tree").await;
    let Some(Dialog::Tree(picker)) = &mut app.main.dialog else {
        panic!("会话树没有打开");
    };
    let shows = |row: &tree::Row| row.label.iter().any(|(_, shown)| shown.contains(text));
    let at = picker.visible().iter().position(|row| shows(row));
    picker.selected = at.unwrap();
    press(app, KeyCode::Enter).await;
}

pub(super) async fn until(mut done: impl FnMut() -> bool) {
    let waiting = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(10), waiting);
    waited.await.expect("一直没有等到");
}

#[tokio::test]
async fn a_report_starts_a_turn_when_nothing_is_in_the_way() {
    let (mut app, _root) = app(false).await;
    assert!(!app.start_queued_turn());
    app.agent_queue.post(finished());
    // 正在选会话或分支，对话马上可能换掉。
    app.open_resume_picker();
    assert!(app.main.dialog.is_some());
    assert!(!app.start_queued_turn());
    app.main.dialog = None;
    assert!(app.start_queued_turn());
    assert!(app.main.busy);
    until(|| !app.agent_queue.has_notices()).await;
}

/// 刚按过 `Esc`，先不打扰；下一句话把它一起带上。
#[tokio::test]
async fn after_an_interruption_reports_wait_for_the_user_to_speak() {
    let mut app = test_support::app();
    submit(&mut app, "hello").await;
    press(&mut app, KeyCode::Esc).await;
    assert!(!app.main.busy);
    app.agent_queue.post(finished());
    assert!(!app.start_queued_turn());

    submit(&mut app, "go on").await;
    until(|| !app.agent_queue.has_notices()).await;
    let added = std::iter::from_fn(|| app.event_rx.try_recv().ok());
    let added: Vec<_> = added.collect();
    for event in added {
        app.apply_event(event);
    }
    // 报告在前，模型最后看到的仍是用户的话。
    let lines = outline(&app);
    let [.., report, words] = lines.as_slice() else {
        panic!("{lines:?}");
    };
    assert!(report.starts_with("agent Done: [subagent a1"), "{lines:?}");
    assert_eq!(words, "user: go on");
}

#[tokio::test]
async fn stop_command_stops_them_all_without_starting_a_turn() {
    let (mut app, _root) = app(false).await;
    submit(&mut app, "/stop").await;
    assert_eq!(last_notice(&app), "Nothing is running in the background");
    launch(&app).await;
    launch(&app).await;
    assert_eq!(app.running().subagents, 2);
    submit(&mut app, "/stop").await;
    assert_eq!(last_notice(&app), "Stopped 2 subagents");
    assert_eq!(app.running().subagents, 0);
    let subagents = app.subagents.clone().unwrap();
    until(|| subagents.reported().len() == 2).await;
    assert!(!app.start_queued_turn());
}

#[tokio::test]
async fn leaving_the_session_or_the_branch_stops_them() {
    let (mut app, _root) = app(false).await;
    let say = async |app: &App, text: &str| app.agent.lock().await.record_message(reply(text));
    app.agent.lock().await.record_message(user("go"));
    say(&app, "before").await;
    launch(&app).await;
    say(&app, "launched").await;
    say(&app, "later").await;

    // 派出它的那次调用还在，接着跑。
    jump(&mut app, "launched").await;
    assert_eq!(last_notice(&app), "Navigated to selected point");
    assert_eq!(app.running().subagents, 1);
    jump(&mut app, "before").await;
    let stopped = "Navigated to selected point · stopped 1 subagent";
    assert_eq!(last_notice(&app), stopped);
    assert_eq!(app.running().subagents, 0);

    launch(&app).await;
    submit(&mut app, "/new").await;
    assert_eq!(
        last_notice(&app),
        "New session started · stopped 1 subagent"
    );
    app.shutdown().await;
    assert!(app.subagents.as_ref().unwrap().reported().is_empty());
}

#[tokio::test]
async fn their_usage_counts_until_the_session_changes() {
    let (mut app, _root) = app(true).await;
    launch(&app).await;
    until(|| app.agent_queue.has_notices()).await;
    app.poll_subagents().await;
    app.poll_subagents().await;
    assert_eq!((app.spending.input, app.spending.output), (900, 100));

    // 还没计入的属于原来的会话。
    launch(&app).await;
    until(|| app.running().subagents == 0).await;
    submit(&mut app, "/new").await;
    app.poll_subagents().await;
    assert_eq!(app.spending, Spending::default());
}

/// 晚到的报告和当场等到的画法一样：一行标题，展开后是报告原文。
#[tokio::test]
async fn a_late_report_is_one_line_that_opens() {
    let mut app = test_support::app();
    let message = Message::Custom(finished());
    app.apply_event(AgentEvent::MessageAdded { message });
    let screen = Screen::of(&mut app, 80, 16);
    let (_, y) = screen.find("Agent explore  Map it");
    let row = &screen.rows()[usize::from(y)];
    assert!(row.contains("Map it  12 tools · 45k tokens"), "{row}");
    assert!(row.trim_end().ends_with("1m 20s"), "{row}");
    assert!(!screen.contains("One entry point."));

    ctrl(&mut app, 'o').await;
    let screen = Screen::of(&mut app, 80, 16);
    assert!(screen.contains("One entry point."), "{}", screen.text());
    assert!(!screen.contains("This is…"));
}

/// 出错的那一行左边线也变红，原因太长时展开看全。
#[tokio::test]
async fn a_late_failure_stands_out() {
    let mut app = test_support::app();
    let reason = "the server said no ".repeat(8);
    let mut failed = report(json!({
        "agent":"a1", "role":"explore", "label":"Map it", "state":"failed", "tookMs":300
    }));
    failed.content = format!("[subagent a1 \"Map it\" failed]\nError: {reason}\n\nGiving up.");
    for notice in [finished(), failed] {
        let message = Message::Custom(notice);
        app.apply_event(AgentEvent::MessageAdded { message });
    }
    let screen = Screen::of(&mut app, 80, 16);
    let (x, y) = screen.find("Agent explore  Map it  the server");
    let rail = |y| screen.at(x - 2, y).fg;
    assert_eq!(rail(y), app.theme.fg(Token::Error).fg.unwrap());
    assert_ne!(rail(y - 1), rail(y));
    // 不到一秒的不写用时。
    assert!(screen.rows()[usize::from(y)].trim_end().ends_with('…'));

    ctrl(&mut app, 'o').await;
    let screen = Screen::of(&mut app, 80, 24);
    let shown: String = screen.text().split_whitespace().collect();
    let whole: String = reason.split_whitespace().collect();
    assert!(shown.replace('│', "").contains(&whole), "{}", screen.text());
}
