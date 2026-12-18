use crate::test_support;
use ahx_host::QueueSnapshot;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

#[tokio::test]
async fn steering_and_follow_up_are_displayed_separately_and_alt_up_restores_them() {
    let mut app = test_support::app();
    app.busy = true;
    app.agent_queue.steer("adjust answer");
    app.agent_queue.follow_up("add tests");
    app.queued_messages = app.agent_queue.snapshot();
    app.input.insert_str("draft");

    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT)))
        .await;
    assert_eq!(
        app.input.lines().join("\n"),
        "adjust answer\n\nadd tests\n\ndraft"
    );
    assert!(app.agent_queue.snapshot().is_empty());
    assert!(app.queued_messages.is_empty());
}

#[tokio::test]
async fn tab_enqueues_nonempty_input_as_follow_up_while_busy() {
    let mut app = test_support::app();
    app.busy = true;
    app.input.insert_str("send after current turn");
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)))
        .await;

    assert_eq!(
        app.agent_queue.snapshot(),
        QueueSnapshot {
            steering: vec![],
            follow_up: vec!["send after current turn".into()],
        }
    );
    assert!(app.input.is_empty());
    assert_eq!(app.input_history, ["send after current turn"]);
}

#[tokio::test]
async fn escape_restores_queues_before_cancelling_a_running_request() {
    let mut app = test_support::app();
    app.input.insert_str("initial");
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))
    .await;
    app.input.insert_str("guide");
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))
    .await;
    app.input.insert_str("after");
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)))
        .await;
    app.input.insert_str("draft");
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)))
        .await;
    assert_eq!(app.input.lines().join("\n"), "guide\n\nafter\n\ndraft");
    assert!(app.agent_queue.snapshot().is_empty());
    assert!(!app.busy);
    assert!(!app.start_next_initial_prompt());
}

#[tokio::test]
async fn busy_enter_and_alt_enter_enqueue_distinct_queue_modes() {
    let mut app = test_support::app();
    app.busy = true;
    app.input.insert_str("steer me");
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))
    .await;
    app.input.insert_str("after me");
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)))
        .await;
    assert_eq!(
        app.agent_queue.snapshot(),
        QueueSnapshot {
            steering: vec!["steer me".into()],
            follow_up: vec!["after me".into()]
        }
    );
    assert!(app.input.is_empty());
}
