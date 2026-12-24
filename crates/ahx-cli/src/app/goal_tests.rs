//! `/goal`：怎么设、怎么去掉、上面那一行怎么写，评估在对话流和会话树里怎么显示。

use super::{
    subagent_tests::{app, app_with, call, jump, launch, until},
    *,
};
use crate::{
    test_support::{
        Screen, assistant, chord, ctrl, last_notice, outline, press, submit, type_text,
    },
    theme::Token,
};
use ahx_host::{CustomMessage, StopReason, asked};
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::style::Modifier;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

const REVIEWER: &str = "a separate reviewer of its work";

/// 目标的一条记录，写法同会话里。
fn note(details: Value) -> Message {
    Message::Custom(CustomMessage {
        custom_type: "goal".into(),
        content: "[goal check]\nThis is an automatic message…".into(),
        display: true,
        details: Some(details),
    })
}

fn set(condition: &str) -> Message {
    let text = format!("/goal {condition}");
    note(json!({"event":"set", "goal":"1", "condition":condition, "text":text}))
}

fn checked(event: &str, reason: &str) -> Message {
    note(json!({
        "event":event, "goal":"1", "condition":"tests pass", "reason":reason,
        "turns":12, "timeMs":8_053_000, "tokens":1_800_000, "cost":8.4,
        "asked":[{"provider":null, "model":null,
            "usage":{"input":5, "output":40, "cacheRead":60_000, "cacheWrite":0, "totalTokens":60_045}}]
    }))
}

async fn record(app: &mut App, message: Message) {
    app.agent.lock().await.record_message(message.clone());
    app.apply_event(AgentEvent::MessageAdded { message });
    app.poll_goal();
}

/// 当作续接回来的：花了多少以记录里的为准。
async fn reopen(app: &mut App) {
    let mut agent = app.agent.lock().await;
    let entries = agent.entries().to_vec();
    agent.open_branch(entries);
    drop(agent);
    app.poll_goal();
}

/// 等一轮跑完，期间的事件都处理掉。
async fn settle(app: &mut App) {
    until(|| app.turn_task.as_ref().is_none_or(JoinHandle::is_finished)).await;
    app.reap_task().await;
    app.settle_notices().await;
    app.poll_goal();
}

async fn point(app: &mut App, kind: MouseEventKind, at: (u16, u16)) {
    app.handle_event(Event::Mouse(MouseEvent {
        kind,
        column: at.0,
        row: at.1,
        modifiers: KeyModifiers::NONE,
    }))
    .await;
    Screen::of(app, 60, 20);
}

/// 从设下到达成：服务端第一次评估说没达成，第二次说达成。
#[tokio::test]
async fn a_goal_runs_until_the_check_passes() {
    let checks = AtomicUsize::new(0);
    let (mut app, _root) = app_with(move |request| {
        if !request.contains(REVIEWER) {
            return Some("done".into());
        }
        let ok = checks.fetch_add(1, Ordering::SeqCst) > 0;
        let reason = if ok { "all green" } else { "two tests fail" };
        Some(json!({"ok":ok, "reason":reason}).to_string())
    })
    .await;
    submit(&mut app, "/goal tests pass").await;
    assert!(app.main.busy);
    settle(&mut app).await;

    let lines: Vec<String> = Screen::of(&mut app, 80, 30).rows();
    let shown = |needle: &str| lines.iter().any(|line| line.starts_with(needle));
    assert!(shown("▌  /goal tests pass"), "{lines:#?}");
    assert!(shown(" ○ Not yet  two tests fail"), "{lines:#?}");
    assert!(shown(" ● Goal met  all green"), "{lines:#?}");
    assert!(
        !lines.iter().any(|line| line.contains("checking")),
        "{lines:#?}"
    );
    assert!(app.goal_line.is_none());

    // 四次请求的用量都算进合计。
    let Spending { input, output, .. } = app.spending;
    assert_eq!((input, output), (3_600, 400));
    // 上一条就是它，可以翻出来改。
    press(&mut app, KeyCode::Up).await;
    assert_eq!(app.main.editor.text(), "/goal tests pass");
}

/// 服务端答的不是要的 JSON：停下来等用户，那一行换成警告色。
#[tokio::test]
async fn a_goal_that_stopped_says_so() {
    let (mut app, _root) = app(true).await;
    submit(&mut app, "/goal tests pass").await;
    app.poll_goal();
    let line = app.goal_line.clone();
    assert!(line.is_none_or(|line| !line.paused), "正在跑");
    settle(&mut app).await;

    app.theme = Theme::markers();
    let screen = Screen::of(&mut app, 80, 20);
    assert!(screen.contains(" ◎ Goal paused  the check gave no usable answer"));
    let row = " ◎ tests pass · paused · 0s";
    let (x, y) = screen.find(row);
    let warning = app.theme.color(Token::Warning);
    assert_eq!(screen.at(x + 1, y).fg, warning);
    // 条件本身是暗的，不抢眼。
    let muted = app.theme.color(Token::Muted);
    assert_eq!(screen.at(x + 3, y).fg, muted);
    assert_eq!(screen.cell("paused · 0s").fg, warning);

    // 用户说话就继续。
    submit(&mut app, "go on").await;
    app.poll_goal();
    assert!(!app.goal_line.as_ref().unwrap().paused);
    settle(&mut app).await;
    assert!(app.goal_line.as_ref().unwrap().paused);
}

#[tokio::test]
async fn the_goal_line_gives_way_in_a_narrow_window_and_can_be_clicked() {
    let (mut app, _root) = app(true).await;
    record(&mut app, set(&"测试全部通过，".repeat(12))).await;
    record(&mut app, checked("not_yet", "two tests fail")).await;
    reopen(&mut app).await;
    for width in [40, 60, 100] {
        let screen = Screen::of(&mut app, width, 20);
        let line = screen.rows().into_iter().find(|line| line.contains("◎ 测"));
        let line = line.unwrap();
        assert!(line.ends_with("… · paused · 2h 14m · 12 turns"), "{line}");
        // 右端给 × 留着地方。
        assert!(
            crate::text::width(&line) <= usize::from(width) - 3,
            "{line}"
        );
    }

    let screen = Screen::of(&mut app, 60, 20);
    let (_, y) = screen.find("◎ 测试");
    // 整行只有 × 能点，点名字没有反应。
    point(&mut app, MouseEventKind::Moved, (5, y)).await;
    assert_eq!(app.spots.len(), 1);
    assert_eq!(app.spots[0].1, Spot::RemoveGoal);
    let left = MouseButton::Left;
    for x in [5, 58] {
        assert!(app.goal_line.is_some());
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Down(left),
            MouseEventKind::Up(left),
        ] {
            point(&mut app, kind, (x, y)).await;
        }
    }
    assert!(app.goal_line.is_none());
    let screen = Screen::of(&mut app, 60, 20);
    assert!(
        screen.contains(" ◎ Goal removed  测试全部通过"),
        "{}",
        screen.text()
    );
    assert!(!app.main.busy && !app.start_queued_turn(), "不为它起一轮");
}

#[tokio::test]
async fn the_command_shows_clears_and_explains() {
    let (mut app, _root) = app(true).await;
    for text in ["/goal", "/goal clear", "/goal pause"] {
        submit(&mut app, text).await;
        let none = "No goal set. /goal <condition> to set one";
        assert_eq!(last_notice(&app), none, "{text}");
        assert!(!app.main.busy);
    }
    submit(&mut app, &format!("/goal {}", "x".repeat(8_001))).await;
    assert!(last_notice(&app).contains("8001 characters"));

    record(&mut app, set("tests pass")).await;
    record(&mut app, checked("not_yet", "two tests fail")).await;
    reopen(&mut app).await;
    submit(&mut app, "/goal resume").await;
    let screen = Screen::of(&mut app, 80, 30).text();
    let status = [
        " ◎ Goal",
        " │   tests pass",
        " │",
        " │   Not yet: two tests fail",
        " │   12 turns · 2h 14m · 1.8M tokens · $8.40",
    ];
    assert!(screen.contains(&status.join("\n")), "{screen}");
    // 只是显示，不进会话。
    assert_eq!(app.agent.lock().await.history().len(), 2);

    submit(&mut app, "/goal clear").await;
    assert!(app.goal_line.is_none());
    submit(&mut app, "/goal").await;
    assert!(last_notice(&app).starts_with("No goal set"));
}

/// 忙的时候设下的目标和用户的话一起排队，取回来时是原来打的那一行。
#[tokio::test]
async fn a_goal_set_while_busy_waits_in_the_queue() {
    let (mut app, _root) = app(false).await;
    submit(&mut app, "hello").await;
    submit(&mut app, "/goal tests pass").await;
    assert_eq!(app.main.queued_messages.steering, ["/goal tests pass"]);
    assert!(app.goal_line.is_none());
    submit(&mut app, "/goal clear").await;
    assert!(app.main.queued_messages.is_empty());

    // 用 Alt-Enter 也是设下目标，不会当成一句话等这一轮结束再发。
    type_text(&mut app, "/goal tests pass").await;
    chord(&mut app, KeyModifiers::ALT, KeyCode::Enter).await;
    let queued = &app.main.queued_messages;
    assert_eq!(queued.steering, ["/goal tests pass"]);
    assert!(queued.follow_up.is_empty());
    press(&mut app, KeyCode::Esc).await;
    assert_eq!(app.main.editor.text(), "/goal tests pass");
    assert!(app.goal.as_ref().unwrap().status().is_none());
}

/// 断线时写几点自己再试，不算停下来等用户。
#[tokio::test]
async fn an_outage_is_not_a_pause() {
    let (mut app, _root) = app(false).await;
    record(&mut app, set("tests pass")).await;
    let mut failed = assistant(Vec::new(), StopReason::Error);
    failed.usage = Usage::default();
    failed.error_message = Some("HTTP 502: bad gateway".into());
    record(&mut app, Message::Assistant(failed)).await;
    app.poll_goal();
    assert!(app.goal_line.as_ref().unwrap().paused);
    let mut agent = app.agent.lock().await;
    agent.record_turn_status("Failed".into(), String::new(), 0, 0, 1);
    drop(agent);
    app.poll_goal();
    assert!(!app.goal_line.as_ref().unwrap().paused);

    app.theme = Theme::markers();
    let screen = Screen::of(&mut app, 80, 20);
    assert!(screen.contains(" ◎ tests pass · trying again at "));
    let dim = app.theme.color(Token::Dim);
    assert_eq!(screen.cell("trying again").fg, dim);
    submit(&mut app, "/goal").await;
    let screen = Screen::of(&mut app, 80, 20);
    assert!(
        screen.contains(": HTTP 502: bad gateway"),
        "{}",
        screen.text()
    );
}

/// 在等后台时照样算在跑；刚按过 Esc，结果来了也先留着，就算停下了。
#[tokio::test]
async fn waiting_for_the_background_is_not_a_pause() {
    let (mut app, _root) = app(false).await;
    record(&mut app, set("tests pass")).await;
    let input = json!({"command":"echo hi; sleep 60", "description":"Full build"});
    let details = call(&app, "bash_background", input).await;
    record(&mut app, checked("waiting", "the build")).await;
    assert!(!app.goal_line.as_ref().unwrap().paused);

    app.quiet = true;
    app.poll_goal();
    assert!(app.goal_line.as_ref().unwrap().paused);
    app.quiet = false;
    app.shutdown().await;
    app.poll_goal();
    assert!(app.goal_line.as_ref().unwrap().paused, "没有东西可等了");
    std::fs::remove_file(details["file"].as_str().unwrap()).unwrap();
}

/// 评估时原地转圈，做完原地换成结论。
#[tokio::test]
async fn a_running_check_turns_into_its_verdict() {
    let (mut app, _root) = app(false).await;
    record(&mut app, set("tests pass")).await;
    let doing = |event: &str| {
        let Message::Custom(message) = checked(event, "") else {
            unreachable!()
        };
        Some(message)
    };
    app.main.begin(app.motion.now);
    app.apply_event(AgentEvent::RunStarted);
    app.apply_event(AgentEvent::TextDelta("Done.".into()));
    app.apply_event(AgentEvent::Checking(doing("checking")));
    let screen = Screen::of(&mut app, 80, 30);
    let (_, y) = screen.find(" Goal  checking");
    assert!(app.main.transcript.running());
    app.apply_event(AgentEvent::Checking(None));
    assert!(!app.main.transcript.running());
    assert!(!Screen::of(&mut app, 80, 30).contains("checking"));

    app.theme = Theme::markers();
    for (event, mark, name, token) in [
        ("not_yet", "○", "Not yet", Token::Muted),
        ("waiting", "○", "Waiting", Token::Muted),
        ("met", "●", "Goal met", Token::Success),
        ("limit", "●", "Goal stopped", Token::Warning),
        ("impossible", "×", "Goal can’t be met", Token::Error),
        ("paused", "◎", "Goal paused", Token::Warning),
    ] {
        let message = checked(event, "why");
        app.apply_event(AgentEvent::MessageAdded { message });
        let screen = Screen::of(&mut app, 80, 40);
        let (x, row) = screen.find(&format!(" {mark} {name}  why"));
        if event == "not_yet" {
            assert_eq!(row, y);
        }
        assert_eq!(screen.at(x + 1, row).fg, app.theme.color(token), "{event}");
        // 还要接着跑的不醒目，结束了的和回答一样亮；名字都加粗。
        let (title, words) = match token {
            Token::Muted => (Token::Muted, Token::Muted),
            _ => (Token::ToolTitle, Token::Text),
        };
        let name = screen.at(x + 3, row);
        assert_eq!(name.fg, app.theme.color(title), "{event}");
        assert!(name.modifier.contains(Modifier::BOLD), "{event}");
        assert_eq!(screen.cell("why").fg, app.theme.color(words), "{event}");
        app.main.transcript.clear();
    }
}

/// 目标是主会话的，进到子代理里就不显示了。
#[tokio::test]
async fn the_goal_line_belongs_to_the_main_session() {
    let (mut app, _root) = app(false).await;
    record(&mut app, set("tests pass")).await;
    launch(&app).await;
    app.poll_subagents().await;
    assert!(Screen::of(&mut app, 80, 20).contains("◎ tests pass"));
    press(&mut app, KeyCode::Tab).await;
    assert!(app.visit.is_some());
    let screen = Screen::of(&mut app, 80, 20);
    assert!(!screen.contains("tests pass") && screen.contains(" main"));
    submit(&mut app, "/goal").await;
    assert!(app.main.transcript.items().count() < 3, "在里面不能用");
    app.shutdown().await;
}

/// 点标题展开：全部理由；结束了的还有条件和用量。
#[tokio::test]
async fn a_verdict_opens_to_the_whole_reason() {
    let (mut app, _root) = app(false).await;
    record(&mut app, set("tests pass")).await;
    record(&mut app, checked("not_yet", "two things:\n- tests\n- lint")).await;
    record(&mut app, checked("met", "all green")).await;
    ctrl(&mut app, 'o').await;
    let screen = Screen::of(&mut app, 80, 30).text();
    let expected = [
        " ○ Not yet",
        " │   two things:",
        " │   - tests",
        " │   - lint",
        "",
        &format!(" ● Goal met{:>68}", "2h 14m 13s"),
        " │   all green",
        " │",
        " │   tests pass",
        " │   12 turns · 2h 14m · 1.8M tokens · $8.40",
    ];
    assert!(screen.contains(&expected.join("\n")), "{screen}");
}

/// 会话树里，设下目标算用户说的话：选中它就回到那之前，原话放进输入框。
#[tokio::test]
async fn the_tree_goes_back_to_before_the_goal() {
    let (mut app, _root) = app(true).await;
    submit(&mut app, "hello").await;
    settle(&mut app).await;
    record(&mut app, set("tests pass")).await;
    record(&mut app, checked("not_yet", "two tests fail")).await;
    submit(&mut app, "/tree").await;
    let screen = Screen::of(&mut app, 80, 30);
    assert!(
        screen.contains("user: /goal tests pass"),
        "{}",
        screen.text()
    );
    assert!(
        screen.contains("[goal]: Not yet  two tests fail"),
        "{}",
        screen.text()
    );
    press(&mut app, KeyCode::Esc).await;

    jump(&mut app, "two tests fail").await;
    app.poll_goal();
    assert!(app.goal_line.is_some());
    jump(&mut app, "/goal tests pass").await;
    app.poll_goal();
    assert_eq!(app.main.editor.text(), "/goal tests pass");
    assert!(app.goal_line.is_none());
}

/// 分叉出来的会话不带目标，原来的会话还在。
#[tokio::test]
async fn a_fork_leaves_the_goal_behind() {
    let (mut app, _root) = app(true).await;
    record(&mut app, set("tests pass")).await;
    submit(&mut app, "hello").await;
    settle(&mut app).await;
    let original = app.log.path().unwrap().to_path_buf();
    assert!(app.goal_line.is_some());

    submit(&mut app, "/fork").await;
    press(&mut app, KeyCode::Enter).await;
    settle(&mut app).await;
    assert!(app.goal_line.is_none());
    submit(&mut app, "hello again").await;
    settle(&mut app).await;
    let copy = app.log.path().unwrap().to_path_buf();
    assert_ne!(copy, original);

    for (path, goal) in [(original, true), (copy, false)] {
        app.resume_session(&path).await.unwrap();
        app.poll_goal();
        assert_eq!(app.goal_line.is_some(), goal, "{path:?}");
    }
    let lines = outline(&app);
    assert!(
        !lines.iter().any(|line| line.contains("copy of an earlier")),
        "{lines:?}"
    );
}

/// 刚去掉就退出，续接时不会又回来。
#[tokio::test]
async fn a_goal_removed_right_before_leaving_stays_removed() {
    let (mut app, _root) = app(true).await;
    submit(&mut app, "hello").await;
    settle(&mut app).await;
    record(&mut app, set("tests pass")).await;
    let path = app.log.path().unwrap().to_path_buf();
    app.goal.as_ref().unwrap().clear();
    app.shutdown().await;
    app.resume_session(&path).await.unwrap();
    assert!(app.goal.as_ref().unwrap().status().is_none());
}

#[tokio::test]
async fn a_goal_can_be_given_on_the_command_line() {
    let (mut app, _root) = app(true).await;
    let given = |content: &str| InitialPrompt {
        content: content.into(),
        images: Vec::new(),
    };
    app.set_initial_prompts(vec![given(&format!("/goal {}", "x".repeat(8_001)))]);
    assert!(app.start_next_initial_prompt().await);
    assert!(!app.main.busy && last_notice(&app).contains("8001 characters"));
    submit(&mut app, "/new").await;

    app.set_initial_prompts(vec![given("/goal tests pass")]);
    assert!(app.start_next_initial_prompt().await);
    settle(&mut app).await;
    assert_eq!(app.goal_line.as_ref().unwrap().condition, "tests pass");
    assert_eq!(outline(&app)[1], "user: /goal tests pass");

    // 只是看一眼、去掉的，也不当成话发出去。
    app.set_initial_prompts(vec![given("/goal"), given("/goal clear")]);
    assert!(app.start_next_initial_prompt().await);
    assert!(!app.main.busy && app.goal_line.is_some());
    let screen = Screen::of(&mut app, 80, 30).text();
    assert!(screen.contains(" ◎ Goal\n │   tests pass\n"), "{screen}");
    assert!(app.start_next_initial_prompt().await);
    assert!(!app.main.busy && app.goal_line.is_none());

    // 新会话没有目标。
    app.set_initial_prompts(vec![given("/goal lint is clean")]);
    assert!(app.start_next_initial_prompt().await);
    settle(&mut app).await;
    assert!(app.goal_line.is_some());
    submit(&mut app, "/new").await;
    app.poll_goal();
    assert!(app.goal_line.is_none());
}

#[test]
fn what_a_check_asked_for_is_read_back() {
    let Message::Custom(message) = checked("not_yet", "why") else {
        unreachable!()
    };
    let usage = &asked(&message)[0].usage;
    assert_eq!((usage.cache_read, usage.output), (60_000, 40));
}
