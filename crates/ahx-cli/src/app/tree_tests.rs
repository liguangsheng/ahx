use super::tree::{TreePicker, TreePickerMode};
use crate::test_support;
use ahx_core::{AssistantMessage, Entry, EntryPayload, Message, StopReason, UserMessage};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use std::{fs, path::PathBuf};

fn entry(id: &str, parent: Option<&str>, payload: EntryPayload) -> Entry {
    Entry {
        id: id.into(),
        parent_id: parent.map(str::to_owned),
        timestamp: "2026-01-01T00:00:00.000Z".into(),
        timestamp_ms: 1,
        payload,
    }
}

fn user(id: &str, parent: Option<&str>, text: &str) -> Entry {
    entry(
        id,
        parent,
        EntryPayload::Message(Message::User(UserMessage {
            content: text.into(),
        })),
    )
}

fn assistant(id: &str, parent: Option<&str>, text: &str) -> Entry {
    entry(
        id,
        parent,
        EntryPayload::Message(Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![ahx_core::ContentBlock::Text {
                text: text.into(),
                text_signature: None,
            }],
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        })),
    )
}

fn enter() -> Event {
    Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
}

fn escape() -> Event {
    Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
}

#[tokio::test]
async fn double_escape_opens_tree_picker() {
    let mut app = test_support::app();
    app.agent
        .lock()
        .await
        .record_message(Message::User(UserMessage {
            content: "root".into(),
        }));

    app.handle_event(escape()).await;
    assert!(app.show_help);
    app.handle_event(escape()).await;

    assert!(!app.show_help);
    assert!(app.tree_picker.is_some());
}

#[tokio::test]
async fn tree_picker_pages_through_older_entries_and_jumps_to_edges() {
    let mut app = test_support::app();
    let entries = (0..31)
        .map(|index| user(&format!("id-{index}"), None, &format!("entry-{index}")))
        .collect();
    app.tree_picker = Some(TreePicker::new(entries, TreePickerMode::Navigate));
    assert_eq!(app.tree_picker.as_ref().unwrap().selected, 30);

    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::PageUp,
        KeyModifiers::NONE,
    )))
    .await;
    assert_eq!(app.tree_picker.as_ref().unwrap().selected, 20);
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)))
        .await;
    assert_eq!(app.tree_picker.as_ref().unwrap().selected, 0);
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::PageDown,
        KeyModifiers::NONE,
    )))
    .await;
    assert_eq!(app.tree_picker.as_ref().unwrap().selected, 10);
    app.handle_event(Event::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)))
        .await;
    assert_eq!(app.tree_picker.as_ref().unwrap().selected, 30);
}

#[tokio::test]
async fn startup_restores_the_active_conversation_and_keeps_both_branches_in_tree() {
    fn conversation(app: &super::App) -> Vec<&str> {
        app.lines.iter().map(|line| line.text.as_str()).collect()
    }

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let config = root.path().join("settings.json");
    fs::write(&config, "{}").unwrap();
    let store = ahx_host::SessionStore::new(root.path(), &workspace, None);
    let (_, writer) = store.create().unwrap();
    for item in [
        user("00000001", None, "root"),
        assistant("00000002", Some("00000001"), "shared reply"),
        user("00000003", Some("00000002"), "old prompt"),
        assistant("00000004", Some("00000003"), "old reply"),
        user("00000005", Some("00000002"), "new prompt"),
        assistant("00000006", Some("00000005"), "new reply"),
    ] {
        writer.append(&item);
    }
    let path = writer.path().display().to_string();
    drop(writer);

    for session in [None, Some(path)] {
        let options = ahx_host::StartupOptions {
            workspace: Some(workspace.clone()),
            config_path: Some(config.clone()),
            session_dir: Some(store.current_dir()),
            continue_session: session.is_none(),
            session,
            interactive: true,
            no_skills: true,
            no_context_files: true,
            ..Default::default()
        };
        let prepared = ahx_host::prepare(options, &mut crate::NonInteractiveTrust)
            .await
            .unwrap()
            .unwrap();
        let mut app = super::App::new(prepared.agent, prepared.workspace, true);
        app.rebuild_session_lines(&prepared.session_entries);
        assert_eq!(
            conversation(&app),
            ["root", "shared reply", "new prompt", "new reply"]
        );
        assert_eq!(app.input_history, ["root", "new prompt"]);

        app.open_tree_picker(TreePickerMode::Navigate).await;
        let picker = app.tree_picker.as_mut().unwrap();
        assert_eq!(picker.visible().len(), 6);
        assert_eq!(picker.visible()[picker.selected].id, "00000006");
        picker.append_filter("old reply");
        app.handle_event(enter()).await;
        assert_eq!(
            conversation(&app),
            ["root", "shared reply", "old prompt", "old reply"]
        );
        assert_eq!(app.input_history, ["root", "old prompt"]);
    }
}

#[tokio::test]
async fn tree_navigation_restores_selected_user_message_and_keeps_other_branches() {
    let mut app = test_support::app();
    {
        let mut agent = app.agent.lock().await;
        agent.record_message(Message::User(UserMessage {
            content: "root".into(),
        }));
        agent.record_message(Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![ahx_core::ContentBlock::Text {
                text: "root answer".into(),
                text_signature: None,
            }],
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        }));
        let root_reply = agent.entries().last().unwrap().id.clone();
        agent.record_message(Message::User(UserMessage {
            content: "abandoned".into(),
        }));
        agent.record_message(Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![ahx_core::ContentBlock::Text {
                text: "old answer".into(),
                text_signature: None,
            }],
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        }));
        agent.navigate_to(Some(&root_reply)).unwrap();
        agent.record_message(Message::User(UserMessage {
            content: "alternative".into(),
        }));
    }
    app.input.insert_str("/tree");
    app.handle_event(enter()).await;
    let selected = app
        .tree_picker
        .as_ref()
        .unwrap()
        .visible()
        .iter()
        .position(|entry| crate::app::tree::entry_text(entry) == "abandoned")
        .unwrap();
    app.tree_picker.as_mut().unwrap().selected = selected;
    app.handle_event(enter()).await;

    assert!(app.tree_picker.is_none());
    assert_eq!(app.input.lines().join("\n"), "abandoned");
    let agent = app.agent.lock().await;
    let users: Vec<_> = agent
        .history()
        .into_iter()
        .filter_map(|message| match message {
            Message::User(user) => Some(user.content),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["root"]);
    assert!(agent.entries().iter().any(|entry| matches!(
        &entry.payload, EntryPayload::Message(Message::User(user)) if user.content == "alternative"
    )));
}

#[tokio::test]
async fn tree_selection_of_current_leaf_is_a_noop() {
    let mut app = test_support::app();
    {
        let mut agent = app.agent.lock().await;
        agent.record_message(Message::User(UserMessage {
            content: "root".into(),
        }));
        agent.record_message(Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![ahx_core::ContentBlock::Text {
                text: "answer".into(),
                text_signature: None,
            }],
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        }));
    }
    let leaf = app.agent.lock().await.active_leaf_id().unwrap().to_owned();
    app.input.insert_str("/tree");
    app.handle_event(enter()).await;
    app.handle_event(enter()).await;

    assert_eq!(app.toast.as_ref().unwrap().0, "Already at this point");
    assert_eq!(app.agent.lock().await.active_leaf_id(), Some(leaf.as_str()));
}

#[tokio::test]
async fn fork_at_root_keeps_new_branch_in_memory_until_conversation() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let store = ahx_host::SessionStore::new(root.path(), &workspace, None);
    let (_header, writer) = store.create().unwrap();
    let source = writer.path().to_path_buf();
    let first = user("00000001", None, "first prompt");
    writer.append(&first);
    let loaded = store.load(&source).unwrap();

    let mut app = test_support::app();
    app.session_store = Some(store.clone());
    app.session_path = Some(source.clone());
    {
        let mut agent = app.agent.lock().await;
        agent.replace_session(loaded.id, loaded.entries);
        let sink = writer.clone();
        agent.set_entry_sink(move |entry| sink.append(entry));
    }
    app.input.insert_str("/fork");
    app.handle_event(enter()).await;
    app.handle_event(enter()).await;

    assert_eq!(app.input.lines().join("\n"), "first prompt");
    let fork_path = app.session_path.clone().unwrap();
    assert!(!fork_path.exists());
    let forked_entries = app.agent.lock().await.active_entries();
    assert_eq!(forked_entries.len(), 2);
    assert!(matches!(
        forked_entries[0].payload,
        EntryPayload::Message(Message::System(_))
    ));
    assert!(matches!(
        forked_entries[1].payload,
        EntryPayload::ThinkingLevelChange { .. }
    ));
}

#[tokio::test]
async fn fork_picker_copies_selected_message_parent_path_to_new_session() {
    let root = tempfile::tempdir().unwrap();
    let workspace: PathBuf = root.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let store = ahx_host::SessionStore::new(root.path(), &workspace, None);
    let (_header, writer) = store.create().unwrap();
    let source = writer.path().to_path_buf();
    let entries = vec![
        user("00000001", None, "first task"),
        assistant("00000002", Some("00000001"), "first answer"),
        user("00000003", Some("00000002"), "second task"),
        assistant("00000004", Some("00000003"), "second answer"),
    ];
    for entry in &entries {
        writer.append(entry);
    }
    let loaded = store.load(&source).unwrap();

    let mut app = test_support::app();
    app.session_store = Some(store.clone());
    app.session_path = Some(source.clone());
    {
        let mut agent = app.agent.lock().await;
        agent.replace_session(loaded.id, loaded.entries);
        let sink = writer.clone();
        agent.set_entry_sink(move |entry| sink.append(entry));
    }
    app.input.insert_str("/fork");
    app.handle_event(enter()).await;
    app.tree_picker.as_mut().unwrap().selected = 1;
    app.handle_event(enter()).await;

    assert_eq!(app.input.lines().join("\n"), "second task");
    let fork_path = app.session_path.clone().unwrap();
    assert_ne!(fork_path, source);
    assert_eq!(store.load(&source).unwrap().entries.len(), 4);
    let forked = store.load(&fork_path).unwrap();
    assert_eq!(forked.entries.len(), 2);
    assert_eq!(forked.header["parentSession"], source.display().to_string());
    assert_eq!(forked.entries[1].parent_id.as_deref(), Some("00000001"));
    let users: Vec<_> = app
        .agent
        .lock()
        .await
        .history()
        .into_iter()
        .filter_map(|message| match message {
            Message::User(user) => Some(user.content),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["first task"]);
}

#[test]
fn fork_picker_only_lists_user_entries_and_filters_text() {
    let mut picker = TreePicker::new(
        vec![
            user("00000001", None, "one"),
            assistant("00000002", Some("00000001"), "reply"),
            user("00000003", Some("00000002"), "two"),
        ],
        TreePickerMode::Fork,
    );
    assert_eq!(picker.visible().len(), 2);
    picker.append_filter("two");
    assert_eq!(picker.visible().len(), 1);
    assert_eq!(crate::app::tree::entry_text(picker.visible()[0]), "two");
}
