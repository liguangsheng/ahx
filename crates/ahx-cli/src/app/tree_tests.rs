//! 会话树：跳转、分叉、过滤和搜索。

use super::{
    tree::{TreeMode, TreePicker, entry_text},
    *,
};
use crate::test_support::{
    self, chain, chord, ctrl, entry, last_notice, outline, press, reply, submit, type_text, user,
};
use ahx_core::{Entry, EntryPayload};
use crossterm::event::{KeyCode, KeyModifiers};
use std::{fs, path::Path};

fn message(id: &str, parent: Option<&str>, message: Message) -> Entry {
    entry(id, parent, EntryPayload::Message(message))
}

/// 一问一答之后分成两支，后写的一支是当前分支。
fn branches() -> [Entry; 6] {
    [
        message("00000001", None, user("root")),
        message("00000002", Some("00000001"), reply("shared reply")),
        message("00000003", Some("00000002"), user("old prompt")),
        message("00000004", Some("00000003"), reply("old reply")),
        message("00000005", Some("00000002"), user("new prompt")),
        message("00000006", Some("00000005"), reply("new reply")),
    ]
}

fn picker(app: &App) -> &TreePicker {
    match &app.dialog {
        Some(Dialog::Tree(picker)) => picker,
        _ => panic!("会话树没有打开"),
    }
}

fn select(app: &mut App, text: &str) {
    let Some(Dialog::Tree(picker)) = &mut app.dialog else {
        panic!("会话树没有打开");
    };
    let visible = picker.visible();
    let index = visible.iter().position(|entry| entry_text(entry) == text);
    picker.selected = index.unwrap();
}

async fn prompts(app: &App) -> Vec<String> {
    let history = app.agent.lock().await.history();
    let users = history.into_iter().filter_map(|message| match message {
        Message::User(user) => Some(user.content),
        _ => None,
    });
    users.collect()
}

async fn app_with(entries: impl IntoIterator<Item = Entry>) -> App {
    let app = test_support::app();
    let id = uuid::Uuid::now_v7();
    let entries = entries.into_iter().collect();
    app.agent.lock().await.replace_session(id, entries);
    app
}

#[tokio::test]
async fn escape_twice_opens_the_tree() {
    let mut app = app_with(chain([user("root")])).await;
    press(&mut app, KeyCode::Esc).await;
    assert!(app.dialog.is_none());
    press(&mut app, KeyCode::Esc).await;
    assert!(matches!(app.dialog, Some(Dialog::Tree(_))));

    // 有草稿时不打开。
    let mut app = app_with(chain([user("root")])).await;
    type_text(&mut app, "draft").await;
    press(&mut app, KeyCode::Esc).await;
    press(&mut app, KeyCode::Esc).await;
    assert!(app.dialog.is_none());
}

#[tokio::test]
async fn paging_and_edges() {
    let mut app = app_with(chain((0..31).map(|index| user(&index.to_string())))).await;
    submit(&mut app, "/tree").await;
    assert_eq!(picker(&app).selected, 30);
    for (key, expected) in [
        (KeyCode::PageUp, 20),
        (KeyCode::Left, 10),
        (KeyCode::Home, 0),
        (KeyCode::Up, 30),
        (KeyCode::Down, 0),
        (KeyCode::PageDown, 10),
        (KeyCode::Right, 20),
        (KeyCode::End, 30),
    ] {
        press(&mut app, key).await;
        assert_eq!(picker(&app).selected, expected, "{key:?}");
    }
}

#[tokio::test]
async fn filters_hide_kinds_of_entries_and_search_narrows_them() {
    let mut app = app_with(branches()).await;
    app.agent.lock().await.record_thinking_level();
    submit(&mut app, "/tree").await;
    assert_eq!(picker(&app).visible().len(), 6);
    ctrl(&mut app, 'a').await;
    assert_eq!(picker(&app).visible().len(), 7);
    ctrl(&mut app, 'u').await;
    assert_eq!(picker(&app).visible().len(), 3);
    // 再按一次回到默认。
    ctrl(&mut app, 'u').await;
    assert_eq!(picker(&app).visible().len(), 6);

    type_text(&mut app, "old rep").await;
    assert_eq!(picker(&app).visible().len(), 1);
    ctrl(&mut app, 'x').await;
    assert_eq!(crate::clipboard::copied(), "old reply");
    // Esc 先清空搜索，再关闭。
    press(&mut app, KeyCode::Esc).await;
    assert_eq!(picker(&app).visible().len(), 6);
    press(&mut app, KeyCode::Esc).await;
    assert!(app.dialog.is_none());
}

#[tokio::test]
async fn entries_with_broken_links_are_still_listed() {
    let mut app = app_with([
        message("00000001", None, user("root")),
        // 父条目不在文件里；两条互相指着；编号与祖先相同，也绕成一圈。
        message("00000002", Some("99999999"), user("orphan")),
        message("00000003", Some("00000004"), user("loop a")),
        message("00000004", Some("00000003"), user("loop b")),
        message("00000005", Some("00000001"), user("next")),
        message("00000001", Some("00000005"), user("same id")),
    ])
    .await;
    submit(&mut app, "/tree").await;
    let visible = picker(&app).visible();
    let texts: Vec<String> = visible.into_iter().map(entry_text).collect();
    assert_eq!(
        texts,
        ["root", "next", "same id", "orphan", "loop a", "loop b"]
    );
    let screen = test_support::Screen::of(&mut app, 80, 30);
    assert!(texts.iter().all(|text| screen.contains(text)));
}

fn save(root: &Path, entries: &[Entry]) -> (SessionStore, PathBuf) {
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let store = SessionStore::new(root, &workspace, None);
    let (_, writer) = store.create().unwrap();
    for entry in entries {
        writer.append(entry);
    }
    let path = writer.path().to_owned();
    (store, path)
}

#[tokio::test]
async fn startup_restores_the_active_branch_and_keeps_the_other_in_the_tree() {
    let root = tempfile::tempdir().unwrap();
    let (store, path) = save(root.path(), &branches());
    let config = root.path().join("settings.json");
    fs::write(&config, "{}").unwrap();
    for session in [None, Some(path.display().to_string())] {
        let options = ahx_host::StartupOptions {
            workspace: Some(root.path().join("workspace")),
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
        let mut app = App::new(prepared.agent, prepared.workspace, true);
        app.show_entries(&prepared.session_entries);
        assert_eq!(
            outline(&app),
            [
                "user: root",
                "reply: shared reply",
                "user: new prompt",
                "reply: new reply"
            ]
        );

        submit(&mut app, "/tree").await;
        assert_eq!(picker(&app).visible().len(), 6);
        assert_eq!(picker(&app).visible()[picker(&app).selected].id, "00000006");
        type_text(&mut app, "old reply").await;
        press(&mut app, KeyCode::Enter).await;
        assert_eq!(
            outline(&app),
            [
                "user: root",
                "reply: shared reply",
                "user: old prompt",
                "reply: old reply",
                "· Navigated to selected point",
            ]
        );
        press(&mut app, KeyCode::Up).await;
        assert_eq!(app.editor.text(), "old prompt");
    }
}

#[tokio::test]
async fn choosing_a_prompt_goes_back_before_it_and_puts_it_in_the_editor() {
    let mut app = app_with(branches()).await;
    submit(&mut app, "/tree").await;
    select(&mut app, "old prompt");
    press(&mut app, KeyCode::Enter).await;
    assert!(app.dialog.is_none());
    assert_eq!(app.editor.text(), "old prompt");
    assert_eq!(prompts(&app).await, ["root"]);
    assert_eq!(app.agent.lock().await.entries().len(), 6);
}

#[tokio::test]
async fn choosing_the_current_position_changes_nothing() {
    let mut app = app_with(chain([user("root"), reply("answer")])).await;
    let leaf = app.agent.lock().await.active_leaf_id().map(str::to_owned);
    submit(&mut app, "/tree").await;
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(last_notice(&app), "Already at this point");
    assert_eq!(app.agent.lock().await.active_leaf_id(), leaf.as_deref());
}

#[tokio::test]
async fn an_empty_session_has_no_tree() {
    let mut app = test_support::app();
    submit(&mut app, "/tree").await;
    assert_eq!(last_notice(&app), "No entries in session");
    submit(&mut app, "/fork").await;
    assert_eq!(last_notice(&app), "No messages to fork from");
    assert!(app.dialog.is_none());
}

async fn stored_app(root: &Path, entries: &[Entry]) -> (App, SessionStore, PathBuf) {
    let (store, path) = save(root, entries);
    let mut app = test_support::app();
    app.session_store = Some(store.clone());
    app.resume_session(&path).await.unwrap();
    (app, store, path)
}

#[tokio::test]
async fn forking_copies_the_path_before_the_chosen_prompt() {
    let root = tempfile::tempdir().unwrap();
    let entries = chain([
        user("first task"),
        reply("first answer"),
        user("second task"),
        reply("second answer"),
    ]);
    let (mut app, store, source) = stored_app(root.path(), &entries).await;
    submit(&mut app, "/fork").await;
    // 只列出用户消息。
    assert_eq!(picker(&app).visible().len(), 2);
    type_text(&mut app, "second").await;
    press(&mut app, KeyCode::Enter).await;

    assert_eq!(app.editor.text(), "second task");
    assert_eq!(prompts(&app).await, ["first task"]);
    let path = app.session_path.clone().unwrap();
    assert_ne!(path, source);
    assert_eq!(store.load(&source).unwrap().entries.len(), 4);
    let forked = store.load(&path).unwrap();
    assert_eq!(forked.entries.len(), 2);
    assert_eq!(forked.header["parentSession"], source.display().to_string());
    assert_eq!(forked.entries[1].parent_id.as_deref(), Some("00000001"));
}

#[tokio::test]
async fn forking_the_first_prompt_starts_an_unwritten_session() {
    let root = tempfile::tempdir().unwrap();
    let (mut app, ..) = stored_app(root.path(), &chain([user("first prompt")])).await;
    submit(&mut app, "/fork").await;
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.editor.text(), "first prompt");
    assert!(!app.session_path.clone().unwrap().exists());
    let entries = app.agent.lock().await.active_entries();
    assert!(matches!(
        entries.as_slice(),
        [
            Entry {
                payload: EntryPayload::Message(Message::System(_)),
                ..
            },
            Entry {
                payload: EntryPayload::ThinkingLevelChange { .. },
                ..
            },
        ]
    ));
}

#[tokio::test]
async fn the_wheel_and_alt_keys_do_not_edit_the_search() {
    let mut app = app_with(branches()).await;
    app.open_tree(TreeMode::Navigate).await;
    chord(&mut app, KeyModifiers::ALT, KeyCode::Char('x')).await;
    app.dialog_wheel(-2);
    assert_eq!(picker(&app).search, "");
    assert_eq!(picker(&app).selected, 3);
    app.dialog_wheel(100);
    assert_eq!(picker(&app).selected, 5);
}
