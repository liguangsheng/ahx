//! 模型和 thinking 档位的切换。

use super::*;
use crate::test_support::{self, chord, ctrl, last_notice, outline, press, submit, type_text};
use crossterm::event::{KeyCode, KeyModifiers};

async fn model_app() -> App {
    let mut app = test_support::app();
    app.catalog = test_support::catalog().await;
    app
}

fn picker(app: &App) -> &ModelPicker {
    match &app.dialog {
        Some(Dialog::Model(picker)) => picker,
        _ => panic!("模型选择器没有打开"),
    }
}

fn alias(app: &App, index: usize) -> &str {
    &app.catalog.entries()[index].alias
}

#[tokio::test]
async fn an_exact_reference_switches_without_the_picker() {
    let mut app = model_app().await;
    submit(&mut app, "/model compat/glm-5.4").await;
    assert!(app.dialog.is_none() && !app.busy);
    assert_eq!(app.model, "GLM-5.4");
    assert_eq!(alias(&app, app.current_model.unwrap()), "glm");
    assert_eq!(app.agent.lock().await.model_name(), "GLM-5.4");
    assert_eq!(
        outline(&app),
        [
            "· Switched to GLM-5.4",
            "! Warning: 未设置环境变量 AHX_TEST_KEY_THAT_IS_NEVER_SET",
        ]
    );
}

#[tokio::test]
async fn a_partial_name_opens_the_picker_already_filtered() {
    let mut app = model_app().await;
    submit(&mut app, "/model fla").await;
    assert_eq!(picker(&app).search.text(), "fla");
    assert_eq!(picker(&app).matches.len(), 1);

    type_text(&mut app, "z").await;
    assert!(picker(&app).matches.is_empty());
    press(&mut app, KeyCode::Backspace).await;
    press(&mut app, KeyCode::Enter).await;
    assert!(app.dialog.is_none());
    assert_eq!(app.model, "GLM 5.3 Flash");
}

#[tokio::test]
async fn arrows_wrap_around_and_paging_stops_at_the_ends() {
    let mut app = model_app().await;
    ctrl(&mut app, 'l').await;
    // 没有搜索词时默认模型排第一。
    assert_eq!(alias(&app, picker(&app).matches[0]), "glm");
    assert_eq!(picker(&app).matches.len(), 3);
    press(&mut app, KeyCode::Up).await;
    assert_eq!(picker(&app).selected, 2);
    press(&mut app, KeyCode::Down).await;
    assert_eq!(picker(&app).selected, 0);
    for _ in 0..2 {
        press(&mut app, KeyCode::PageDown).await;
        assert_eq!(picker(&app).selected, 2);
    }
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.model, "Claude Opus 5.5");
    assert_eq!(app.agent.lock().await.model_name(), "Claude Opus 5.5");
}

#[tokio::test]
async fn clearing_the_search_keeps_the_selection() {
    let mut app = model_app().await;
    submit(&mut app, "/model").await;
    type_text(&mut app, "g").await;
    press(&mut app, KeyCode::Down).await;
    press(&mut app, KeyCode::Backspace).await;
    assert!(picker(&app).search.is_empty());
    assert_eq!(picker(&app).selected, 1);
    press(&mut app, KeyCode::Esc).await;
    assert!(app.dialog.is_none());
    assert_eq!(app.model, "test-model");
}

#[tokio::test]
async fn without_models_the_commands_say_where_to_configure_them() {
    let mut app = test_support::app();
    submit(&mut app, "/model glm").await;
    assert!(last_notice(&app).contains("settings.json"));
    ctrl(&mut app, 'l').await;
    ctrl(&mut app, 'p').await;
    assert!(app.dialog.is_none());
    assert_eq!(outline(&app).len(), 1);
}

#[tokio::test]
async fn ctrl_p_cycles_models_in_both_directions() {
    let mut app = model_app().await;
    let name = |app: &App, index: usize| app.catalog.entries()[index].name.clone();
    let first = app.catalog.cycle(None, true).unwrap();
    let second = app.catalog.cycle(Some(first), true).unwrap();
    let last = app.catalog.cycle(Some(first), false).unwrap();
    let shift_ctrl = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    for (modifiers, key, expected) in [
        (KeyModifiers::CONTROL, 'p', first),
        (KeyModifiers::CONTROL, 'p', second),
        (shift_ctrl, 'p', first),
        (KeyModifiers::ALT, 'p', last),
        (KeyModifiers::CONTROL, 'p', first),
        // 有的终端用大写字母表示同时按着 Shift。
        (KeyModifiers::CONTROL, 'P', last),
    ] {
        chord(&mut app, modifiers, KeyCode::Char(key)).await;
        assert_eq!(app.model, name(&app, expected), "{modifiers:?} {key}");
    }
    assert!(app.editor.is_empty(), "快捷键不应写进输入框");
}

#[tokio::test]
async fn cycling_with_a_single_model_says_so() {
    let mut app = test_support::app();
    app.catalog =
        test_support::catalog_from_settings(r#"{"models": {"only": {"model": "only-id"}}}"#).await;
    ctrl(&mut app, 'p').await;
    assert_eq!(app.model, "only");
    ctrl(&mut app, 'p').await;
    assert_eq!(last_notice(&app), "Only one model available");
}

#[tokio::test]
async fn models_do_not_change_during_a_request_but_thinking_does() {
    let mut app = model_app().await;
    app.thinking_levels = vec![ThinkingLevel::Off, ThinkingLevel::High];
    submit(&mut app, "hello").await;
    assert!(app.busy);
    assert!(!app.switch_model(0).await);
    submit(&mut app, "/model glm").await;
    assert_eq!(app.model, "test-model");
    // 档位在下一轮开始时生效。
    chord(&mut app, KeyModifiers::SHIFT, KeyCode::BackTab).await;
    assert_eq!(app.thinking_level, ThinkingLevel::High);
    assert_eq!(last_notice(&app), "Thinking level: high");
    app.shutdown().await;
}

const REASONING: &str = r#"{
    "providers": {"compat": {"api": "openai-completions", "baseUrl": "http://compat.invalid/v1"}},
    "models": {
        "reasoner": {
            "provider": "compat",
            "model": "reasoner",
            "contextWindow": 4096,
            "reasoning": true,
            "thinkingLevelMap": {"minimal": false, "xhigh": "extended"}
        },
        "plain": {"provider": "compat", "model": "plain", "contextWindow": 2048}
    }
}"#;

#[tokio::test]
async fn the_thinking_picker_lists_what_the_model_supports() {
    use ThinkingLevel::{High, Low, Medium, Off, XHigh};

    let mut app = test_support::app();
    app.catalog = test_support::catalog_from_settings(REASONING).await;
    let reasoner = app.catalog.exact("reasoner").unwrap();
    assert!(app.switch_model(reasoner).await);
    submit(&mut app, "/thinking").await;
    let Some(Dialog::Thinking(picker)) = &app.dialog else {
        panic!("thinking 选择器没有打开");
    };
    assert_eq!(picker.levels, [Off, Low, Medium, High, XHigh]);
    assert_eq!(picker.selected, 0);
    press(&mut app, KeyCode::Down).await;
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.thinking_level, Low);
    assert!(app.dialog.is_none());

    // 换到不支持 thinking 的模型：档位归零，占用保留，窗口按新模型算。
    app.set_thinking_level(High);
    app.context_usage.used_tokens = 37;
    let plain = app.catalog.exact("plain").unwrap();
    assert!(app.switch_model(plain).await);
    assert_eq!(app.thinking_level, Off);
    assert_eq!(app.context_usage.used_tokens, 37);
    assert_eq!(app.context_usage.context_window, 2048);
}

#[tokio::test]
async fn models_without_thinking_say_so() {
    let mut app = test_support::app();
    submit(&mut app, "/thinking").await;
    assert!(app.dialog.is_none());
    chord(&mut app, KeyModifiers::SHIFT, KeyCode::BackTab).await;
    assert_eq!(outline(&app), ["· Current model does not support thinking"]);
    submit(&mut app, "/thinking nonsense").await;
    assert!(last_notice(&app).starts_with("Error: "));
}
