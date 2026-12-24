//! 新建、续接、命名会话，以及从记录还原对话流。

use super::*;
use crate::test_support::{
    self, assistant, chain, entry, last_notice, outline, press, reply, submit, text, thought,
    type_text, user,
};
use ahx_core::{EntryLog, EntryPayload};
use ahx_host::StopReason;
use crossterm::event::KeyCode;
use std::{fs, path::Path};

fn store(root: &Path, directory: &str) -> SessionStore {
    let workspace = root.join(directory);
    fs::create_dir_all(&workspace).unwrap();
    SessionStore::new(root, &workspace, None)
}

fn save(store: &SessionStore, messages: impl IntoIterator<Item = Message>) -> PathBuf {
    let (_, log) = store.create(uuid::Uuid::now_v7());
    for entry in chain(messages) {
        log.append(&entry);
    }
    log.path().unwrap().to_owned()
}

fn picker(app: &App) -> &SessionPicker {
    match &app.main.dialog {
        Some(Dialog::Sessions(picker)) => picker,
        _ => panic!("会话选择器没有打开"),
    }
}

#[tokio::test]
async fn the_resume_picker_searches_and_restores_a_session() {
    let root = tempfile::tempdir().unwrap();
    let here = store(root.path(), "here");
    let thinking = Message::Assistant(assistant(
        vec![thought("restored thought"), text("restored answer")],
        StopReason::Stop,
    ));
    let path = save(&here, [user("searchable marker"), thinking]);
    save(&here, [user("another"), reply("answer")]);
    save(
        &store(root.path(), "elsewhere"),
        [user("far away"), reply("ok")],
    );

    let mut app = test_support::app();
    app.session_store = Some(here);
    submit(&mut app, "/resume").await;
    assert_eq!(picker(&app).visible().len(), 2);
    // Tab 在当前目录和全部目录之间切换。
    press(&mut app, KeyCode::Tab).await;
    assert_eq!(picker(&app).visible().len(), 3);
    press(&mut app, KeyCode::Tab).await;
    type_text(&mut app, "searchable").await;
    assert_eq!(picker(&app).visible().len(), 1);
    press(&mut app, KeyCode::Enter).await;

    assert!(app.main.dialog.is_none());
    assert_eq!(app.log.path(), Some(path.as_path()));
    assert_eq!(
        outline(&app),
        [
            "user: searchable marker",
            "thinking: restored thought",
            "reply: restored answer",
            "· Resumed session",
        ]
    );
    press(&mut app, KeyCode::Up).await;
    assert_eq!(app.main.editor.text(), "searchable marker");
}

#[tokio::test]
async fn cancelling_the_picker_opened_at_startup_quits() {
    let root = tempfile::tempdir().unwrap();
    let here = store(root.path(), "here");
    save(&here, [user("one"), reply("two")]);
    for startup in [false, true] {
        let mut app = test_support::app();
        app.session_store = Some(here.clone());
        app.resume_on_start = startup;
        app.open_resume_picker();
        press(&mut app, KeyCode::Esc).await;
        assert!(app.main.dialog.is_none());
        assert_eq!(app.should_quit, startup);
    }
}

#[tokio::test]
async fn new_and_name_leave_an_empty_session_unwritten() {
    let root = tempfile::tempdir().unwrap();
    let mut app = test_support::app();
    app.session_store = Some(store(root.path(), "here"));
    app.main.transcript.push(Item::User("old".into()));
    app.spending.cost = 1.5;
    submit(&mut app, "/new").await;
    assert_eq!(outline(&app), ["· New session started"]);
    assert_eq!(app.spending, Spending::default());
    let path = app.log.path().unwrap().to_owned();

    submit(&mut app, "/name").await;
    assert_eq!(last_notice(&app), "Usage: /name <name>");
    submit(&mut app, "/name smoke").await;
    assert_eq!(app.session_name.as_deref(), Some("smoke"));
    assert_eq!(app.title(), "ahx - smoke - ahx");
    submit(&mut app, "/session").await;
    assert!(outline(&app).contains(&"facts".to_owned()));
    assert!(!path.exists(), "没有对话的会话不写文件");
}

#[tokio::test]
async fn settings_changes_are_not_part_of_the_conversation() {
    let mut app = test_support::app();
    let entries = {
        let mut agent = app.agent.lock().await;
        agent.begin_session();
        agent.record_model_change("compat", "model", None);
        agent.record_message(user("hello"));
        agent.record_thinking_level();
        agent.entries().to_vec()
    };
    app.main.show_entries(&entries);
    assert_eq!(outline(&app), ["user: hello"]);
}

#[tokio::test]
async fn turn_results_and_compaction_failures_are_restored() {
    let mut app = test_support::app();
    let status = EntryPayload::TurnStatus {
        outcome: "Done".into(),
        ended_at: "2026-06-01 12:00:00 +00:00".into(),
        duration_ms: 1500,
        total_tokens: 1200,
        rounds: 2,
    };
    let failure = EntryPayload::CompactionFailure {
        reason: ahx_core::CompactionReason::Overflow,
        error_message: "Context overflow recovery failed: HTTP 400".into(),
        asked: Vec::new(),
    };
    app.main.show_entries(&[
        entry("a", None, EntryPayload::Message(user("hello"))),
        entry("b", Some("a"), status),
        entry("c", Some("b"), failure),
    ]);
    assert_eq!(
        outline(&app),
        [
            "user: hello",
            "turn: Done",
            "✗ Context overflow recovery failed: HTTP 400",
        ]
    );
}

#[test]
fn plugin_messages_are_shown_live_and_restored_unless_hidden() {
    let message = |content: &str, display| {
        Message::Custom(ahx_host::CustomMessage {
            custom_type: "background-task".into(),
            content: content.into(),
            display,
            details: None,
        })
    };
    let messages = [message("visible", true), message("hidden", false)];
    let mut live = test_support::app();
    for message in messages.clone() {
        live.apply_event(AgentEvent::MessageAdded { message });
    }
    let mut restored = test_support::app();
    restored.main.show_entries(&chain(messages));
    for app in [&live, &restored] {
        assert_eq!(outline(app), ["[background-task] visible"]);
    }
}

/// 写摘要也要请求模型，没写成的那次同样计费。
#[test]
fn compactions_are_counted_in_the_total() {
    let mut app = test_support::app();
    for (done, input) in [(false, 300), (true, 500)] {
        let mut event = compacted(ahx_core::CompactionReason::Threshold, done, false);
        if let AgentEvent::CompactionFinished { asked, .. } = &mut event {
            asked.push(ahx_core::ReplyUsage {
                usage: Usage {
                    input,
                    output: 10,
                    ..Usage::default()
                },
                ..Default::default()
            });
        }
        app.apply_event(event);
    }
    assert_eq!((app.spending.input, app.spending.output), (800, 20));
}

fn compacted(reason: ahx_core::CompactionReason, done: bool, will_retry: bool) -> AgentEvent {
    AgentEvent::CompactionFinished {
        reason,
        result: done.then(|| ahx_core::CompactionResult {
            summary: "checkpoint".into(),
            first_kept_entry_id: "00000001".into(),
            tokens_before: 20_000,
            estimated_tokens_after: 5_000,
            details: serde_json::Value::Null,
        }),
        aborted: false,
        will_retry,
        error_message: None,
        asked: Vec::new(),
        entries: Vec::new(),
    }
}

#[tokio::test]
async fn compaction_stays_busy_until_the_run_settles() {
    use ahx_core::CompactionReason::{Manual, Overflow, Threshold};

    let mut app = test_support::app();
    app.apply_event(AgentEvent::CompactionStarted { reason: Manual });
    let compacting = Activity::Compacting("Compacting".into());
    assert_eq!(app.main.activity(), Some(compacting));
    app.apply_event(compacted(Manual, true, false));
    assert_eq!(app.main.activity(), None);

    // 发消息时上下文快满了，先压缩再请求：还是同一轮，用时接着算。
    app.main.begin(app.motion.now);
    app.apply_event(AgentEvent::CompactionStarted { reason: Threshold });
    app.apply_event(compacted(Threshold, true, false));
    app.apply_event(AgentEvent::RunStarted);
    app.motion.now += Duration::from_secs(5);
    assert_eq!(app.main.activity(), Some(Activity::Working));
    assert_eq!(app.elapsed(), Duration::from_secs(5));
    app.apply_event(AgentEvent::RunFinished {
        reason: TurnEndReason::Completed,
    });

    // 溢出后还要重发请求。
    app.apply_event(AgentEvent::CompactionStarted { reason: Overflow });
    app.apply_event(compacted(Overflow, false, true));
    assert_eq!(app.main.activity(), Some(Activity::Working));

    // 工具轮之间压缩，压完接着跑。
    app.apply_event(AgentEvent::RunStarted);
    app.apply_event(AgentEvent::CompactionStarted { reason: Threshold });
    app.apply_event(compacted(Threshold, false, false));
    assert_eq!(app.main.activity(), Some(Activity::Working));
}
