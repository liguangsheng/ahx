//! 后台的命令：在名单里怎么写、怎么停，在对话流里怎么写，换会话、换分支和退出时怎么收。

use super::{
    subagent_tests::{app, call, jump, launch, until},
    *,
};
use crate::{
    test_support::{self, Screen, ctrl, last_notice, press, reply, submit, tool_result, user},
    theme::Token,
};
use ahx_host::CustomMessage;
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::{Value, json};

/// 一条命令的输出文件，用完删掉。
struct Saved(PathBuf);

impl Drop for Saved {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 模型在后台启动 `script`，等它有了输出。
async fn run(app: &App, script: &str) -> Saved {
    let input = json!({"command": script, "description": "Full build"});
    let details = call(app, "bash_background", input).await;
    let speaks = |job: &ahx_host::jobs::Job| details["job"] == job.id && !job.last_line.is_empty();
    until(|| app.jobs.list().iter().any(speaks)).await;
    Saved(details["file"].as_str().unwrap().into())
}

async fn click(app: &mut App, at: (u16, u16)) {
    let left = MouseButton::Left;
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Down(left),
        MouseEventKind::Up(left),
    ] {
        app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column: at.0,
            row: at.1,
            modifiers: KeyModifiers::NONE,
        }))
        .await;
        Screen::of(app, 80, 20);
    }
}

/// 名单里写着名字和最近一行输出；点不进去，点 `×` 停下，不为它起一轮。
#[tokio::test]
async fn a_command_sits_in_the_roster_until_it_is_stopped() {
    let (mut app, _root) = app(false).await;
    let _saved = run(&app, "echo compiling; echo linking; sleep 60").await;
    until(|| app.jobs.list()[0].last_line == "linking").await;
    app.poll_subagents().await;
    let screen = Screen::of(&mut app, 80, 20);
    let (x, y) = screen.find("$  Full build");
    let row = &screen.rows()[usize::from(y)];
    assert!(x == 1 && row.trim_end().ends_with(" · linking"), "{row}");

    // 名字不亮，点了也没有反应。
    click(&mut app, (3, y)).await;
    assert!(
        app.spots
            .iter()
            .all(|(_, spot)| matches!(spot, Spot::Stop(_)))
    );
    press(&mut app, KeyCode::Tab).await;
    assert!(app.visit.is_none());
    // 按键之后指针不算数，要再动一下。
    click(&mut app, (78, y)).await;
    until(|| app.jobs.list().is_empty()).await;
    assert!(app.agent_queue.has_only_left() && !app.start_queued_turn());
    app.poll_subagents().await;
    assert!(app.roster.is_empty());
}

/// 做完了、模型还没读到的留在名单里；用 `Tab` 走的时候跳过命令。
#[tokio::test]
async fn finished_commands_stay_until_they_are_read() {
    let (mut app, root) = app(false).await;
    let gate = root.path().join("gate");
    let wait = format!("until [ -e {} ]; do sleep 0.01; done", gate.display());
    let mut saved = Vec::new();
    for code in [0, 3] {
        saved.push(run(&app, &format!("echo hi; {wait}; exit {code}")).await);
    }
    launch(&app).await;
    app.poll_subagents().await;
    std::fs::write(gate, "").unwrap();
    until(|| app.jobs.reported().len() == 2).await;
    app.poll_subagents().await;
    let states: Vec<_> = app.roster.iter().map(|member| member.state).collect();
    assert_eq!(states.len(), 3);
    for how in ["finished", "failed"] {
        assert!(states.contains(&MemberState::Ended(how)), "{states:?}");
    }

    press(&mut app, KeyCode::Tab).await;
    let inside = app.visit.as_ref().map(|visit| visit.id.clone());
    let subagents = app.subagents.as_ref().unwrap().list();
    assert_eq!(inside.as_deref(), Some(&*subagents[0].id));
    press(&mut app, KeyCode::Tab).await;
    assert!(app.visit.is_none());
    app.shutdown().await;
}

#[tokio::test]
async fn stop_command_covers_both_kinds() {
    let (mut app, _root) = app(false).await;
    launch(&app).await;
    let _saved = [
        run(&app, "echo hi; sleep 60").await,
        run(&app, "echo hi; sleep 60").await,
    ];
    submit(&mut app, "/stop").await;
    assert_eq!(last_notice(&app), "Stopped 1 subagent, 2 commands");
    assert_eq!(app.running(), subagents::Headcount::default());
    until(|| app.jobs.list().is_empty()).await;
    assert!(!app.start_queued_turn());
    submit(&mut app, "/stop").await;
    assert_eq!(last_notice(&app), "Nothing is running in the background");
}

#[tokio::test]
async fn leaving_the_session_or_the_branch_stops_commands() {
    let (mut app, _root) = app(false).await;
    let say = async |app: &App, text: &str| app.agent.lock().await.record_message(reply(text));
    app.agent.lock().await.record_message(user("go"));
    say(&app, "before").await;
    let _first = run(&app, "echo hi; sleep 60").await;
    say(&app, "launched").await;
    say(&app, "later").await;

    // 启动它的那次调用还在，接着跑。
    jump(&mut app, "launched").await;
    assert_eq!(last_notice(&app), "Navigated to selected point");
    assert_eq!(app.running().commands, 1);
    jump(&mut app, "before").await;
    let stopped = "Navigated to selected point · stopped 1 command";
    assert_eq!(last_notice(&app), stopped);

    let _second = run(&app, "echo hi; sleep 60").await;
    submit(&mut app, "/new").await;
    assert_eq!(last_notice(&app), "New session started · stopped 1 command");
    let _third = run(&app, "echo hi; sleep 60").await;
    app.shutdown().await;
    assert!(app.jobs.list().is_empty() && app.jobs.reported().is_empty());
}

fn started(id: &str, name: &str, arguments: Value) -> AgentEvent {
    AgentEvent::ToolCallStarted {
        call_id: id.into(),
        name: name.into(),
        arguments,
    }
}

fn finished(id: &str, name: &str, details: Value) -> AgentEvent {
    let mut message = tool_result(id, name, "Started command 3fa9c1d2…", false);
    if let Message::ToolResult(result) = &mut message {
        result.details = Some(details);
    }
    AgentEvent::ToolCallFinished {
        call_id: id.into(),
        message,
        duration_ms: 3,
        cancelled: false,
    }
}

/// 启动算执行了一条命令，和别的步骤并成一行；`bash` 转到后台的也一样。
#[tokio::test]
async fn starting_one_is_a_step_like_any_other_command() {
    let mut app = test_support::app();
    let running = json!({"job": "3fa9c1d2", "label": "Full build", "state": "background"});
    let build = json!({"command": "set -eu\nmake", "description": "Full build"});
    app.apply_event(started("a", "bash_background", build));
    app.apply_event(finished("a", "bash_background", running.clone()));
    let screen = Screen::of(&mut app, 80, 16);
    assert!(
        screen.contains("$ Full build  in background"),
        "{}",
        screen.text()
    );

    app.apply_event(started("b", "bash", json!({"command": "make slow"})));
    app.apply_event(finished("b", "bash", running));
    let screen = Screen::of(&mut app, 80, 16);
    assert!(
        screen.contains("$ make slow  in background"),
        "{}",
        screen.text()
    );

    let message = reply("Meanwhile.");
    app.apply_event(AgentEvent::MessageAdded { message });
    let screen = Screen::of(&mut app, 80, 16);
    assert!(screen.contains("Ran 2 commands"), "{}", screen.text());
    assert!(!screen.contains("in background"));
}

/// 结束时单独一行，后面又做了别的也一直看得到；没成功的标红，展开看输出。
#[tokio::test]
async fn its_end_is_a_line_that_stays_and_opens() {
    let mut app = test_support::app();
    let notice = |state: &str, code: Option<i32>, output: &str| {
        Message::Custom(CustomMessage {
            custom_type: "bash_background".into(),
            content: format!("[command 3fa9c1d2 \"Full build\" …]\nThis is…\n\n{output}"),
            display: true,
            details: Some(json!({
                "job": "3fa9c1d2", "label": "Full build", "state": state, "code": code,
                "tookMs": 130_000, "file": "/tmp/a.log", "cut": false
            })),
        })
    };
    for message in [
        notice("exited", Some(0), "one\nall good"),
        notice("exited", Some(2), "one\nboom"),
    ] {
        app.apply_event(AgentEvent::MessageAdded { message });
    }
    for id in ["a", "b"] {
        app.apply_event(started(id, "bash", json!({"command": "ls"})));
        app.apply_event(finished(id, "bash", Value::Null));
    }
    let message = reply("Done.");
    app.apply_event(AgentEvent::MessageAdded { message });

    let screen = Screen::of(&mut app, 80, 20);
    let (_, good) = screen.find("$ Full build  all good");
    let (x, bad) = screen.find("$ Full build  exit 2 · boom");
    for y in [good, bad] {
        let row = &screen.rows()[usize::from(y)];
        assert!(row.trim_end().ends_with("2m 10s"), "{row}");
    }
    let rail = |y| screen.at(x - 2, y).fg;
    assert_eq!(rail(bad), app.theme.fg(Token::Error).fg.unwrap());
    assert_ne!(rail(good), rail(bad));
    assert!(screen.contains("Ran 2 commands"), "{}", screen.text());

    ctrl(&mut app, 'o').await;
    let screen = Screen::of(&mut app, 80, 30);
    assert!(
        screen.contains("one") && !screen.contains("This is…"),
        "{}",
        screen.text()
    );
}
