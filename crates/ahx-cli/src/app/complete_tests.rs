//! 补全菜单：命令、命令参数、`@文件` 和 Tab 路径。

use super::*;
use crate::test_support::{self, ctrl, press, type_text};
use crossterm::event::{Event, KeyCode};
use std::fs;

async fn model_app() -> App {
    let mut app = test_support::app();
    app.catalog = test_support::catalog().await;
    app
}

fn labels(app: &App) -> Vec<&str> {
    app.completion
        .iter()
        .flat_map(|menu| &menu.items)
        .map(|item| item.label.as_str())
        .collect()
}

fn selected(app: &App) -> usize {
    app.completion.as_ref().expect("菜单没有打开").selected
}

#[tokio::test]
async fn model_arguments_filter_while_typing_and_tab_completes() {
    let mut app = model_app().await;
    type_text(&mut app, "/model 5").await;
    let mut all = labels(&app);
    all.sort_unstable();
    assert_eq!(all, ["claude-opus-5-5", "glm-5.3-flash", "glm-5.4"]);
    type_text(&mut app, "4").await;
    assert_eq!(labels(&app), ["glm-5.4"]);
    press(&mut app, KeyCode::Tab).await;
    assert!(app.completion.is_none());
    assert_eq!(app.main.editor.text(), "/model compat/glm-5.4");

    // 补全的结果能直接定位到模型，不再打开选择器。
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.main.model, "GLM-5.4");
    assert!(app.main.dialog.is_none());
}

#[tokio::test]
async fn enter_only_completes_an_argument_but_runs_a_command() {
    let mut app = model_app().await;
    type_text(&mut app, "/model fla").await;
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.main.editor.text(), "/model compat/glm-5.3-flash");
    assert_eq!(app.main.model, "test-model");
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.main.model, "GLM 5.3 Flash");

    type_text(&mut app, "/mo").await;
    assert!(labels(&app).contains(&"model") && labels(&app).contains(&"motion"));
    type_text(&mut app, "d").await;
    assert_eq!(labels(&app), ["model"]);
    press(&mut app, KeyCode::Enter).await;
    assert!(matches!(app.main.dialog, Some(Dialog::Model(_))));
    assert!(app.main.editor.is_empty() && app.completion.is_none());
}

#[tokio::test]
async fn the_menu_opens_and_closes_with_the_text() {
    let mut app = model_app().await;
    type_text(&mut app, "/model ").await;
    let last = labels(&app).len() - 1;
    press(&mut app, KeyCode::Up).await;
    assert_eq!(selected(&app), last);
    press(&mut app, KeyCode::Down).await;
    assert_eq!(selected(&app), 0);

    press(&mut app, KeyCode::Esc).await;
    assert!(app.completion.is_none());
    press(&mut app, KeyCode::Tab).await;
    assert!(app.completion.is_some());
    assert_eq!(app.main.editor.text(), "/model ");

    app.handle_event(Event::Paste("g".into())).await;
    assert!(app.completion.is_none());
    type_text(&mut app, "l").await;
    assert!(app.completion.is_some());
    ctrl(&mut app, 'j').await;
    assert!(app.completion.is_none());

    for text in ["/foo bar", "hello /model", "/zzz"] {
        let mut app = model_app().await;
        type_text(&mut app, text).await;
        assert!(app.completion.is_none(), "{text}");
    }
}

fn workspace() -> (tempfile::TempDir, App) {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("src/app")).unwrap();
    for file in ["src/main.rs", "src/app/keys.rs", "my notes.md"] {
        fs::write(root.path().join(file), "").unwrap();
    }
    let mut app = test_support::app();
    app.workspace = root.path().to_owned();
    app.listing = Listing::new(root.path().to_owned());
    (root, app)
}

async fn finish_scan(app: &mut App) {
    while app.listing.scanning() {
        app.poll_background().await;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test]
async fn files_appear_once_the_listing_is_ready() {
    let (_root, mut app) = workspace();
    type_text(&mut app, "看看 @src").await;
    assert!(app.completion.is_none(), "清单还没扫描完");
    finish_scan(&mut app).await;
    assert_eq!(labels(&app), ["src/", "app/", "main.rs", "keys.rs"]);

    // 目录后面接着选；选定文件后不留 `@`。
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.main.editor.text(), "看看 @src/");
    assert_eq!(labels(&app), ["app/", "main.rs", "keys.rs"]);
    type_text(&mut app, "ma").await;
    press(&mut app, KeyCode::Tab).await;
    assert_eq!(app.main.editor.text(), "看看 src/main.rs ");
    assert!(app.completion.is_none() && !app.main.busy);

    type_text(&mut app, "@notes").await;
    press(&mut app, KeyCode::Tab).await;
    assert_eq!(app.main.editor.text(), "看看 src/main.rs \"my notes.md\" ");
}

#[tokio::test]
async fn a_finished_scan_does_not_reopen_a_dismissed_menu() {
    let (_root, mut app) = workspace();
    type_text(&mut app, "@src").await;
    press(&mut app, KeyCode::Esc).await;
    finish_scan(&mut app).await;
    assert!(app.completion.is_none());
}

#[tokio::test]
async fn tab_completes_plain_paths() {
    let (_root, mut app) = workspace();
    type_text(&mut app, "cat sr").await;
    press(&mut app, KeyCode::Tab).await;
    assert_eq!(app.main.editor.text(), "cat src/");
    press(&mut app, KeyCode::Tab).await;
    assert_eq!(labels(&app), ["app/", "main.rs"]);
    press(&mut app, KeyCode::Down).await;
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.main.editor.text(), "cat src/main.rs ");
    assert!(!app.main.busy);
}
