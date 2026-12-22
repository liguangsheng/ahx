//! 整屏画出来的样子。对话流里每种内容的画法另在 `transcript/tests.rs` 里检查。

use super::{composer::format_elapsed, dialogs::adds_words, format_tokens, trust};
use crate::{
    app::{
        App, Dialog, SessionPicker,
        tree::{TreeMode, TreePicker},
    },
    test_support::{self, Screen, chain, ctrl, press, submit, type_text, user},
    theme::{Display, Rgb, TerminalColors, Theme, Token},
    transcript::{Header, Item, TurnSummary},
};
use ahx_host::{
    AgentEvent, ContextUsage, SessionSummary,
    view::{Part, PluginView, Role},
};
use crossterm::event::KeyCode;
use ratatui::style::Color;
use std::time::{Duration, SystemTime};

const SIZES: [(u16, u16); 7] = [
    (1, 1),
    (19, 5),
    (20, 6),
    (40, 12),
    (80, 24),
    (120, 36),
    (180, 50),
];

/// 主题换成标记色，便于按槽位断言颜色。
fn marked() -> App {
    let mut app = test_support::app();
    app.theme = Theme::markers();
    app
}

fn color(app: &App, token: Token) -> Color {
    app.theme.color(token)
}

fn usage(app: &mut App, used_tokens: u64, unknown: bool) {
    app.context_usage = ContextUsage {
        used_tokens,
        context_window: 128_000,
        unknown,
    };
}

#[tokio::test]
async fn every_screen_survives_any_size() {
    for keys in ["", "/", "@", "/model", "/tree", "/resume", "/hotkeys"] {
        let mut app = test_support::app();
        app.catalog = test_support::catalog().await;
        app.session_name = Some("一个很长很长很长的会话名称".into());
        app.show_entries(&chain((0..40).map(|index| user(&format!("消息 {index}")))));
        if keys.len() > 1 {
            submit(&mut app, keys).await;
        } else {
            type_text(&mut app, keys).await;
        }
        app.busy = true;
        app.queued_messages.steering = vec!["排队的消息".into()];
        for (width, height) in SIZES {
            let screen = Screen::of(&mut app, width, height);
            if width >= 40 && app.dialog.is_none() {
                let rows = screen.rows();
                let borders = rows.iter().filter(|row| row.starts_with(" ──")).count();
                assert_eq!(borders, 2, "{width}x{height} {keys}\n{}", screen.text());
            }
            let (columns, lines) = (width.max(1) - 1, height.max(1) - 1);
            let cursor = app.cursor.unwrap_or_default();
            assert!(cursor.0 <= columns && cursor.1 <= lines, "{cursor:?}");
        }
    }
}

#[tokio::test]
async fn the_header_lists_what_was_loaded_and_expands() {
    let mut app = marked();
    app.header = Header {
        context: vec!["~/.ahx/AGENTS.md".into(), "AGENTS.md".into()],
        skills: vec!["review".into()],
        tools: vec!["read".into(), "bash".into(), "todo".into()],
        plugins: Vec::new(),
    };
    app.show_entries(&[]);
    assert!(!Screen::of(&mut app, 100, 40).contains("Plugins"));

    app.header.plugins.push("todo v0.1.0".into());
    app.show_entries(&[]);
    let screen = Screen::of(&mut app, 100, 40);
    assert!(
        screen.rows()[1].starts_with("   ahx v"),
        "{}",
        screen.text()
    );
    assert_eq!(
        screen.rows()[3..9],
        [
            "   Context   ~/.ahx/AGENTS.md · AGENTS.md",
            "   Skills    review",
            "   Tools     read · bash · todo",
            "   Plugins   todo v0.1.0",
            "",
            "   escape interrupt · ctrl+c/ctrl+d clear/exit · / commands · ! bash · ctrl+o more",
        ]
    );
    assert_eq!(screen.cell("Context").fg, color(&app, Token::Dim));

    // 展开后一项一行，按键也列全。
    ctrl(&mut app, 'o').await;
    let screen = Screen::of(&mut app, 100, 40);
    assert!(screen.contains("   alt+enter to queue follow-up"));
    assert_eq!(
        screen.rows()[6..10],
        [
            "   Tools     read",
            "             bash",
            "             todo",
            "   Plugins   todo v0.1.0",
        ]
    );
    // 放不下时折行，对齐到内容那一列。
    ctrl(&mut app, 'o').await;
    let narrow = Screen::of(&mut app, 32, 40);
    assert_eq!(
        narrow.rows()[3..5],
        ["   Context   ~/.ahx/AGENTS.md ·", "             AGENTS.md"]
    );
}

#[test]
fn the_top_border_carries_the_activity_and_the_session_name() {
    let mut app = marked();
    app.session_name = Some("重构".into());
    let idle = Screen::of(&mut app, 60, 20);
    let (_, border) = idle.find("重构");
    assert_eq!(
        idle.rows()[border as usize],
        format!(" {} 重构 ──", "─".repeat(50))
    );

    app.apply_event(AgentEvent::CompactionStarted {
        reason: ahx_core::CompactionReason::Manual,
    });
    app.motion.now += Duration::from_millis(2_300);
    let busy = Screen::of(&mut app, 80, 20);
    let row = &busy.rows()[border as usize];
    assert!(
        row.starts_with(" ── ● Compacting context... (escape to cancel) 2.3s ─")
            && row.ends_with("─ 重构 ──"),
        "{row}"
    );

    app.apply_event(AgentEvent::RetryStarted {
        attempt: 2,
        max_attempts: 100,
        delay_ms: 9_000,
        error_message: "HTTP 503".into(),
    });
    app.apply_event(AgentEvent::CompactionFinished {
        reason: ahx_core::CompactionReason::Manual,
        result: None,
        aborted: true,
        will_retry: true,
        error_message: None,
        entries: Vec::new(),
    });
    let retrying = Screen::of(&mut app, 100, 20);
    assert!(retrying.contains("● Retrying (2/100) in 9s... (escape to cancel) 2.3s"));
    assert_eq!(retrying.cell("● Retrying").fg, color(&app, Token::Warning));
    assert_eq!(retrying.cell("Retrying").fg, color(&app, Token::Muted));
}

#[tokio::test]
async fn the_editor_grows_scrolls_and_marks_shell_commands() {
    let mut app = marked();
    type_text(&mut app, "!ls").await;
    let screen = Screen::of(&mut app, 60, 20);
    assert!(screen.contains(" > !ls"));
    assert_eq!(screen.cell("──").fg, color(&app, Token::BashMode));
    // 终端光标跟着输入位置，输入法的候选框才会贴在旁边。
    let (x, y) = screen.find("!ls");
    assert_eq!(app.cursor, Some((x + 3, y)));

    app.editor.set_text(
        &(0..20)
            .map(|n| format!("第{n}行"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let screen = Screen::of(&mut app, 60, 20);
    assert!(screen.contains("↑ 14 more"), "{}", screen.text());
    assert!(screen.contains("第19行") && !screen.contains("第13行"));
}

#[test]
fn queued_messages_sit_right_above_the_editor() {
    let mut app = marked();
    app.queued_messages.steering = vec!["adjust\nanswer".into()];
    app.queued_messages.follow_up = vec!["add tests".into()];
    let screen = Screen::of(&mut app, 80, 24);
    let (_, y) = screen.find(" Steering: adjust answer");
    let rows = screen.rows();
    assert_eq!(rows[y as usize + 1], " Follow-up: add tests");
    assert_eq!(
        rows[y as usize + 2],
        " ↳ Alt+Up to edit all queued messages"
    );
    assert!(rows[y as usize + 4].starts_with(" ──"), "{}", screen.text());
}

#[test]
fn the_footer_shows_context_cost_and_plugin_labels() {
    let mut app = marked();
    let footer = |app: &mut App| Screen::of(app, 120, 24).rows().pop().unwrap();
    assert_eq!(
        footer(&mut app),
        " test-model . think:off . /workspace/ahx . 0/128k (0.0%) AC"
    );
    app.auto_compact = false;
    app.spending.cache_read = 18_000;
    app.spending.cost = 0.154;
    app.plugin_views = vec![panel(Some("BG 2"), &[])];
    usage(&mut app, 12_000, false);
    assert!(footer(&mut app).ends_with(" . 12k/128k (9.4%) . cache in: 18k . $0.15 . BG 2"));

    // 刚压缩完，下一次回复之前不知道占用多少。
    usage(&mut app, 12_000, true);
    assert!(footer(&mut app).contains(" . ?/128k . "));

    // 一行放不下时折到第二行。
    let rows = Screen::of(&mut app, 60, 24).rows();
    assert!(rows[22].starts_with(" test-model"), "{rows:?}");
    assert!(rows[23].ends_with("$0.15 . BG 2"), "{rows:?}");
}

#[test]
fn a_filling_context_changes_color() {
    let mut app = marked();
    for (percent, token) in [
        (70, Token::Dim),
        (71, Token::Warning),
        (90, Token::Warning),
        (91, Token::Error),
    ] {
        usage(&mut app, 1_280 * percent, false);
        let screen = Screen::of(&mut app, 100, 24);
        assert_eq!(screen.cell("/128k").fg, color(&app, token), "{percent}%");
    }
}

#[test]
fn a_model_name_is_shown_only_when_it_adds_words() {
    for (name, id, shown) in [
        ("Claude Opus 5.6", "claude-opus-5-6", false),
        ("GLM-5.4", "glm-5.4", false),
        ("MiniMax M3", "minimax/minimax-m3", false),
        ("Claude Opus 5.6 (公司)", "claude-opus-5-6", true),
        ("Mistral Small 6", "mistral-small-2603", true),
        ("主力", "glm-5.4", true),
    ] {
        assert_eq!(adds_words(name, id), shown, "{name}");
    }
}

#[test]
fn numbers_are_abbreviated_like_pi() {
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
    for (milliseconds, expected) in [
        (1_299, "1.2s"),
        (59_999, "59.9s"),
        (60_000, "1m 0s"),
        (3_600_000, "1h 0s"),
        (90_061_000, "1d 1h 1m 1s"),
    ] {
        assert_eq!(
            format_elapsed(Duration::from_millis(milliseconds)),
            expected
        );
    }
}

fn panel(status: Option<&str>, lines: &[(&str, Role)]) -> PluginView {
    let lines = lines.iter().map(|(text, role)| Part::new(*role, *text));
    PluginView {
        status: status.map(str::to_owned),
        panel: lines.collect(),
    }
}

#[test]
fn plugin_panels_sit_above_the_editor_and_give_way() {
    let mut app = marked();
    app.plugin_views = vec![panel(
        None,
        &[("计划", Role::Plain), ("  进行中", Role::Accent)],
    )];
    let screen = Screen::of(&mut app, 100, 24);
    let (_, y) = screen.find("进行中");
    assert_eq!(screen.find("计划").1 + 1, y);
    assert!(screen.rows()[y as usize + 1].starts_with(" ──"));
    assert_eq!(screen.cell("进行中").fg, color(&app, Token::Accent));

    let texts: Vec<String> = (0..30).map(|index| format!("LINE-{index:02}")).collect();
    let lines: Vec<_> = texts
        .iter()
        .map(|text| (text.as_str(), Role::Muted))
        .collect();
    app.plugin_views = vec![panel(None, &lines)];
    // 最多占三分之一屏，最后一行写明省略了多少。
    let screen = Screen::of(&mut app, 100, 36);
    assert!(screen.contains("LINE-10") && !screen.contains("LINE-11"));
    assert!(screen.contains("… 还有 19 行"));
    // 很矮的终端里输入框和页脚仍然完整。
    let rows = Screen::of(&mut app, 60, 8).rows();
    assert!(
        rows[4].starts_with(" ──") && rows[6].starts_with(" ──"),
        "{rows:?}"
    );
    assert!(rows[7].starts_with(" test-model"), "{rows:?}");
}

fn tree(entries: Vec<ahx_core::Entry>) -> App {
    let mut app = marked();
    let leaf = entries.last().map(|entry| entry.id.clone());
    app.dialog = Some(Dialog::Tree(TreePicker::new(
        entries,
        TreeMode::Navigate,
        leaf,
    )));
    app
}

#[test]
fn the_tree_fills_most_of_the_window_and_draws_branches() {
    let entry = |id: &str, parent: Option<&str>, text: &str| {
        test_support::entry(id, parent, ahx_core::EntryPayload::Message(user(text)))
    };
    let mut app = tree(vec![
        entry("root", None, "root prompt"),
        entry("first", Some("root"), "first branch"),
        entry("nested", Some("first"), "nested prompt"),
        entry("second", Some("root"), "second branch"),
    ]);
    let screen = Screen::of(&mut app, 100, 40);
    let rows = screen.rows();
    let borders: Vec<usize> = (0..rows.len())
        .filter(|row| rows[*row].starts_with("──"))
        .collect();
    assert_eq!(borders.last().unwrap() - borders[0] + 1, 32, "占八成高");
    let list: Vec<&str> = rows
        .iter()
        .filter(|row| row.contains("user: "))
        .map(String::as_str)
        .collect();
    assert_eq!(
        list,
        [
            "  • user: root prompt",
            "  ├─ user: first branch",
            "  │  user: nested prompt",
            "› └─ • user: second branch",
        ]
    );
    assert!(screen.contains("  (4/4)"));
    // 输入法的候选框跟着搜索光标。
    let (x, y) = screen.find("Type to search:");
    assert_eq!(app.cursor, Some((x + 16, y)));
}

#[test]
fn a_session_without_branches_is_not_indented() {
    let entries = chain((0..12).map(|index| user(&format!("prompt {index}"))));
    let screen = Screen::of(&mut tree(entries), 100, 40);
    let rows = screen.rows();
    let leads: Vec<usize> = rows
        .iter()
        .filter_map(|row| Some(row.split_once("user: ")?.0.chars().count()))
        .collect();
    assert_eq!(leads, [4; 12]);
}

#[tokio::test]
async fn completions_open_below_the_editor() {
    let mut app = marked();
    app.catalog = test_support::catalog().await;
    type_text(&mut app, "/model ").await;
    let screen = Screen::of(&mut app, 80, 24);
    let rows = screen.rows();
    let bottom = rows.iter().rposition(|row| row.starts_with(" ──")).unwrap();
    assert_eq!(rows[bottom + 1], "→ glm-5.4          compat");
    assert!(rows.contains(&"  claude-opus-5-5  messages".to_owned()));
    assert_eq!(screen.cell("glm-5.4").fg, color(&app, Token::Accent));
}

#[tokio::test]
async fn the_model_picker_marks_the_current_and_the_selected_model() {
    let mut app = marked();
    app.catalog = test_support::catalog().await;
    app.current_model = app.catalog.exact("glm");
    submit(&mut app, "/model").await;
    press(&mut app, KeyCode::Down).await;
    let screen = Screen::of(&mut app, 80, 24);
    assert!(screen.contains("  ✓ glm-5.4 [compat] · default"));
    let (_, y) = screen.find("→ ");
    assert_ne!(y, screen.find("✓ ").1);
    type_text(&mut app, "zzz").await;
    let screen = Screen::of(&mut app, 80, 24);
    assert!(screen.contains("> zzz") && screen.contains("  No matching models"));
}

#[test]
fn the_session_picker_keeps_the_selection_in_view() {
    let sessions = (0..30)
        .map(|index| SessionSummary {
            path: format!("/tmp/{index}.jsonl").into(),
            id: format!("{index:08x}"),
            cwd: "/tmp/workspace".into(),
            name: Some(format!("session-{index:02}")),
            first_message: "message".into(),
            search_text: String::new(),
            message_count: index,
            modified: SystemTime::now() - Duration::from_secs(7_200),
        })
        .collect();
    let mut picker = SessionPicker::new(sessions, false);
    picker.selected = 20;
    let mut app = marked();
    app.dialog = Some(Dialog::Sessions(picker));
    let screen = Screen::of(&mut app, 80, 24);
    assert!(screen.contains("Resume Session (Current Folder)"));
    assert!(screen.contains("› session-20"));
    assert!(screen.rows().iter().any(|row| row.ends_with("20 2h")));
    assert!(!screen.contains("session-05") && screen.contains("  (21/30)"));
}

#[tokio::test]
async fn a_long_conversation_scrolls_to_both_ends() {
    let mut app = marked();
    let lines: Vec<String> = (0..100).map(|line| format!("第 {line:03} 行")).collect();
    app.transcript.push(Item::User(lines.join("\n")));
    app.transcript.push(Item::Turn(TurnSummary {
        outcome: "Done".into(),
        ended_at: "12:00:00".into(),
        took: Some(Duration::from_millis(1_300)),
        total_tokens: 42_000,
        rounds: 4,
    }));
    let screen = Screen::of(&mut app, 80, 24);
    assert!(screen.contains(" ● Done · 1.3s · 12:00:00 · 42k tokens · 4 rounds"));
    assert_eq!(screen.cell("● Done").fg, color(&app, Token::Success));
    assert!(screen.contains("第 099 行") && !screen.contains("第 000 行"));

    test_support::chord(
        &mut app,
        crossterm::event::KeyModifiers::CONTROL,
        KeyCode::Home,
    )
    .await;
    let screen = Screen::of(&mut app, 80, 24);
    assert!(screen.contains("第 000 行") && screen.contains("↓ Jump to latest message · Ctrl+End"));
    // 色带铺满整行。
    assert_eq!(
        screen.cell("第 000 行").bg,
        color(&app, Token::UserMessageBg)
    );
    assert_eq!(screen.at(79, 1).bg, color(&app, Token::UserMessageBg));
}

/// 真彩色的主题，光才画得出来。
fn colorful(reduced: bool) -> App {
    let color = |level| Rgb {
        r: level,
        g: level,
        b: level,
    };
    let mut app = test_support::app();
    app.theme = Theme::system(&Display {
        colors: TerminalColors {
            foreground: Some(color(230)),
            background: Some(color(20)),
            palette: None,
        },
        true_color: true,
        dark_hint: None,
    });
    app.motion.reduced = reduced;
    app
}

/// 一行里被光照亮的字。
fn lit(app: &mut App, needle: &str, base: Token) -> String {
    let screen = Screen::of(app, 80, 24);
    let (_, row) = screen.find(needle);
    let base = [base, Token::Muted, Token::Dim, Token::Success, Token::Error]
        .map(|token| app.theme.color(token));
    (3..60)
        .map(|column| screen.at(column, row))
        .filter(|cell| cell.symbol() != " " && !base.contains(&cell.fg))
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}

fn entry_of_a_finished_turn() -> AgentEvent {
    let payload = ahx_core::EntryPayload::TurnStatus {
        outcome: "Done".into(),
        ended_at: "2026-06-01 12:00:00 +00:00".into(),
        duration_ms: 65_000,
        total_tokens: 0,
        rounds: 1,
    };
    AgentEvent::EntryAppended {
        entry: test_support::entry("done", None, payload),
    }
}

/// 执行中的一步左边转圈，光在字上走；一轮结束时收起来的那一行扫一次光，然后安静下来。
#[test]
fn light_follows_the_work_and_then_goes_out() {
    let start = |reduced: bool| {
        let mut app = colorful(reduced);
        app.busy = true;
        app.apply_event(AgentEvent::MessageAdded {
            message: user("做事"),
        });
        app.apply_event(AgentEvent::ToolCallStarted {
            call_id: "one".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"command": "cargo test --workspace"}),
        });
        app
    };
    let mut app = start(false);
    let mut seen = Vec::new();
    for step in 0..4 {
        app.motion.now = Duration::from_millis(500 + step * 300);
        seen.push(lit(&mut app, "$ cargo", Token::Muted));
        let screen = Screen::of(&mut app, 80, 24);
        let (_, row) = screen.find("$ cargo");
        assert_eq!(screen.at(1, row).symbol(), app.motion.spinner());
    }
    seen.dedup();
    assert!(seen.len() == 4 && app.glowing(), "光没有动：{seen:?}");

    app.apply_event(AgentEvent::ToolCallFinished {
        call_id: "one".into(),
        message: test_support::tool_result("one", "bash", "ok", false),
        duration_ms: 5,
        cancelled: false,
    });
    let screen = Screen::of(&mut app, 80, 24);
    let (_, row) = screen.find("$ cargo");
    assert_eq!(screen.at(1, row).symbol(), "│");
    assert_eq!(lit(&mut app, "$ cargo", Token::Muted), "");

    let ended = app.motion.now;
    app.apply_event(entry_of_a_finished_turn());
    app.busy = false;
    app.motion.now = ended + Duration::from_millis(400);
    assert_ne!(lit(&mut app, "Completed in 1m 5s", Token::Muted), "");
    assert!(app.animating());
    app.motion.now = ended + Duration::from_secs(1);
    assert_eq!(lit(&mut app, "Completed in 1m 5s", Token::Muted), "");
    assert!(!app.animating());

    // 下一轮只是答一句话：结束时不再扫上一轮收起的那一行。
    app.apply_event(AgentEvent::MessageAdded {
        message: user("谢谢"),
    });
    app.apply_event(AgentEvent::TextDelta("不客气。".into()));
    app.apply_event(entry_of_a_finished_turn());
    app.motion.now += Duration::from_millis(400);
    assert_eq!(lit(&mut app, "Completed in 1m 5s", Token::Muted), "");

    // 关掉动画：转圈换成一个点，没有光。
    let mut still = start(true);
    still.motion.now = Duration::from_secs(1);
    assert_eq!(lit(&mut still, "$ cargo", Token::Muted), "");
    assert!(Screen::of(&mut still, 80, 24).contains(" ● $ cargo"));
    assert!(!still.glowing());
}

#[test]
fn without_motion_frames_do_not_change_while_idle() {
    let mut app = marked();
    app.transcript.push(Item::Reply("内容".into()));
    let first = Screen::of(&mut app, 80, 24).text();
    app.motion.now += Duration::from_secs(10);
    assert_eq!(Screen::of(&mut app, 80, 24).text(), first);
}

#[test]
fn startup_questions_show_the_context_and_the_choices() {
    let theme = Theme::markers();
    let question = trust::Question {
        title: "Project trust".into(),
        details: vec!["/work/repo".into(), "  .ahx/SYSTEM.md".into()],
        choices: vec!["Trust".into(), "Do not trust".into()],
    };
    for (width, height) in SIZES {
        let screen = Screen::draw(width, height, |frame| {
            trust::draw(frame, &question, 1, &theme);
        });
        if height >= 6 {
            assert!(screen.contains(" → Do not trust"), "{}", screen.text());
        }
        if height >= 12 {
            assert!(screen.contains(" Project trust") && screen.contains(".ahx/SYSTEM.md"));
        }
    }
}
