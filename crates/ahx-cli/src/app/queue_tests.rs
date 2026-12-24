//! 忙时发送的消息。

use crate::test_support::{self, chord, last_notice, outline, press, submit, type_text};
use ahx_host::QueueSnapshot;
use crossterm::event::{KeyCode, KeyModifiers};

fn queued(steering: &[&str], follow_up: &[&str]) -> QueueSnapshot {
    let own = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect();
    QueueSnapshot {
        steering: own(steering),
        follow_up: own(follow_up),
    }
}

#[tokio::test]
async fn enter_steers_and_alt_enter_waits_for_the_turn() {
    let mut app = test_support::app();
    app.main.busy = true;
    submit(&mut app, "steer me").await;
    type_text(&mut app, "after me").await;
    chord(&mut app, KeyModifiers::ALT, KeyCode::Enter).await;
    // 不认识的命令和单独的感叹号都是普通消息，不能丢。
    submit(&mut app, "/tmp 是什么").await;
    submit(&mut app, "!").await;
    assert_eq!(
        app.main.queued_messages,
        queued(&["steer me", "/tmp 是什么", "!"], &["after me"])
    );
    assert!(app.main.editor.is_empty());

    // 排过队的也进输入历史。
    press(&mut app, KeyCode::Up).await;
    assert_eq!(app.main.editor.text(), "!");
}

#[tokio::test]
async fn commands_run_at_once_while_busy() {
    let mut app = test_support::app();
    app.main.busy = true;
    submit(&mut app, "/motion").await;
    assert!(!app.motion.reduced);
    submit(&mut app, "/new").await;
    assert_eq!(last_notice(&app), "请求进行中，结束后再执行 /new");
    assert!(app.agent_queue.snapshot().is_empty());
}

#[tokio::test]
async fn alt_up_takes_queued_messages_back_in_front_of_the_draft() {
    let mut app = test_support::app();
    app.main.busy = true;
    chord(&mut app, KeyModifiers::ALT, KeyCode::Up).await;
    assert_eq!(last_notice(&app), "No queued messages to restore");
    app.agent_queue.follow_up("add tests");
    app.agent_queue.steer("adjust answer");
    type_text(&mut app, "draft").await;
    chord(&mut app, KeyModifiers::ALT, KeyCode::Up).await;
    assert_eq!(
        app.main.editor.text(),
        "adjust answer\n\nadd tests\n\ndraft"
    );
    assert_eq!(app.main.queued_messages, QueueSnapshot::default());
    assert!(app.agent_queue.snapshot().is_empty());
    assert_eq!(outline(&app), ["· Restored 2 queued messages to editor"]);
}

#[tokio::test]
async fn escape_takes_the_queue_back_before_cancelling() {
    let mut app = test_support::app();
    submit(&mut app, "initial").await;
    submit(&mut app, "guide").await;
    type_text(&mut app, "after").await;
    chord(&mut app, KeyModifiers::ALT, KeyCode::Enter).await;
    type_text(&mut app, "draft").await;
    press(&mut app, KeyCode::Esc).await;
    assert_eq!(app.main.editor.text(), "guide\n\nafter\n\ndraft");
    assert!(!app.main.busy);
    assert!(!app.start_next_initial_prompt().await);
}
