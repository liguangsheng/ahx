use super::{context_color, draw, format_elapsed, format_tokens, theme::*};
use crate::{app::App, test_support};
use ahx_core::{Entry, EntryPayload, ImageContent, ToolOutput, UserMessage};
use ahx_host::{
    AgentEvent, AssistantMessage, ContentBlock, ContextUsage, Message, SessionStore,
    SessionSummary, StopReason, ToolResultMessage, TurnEndReason, Usage,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend, style::Color};
use serde_json::json;
use std::path::Path;
use tempfile::tempdir;

async fn picker_app(query: &str, selected: usize) -> App {
    let mut app = test_support::app();
    app.catalog = test_support::catalog().await;
    app.current_model = Some(1);
    let matches = app.catalog.filter(query, app.current_model);
    app.picker = Some(crate::app::Picker {
        query: query.into(),
        matches,
        selected,
    });
    app
}

#[tokio::test]
async fn tree_picker_uses_large_overlay_and_draws_branch_guides() {
    let mut app = test_support::app();
    let make_user = |id: &str, parent: Option<&str>, content: &str| Entry {
        id: id.into(),
        parent_id: parent.map(str::to_owned),
        timestamp: "2026-01-01T00:00:00.000Z".into(),
        timestamp_ms: 1,
        payload: EntryPayload::Message(Message::User(UserMessage {
            content: content.into(),
        })),
    };
    app.tree_picker = Some(crate::app::tree::TreePicker::new(
        vec![
            make_user("root", None, "root prompt"),
            make_user("first", Some("root"), "first branch"),
            make_user("nested", Some("first"), "nested prompt"),
            make_user("second", Some("root"), "second branch"),
        ],
        crate::app::tree::TreePickerMode::Navigate,
    ));

    let output = render(&mut app, 100, 40);
    let rows: Vec<_> = output.lines().collect();
    let (top, top_line) = rows
        .iter()
        .enumerate()
        .find(|(_, line)| line.contains("Session Tree"))
        .unwrap();
    let left = top_line
        .chars()
        .position(|character| character == '╭')
        .unwrap();
    let right = top_line
        .chars()
        .enumerate()
        .filter(|(_, character)| *character == '╮')
        .map(|(index, _)| index)
        .last()
        .unwrap();
    assert_eq!(right - left + 1, 80);
    assert_eq!(top, 4);
    let bottom = rows
        .iter()
        .position(|line| line.chars().nth(left) == Some('╰'))
        .unwrap();
    assert_eq!(bottom - top + 1, 32);
    assert!(output.contains("(4/4)"), "{output}");
    assert!(output.contains("├─ "), "{output}");
    assert!(output.contains("│  "), "{output}");
    assert!(output.contains("└─ "), "{output}");
}

#[tokio::test]
async fn linear_session_entries_do_not_render_as_a_deep_tree() {
    let mut app = test_support::app();
    let mut entries = Vec::new();
    let mut parent = None;
    for index in 0..12 {
        let id = format!("linear-{index}");
        entries.push(Entry {
            id: id.clone(),
            parent_id: parent,
            timestamp: "2026-01-01T00:00:00.000Z".into(),
            timestamp_ms: index,
            payload: EntryPayload::Message(Message::User(UserMessage {
                content: format!("prompt {index}"),
            })),
        });
        parent = Some(id);
    }
    app.tree_picker = Some(crate::app::tree::TreePicker::new(
        entries,
        crate::app::tree::TreePickerMode::Navigate,
    ));

    let output = render(&mut app, 100, 40);
    assert!(!output.contains("├─"), "{output}");
    assert!(!output.contains("└─"), "{output}");
    let user_columns: Vec<_> = output
        .lines()
        .filter_map(|line| {
            line.find("user: prompt")
                .map(|byte| line[..byte].chars().count())
        })
        .collect();
    assert_eq!(user_columns.len(), 12, "{output}");
    assert!(
        user_columns.iter().all(|column| *column == user_columns[0]),
        "{output}"
    );
}

#[tokio::test]
async fn completion_menu_sits_below_the_composer() {
    let mut app = test_support::app();
    app.catalog = test_support::catalog().await;
    for c in "/model ".chars() {
        let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        app.handle_event(Event::Key(key)).await;
    }
    let output = render(&mut app, 80, 24);
    let text = squash(&output);
    let composer_bottom = output.lines().position(|line| line.contains('╰')).unwrap();
    let option_row = output
        .lines()
        .position(|line| line.contains("glm-5.4"))
        .unwrap();
    assert!(option_row > composer_bottom, "{output}");
    // 默认模型在最前并被选中；Anthropic adapter 可用并显示协议。
    assert!(text.contains("›glm-5.4compat·默认"), "{text}");
    assert!(text.contains("claude-opus-5-5messages"), "{text}");
    assert!(!text.contains("不可用"), "{text}");
    for (width, height) in [(1, 1), (40, 12), (120, 36)] {
        let _ = render(&mut app, width, height);
    }

    app.show_help = true;
    let text = squash(&render(&mut app, 80, 24));
    assert!(!text.contains("claude-opus-5-5"), "帮助打开时不显示菜单");
}

#[tokio::test]
async fn model_picker_marks_current_selected_and_supported_at_any_size() {
    for (width, height) in [(1, 1), (40, 12), (80, 24), (120, 36)] {
        let mut app = picker_app("", 2).await;
        let text = squash(&render(&mut app, width, height));
        if width >= 80 {
            assert!(text.contains("╭模型─"), "{text}");
            assert!(text.contains("3/3"), "{text}");
            assert!(text.contains("✓glm-5.4·glm[compat]·默认"), "{text}");
            assert!(text.contains("glm-5.3-flash·flash[compat]"), "{text}");
            assert!(text.contains("›claude-opus-5-5·opus[messages]"), "{text}");
            assert!(
                text.contains("ClaudeOpus5.5·messages·anthropic-messages"),
                "{text}"
            );
            assert!(!text.contains("不可用"), "{text}");
        }
    }
    let mut usable = picker_app("", 0).await;
    let text = squash(&render(&mut usable, 80, 24));
    assert!(text.contains("GLM-5.4·compat·openai-completions"), "{text}");
    let mut empty = picker_app("zzz", 0).await;
    let text = squash(&render(&mut empty, 120, 36));
    assert!(text.contains("没有匹配的模型"), "{text}");
    assert!(text.contains("0/3"), "{text}");
}

fn render(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
    assert_eq!(terminal.backend().buffer().cell((0, 0)).unwrap().bg, BG);
    screen(&terminal)
}

fn screen(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer.cell((x, y)).unwrap().symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// 宽字符后面的占位格是空格，比较中文前先去掉空格。
fn squash(text: &str) -> String {
    text.chars().filter(|c| *c != ' ').collect()
}

fn turn_status_event(
    id: &str,
    outcome: &str,
    ended_at: &str,
    duration_ms: u64,
    total_tokens: u64,
    rounds: usize,
) -> AgentEvent {
    AgentEvent::EntryAppended {
        entry: Entry {
            id: id.into(),
            parent_id: None,
            timestamp: "2026-06-01T12:00:00.000Z".into(),
            timestamp_ms: 0,
            payload: EntryPayload::TurnStatus {
                outcome: outcome.into(),
                ended_at: ended_at.into(),
                duration_ms,
                total_tokens,
                rounds,
            },
        },
    }
}

fn conversation(app: &mut App) {
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![ContentBlock::Text {
                text: "## 一个清晰的边界\n\n用 **Rust** 组合能力，保留 `Model`、`Tool` 和 `Plugin` 三个接口。\n\n```rust\nregistry.register_plugin(WorkspacePlugin::new(root)?)?;\n```".into(),
                text_signature: None,
            }],
            usage: Usage {
                cache_read: 0,
                cache_write: 0,

                input: 1200,
                output: 34,
                total_tokens: 1234,
            },
            stop_reason: StopReason::Stop,
            error_message: None,
        }),
    });
    app.apply_event(AgentEvent::ContextUsageChanged {
        context_usage: ContextUsage {
            used_tokens: 1234,
            context_window: 128_000,
            unknown: false,
        },
    });
    app.apply_event(AgentEvent::ToolCallStarted {
        call_id: "call-1".into(),
        name: "read".into(),
        arguments: json!({"path":"README.md"}),
    });
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::ToolResult(ToolResultMessage {
            tool_call_id: "call-1".into(),
            tool_name: "read".into(),
            content: "# AHX\n\nA small agent workspace.".into(),
            details: Some(json!({"path":"README.md"})),
            is_error: false,
        }),
    });
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "call-1".into(),
        duration_ms: 12,
        cancelled: false,
    });
    app.apply_event(AgentEvent::TurnFinished {
        reason: TurnEndReason::Completed,
        usage: Usage::default(),
        rounds: 2,
    });
}

#[tokio::test]
async fn compaction_events_hold_the_busy_state_until_settlement() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::CompactionStarted {
        reason: ahx_core::CompactionReason::Threshold,
    });
    assert!(app.busy);
    assert!(app.compacting);

    app.apply_event(AgentEvent::CompactionFinished {
        reason: ahx_core::CompactionReason::Threshold,
        result: Some(ahx_core::CompactionResult {
            summary: "checkpoint".into(),
            first_kept_entry_id: "abcd1234".into(),
            tokens_before: 20_000,
            estimated_tokens_after: 5_000,
            usage: Usage::default(),
            details: json!({"readFiles":[],"modifiedFiles":[]}),
        }),
        aborted: false,
        will_retry: false,
        error_message: None,
        entries: Vec::new(),
    });
    assert!(!app.busy);
    assert!(!app.compacting);

    app.apply_event(AgentEvent::CompactionStarted {
        reason: ahx_core::CompactionReason::Overflow,
    });
    app.apply_event(AgentEvent::CompactionFinished {
        reason: ahx_core::CompactionReason::Overflow,
        result: None,
        aborted: false,
        will_retry: true,
        error_message: None,
        entries: Vec::new(),
    });
    assert!(app.busy);
    assert!(!app.compacting);

    app.apply_event(AgentEvent::RunStarted);
    app.apply_event(AgentEvent::CompactionStarted {
        reason: ahx_core::CompactionReason::Threshold,
    });
    app.apply_event(AgentEvent::CompactionFinished {
        reason: ahx_core::CompactionReason::Threshold,
        result: None,
        aborted: false,
        will_retry: false,
        error_message: None,
        entries: Vec::new(),
    });
    assert!(
        app.busy,
        "a tool round continues after threshold compaction"
    );
    assert!(!app.compacting);
}

#[test]
fn composer_shows_compaction_status_between_spinner_and_elapsed() {
    let mut app = test_support::app();
    app.turn_started = Some(std::time::Duration::from_secs(1));
    app.motion.now = std::time::Duration::from_secs(3);
    app.apply_event(AgentEvent::CompactionStarted {
        reason: ahx_core::CompactionReason::Manual,
    });

    assert!(app.compacting);
    assert!(app.busy);
    let output = render(&mut app, 120, 36);
    let status_line = output
        .lines()
        .find(|line| squash(line).contains("压缩中"))
        .unwrap_or_else(|| panic!("{output}"));
    let status_line = squash(status_line);
    let spinner = status_line.find('●').unwrap();
    let status = status_line.find("压缩中").unwrap();
    let elapsed = status_line.find("2.0s").unwrap();
    assert!(spinner < status && status < elapsed, "{status_line}");

    app.apply_event(AgentEvent::CompactionFinished {
        reason: ahx_core::CompactionReason::Manual,
        result: None,
        aborted: true,
        will_retry: false,
        error_message: None,
        entries: Vec::new(),
    });
    let output = render(&mut app, 120, 36);
    assert!(!squash(&output).contains("压缩中"), "{output}");
}

#[test]
fn queue_panel_shows_both_modes_above_the_editor() {
    let mut app = test_support::app();
    app.queued_messages = ahx_host::QueueSnapshot {
        steering: vec!["adjust answer".into()],
        follow_up: vec!["add tests".into()],
    };
    let output = squash(&render(&mut app, 120, 36));
    assert!(output.contains("Steering:adjustanswer"), "{output}");
    assert!(output.contains("Follow-up:addtests"), "{output}");
    assert!(output.contains("Alt+Uptoeditallqueuedmessages"), "{output}");
    assert!(output.find("Steering:").unwrap() < output.find("Follow-up:").unwrap());
}

#[test]
fn compacted_context_meter_is_unknown_until_the_next_reply() {
    let mut app = test_support::app();
    app.context_usage = ContextUsage {
        used_tokens: 12_000,
        context_window: 128_000,
        unknown: true,
    };
    let text = squash(&render(&mut app, 120, 36));
    assert!(text.contains("?/128k"), "{text}");
    assert!(!text.contains("12k/128k"), "{text}");

    app.push_compaction("## Goal\nkeep the request", 150_000);
    let transcript = squash(&render(&mut app, 120, 36));
    assert!(transcript.contains("compaction"), "{transcript}");
    assert!(transcript.contains("Compactedfrom150k"), "{transcript}");
    assert!(
        !transcript.contains("keeptherequest"),
        "collapsed card hides the summary"
    );
    app.expand_tools = true;
    let expanded = squash(&render(&mut app, 120, 36));
    assert!(expanded.contains("keeptherequest"), "{expanded}");
}

#[test]
fn bottom_status_bar_always_shows_context_usage() {
    let mut app = test_support::app();
    let empty_output = render(&mut app, 120, 36);
    let empty = squash(&empty_output);
    assert!(empty.contains("0/128k(0.0%)"), "{empty}");
    assert!(squash(empty_output.lines().last().unwrap()).contains("0/128k"));
    assert!(squash(empty_output.lines().last().unwrap()).contains("/workspace/ahx"));
    assert!(!empty_output.lines().next().unwrap().contains("0/128k"));

    app.apply_event(AgentEvent::ContextUsageChanged {
        context_usage: ContextUsage {
            used_tokens: 12_000,
            context_window: 128_000,
            unknown: false,
        },
    });
    let idle = squash(&render(&mut app, 120, 36));
    assert!(idle.contains("12k/128k(9.4%)"), "{idle}");

    app.busy = true;
    app.turn_started = Some(std::time::Duration::from_secs(1));
    app.motion.now = std::time::Duration::from_secs(3);
    let busy_output = render(&mut app, 120, 36);
    let busy = squash(&busy_output);
    assert!(busy.contains("2.0s"), "{busy}");
    let elapsed_line = busy_output
        .lines()
        .find(|line| line.contains("2.0s"))
        .unwrap();
    assert!(elapsed_line.contains('╭'), "{busy_output}");
    assert!(!busy_output.lines().last().unwrap().contains("2.0s"));
    assert!(busy.contains("12k/128k"), "{busy}");
    assert!(
        squash(busy_output.lines().last().unwrap()).contains("12k/128k"),
        "{busy_output}"
    );
}

#[test]
fn elapsed_format_uses_tenths_below_a_minute_and_compound_units_afterward() {
    use std::time::Duration;

    for (elapsed, expected) in [
        (Duration::from_millis(1_299), "1.2s"),
        (Duration::from_millis(59_999), "59.9s"),
        (Duration::from_secs(60), "1m 0s"),
        (Duration::from_secs(3_600), "1h 0s"),
        (Duration::from_secs(86_400), "1d 0s"),
        (Duration::from_secs(90_061), "1d 1h 1m 1s"),
    ] {
        assert_eq!(format_elapsed(elapsed), expected);
    }
}

#[test]
fn token_abbreviations_match_pi_and_context_colors_use_thresholds() {
    for (value, expected) in [
        (999, "999"),
        (1_234, "1.2k"),
        (12_345, "12k"),
        (128_000, "128k"),
        (1_048_576, "1.0M"),
        (20_000_000, "20M"),
    ] {
        assert_eq!(format_tokens(value), expected);
    }
    assert_eq!(context_color(70, 100), DIM);
    assert_eq!(context_color(71, 100), AMBER);
    assert_eq!(context_color(90, 100), AMBER);
    assert_eq!(context_color(91, 100), RED);
}

#[test]
fn fit_keeps_unicode_terminal_width_bounded() {
    assert_eq!(fit("hello", 5), "hello");
    assert_eq!(fit("abcdef", 5), "abcd…");
    for width in 0..10 {
        assert!(
            unicode_width::UnicodeWidthStr::width(fit("你好 abc 世界", width).as_str())
                <= width as usize
        );
    }
    assert!(!fit("bad\x1b[2J", 30).contains('\x1b'));
}

#[test]
fn mix_interpolates_rgb_colors() {
    assert_eq!(mix(BG, MINT, 0.0), BG);
    assert_eq!(mix(BG, MINT, 1.0), MINT);
    assert!(matches!(mix(Color::Red, MINT, 0.5), Color::Rgb(_, _, _)));
}

#[test]
fn welcome_and_conversation_adapt_to_terminal_sizes() {
    for (width, height) in [(1, 1), (39, 11), (40, 12), (80, 24), (120, 36), (180, 50)] {
        let mut app = test_support::app();
        let welcome = render(&mut app, width, height);
        if width == 180 {
            assert!(
                welcome.lines().next().unwrap().trim().is_empty(),
                "{welcome}"
            );
        }
        if width >= 80 {
            assert!(welcome.contains("ahx"));
            assert!(welcome.contains("/workspace/ahx"));
        }
        conversation(&mut app);
        let output = render(&mut app, width, height);
        if width >= 80 {
            let flat = squash(&output);
            assert!(flat.contains("1.2k/128k(1.0%)"));
            assert!(output.contains("read  README.md"));
        }
        app.show_help = true;
        let help = render(&mut app, width, height);
        if (width, height) == (80, 24) {
            // 同 Pi 的模型快捷键；全部快捷键与提示都在 24 行内放得下。
            assert!(help.contains("Ctrl-L                 选"), "{help}");
            assert!(help.contains("Ctrl-P / Shift-Ctrl-P  下"), "{help}");
            let flat = squash(&help);
            assert!(flat.contains("选择模型"), "{help}");
            assert!(flat.contains("下一个/上一个模型"), "{help}");
            assert!(flat.contains("Ctrl-Tthinking显示"), "{help}");
            assert!(flat.contains("Ctrl-O工具详情"), "{help}");
            assert!(flat.contains("Shift-Tab切换thinking档位"), "{help}");
            assert!(!flat.contains("清屏"), "{help}");
            assert!(flat.contains("/model/thinking/compact/resume"), "{help}");
            assert!(
                flat.contains("/new/session/name/plugins/motion/quit"),
                "{help}"
            );
        }
    }
}

#[test]
fn long_multiline_response_can_scroll_to_both_ends() {
    let mut app = test_support::app();
    let content = (0..100)
        .map(|n| format!("line {n:03} — 中文内容"))
        .collect::<Vec<_>>()
        .join("\n");
    // 用户文本保留硬换行，不依赖 Markdown 的软换行规则。
    app.input.insert_str(content);
    let text = app.input.lines().join("\n");
    app.input = ratatui_textarea::TextArea::default();
    app.lines.push(crate::app::UiLine {
        kind: crate::app::LineKind::User,
        label: "YOU".into(),
        text,
        arrived: app.motion.now,
        tool_id: None,
        call_arguments: None,
        details: None,
        bash: None,
        rendered: None,
    });
    let bottom = render(&mut app, 80, 24);
    assert!(bottom.contains("line 099"));
    assert!(!bottom.contains("line 000"));
    app.scroll.up(1000);
    let top = render(&mut app, 80, 24);
    assert!(top.contains("line 000"));
    assert!(!top.contains("line 099"));
}

#[test]
fn markdown_is_rendered_and_tool_cards_collapse_in_place() {
    let mut app = test_support::app();
    conversation(&mut app);
    let output = render(&mut app, 120, 36);
    assert!(!output.contains("**Rust**"));
    assert!(output.contains("Rust"));
    assert_eq!(app.lines.len(), 2);
    let collapsed = app.scroll.max;
    app.expand_tools = true;
    let _ = render(&mut app, 120, 36);
    assert!(app.scroll.max >= collapsed);
}

#[test]
fn reduced_motion_renders_identical_frames() {
    let mut app = test_support::app();
    conversation(&mut app);
    let first = render(&mut app, 120, 36);
    app.motion.now += std::time::Duration::from_secs(10);
    let second = render(&mut app, 120, 36);
    assert_eq!(first, second);
}

#[test]
fn running_tool_card_shows_only_the_latest_progress_tail() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::ToolCallStarted {
        call_id: "progress-call".into(),
        name: "bash".into(),
        arguments: json!({"command":"task"}),
    });
    app.apply_event(AgentEvent::ToolCallUpdated {
        call_id: "progress-call".into(),
        partial_result: ToolOutput {
            content: "discarded\nline two\nline three\nline four\nline five\nline six".into(),
            images: Vec::new(),
            details: None,
        },
    });
    let before = render(&mut app, 80, 24);
    assert!(!before.contains("discarded"));
    assert!(before.contains("line two"));
    assert!(before.contains("line three"));
    assert!(before.contains("line six"));

    app.apply_event(AgentEvent::ToolCallUpdated {
        call_id: "progress-call".into(),
        partial_result: ToolOutput {
            content: "latest output".into(),
            images: Vec::new(),
            details: None,
        },
    });
    let after = render(&mut app, 80, 24);
    assert!(after.contains("latest output"));
    assert!(!after.contains("line two"));
    app.expand_tools = true;
    let expanded = render(&mut app, 80, 24);
    assert!(expanded.contains("latest output"));
    assert!(expanded.contains("task"));
}

#[test]
fn tool_result_previews_are_compact_and_expand_on_ctrl_o() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::ToolCallStarted {
        call_id: "grep-preview".into(),
        name: "grep".into(),
        arguments: json!({"pattern":"needle","path":"."}),
    });
    let output = (1..=18)
        .map(|line| format!("match {line:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::ToolResult(ToolResultMessage {
            tool_call_id: "grep-preview".into(),
            tool_name: "grep".into(),
            content: output,
            details: None,
            is_error: false,
        }),
    });
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "grep-preview".into(),
        duration_ms: 10,
        cancelled: false,
    });

    let collapsed = render(&mut app, 100, 30);
    assert!(collapsed.contains("match 01"), "{collapsed}");
    assert!(collapsed.contains("match 15"), "{collapsed}");
    assert!(!collapsed.contains("match 18"), "{collapsed}");
    assert!(collapsed.contains("3 more lines"), "{collapsed}");

    app.expand_tools = true;
    let expanded = render(&mut app, 100, 30);
    assert!(expanded.contains("match 18"), "{expanded}");
    assert!(
        expanded.contains("needle"),
        "expanded output retains the call arguments"
    );
}

#[test]
fn edit_card_shows_colored_diff_when_expanded() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::ToolCallStarted {
        call_id: "edit-call".into(),
        name: "edit".into(),
        arguments: json!({"path":"f.txt"}),
    });
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::ToolResult(ToolResultMessage {
            tool_call_id: "edit-call".into(),
            tool_name: "edit".into(),
            content: "Successfully replaced 1 block(s) in f.txt.".into(),
            details: Some(json!({
                "diff": " 1 alpha\n-2 beta\n+2 BETA\n 3 gamma",
                "patch": "--- f.txt\n+++ f.txt\n@@ -1,3 +1,3 @@\n",
                "firstChangedLine": 2,
            })),
            is_error: false,
        }),
    });
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "edit-call".into(),
        duration_ms: 3,
        cancelled: false,
    });

    // Pi-style edit rendering keeps a compact diff preview visible; Ctrl-O reveals the full result.
    let collapsed = render(&mut app, 100, 30);
    assert!(collapsed.contains("+2 BETA"), "{collapsed}");

    app.expand_tools = true;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
    let text = screen(&terminal);
    assert!(
        text.contains("Successfully replaced 1 block(s) in f.txt."),
        "{text}"
    );
    assert!(text.contains("-2 beta"), "{text}");
    assert!(text.contains("+2 BETA"), "{text}");

    let buffer = terminal.backend().buffer();
    let (mut removed, mut added) = (false, false);
    for y in 0..30 {
        let row: String = (0..100)
            .map(|x| buffer.cell((x, y)).unwrap().symbol().to_string())
            .collect();
        if let Some(index) = row.find("beta") {
            assert_eq!(buffer.cell((index as u16, y)).unwrap().fg, RED, "{row}");
            removed = true;
        }
        if let Some(index) = row.find("BETA") {
            assert_eq!(buffer.cell((index as u16, y)).unwrap().fg, MINT, "{row}");
            added = true;
        }
    }
    assert!(removed && added, "diff 未显示出两种颜色\n{text}");
}

#[test]
fn bash_execution_card_shows_command_and_exit_code() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::BashExecution(ahx_host::BashExecutionMessage {
            command: "echo hi".into(),
            output: "hi\n".into(),
            exit_code: Some(0),
            cancelled: false,
            truncated: false,
            full_output_path: None,
            full_output_error: None,
            exclude_from_context: false,
        }),
    });
    let output = render(&mut app, 100, 24);
    assert!(output.contains("! echo hi"), "{output}");
    assert!(output.contains("exit 0"), "{output}");
    assert!(output.contains("hi"), "{output}");
}

#[test]
fn bash_tool_card_shows_exit_code_and_write_card_shows_size() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::ToolCallStarted {
        call_id: "bash-1".into(),
        name: "bash".into(),
        arguments: json!({"command": "false"}),
    });
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::ToolResult(ToolResultMessage {
            tool_call_id: "bash-1".into(),
            tool_name: "bash".into(),
            content: "boom\n\nCommand exited with code 2".into(),
            details: None,
            is_error: true,
        }),
    });
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "bash-1".into(),
        duration_ms: 5,
        cancelled: false,
    });
    app.apply_event(AgentEvent::ToolCallStarted {
        call_id: "write-1".into(),
        name: "write".into(),
        arguments: json!({"path": "f.txt", "content": "abcde"}),
    });
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::ToolResult(ToolResultMessage {
            tool_call_id: "write-1".into(),
            tool_name: "write".into(),
            content: "Successfully wrote to f.txt".into(),
            details: None,
            is_error: false,
        }),
    });
    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "write-1".into(),
        duration_ms: 2,
        cancelled: false,
    });
    let output = squash(&render(&mut app, 100, 24));
    assert!(output.contains("bashfalseexit2"), "{output}");
    assert!(output.contains("writef.txt5B"), "{output}");
    assert!(
        output.contains("abcde"),
        "write preview should retain a compact content sample"
    );
}

#[test]
fn image_attachments_are_visible_without_rendering_base64() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::UserWithImages {
            content: "Describe this".into(),
            images: vec![ImageContent {
                mime_type: "image/png".into(),
                data: "private-base64-payload".into(),
            }],
        },
    });

    let output = render(&mut app, 100, 24);
    assert!(output.contains("Describe this"), "{output}");
    assert!(output.contains("[image: image/png]"), "{output}");
    assert!(!output.contains("private-base64-payload"), "{output}");
}

#[test]
fn thinking_card_visibility_is_toggled_independently_of_text() {
    let mut app = test_support::app();
    app.apply_event(AgentEvent::ThinkingDelta("private reasoning".into()));
    assert!(render(&mut app, 80, 24).contains("private reasoning"));
    app.toggle_thinking();
    let hidden = render(&mut app, 80, 24);
    assert!(!hidden.contains("private reasoning"));
    assert!(hidden.contains("Thinking..."));
    app.toggle_thinking();
    assert!(render(&mut app, 80, 24).contains("private reasoning"));
}

#[test]
fn session_startup_dialog_shows_context_and_available_choices() {
    let prompt = ahx_host::SessionStartupPrompt {
        session_path: "/tmp/session.jsonl".into(),
        session_cwd: "/tmp/removed".into(),
        current_cwd: "/tmp/current".into(),
        missing_cwd: true,
    };
    let labels = ["在当前目录继续", "在当前目录分叉", "取消"];
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| super::trust::draw_session_choice(frame, &prompt, &labels, 0))
        .unwrap();
    let text = squash(&screen(&terminal));
    assert!(text.contains("会话工作目录不存在"), "{text}");
    assert!(text.contains("/tmp/session.jsonl"), "{text}");
    assert!(text.contains("/tmp/removed"), "{text}");
    assert!(text.contains("/tmp/current"), "{text}");
    assert!(text.contains("在当前目录继续"), "{text}");
    assert!(text.contains("在当前目录分叉"), "{text}");
    assert!(text.contains("取消"), "{text}");

    let prompt = ahx_host::SessionStartupPrompt {
        session_path: "/tmp/global.jsonl".into(),
        session_cwd: "/tmp/other".into(),
        current_cwd: "/tmp/current".into(),
        missing_cwd: false,
    };
    let labels = ["分叉到当前目录", "取消"];
    terminal
        .draw(|frame| super::trust::draw_session_choice(frame, &prompt, &labels, 0))
        .unwrap();
    let text = squash(&screen(&terminal));
    assert!(text.contains("会话位于其他目录"), "{text}");
    assert!(text.contains("分叉到当前目录"), "{text}");
}

#[test]
fn resume_picker_scrolls_to_keep_the_selected_session_visible() {
    let mut app = test_support::app();
    app.session_picker = Some(crate::app::SessionPicker {
        sessions: (0..30)
            .map(|index| SessionSummary {
                path: format!("/tmp/session-{index:02}.jsonl").into(),
                id: format!("{index:08x}"),
                cwd: "/tmp/workspace".into(),
                name: Some(format!("session-{index:02}")),
                first_message: format!("message-{index:02}"),
                search_text: format!("message-{index:02}"),
                message_count: index,
                modified: std::time::SystemTime::now(),
            })
            .collect(),
        filter: String::new(),
        selected: 20,
        startup: false,
    });

    let text = squash(&render(&mut app, 80, 24));
    assert!(text.contains("›session-20"), "{text}");
    assert!(text.contains("session-08"), "{text}");
    assert!(!text.contains("session-07"), "{text}");
}

#[tokio::test]
async fn resume_picker_filters_and_restores_session_history() {
    let root = tempdir().unwrap();
    let cwd = root.path().join("workspace");
    std::fs::create_dir_all(&cwd).unwrap();
    let store = SessionStore::new(root.path(), &cwd, None);
    let (header, writer) = store.create().unwrap();
    let entry = Entry {
        id: "a1b2c3d4".into(),
        parent_id: None,
        timestamp: "2026-12-16T00:00:00.000Z".into(),
        timestamp_ms: 1,
        payload: EntryPayload::Message(Message::User(UserMessage {
            content: "resume searchable marker".into(),
        })),
    };
    writer.append(&entry);
    writer.append(&Entry {
        id: "a1b2c3d5".into(),
        parent_id: Some(entry.id.clone()),
        timestamp: "2026-12-16T00:00:01.000Z".into(),
        timestamp_ms: 2,
        payload: EntryPayload::Message(Message::Assistant(ahx_core::AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![
                ahx_core::ContentBlock::Thinking {
                    thinking_signature: None,
                    redacted: false,

                    thinking: "restored thought".into(),
                },
                ahx_core::ContentBlock::Text {
                    text: "restored answer".into(),
                    text_signature: None,
                },
            ],
            usage: Default::default(),
            stop_reason: ahx_host::StopReason::Stop,
            error_message: None,
        })),
    });
    let session_path = writer.path().to_path_buf();

    let mut app = test_support::app();
    app.session_store = Some(store);
    app.open_resume_picker();
    assert!(app.session_picker.is_some());
    app.session_picker_filter("searchable");
    assert_eq!(app.session_picker.as_ref().unwrap().visible().len(), 1);
    app.select_session().await;
    assert!(app.session_picker.is_none());
    assert_eq!(app.session_path.as_deref(), Some(session_path.as_path()));
    assert!(
        app.lines
            .iter()
            .any(|line| line.text == "resume searchable marker")
    );
    assert!(app.lines.iter().any(|line| line.text == "restored thought"));
    assert!(app.lines.iter().any(|line| line.text == "restored answer"));
    assert!(
        app.session_info()
            .await
            .contains(header["id"].as_str().unwrap())
    );
}

#[tokio::test]
async fn resume_restores_assistant_error_and_cancelled_cards() {
    let error = "model API error: upstream_error: Upstream request failed";
    for (stop_reason, error_message, notice, label, color) in [
        (
            StopReason::Error,
            Some(error),
            error,
            crate::app::FAILED,
            RED,
        ),
        (
            StopReason::Error,
            None,
            "assistant reply failed",
            crate::app::FAILED,
            RED,
        ),
        (
            StopReason::Aborted,
            None,
            "Operation aborted",
            crate::app::CANCELLED,
            AMBER,
        ),
    ] {
        let text = |text: &str| ContentBlock::Text {
            text: text.into(),
            text_signature: None,
        };
        let thought = ContentBlock::Thinking {
            thinking: "unfinished thought".into(),
            thinking_signature: None,
            redacted: false,
        };
        for content in [
            vec![],
            vec![text("\n")],
            vec![thought.clone()],
            vec![text("partial answer")],
            vec![text("partial "), text("answer")],
            vec![thought.clone(), text("partial answer")],
            vec![text("first part"), thought.clone(), text("last part")],
            vec![text("partial answer"), thought],
        ] {
            let message = Message::Assistant(AssistantMessage {
                api: None,
                provider: None,
                model: None,
                content: content.clone(),
                usage: Usage::default(),
                stop_reason,
                error_message: error_message.map(str::to_owned),
            });
            let mut live = test_support::app();
            live.apply_event(AgentEvent::AssistantStarted);
            for block in &content {
                match block {
                    ContentBlock::Text { text, .. } => {
                        live.apply_event(AgentEvent::TextDelta(text.clone()));
                    }
                    ContentBlock::Thinking { thinking, .. } => {
                        live.apply_event(AgentEvent::ThinkingDelta(thinking.clone()));
                    }
                    _ => unreachable!(),
                }
            }
            live.apply_event(AgentEvent::MessageAdded {
                message: message.clone(),
            });

            let root = tempdir().unwrap();
            let store = SessionStore::new(root.path(), "/workspace/ahx", None);
            let (_, writer) = store.create().unwrap();
            writer.append(&Entry {
                id: "a1b2c3d4".into(),
                parent_id: None,
                timestamp: "2026-12-18T08:58:47.009Z".into(),
                timestamp_ms: 0,
                payload: EntryPayload::Message(message),
            });
            let mut resumed = test_support::app();
            resumed.session_store = Some(store);
            resumed.resume_session(writer.path()).await.unwrap();

            let snapshot = |app: &App| {
                app.lines
                    .iter()
                    .map(|line| (line.label.clone(), line.text.clone()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(snapshot(&resumed), snapshot(&live), "{stop_reason:?}");
            assert_eq!(resumed.lines.last().unwrap().label, label);
            let output = render(&mut resumed, 120, 24);
            assert!(output.contains(notice), "{output}");
            let status = resumed.lines.last().unwrap().rendered.as_ref().unwrap();
            assert!(
                status
                    .text
                    .lines
                    .iter()
                    .any(|line| line.style.fg == Some(color))
            );
        }
    }
}

#[tokio::test]
async fn new_and_name_commands_leave_an_empty_session_unwritten() {
    let root = tempdir().unwrap();
    let cwd = root.path().join("workspace");
    std::fs::create_dir_all(&cwd).unwrap();
    let mut app = test_support::app();
    app.session_store = Some(SessionStore::new(root.path(), &cwd, None));
    app.session_enabled = true;
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::User(UserMessage {
            content: "old".into(),
        }),
    });
    app.input.insert_str("/new");
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))
    .await;
    assert!(app.lines.is_empty());
    let session_path = app.session_path.clone().unwrap();
    assert!(!session_path.exists());

    app.input.insert_str("/name smoke");
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))
    .await;
    assert_eq!(app.session_name.as_deref(), Some("smoke"));
    assert!(!session_path.exists());

    app.input.insert_str("/session");
    app.handle_event(Event::Key(KeyEvent::new(
        KeyCode::Enter,
        KeyModifiers::NONE,
    )))
    .await;
    assert!(app.lines.last().unwrap().text.contains("Session Info"));
    assert!(app.lines.last().unwrap().text.contains("Name: smoke"));
}

#[test]
fn conversation_cards_render_markdown_without_role_prefixes() {
    let mut app = test_support::app();
    app.lines.push(crate::app::UiLine {
        kind: crate::app::LineKind::User,
        label: "YOU".into(),
        text: "**user prompt**".into(),
        arrived: app.motion.now,
        tool_id: None,
        call_arguments: None,
        details: None,
        bash: None,
        rendered: None,
    });
    conversation(&mut app);
    let output = render(&mut app, 120, 36);
    let flat = squash(&output);
    assert!(flat.contains("userprompt"), "{output}");
    assert!(flat.contains("一个清晰的边界"), "{output}");
    assert!(!flat.contains("YOUuserprompt"), "{output}");
    assert!(!flat.contains("AHX"), "{output}");
    assert!(flat.contains("┃readREADME.mdL1✓12ms"), "{output}");
    assert!(!output.contains("A small agent workspace."), "{output}");
    assert!(flat.contains("1.2k/128k(1.0%)test-model·off"), "{output}");
}

#[test]
fn conversation_separates_each_message_with_one_spacer_row() {
    let mut app = test_support::app();
    for (kind, label, text) in [
        (crate::app::LineKind::User, "YOU", "first"),
        (crate::app::LineKind::Assistant, "AHX", "reply"),
        (crate::app::LineKind::User, "YOU", "next"),
    ] {
        app.lines.push(crate::app::UiLine {
            kind,
            label: label.into(),
            text: text.into(),
            arrived: app.motion.now,
            tool_id: None,
            call_arguments: None,
            details: None,
            bash: None,
            rendered: None,
        });
    }
    let output = render(&mut app, 100, 24);
    let rows: Vec<_> = output.lines().collect();
    let first = rows.iter().position(|line| line.contains("first")).unwrap();
    let reply = rows.iter().position(|line| line.contains("reply")).unwrap();
    let next = rows.iter().position(|line| line.contains("next")).unwrap();
    assert_eq!(reply, first + 2, "{output}");
    assert_eq!(next, reply + 2, "{output}");
}

#[test]
fn session_rebuild_restores_turn_status_without_model_messages() {
    let mut app = test_support::app();
    app.rebuild_session_lines(&[Entry {
        id: "status-entry".into(),
        parent_id: None,
        timestamp: "2026-06-01T12:00:00.000Z".into(),
        timestamp_ms: 0,
        payload: EntryPayload::TurnStatus {
            outcome: "Done".into(),
            ended_at: "2026-06-01 12:00:00 +00:00".into(),
            duration_ms: 1500,
            total_tokens: 1200,
            rounds: 2,
        },
    }]);

    assert_eq!(app.lines.len(), 1);
    assert!(matches!(
        app.lines[0].kind,
        crate::app::LineKind::TurnStatus
    ));
    let output = render(&mut app, 100, 24);
    assert!(output.contains("Done"), "{output}");
    assert!(
        output.contains("ended 2026-06-01 12:00:00 +00:00"),
        "{output}"
    );
    assert!(output.contains("1.5s"), "{output}");
}

fn plugin_view(status: Option<&str>, lines: &[(&str, ahx_host::Tone)]) -> ahx_host::PluginView {
    ahx_host::PluginView {
        status: status.map(str::to_owned),
        panel: lines
            .iter()
            .map(|(text, tone)| ahx_host::ViewLine {
                text: (*text).into(),
                tone: *tone,
            })
            .collect(),
    }
}

#[test]
fn plugin_panel_sits_above_the_editor_and_labels_the_status_bar() {
    let mut app = test_support::app();
    app.plugin_views = vec![
        plugin_view(
            None,
            &[
                ("PLAN-TITLE", ahx_host::Tone::Normal),
                ("  ACTIVE-TASK", ahx_host::Tone::Active),
            ],
        ),
        plugin_view(Some("BG 2"), &[]),
    ];
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
    let output = screen(&terminal);
    let rows: Vec<_> = output.lines().collect();
    let find = |needle: &str| {
        rows.iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("{needle} missing\n{output}"))
    };
    let (title, task) = (find("PLAN-TITLE"), find("ACTIVE-TASK"));
    assert_eq!(task, title + 1);
    // 面板下面紧接输入框的上边框，标签在最后一行。
    assert!(rows[task + 1].contains('╭'), "{output}");
    assert_eq!(find("BG 2"), rows.len() - 1);

    let column = rows[task].find("ACTIVE-TASK").unwrap() as u16;
    let cell = terminal.backend().buffer().cell((column, task as u16));
    assert_eq!(cell.unwrap().fg, MINT);
}

#[test]
fn long_plugin_panel_is_truncated_and_yields_to_the_editor() {
    let lines: Vec<String> = (0..30).map(|index| format!("LINE-{index:02}")).collect();
    let lines: Vec<_> = lines
        .iter()
        .map(|line| (line.as_str(), ahx_host::Tone::Muted))
        .collect();
    let mut app = test_support::app();
    app.plugin_views = vec![plugin_view(None, &lines)];

    // 36 行屏最多占 12 行，最后一行说明省略了多少。
    let output = render(&mut app, 100, 36);
    assert!(
        output.contains("LINE-10") && !output.contains("LINE-11"),
        "{output}"
    );
    assert!(squash(&output).contains("…还有19行"), "{output}");

    // 最小的终端里输入框和状态栏仍然完整。
    let output = render(&mut app, 40, 12);
    assert!(output.contains('╭') && output.contains('╰'), "{output}");
    assert!(output.lines().last().unwrap().contains("off"), "{output}");
}

#[test]
fn plugin_messages_are_shown_live_and_after_rebuild_unless_hidden() {
    let message = |content: &str, display| {
        Message::Custom(ahx_host::CustomMessage {
            custom_type: "background-task".into(),
            content: content.into(),
            display,
            details: None,
        })
    };
    let messages = [
        message("VISIBLE-NOTICE", true),
        message("HIDDEN-NOTICE", false),
    ];

    let mut live = test_support::app();
    for message in messages.clone() {
        live.apply_event(AgentEvent::MessageAdded { message });
    }
    let entries: Vec<_> = messages
        .into_iter()
        .enumerate()
        .map(|(index, message)| Entry {
            id: format!("entry-{index}"),
            parent_id: (index > 0).then(|| format!("entry-{}", index - 1)),
            timestamp: "2026-06-01T12:00:00.000Z".into(),
            timestamp_ms: 0,
            payload: EntryPayload::Message(message),
        })
        .collect();
    let mut rebuilt = test_support::app();
    rebuilt.rebuild_session_lines(&entries);

    for app in [&mut live, &mut rebuilt] {
        let output = render(app, 100, 24);
        assert!(
            output.contains("background-task") && output.contains("VISIBLE-NOTICE"),
            "{output}"
        );
        assert!(!output.contains("HIDDEN-NOTICE"), "{output}");
    }
}

#[test]
fn session_rebuild_restores_the_compaction_failure() {
    let mut app = test_support::app();
    app.rebuild_session_lines(&[Entry {
        id: "failure-entry".into(),
        parent_id: None,
        timestamp: "2026-06-01T12:00:00.000Z".into(),
        timestamp_ms: 0,
        payload: EntryPayload::CompactionFailure {
            reason: ahx_core::CompactionReason::Overflow,
            error_message: "Context overflow recovery failed: HTTP 400".into(),
        },
    }]);

    assert_eq!(app.lines.len(), 1);
    assert!(matches!(app.lines[0].kind, crate::app::LineKind::Error));
    let output = render(&mut app, 100, 24);
    assert!(
        output.contains("Context overflow recovery failed: HTTP 400"),
        "{output}"
    );
}

#[test]
fn turn_status_messages_remain_in_the_conversation_history() {
    let mut app = test_support::app();
    conversation(&mut app);
    app.apply_event(turn_status_event(
        "status-done",
        "Done",
        "2026-06-01 12:00:00 +00:00",
        1300,
        1234,
        2,
    ));
    app.apply_event(AgentEvent::TurnFinished {
        reason: TurnEndReason::Error {
            message: "request failed".into(),
        },
        usage: Usage::default(),
        rounds: 1,
    });
    app.apply_event(turn_status_event(
        "status-failed",
        "Failed",
        "2026-06-01 12:00:05 +00:00",
        2500,
        0,
        1,
    ));
    app.apply_event(AgentEvent::MessageAdded {
        message: Message::User(UserMessage {
            content: "next prompt".into(),
        }),
    });

    assert_eq!(
        app.lines
            .iter()
            .filter(|line| matches!(line.kind, crate::app::LineKind::TurnStatus))
            .count(),
        2
    );
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|frame| draw(frame, &mut app)).unwrap();
    let rendered = screen(&terminal);
    assert!(rendered.contains("Done"), "{rendered}");
    assert!(rendered.contains("Failed"), "{rendered}");
    assert!(rendered.contains("next prompt"), "{rendered}");
    let status_line = rendered.lines().last().unwrap();
    assert!(!status_line.contains('●'), "{status_line}");
    assert_eq!(
        status_line.find(|character: char| !character.is_whitespace()),
        Some(2),
        "{status_line}"
    );
    let buffer = terminal.backend().buffer();
    let status_y = buffer.area.bottom().saturating_sub(1);
    let (dot_y, dot) = (0..buffer.area.height)
        .flat_map(|y| (0..buffer.area.width).map(move |x| (y, x)))
        .find_map(|(y, x)| {
            let cell = buffer.cell((x, y)).unwrap();
            (cell.symbol() == "●" && cell.fg == RED).then_some((y, cell))
        })
        .unwrap();
    assert_ne!(dot_y, status_y);
    assert_eq!(dot.fg, RED);
}

#[test]
fn welcome_lists_workspace_and_prompt_sources() {
    let mut app = test_support::app();
    let plain = squash(&render(&mut app, 120, 36));
    assert!(
        plain.contains("◆ahx") && plain.contains("/workspace/ahx"),
        "{plain}"
    );
    assert!(!plain.contains("SYSTEM.md"), "{plain}");
    app.prompt_sources = vec!["SYSTEM.md · 项目".into(), "APPEND_SYSTEM.md · 全局".into()];
    let output = squash(&render(&mut app, 120, 36));
    assert!(
        output.contains("SYSTEM.md·项目APPEND_SYSTEM.md·全局"),
        "{output}"
    );
}

#[test]
fn trust_dialog_lists_files_and_marks_selection_at_any_size() {
    let files = [
        ".ahx/SYSTEM.md".to_owned(),
        ".ahx/APPEND_SYSTEM.md".to_owned(),
    ];
    let choices = ["信任此目录", "仅本次信任", "仅本次不信任"];
    for (width, height) in [(1, 1), (30, 8), (80, 24), (140, 42)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                super::trust::draw(frame, Path::new("/work/repo"), &files, &choices, 2);
            })
            .unwrap();
        if width >= 80 {
            let text = squash(&screen(&terminal));
            assert!(text.contains("╭信任此目录？"), "{text}");
            assert!(text.contains(".ahx/APPEND_SYSTEM.md"), "{text}");
            assert!(text.contains("›3.仅本次不信任"), "{text}");
        }
    }
}
