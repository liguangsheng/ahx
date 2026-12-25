//! 模型和 thinking 档位的切换。

use super::*;
use crate::test_support::{
    self, chord, ctrl, entry, last_notice, outline, press, submit, type_text, user,
};
use ahx_core::{CustomMessage, EntryLog, EntryPayload};
use crossterm::event::{KeyCode, KeyModifiers};

async fn model_app() -> App {
    let mut app = test_support::app();
    app.catalog = test_support::catalog().await;
    app
}

fn picker(app: &App) -> &ModelPicker {
    match &app.main.dialog {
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
    assert!(app.main.dialog.is_none() && !app.main.busy);
    assert_eq!(app.main.model, "GLM-5.4");
    assert_eq!(alias(&app, app.current_model.unwrap()), "glm");
    assert_eq!(app.agent.lock().await.model_name(), "GLM-5.4");
    assert_eq!(
        outline(&app),
        [
            "· Switched to GLM-5.4",
            "! 未设置环境变量 AHX_TEST_KEY_THAT_IS_NEVER_SET",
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
    assert!(app.main.dialog.is_none());
    assert_eq!(app.main.model, "GLM 5.3 Flash");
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
    assert_eq!(app.main.model, "Claude Opus 5.5");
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
    assert!(app.main.dialog.is_none());
    assert_eq!(app.main.model, "test-model");
}

#[tokio::test]
async fn without_models_the_commands_say_where_to_configure_them() {
    let mut app = test_support::app();
    submit(&mut app, "/model glm").await;
    assert!(last_notice(&app).contains("settings.json"));
    ctrl(&mut app, 'l').await;
    ctrl(&mut app, 'p').await;
    assert!(app.main.dialog.is_none());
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
        assert_eq!(app.main.model, name(&app, expected), "{modifiers:?} {key}");
    }
    assert!(app.main.editor.is_empty(), "快捷键不应写进输入框");
}

#[tokio::test]
async fn cycling_with_a_single_model_says_so() {
    let mut app = test_support::app();
    app.catalog =
        test_support::catalog_from_settings(r#"{"models": {"only": {"model": "only-id"}}}"#).await;
    ctrl(&mut app, 'p').await;
    assert_eq!(app.main.model, "only");
    ctrl(&mut app, 'p').await;
    assert_eq!(last_notice(&app), "Only one model available");
}

/// 请求进行中也能选：正在跑的这一轮照旧，结束之后马上换上，那时才记进会话。
/// 连着选了几次的，只算最后一次。
#[tokio::test]
async fn what_is_chosen_during_a_request_waits_for_the_turn_to_end() {
    let mut app = test_support::app();
    app.catalog = test_support::catalog_from_settings(REASONING).await;
    let before = app.main.context_usage.context_window;
    start_running(&mut app).await;
    submit(&mut app, "/model plain").await;
    assert_eq!(last_notice(&app), "Switched to plain from the next turn");
    ctrl(&mut app, 'l').await;
    type_text(&mut app, "reas").await;
    press(&mut app, KeyCode::Enter).await;
    assert!(app.main.dialog.is_none());
    let said = "Switched to reasoner from the next turn";
    assert_eq!(last_notice(&app), said);
    // 档位按选好的模型来，跟它一起换。
    chord(&mut app, KeyModifiers::SHIFT, KeyCode::BackTab).await;
    assert_eq!(last_notice(&app), "Thinking level: low");
    assert_eq!(app.main.model, "reasoner");
    // 上下文还是按正在用的模型量。
    assert_eq!(app.main.context_usage.context_window, before);
    assert!(app.main.busy && app.agent.try_lock().is_err());

    press(&mut app, KeyCode::Esc).await;
    let agent = Arc::clone(&app.agent);
    let agent = agent.lock().await;
    assert_eq!(agent.model_name(), "reasoner");
    assert_eq!(agent.thinking_level(), ThinkingLevel::Low);
    let entries = agent.entries().iter();
    let kinds = entries.map(|entry| match &entry.payload {
        EntryPayload::Message(Message::User(user)) => user.content.clone(),
        EntryPayload::Message(_) => "reply".into(),
        EntryPayload::TurnStatus { outcome, .. } => outcome.clone(),
        EntryPayload::ModelChange { model_id, .. } => model_id.clone(),
        EntryPayload::ThinkingLevelChange { level } => level.to_string(),
        other => panic!("{other:?}"),
    });
    let expected = ["hello", "reply", "Cancelled", "reasoner", "low"];
    assert_eq!(kinds.collect::<Vec<_>>(), expected);
    drop(agent);
    app.drain_events();
    assert_eq!(app.main.context_usage.context_window, 4096);
}

/// 不用等到说下一句话：这一轮一结束就换上，`/new`、`/compact` 用的也是它。
#[tokio::test]
async fn the_chosen_model_is_in_place_as_soon_as_the_turn_ends() {
    let mut app = model_app().await;
    start_running(&mut app).await;
    ctrl(&mut app, 'p').await;
    let chosen = app.main.model.clone();
    press(&mut app, KeyCode::Esc).await;
    assert_eq!(app.agent.lock().await.model_name(), chosen);
}

/// 说一句话，等它真的跑起来。
async fn start_running(app: &mut App) {
    submit(app, "hello").await;
    while app.agent.try_lock().is_ok() {
        tokio::task::yield_now().await;
    }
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
    let Some(Dialog::Thinking(picker)) = &app.main.dialog else {
        panic!("thinking 选择器没有打开");
    };
    assert_eq!(picker.levels, [Off, Low, Medium, High, XHigh]);
    assert_eq!(picker.selected, 0);
    press(&mut app, KeyCode::Down).await;
    press(&mut app, KeyCode::Enter).await;
    assert_eq!(app.main.thinking_level, Low);
    assert!(app.main.dialog.is_none());

    // 换到不支持 thinking 的模型：档位归零，占用保留，窗口按新模型算。
    app.set_thinking_level(High);
    app.agent_queue.leave(CustomMessage {
        custom_type: "note".into(),
        content: "said before".into(),
        display: false,
        details: None,
    });
    app.settle_notices().await;
    let used = app.main.context_usage.used_tokens;
    assert!(used > 0);
    let plain = app.catalog.exact("plain").unwrap();
    assert!(app.switch_model(plain).await);
    assert_eq!(app.main.thinking_level, Off);
    assert_eq!(app.main.context_usage.used_tokens, used);
    assert_eq!(app.main.context_usage.context_window, 2048);
}

#[tokio::test]
async fn models_without_thinking_say_so() {
    let mut app = test_support::app();
    submit(&mut app, "/thinking").await;
    assert!(app.main.dialog.is_none());
    chord(&mut app, KeyModifiers::SHIFT, KeyCode::BackTab).await;
    assert_eq!(outline(&app), ["· Current model does not support thinking"]);
    submit(&mut app, "/thinking nonsense").await;
    assert!(outline(&app).last().unwrap().starts_with("✗ "));
}

#[tokio::test]
async fn switching_is_remembered_but_resuming_a_session_is_not() {
    let home = tempfile::tempdir().unwrap();
    let remembered = || {
        let text = std::fs::read_to_string(home.path().join("state.json")).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["lastModel"]["model"].clone()
    };
    let mut app = model_app().await;
    app.last_model = Some(LastModel::new(home.path()));
    submit(&mut app, "/model glm").await;
    assert_eq!(remembered(), "glm");
    ctrl(&mut app, 'p').await;
    assert_eq!(remembered(), "opus");

    // 会话里用的是 flash：续接后换成它，但这不是用户选的。
    let store = SessionStore::new(home.path(), home.path(), None);
    let (_, log) = store.create(uuid::Uuid::now_v7());
    let model_change = EntryPayload::ModelChange {
        provider: "compat".into(),
        model_id: "glm-5.3-flash".into(),
        alias: Some("flash".into()),
    };
    log.append(&entry("a", None, model_change));
    log.append(&entry("b", Some("a"), EntryPayload::Message(user("hello"))));
    app.session_store = Some(store);
    app.resume_session(log.path().unwrap()).await.unwrap();
    assert_eq!(app.main.model, "GLM 5.3 Flash");
    assert_eq!(remembered(), "opus");
}

#[tokio::test]
async fn failing_to_remember_is_reported_once_and_does_not_block_switching() {
    // 配置目录的位置被一个文件占着，写不进去。
    let occupied = tempfile::NamedTempFile::new().unwrap();
    let mut app = model_app().await;
    app.last_model = Some(LastModel::new(occupied.path()));
    submit(&mut app, "/model flash").await;
    submit(&mut app, "/model opus").await;
    assert_eq!(app.main.model, "Claude Opus 5.5");
    let notices = outline(&app);
    let failures = notices.iter().filter(|line| line.contains("没能记住模型"));
    assert_eq!(failures.count(), 1, "{notices:?}");
}

/// 同一个模型 ID 走两种协议。
const SHARED_ID: &str = r#"{
    "providers": {"gateway": {
        "baseUrl": "http://gateway.invalid/v1",
        "models": {
            "sol": {"model": "gpt-sol", "name": "GPT Sol", "api": "openai-responses"},
            "sol-chat": {"model": "gpt-sol", "name": "GPT Sol", "stream": false},
            "luna": {"model": "gpt-luna"}
        }
    }}
}"#;

#[tokio::test]
async fn models_sharing_an_id_are_told_apart_by_alias() {
    let mut app = test_support::app();
    app.catalog = test_support::catalog_from_settings(SHARED_ID).await;
    let home = tempfile::tempdir().unwrap();
    app.session_store = Some(SessionStore::new(home.path(), home.path(), None));
    app.new_session().await.unwrap();

    type_text(&mut app, "/model chat").await;
    press(&mut app, KeyCode::Tab).await;
    assert_eq!(app.main.editor.text(), "/model gateway/sol-chat");
    press(&mut app, KeyCode::Enter).await;
    assert!(app.main.dialog.is_none());
    assert_eq!(alias(&app, app.current_model.unwrap()), "sol-chat");
    app.agent.lock().await.record_message(user("hello"));
    let chatted = app.log.path().unwrap().to_owned();

    // 换到别的会话再回来，还是当时的那一个。
    app.new_session().await.unwrap();
    submit(&mut app, "/model gateway/sol").await;
    assert_eq!(alias(&app, app.current_model.unwrap()), "sol");
    app.resume_session(&chatted).await.unwrap();
    assert_eq!(alias(&app, app.current_model.unwrap()), "sol-chat");
    assert_eq!(last_notice(&app), "Resumed session");
}

#[tokio::test]
async fn resuming_a_session_of_a_renamed_provider_says_where_it_went() {
    let mut app = model_app().await;
    let home = tempfile::tempdir().unwrap();
    let store = SessionStore::new(home.path(), home.path(), None);
    let (_, log) = store.create(uuid::Uuid::now_v7());
    let model_change = EntryPayload::ModelChange {
        provider: "compat-old".into(),
        model_id: "glm-5.3-flash".into(),
        alias: None,
    };
    log.append(&entry("a", None, model_change));
    log.append(&entry("b", Some("a"), EntryPayload::Message(user("hello"))));
    app.session_store = Some(store);
    app.resume_session(log.path().unwrap()).await.unwrap();
    assert_eq!(app.main.model, "GLM 5.3 Flash");
    assert_eq!(
        outline(&app),
        [
            "user: hello",
            "! 会话使用的模型 compat-old/glm-5.3-flash 不在配置里，改用 compat/glm-5.3-flash",
            "· Resumed session",
        ]
    );
}
