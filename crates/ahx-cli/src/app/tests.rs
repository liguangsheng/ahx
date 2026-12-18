use super::*;
use crate::test_support;
use ahx_host::{
    AgentEvent, AssistantMessage, ContentBlock, Message, SessionStore, StopReason,
    ToolResultMessage, TurnEndReason, Usage,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

#[test]
fn scroll_tracks_the_real_viewport_without_jumping_on_append() {
    let mut scroll = Scroll::default();
    scroll.update(100, 20);
    assert_eq!(scroll.position(), 80);
    scroll.up(8);
    assert_eq!(scroll.position(), 72);
    scroll.update(150, 20);
    assert_eq!(scroll.position(), 72);
    scroll.down(100);
    assert_eq!(scroll.position(), 130);
    assert!(scroll.offset.is_none());
}

#[tokio::test]
async fn up_down_navigate_input_history_and_restore_the_draft() {
    let mut app = test_support::app();
    app.input_history = vec!["first prompt".into(), "second prompt".into()];
    app.input.insert_str("unfinished draft");

    app.handle_event(key(KeyCode::Up, KeyModifiers::NONE)).await;
    assert_eq!(app.input.lines().join("\n"), "second prompt");
    app.handle_event(key(KeyCode::Up, KeyModifiers::NONE)).await;
    assert_eq!(app.input.lines().join("\n"), "first prompt");
    app.handle_event(key(KeyCode::Up, KeyModifiers::NONE)).await;
    assert_eq!(app.input.lines().join("\n"), "first prompt");

    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE))
        .await;
    assert_eq!(app.input.lines().join("\n"), "second prompt");
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE))
        .await;
    assert_eq!(app.input.lines().join("\n"), "unfinished draft");
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE))
        .await;
    assert_eq!(app.input.lines().join("\n"), "unfinished draft");
}

#[test]
fn scroll_clamps_when_content_shrinks() {
    let mut scroll = Scroll::default();
    scroll.update(100, 20);
    scroll.up(10);
    scroll.update(22, 20);
    assert_eq!(scroll.position(), 2);
}

#[test]
fn streaming_preserves_manual_scroll_and_commits_one_message() {
    let mut app = test_support::app();
    app.scroll.offset = Some(12);
    app.apply_event(AgentEvent::TextDelta("你".into()));
    app.apply_event(AgentEvent::TextDelta("好".into()));
    assert_eq!(app.lines.len(), 1);
    assert!(app.is_streaming(0));
    assert_eq!(app.scroll.offset, Some(12));
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![ContentBlock::Text {
                text: "你好".into(),
                text_signature: None,
            }],
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        }),
    });
    assert!(!app.is_streaming(0));
    assert_eq!(app.lines.len(), 1);
    assert_eq!(app.lines[0].text, "你好");
}

#[test]
fn thinking_stream_starts_a_new_card_after_bash() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::AssistantStarted);
    app.apply_event(AgentEvent::ModelThinking { round: 1 });
    app.apply_event(AgentEvent::ThinkingDelta("before ".into()));
    app.apply_event(AgentEvent::ThinkingDelta("bash".into()));
    let arguments = json!({"command": "printf result"});
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "before bash".into(),
                    thinking_signature: None,
                    redacted: false,
                },
                ContentBlock::ToolCall(ahx_core::ToolCall {
                    id: "bash-1".into(),
                    name: "bash".into(),
                    arguments: arguments.clone(),
                    thought_signature: None,
                }),
            ],
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
        }),
    });
    app.apply_event(AgentEvent::ToolCallStarted {
        call_id: "bash-1".into(),
        name: "bash".into(),
        arguments,
    });
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::ToolResult(ToolResultMessage {
            tool_call_id: "bash-1".into(),
            tool_name: "bash".into(),
            content: "result".into(),
            details: None,
            is_error: false,
        }),
    });
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "bash-1".into(),
        duration_ms: 1,
        cancelled: false,
    });
    app.apply_event(AgentEvent::AssistantStarted);
    app.apply_event(AgentEvent::ModelThinking { round: 2 });
    app.apply_event(AgentEvent::ThinkingDelta("after ".into()));
    app.apply_event(AgentEvent::ThinkingDelta("bash".into()));
    app.apply_event(AgentEvent::TextDelta("done".into()));

    let text: Vec<_> = app.lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(text, ["before bash", "result", "after bash", "done"]);
    assert!(app.lines[0].kind == LineKind::Thinking);
    assert_eq!(app.lines[1].tool_id.as_deref(), Some("bash-1"));
    assert!(app.lines[2].kind == LineKind::Thinking);
    assert!(app.lines[3].kind == LineKind::Assistant);
}

#[test]
fn thinking_stream_closes_when_assistant_message_is_committed() {
    for stop_reason in [StopReason::Stop, StopReason::Error, StopReason::Aborted] {
        let mut app = test_support::app();
        app.apply_event(AgentEvent::AssistantStarted);
        app.apply_event(AgentEvent::ThinkingDelta("first thought".into()));
        app.apply_event(AgentEvent::MessageAdded {
            message: Message::Assistant(AssistantMessage {
                api: None,
                provider: None,
                model: None,
                content: vec![ContentBlock::Thinking {
                    thinking: "first thought".into(),
                    thinking_signature: None,
                    redacted: false,
                }],
                usage: Usage::default(),
                stop_reason,
                error_message: None,
            }),
        });

        app.apply_event(AgentEvent::ThinkingDelta("second thought".into()));

        assert_eq!(app.lines[0].text, "first thought", "{stop_reason:?}");
        assert_eq!(
            app.lines.last().unwrap().text,
            "second thought",
            "{stop_reason:?}"
        );
    }
}

#[test]
fn interrupted_stream_card_is_reconstructed_from_the_assistant_message() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::TextDelta("partial".into()));
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![ContentBlock::Text {
                text: "partial".into(),
                text_signature: None,
            }],
            usage: Default::default(),
            stop_reason: StopReason::Aborted,
            error_message: None,
        }),
    });
    app.apply_event(AgentEvent::TurnFinished {
        reason: TurnEndReason::Interrupted,
        usage: Usage::default(),
        rounds: 1,
    });

    assert_eq!(app.lines.len(), 1);
    assert_eq!(app.lines[0].label, CANCELLED);
    assert_eq!(app.lines[0].text, "partial\n\nOperation aborted");
    assert_eq!(app.outcome, Outcome::Cancelled);
}

#[test]
fn retry_status_is_visible_and_cleared_after_retry_finishes() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::RetryStarted {
        attempt: 1,
        max_attempts: 3,
        delay_ms: 25,
        error_message: "temporary failure".into(),
    });
    assert!(app.toast.as_ref().unwrap().0.contains("重试 1/3"));
    app.apply_event(AgentEvent::RetryFinished {
        success: true,
        attempt: 1,
        final_error: None,
    });
    assert!(app.toast.is_none());
}
#[test]
fn turn_end_reason_uses_the_existing_system_card() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::TurnFinished {
        reason: TurnEndReason::Length,
        usage: Usage::default(),
        rounds: 1,
    });

    assert_eq!(app.lines.len(), 1);
    assert!(matches!(app.lines[0].kind, LineKind::System));
    assert_eq!(app.lines[0].text, "回复达到长度上限；可以继续发送消息。");
}

#[test]
fn tool_status_uses_call_id_not_tool_name() {
    let mut app = test_support::app();
    for id in ["one", "two"] {
        app.apply_event(AgentEvent::ToolCallStarted {
            call_id: id.into(),
            name: "read".into(),
            arguments: json!({"path":"README.md"}),
        });
    }
    let file_text = "{\"content\":\"this is the complete file\"}\nquoted: \"text\"\\path";
    let result = Message::ToolResult(ToolResultMessage {
        tool_call_id: "one".into(),
        tool_name: "read".into(),
        content: file_text.into(),
        details: Some(json!({"path":"README.md"})),
        is_error: false,
    });
    app.apply_event(AgentEvent::MessageAdded { message: result });
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "one".into(),
        duration_ms: 10,
        cancelled: false,
    });
    assert!(app.tool_states[0].status == ToolStatus::Done);
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::ToolResult(ToolResultMessage {
            tool_call_id: "two".into(),
            tool_name: "read".into(),
            content: "Tool execution cancelled.".into(),
            details: None,
            is_error: true,
        }),
    });
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "two".into(),
        duration_ms: 0,
        cancelled: true,
    });
    assert!(app.tool_states[1].status == ToolStatus::Cancelled);
    assert_eq!(app.lines[0].text, file_text);
    assert_eq!(app.lines.len(), 2);
}

#[tokio::test]
async fn paste_and_multiline_input_never_submit() {
    let mut app = test_support::app();
    app.handle_event(Event::Paste("你好\n/quit\x1b".into()))
        .await;
    assert_eq!(app.input.lines().join("\n"), "你好\n/quit");
    assert!(!app.should_quit);
    assert!(!app.busy);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::SHIFT))
        .await;
    assert_eq!(app.input.lines().len(), 3);
}

#[tokio::test]
async fn escape_cancels_but_keeps_draft_and_session_usable() {
    let mut app = test_support::app();
    app.input.insert_str("first request");
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(app.busy);
    app.input.insert_str("next draft");
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert!(!app.busy);
    assert!(!app.should_quit);
    assert_eq!(app.outcome, Outcome::Cancelled);
    assert_eq!(app.input.lines()[0], "next draft");
    let history = app.agent.lock().await.history().to_vec();
    assert_eq!(history.len(), 2);
    assert!(matches!(&history[0], Message::User(user) if user.content == "first request"));
    assert!(matches!(&history[1], Message::Assistant(message)
        if message.stop_reason == StopReason::Aborted));
    for _ in 0..2 {
        app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
            .await;
        assert!(app.busy);
        app.input.insert_str("draft");
        app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE))
            .await;
        assert!(!app.busy);
        assert_eq!(app.outcome, Outcome::Cancelled);
    }
    app.shutdown().await;
    let history = app.agent.lock().await.history().to_vec();
    assert_eq!(history.len(), 6);
    assert!(
        history
            .iter()
            .filter(|message| matches!(message,
        Message::Assistant(assistant) if assistant.stop_reason == StopReason::Aborted))
            .count()
            == 3
    );
}

#[tokio::test]
async fn shortcuts_and_motion_command_update_the_view() {
    let mut app = test_support::app();
    app.handle_event(key(KeyCode::Char('t'), KeyModifiers::CONTROL))
        .await;
    assert!(!app.show_thinking);
    app.handle_event(key(KeyCode::Char('o'), KeyModifiers::CONTROL))
        .await;
    assert!(app.expand_tools);
    app.handle_event(key(KeyCode::F(1), KeyModifiers::NONE))
        .await;
    assert!(app.show_help);
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    app.input.insert_str("/motion");
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(!app.motion.reduced);
}

async fn submit(app: &mut App, text: &str) {
    app.input.insert_str(text);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
}

async fn model_app() -> App {
    let mut app = test_support::app();
    app.catalog = test_support::catalog().await;
    app
}

#[tokio::test]
async fn thinking_picker_shows_supported_levels_and_model_switch_clamps_selection() {
    let mut app = test_support::app();
    app.catalog = test_support::catalog_from_settings(
        r#"{
    "providers": {
        "compat": {
            "api": "openai-completions",
            "baseUrl": "http://compat.invalid/v1"
        }
    },
    "models": {
        "reasoner": {
            "provider": "compat",
            "model": "reasoner",
            "contextWindow": 4096,
            "reasoning": true,
            "thinkingLevelMap": {
                "minimal": false,
                "xhigh": "extended"
            }
        },
        "plain": {
            "provider": "compat",
            "model": "plain",
            "contextWindow": 2048
        }
    }
}"#,
    )
    .await;
    let reasoner = app.catalog.exact("reasoner").unwrap();
    assert!(app.switch_model(reasoner).await);
    assert_eq!(app.context_usage.context_window, 4096);
    app.thinking_command("");
    let picker = app.thinking_picker.as_ref().unwrap();
    assert_eq!(
        picker.levels,
        [
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::XHigh,
        ]
    );
    assert_eq!(picker.selected, 0);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE))
        .await;
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.thinking_level, ThinkingLevel::Low);

    app.set_thinking_level(ThinkingLevel::High);
    app.context_usage.used_tokens = 37;
    let plain = app.catalog.exact("plain").unwrap();
    assert!(app.switch_model(plain).await);
    assert_eq!(app.thinking_level, ThinkingLevel::Off);
    assert_eq!(app.context_usage.used_tokens, 37);
    assert_eq!(app.context_usage.context_window, 2048);

    app.session_store = Some(SessionStore::new(
        tempfile::tempdir().unwrap().path(),
        "/workspace/ahx",
        None,
    ));
    app.session_enabled = false;
    app.input.insert_str("/new");
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(app.lines.is_empty());
    assert_eq!(
        app.context_usage.used_tokens,
        app.agent.lock().await.context_usage().used_tokens
    );
    assert_eq!(app.context_usage.context_window, 2048);
}

#[tokio::test]
async fn unsupported_thinking_command_and_shift_tab_report_status() {
    let mut app = test_support::app();
    app.thinking_command("");
    assert!(app.thinking_picker.is_none());
    assert!(app.toast.as_ref().unwrap().0.contains("不支持 thinking"));
    app.handle_event(key(KeyCode::BackTab, KeyModifiers::SHIFT))
        .await;
    assert!(app.toast.as_ref().unwrap().0.contains("不支持 thinking"));
}

fn alias(app: &App, index: usize) -> &str {
    &app.catalog.entries()[index].alias
}

#[tokio::test]
async fn exact_model_reference_switches_without_picker() {
    let mut app = model_app().await;
    submit(&mut app, "/model compat/glm-5.4").await;
    assert!(app.picker.is_none());
    assert_eq!(app.model, "GLM-5.4");
    assert_eq!(alias(&app, app.current_model.unwrap()), "glm");
    assert_eq!(app.agent.lock().await.model_name(), "GLM-5.4");
    let notice = app.lines.last().unwrap();
    assert!(notice.kind == LineKind::System && notice.text.contains("compat"));
    assert!(
        app.toast
            .as_ref()
            .unwrap()
            .0
            .contains("AHX_TEST_KEY_THAT_IS_NEVER_SET")
    );
    // 命令不应当作消息发给模型。
    assert!(!app.busy);
}

#[tokio::test]
async fn fuzzy_term_opens_filtered_picker_and_enter_switches() {
    let mut app = model_app().await;
    submit(&mut app, "/model fla").await;
    let picker = app.picker.as_ref().expect("picker");
    assert_eq!(picker.query, "fla");
    assert_eq!(picker.matches.len(), 1);

    // 继续输入会重新筛选；退格后恢复。
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE))
        .await;
    assert!(app.picker.as_ref().unwrap().matches.is_empty());
    app.handle_event(key(KeyCode::Backspace, KeyModifiers::NONE))
        .await;
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(app.picker.is_none());
    assert_eq!(app.model, "GLM 5.3 Flash");
}

#[tokio::test]
async fn picker_arrows_wrap_and_switch_supported_anthropic_model() {
    let mut app = model_app().await;
    submit(&mut app, "/model").await;
    // 空查询：默认模型 glm 排第一。
    let first = app.picker.as_ref().unwrap().matches[0];
    assert_eq!(alias(&app, first), "glm");

    // 方向键在两端循环；翻页停在两端。
    app.handle_event(key(KeyCode::Up, KeyModifiers::NONE)).await;
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.selected, picker.matches.len() - 1);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE))
        .await;
    assert_eq!(app.picker.as_ref().unwrap().selected, 0);
    for _ in 0..2 {
        app.handle_event(key(KeyCode::PageDown, KeyModifiers::NONE))
            .await;
    }
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.selected, picker.matches.len() - 1);
    assert_eq!(alias(&app, picker.matches[picker.selected]), "opus");

    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert!(app.picker.is_none(), "支持的 Anthropic adapter 可以切换");
    assert_eq!(app.model, "Claude Opus 5.5");
    assert_eq!(app.agent.lock().await.model_name(), "Claude Opus 5.5");
}

#[tokio::test]
async fn clearing_the_query_keeps_the_selection() {
    let mut app = model_app().await;
    submit(&mut app, "/model").await;
    app.handle_event(key(KeyCode::Char('g'), KeyModifiers::NONE))
        .await;
    assert_eq!(app.picker.as_ref().unwrap().selected, 0);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE))
        .await;
    app.handle_event(key(KeyCode::Backspace, KeyModifiers::NONE))
        .await;
    let picker = app.picker.as_ref().unwrap();
    assert!(picker.query.is_empty());
    assert_eq!((picker.selected, picker.matches.len()), (1, 3));
}

#[tokio::test]
async fn model_command_without_catalog_explains_where_to_configure() {
    let mut app = test_support::app();
    submit(&mut app, "/model glm").await;
    assert!(app.toast.as_ref().unwrap().0.contains("models"));

    app.toast = None;
    app.handle_event(key(KeyCode::Char('l'), KeyModifiers::CONTROL))
        .await;
    assert!(app.picker.is_none());
    assert!(app.toast.as_ref().unwrap().0.contains("models"));
}

#[tokio::test]
async fn ctrl_l_opens_the_model_picker_like_pi() {
    let mut app = model_app().await;
    app.handle_event(key(KeyCode::Char('l'), KeyModifiers::CONTROL))
        .await;
    let picker = app.picker.as_ref().expect("picker");
    assert!(picker.query.is_empty());
    assert_eq!(picker.matches.len(), 3);
}

#[tokio::test]
async fn initial_session_metadata_is_hidden_but_later_changes_remain_visible() {
    let mut app = test_support::app();
    let entries = {
        let mut agent = app.agent.lock().await;
        agent.begin_session();
        agent.record_model_change("initial", "model");
        agent.record_thinking_level();
        agent.record_model_change("later", "model");
        agent.record_thinking_level();
        agent.entries().to_vec()
    };

    app.rebuild_session_lines(&entries);

    assert_eq!(app.lines.len(), 2);
    assert_eq!(app.lines[0].label, "MODEL");
    assert_eq!(app.lines[0].text, "later/model");
    assert_eq!(app.lines[1].label, "THINKING");
}

#[tokio::test]
async fn ctrl_p_cycles_usable_models_and_keeps_one_marker() {
    let mut app = model_app().await;
    let ctrl = KeyModifiers::CONTROL;
    let first = app.catalog.cycle(None, true).unwrap();
    let second = app.catalog.cycle(Some(first), true).unwrap();
    let third = app.catalog.cycle(Some(second), true).unwrap();
    let previous = app.catalog.cycle(Some(first), false).unwrap();
    let expected = [first, second, third, second, first];
    let names: Vec<_> = expected
        .iter()
        .map(|&index| app.catalog.entries()[index].name.clone())
        .collect();
    let previous_name = app.catalog.entries()[previous].name.clone();
    let inputs = [
        (KeyCode::Char('p'), ctrl),
        (KeyCode::Char('p'), ctrl),
        (KeyCode::Char('p'), ctrl),
        (KeyCode::Char('p'), ctrl | KeyModifiers::SHIFT),
        (KeyCode::Char('P'), ctrl),
    ];
    let mut press = async |code, modifiers| {
        app.handle_event(key(code, modifiers)).await;
        app.model.clone()
    };
    for ((code, modifiers), expected) in inputs.into_iter().zip(names) {
        assert_eq!(press(code, modifiers).await, expected);
    }
    assert_eq!(
        press(KeyCode::Char('p'), KeyModifiers::ALT).await,
        previous_name
    );

    let markers: Vec<_> = app
        .lines
        .iter()
        .filter(|line| line.label == "MODEL")
        .collect();
    assert_eq!(markers.len(), 1, "连续切换只更新同一张卡片");
    assert_eq!(markers[0].text, "Claude Opus 5.5 · messages");
    assert!(
        app.input.lines().concat().is_empty(),
        "快捷键不应写进输入框"
    );
    assert!(app.picker.is_none());
}

async fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE))
            .await;
    }
}

fn labels(app: &App) -> Vec<String> {
    app.completion
        .iter()
        .flat_map(|completion| &completion.items)
        .map(|item| item.label.clone())
        .collect()
}

#[tokio::test]
async fn typing_a_model_argument_filters_live_and_tab_completes() {
    let mut app = model_app().await;
    type_text(&mut app, "/model 5").await;
    // 三个模型都命中 "5"，Anthropic 模型现在可运行。
    let mut all = labels(&app);
    assert_eq!(all.len(), 3);
    all.sort();
    assert_eq!(all, ["claude-opus-5-5", "glm-5.3-flash", "glm-5.4"]);

    type_text(&mut app, "4").await;
    assert_eq!(labels(&app), ["glm-5.4"]);
    assert!(!app.completion.as_ref().unwrap().command);
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE))
        .await;
    assert!(app.completion.is_none());
    assert_eq!(app.input.lines(), ["/model compat/glm-5.4"]);

    // 补全结果是精确引用，再按 Enter 直接切换。
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.model, "GLM-5.4");
    assert!(app.picker.is_none());
}

#[tokio::test]
async fn enter_in_the_argument_menu_completes_without_running() {
    let mut app = model_app().await;
    type_text(&mut app, "/model fla").await;
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.input.lines(), ["/model compat/glm-5.3-flash"]);
    assert_eq!(app.model, "test-model");
    assert!(!app.busy);

    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(app.model, "GLM 5.3 Flash");
}

#[tokio::test]
async fn enter_in_the_command_menu_completes_and_runs() {
    let mut app = model_app().await;
    type_text(&mut app, "/mo").await;
    assert!(app.completion.as_ref().unwrap().command);
    let both = labels(&app);
    assert!(both.contains(&"/model".into()) && both.contains(&"/motion".into()));

    type_text(&mut app, "d").await;
    assert_eq!(labels(&app), ["/model"]);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    // 补全成 "/model " 后立即执行：无参数，打开选择器。
    assert!(app.picker.is_some());
    assert!(app.input.is_empty());
    assert!(app.completion.is_none());
}

#[tokio::test]
async fn menu_navigation_and_closing_follow_pi() {
    let mut app = model_app().await;
    type_text(&mut app, "/model ").await;
    let last = labels(&app).len() - 1;
    app.handle_event(key(KeyCode::Up, KeyModifiers::NONE)).await;
    assert_eq!(app.completion.as_ref().unwrap().selected, last);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE))
        .await;
    assert_eq!(app.completion.as_ref().unwrap().selected, 0);

    // Esc 只关菜单，不打开帮助；Tab 重新打开且不插入制表符。
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE))
        .await;
    assert!(app.completion.is_none() && !app.show_help);
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE))
        .await;
    assert!(app.completion.is_some());
    assert_eq!(app.input.lines(), ["/model "]);

    // 粘贴和换行都关闭菜单；继续输入会重新打开。
    app.handle_event(Event::Paste("g".into())).await;
    assert!(app.completion.is_none());
    type_text(&mut app, "l").await;
    assert!(app.completion.is_some());
    app.handle_event(key(KeyCode::Char('j'), KeyModifiers::CONTROL))
        .await;
    assert!(app.completion.is_none());

    for text in ["/foo bar", "hello /model", "/zzz"] {
        let mut app = model_app().await;
        type_text(&mut app, text).await;
        assert!(app.completion.is_none(), "{text}");
    }
}

#[tokio::test]
async fn cycling_with_a_single_usable_model_says_so() {
    let mut app = test_support::app();
    app.catalog = test_support::catalog_from_settings("{\n    \"models\": {\n        \"only\": {\n            \"model\": \"only-id\"\n        }\n    }\n}").await;
    app.handle_event(key(KeyCode::Char('p'), KeyModifiers::CONTROL))
        .await;
    assert_eq!(app.model, "only");
    app.handle_event(key(KeyCode::Char('p'), KeyModifiers::CONTROL))
        .await;
    assert_eq!(app.toast.as_ref().unwrap().0, "只有一个可用模型");
}

#[tokio::test]
async fn model_switch_is_refused_while_a_turn_runs() {
    let mut app = model_app().await;
    submit(&mut app, "hello").await;
    assert!(app.busy);
    assert!(!app.switch_model(0).await);
    assert_eq!(app.model, "test-model");
    app.shutdown().await;
}
