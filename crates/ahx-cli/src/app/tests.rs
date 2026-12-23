//! 收发消息：流式内容、工具、重试、中断，以及不属于别处的按键。

use super::*;
use crate::test_support::{
    self, assistant, chain, chord, ctrl, last_notice, outline, press, reply, submit, text, thought,
    tool_result, type_text, user,
};
use ahx_host::{AgentEvent, AssistantMessage, ContentBlock, StopReason};
use crossterm::event::{Event, KeyCode, KeyModifiers};
use serde_json::json;

fn call(id: &str) -> AgentEvent {
    AgentEvent::ToolCallStarted {
        call_id: id.into(),
        name: "read".into(),
        arguments: json!({"path": "README.md"}),
    }
}

fn added(message: Message) -> AgentEvent {
    AgentEvent::MessageAdded { message }
}

fn finished(reason: TurnEndReason) -> AgentEvent {
    AgentEvent::TurnFinished {
        reason,
        usage: Usage::default(),
        rounds: 1,
    }
}

#[test]
fn a_streamed_reply_is_one_item_and_the_final_message_does_not_repeat_it() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::TextDelta("你".into()));
    app.apply_event(AgentEvent::TextDelta("好".into()));
    assert_eq!(outline(&app), ["reply: 你好"]);
    app.apply_event(added(reply("你好")));
    assert_eq!(outline(&app), ["reply: 你好"]);

    // 没有流式输出的消息按内容显示。
    app.apply_event(added(reply("第二条")));
    assert_eq!(outline(&app), ["reply: 你好", "reply: 第二条"]);
}

#[test]
fn thinking_after_a_tool_starts_a_new_item() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::ThinkingDelta("before ".into()));
    app.apply_event(AgentEvent::ThinkingDelta("tool".into()));
    app.apply_event(added(Message::Assistant(assistant(
        vec![thought("before tool")],
        StopReason::ToolUse,
    ))));
    app.apply_event(call("one"));
    app.apply_event(added(tool_result("one", "read", "result", false)));
    app.apply_event(AgentEvent::ThinkingDelta("after".into()));
    app.apply_event(AgentEvent::TextDelta("done".into()));
    assert_eq!(
        outline(&app),
        [
            "thinking: before tool",
            "read Done: result",
            "thinking: after",
            "reply: done",
        ]
    );
}

#[test]
fn deltas_after_a_committed_message_belong_to_the_next_one() {
    for reason in [StopReason::Stop, StopReason::Error, StopReason::Aborted] {
        let mut app = test_support::app();
        app.apply_event(AgentEvent::ThinkingDelta("first".into()));
        app.apply_event(added(Message::Assistant(assistant(
            vec![thought("first")],
            reason,
        ))));
        app.apply_event(AgentEvent::ThinkingDelta("second".into()));
        let lines = outline(&app);
        assert_eq!(lines[0], "thinking: first", "{reason:?}");
        assert_eq!(lines.last().unwrap(), "thinking: second", "{reason:?}");
    }
}

/// 实时看到的和续接会话后看到的要一样。
#[tokio::test]
async fn errors_and_interruptions_look_the_same_live_and_restored() {
    let error = "model API error: upstream failed";
    for (reason, message, notice) in [
        (
            StopReason::Error,
            Some(error),
            "✗ model API error: upstream failed",
        ),
        (StopReason::Error, None, "✗ Unknown error"),
        (StopReason::Aborted, None, "✗ Operation aborted"),
        (
            StopReason::Length,
            None,
            "✗ Response was truncated before completion.",
        ),
    ] {
        for content in [
            vec![],
            vec![thought("unfinished")],
            vec![text("partial")],
            vec![thought("why"), text("partial")],
            vec![text("first"), thought("why"), text("last")],
        ] {
            let mut live = test_support::app();
            for block in &content {
                live.apply_event(match block {
                    ContentBlock::Text { text, .. } => AgentEvent::TextDelta(text.clone()),
                    ContentBlock::Thinking { thinking, .. } => {
                        AgentEvent::ThinkingDelta(thinking.clone())
                    }
                    ContentBlock::ToolCall(_) => unreachable!(),
                });
            }
            let message = Message::Assistant(AssistantMessage {
                error_message: message.map(str::to_owned),
                ..assistant(content, reason)
            });
            live.apply_event(added(message.clone()));
            assert_eq!(outline(&live).last().unwrap(), notice);

            let mut restored = test_support::app();
            restored.main.show_entries(&chain([message]));
            assert_eq!(outline(&restored), outline(&live), "{reason:?}");
        }
    }
}

#[test]
fn repeated_failures_during_retries_are_shown_once() {
    let mut app = test_support::app();
    for _ in 0..3 {
        app.apply_event(added(Message::Assistant(AssistantMessage {
            error_message: Some("HTTP 503".into()),
            ..assistant(vec![], StopReason::Error)
        })));
    }
    assert_eq!(outline(&app), ["✗ HTTP 503"]);
}

#[test]
fn the_retry_countdown_replaces_working_until_the_next_attempt() {
    let mut app = test_support::app();
    assert_eq!(app.main.activity(), None);
    app.main.busy = true;
    let retry = || AgentEvent::RetryStarted {
        attempt: 1,
        max_attempts: 3,
        delay_ms: 1_500,
        error_message: "temporary".into(),
    };
    app.apply_event(retry());
    assert_eq!(
        app.main.activity(),
        Some(Activity::Retrying {
            attempt: 1,
            max_attempts: 3,
            seconds: 2,
        })
    );
    // 等待结束后正在重新请求，不再倒计时。
    let earlier = Instant::now() - Duration::from_secs(2);
    app.main.apply(retry(), earlier, app.motion.now);
    assert_eq!(app.main.activity(), Some(Activity::Working));
    app.apply_event(retry());
    app.apply_event(AgentEvent::RetryFinished {
        success: true,
        attempt: 1,
        final_error: None,
    });
    assert_eq!(app.main.activity(), Some(Activity::Working));
}

#[test]
fn tool_results_are_matched_by_call_id() {
    let mut app = test_support::app();
    app.apply_event(call("one"));
    app.apply_event(call("two"));
    app.apply_event(AgentEvent::ToolCallUpdated {
        call_id: "two".into(),
        partial_result: ahx_core::ToolOutput {
            content: "half".into(),
            images: Vec::new(),
            details: None,
        },
    });
    // 先结束的先显示结果，不等同一轮的其他调用。
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "one".into(),
        message: tool_result("one", "read", "file", false),
        duration_ms: 5,
        cancelled: false,
    });
    assert_eq!(outline(&app), ["read Done: file", "read Running: half"]);
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "two".into(),
        message: tool_result("two", "read", "cancelled", true),
        duration_ms: 0,
        cancelled: true,
    });
    app.apply_event(added(tool_result("one", "read", "file", false)));
    assert_eq!(outline(&app), ["read Done: file", "read Failed: cancelled"]);
}

#[test]
fn an_interrupted_turn_leaves_no_tool_running() {
    let mut app = test_support::app();
    app.apply_event(call("one"));
    app.apply_event(finished(TurnEndReason::Interrupted));
    assert_eq!(outline(&app), ["read Failed: Operation aborted"]);
}

#[test]
fn the_tool_round_limit_is_explained() {
    let mut app = test_support::app();
    app.apply_event(finished(TurnEndReason::ToolRoundLimit));
    assert!(last_notice(&app).starts_with("达到工具轮数上限"));
}

#[tokio::test]
async fn paste_and_multiline_input_never_submit() {
    let mut app = test_support::app();
    app.handle_event(Event::Paste("你好\n/quit\x1b".into()))
        .await;
    chord(&mut app, KeyModifiers::SHIFT, KeyCode::Enter).await;
    ctrl(&mut app, 'j').await;
    assert_eq!(app.main.editor.text(), "你好\n/quit\n\n");
    assert!(!app.should_quit && !app.main.busy);
}

#[tokio::test]
async fn escape_cancels_but_keeps_the_draft_and_the_session_usable() {
    let mut app = test_support::app();
    for round in 1..=3 {
        submit(&mut app, "request").await;
        assert!(app.main.busy);
        type_text(&mut app, "draft").await;
        press(&mut app, KeyCode::Esc).await;
        assert!(!app.main.busy && !app.should_quit);
        assert_eq!(app.main.editor.text(), "draft");
        assert_eq!(
            outline(&app)[(round - 1) * 2..],
            ["user: request", "turn: Cancelled"]
        );
    }
    app.shutdown().await;
    assert_eq!(app.agent.lock().await.history().len(), 6);
}

#[tokio::test]
async fn ctrl_c_clears_the_draft_first_and_quits_on_the_second_press() {
    let mut app = test_support::app();
    type_text(&mut app, "draft").await;
    ctrl(&mut app, 'd').await;
    assert!(!app.should_quit, "有草稿时 Ctrl-D 是向后删除");
    ctrl(&mut app, 'c').await;
    assert!(app.main.editor.is_empty() && !app.should_quit);
    ctrl(&mut app, 'c').await;
    assert!(app.should_quit);

    let mut app = test_support::app();
    ctrl(&mut app, 'd').await;
    assert!(app.should_quit);
}

#[tokio::test]
async fn display_shortcuts_report_what_changed() {
    let mut app = test_support::app();
    let flash = |app: &App| app.flash.as_ref().map(|(text, _)| text.clone());
    ctrl(&mut app, 't').await;
    assert!(app.hide_thinking);
    assert_eq!(flash(&app).as_deref(), Some("Thinking blocks: hidden"));
    ctrl(&mut app, 'o').await;
    assert!(app.expand_tools);
    assert_eq!(flash(&app).as_deref(), Some("Steps: expanded"));
    assert!(outline(&app).is_empty(), "只在右上角闪一下，不写进对话流");
    submit(&mut app, "/motion").await;
    assert!(!app.motion.reduced);
    // 连续的操作结果互相替换，不刷屏。
    assert_eq!(outline(&app), ["· 动画已开启"]);

    press(&mut app, KeyCode::F(1)).await;
    submit(&mut app, "/help").await;
    assert_eq!(outline(&app), ["· 动画已开启", "document", "document"]);
}

#[tokio::test]
async fn leaving_the_screen_is_left_to_the_main_loop() {
    let mut app = test_support::app();
    ctrl(&mut app, 'z').await;
    assert_eq!(app.detour.take(), Some(Detour::Suspend));
    app.set_external_editor(Some("code --wait".into()));
    ctrl(&mut app, 'g').await;
    assert_eq!(app.detour, Some(Detour::Editor("code --wait".into())));
}

#[tokio::test]
async fn there_is_nothing_to_copy_before_the_first_reply() {
    let mut app = test_support::app();
    submit(&mut app, "/copy").await;
    assert_eq!(last_notice(&app), "No agent messages to copy yet.");
    app.main.transcript.push(Item::Reply("\n第一条".into()));
    app.show_hotkeys();
    submit(&mut app, "/copy").await;
    assert_eq!(crate::clipboard::copied(), "第一条");
    assert_eq!(last_notice(&app), "Copied last agent message to clipboard");
}

#[tokio::test]
async fn ctrl_v_pastes_text_or_the_path_of_a_saved_image() {
    use crate::clipboard::{Content, hold};

    let mut app = test_support::app();
    ctrl(&mut app, 'v').await;
    assert!(app.main.editor.is_empty());
    hold(Content::Text("看图".into()));
    ctrl(&mut app, 'v').await;
    hold(Content::Image(b"PNG".to_vec(), "png"));
    ctrl(&mut app, 'v').await;
    let text = app.main.editor.text();
    let path = text.strip_prefix("看图 ").expect("路径和前面的字隔开");
    assert!(path.ends_with(".png"), "{path}");
    assert_eq!(std::fs::read(path).unwrap(), b"PNG");
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn compaction_keeps_the_input_history() {
    let mut app = test_support::app();
    app.main.show_entries(&chain([user("旧消息")]));
    submit(&mut app, "/motion").await;
    app.main.rebuild(&chain([user("压缩后")]));
    press(&mut app, KeyCode::Up).await;
    assert_eq!(app.main.editor.text(), "/motion");
    press(&mut app, KeyCode::Up).await;
    assert_eq!(app.main.editor.text(), "旧消息");
}
