//! 整屏画出来的样子。对话流里每种内容的画法另在 `transcript/tests.rs` 里检查。

use super::{composer::format_elapsed, dialogs::adds_words, format_tokens, trust};
use crate::{
    app::{
        App, Dialog, SessionPicker,
        tree::{Rows, TreeMode, TreePicker},
    },
    test_support::{self, Screen, chain, ctrl, press, reply, submit, type_text, user},
    theme::{Display, Rgb, TerminalColors, Theme, Token},
    transcript::{Header, Item, TurnSummary},
};
use ahx_core::EntryLog;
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
    app.main.context_usage = ContextUsage {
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
        let entries = chain((0..40).map(|index| user(&format!("消息 {index}"))));
        for entry in &entries {
            app.log.append(entry);
        }
        app.main.show_entries(&entries);
        if keys.len() > 1 {
            submit(&mut app, keys).await;
        } else {
            type_text(&mut app, keys).await;
        }
        app.main.busy = true;
        app.main.queued_messages.steering = vec!["排队的消息".into()];
        for (width, height) in SIZES {
            let screen = Screen::of(&mut app, width, height);
            if width >= 40 && app.main.dialog.is_none() {
                let rows = screen.rows();
                let count = |is: fn(&&String) -> bool| rows.iter().filter(is).count();
                let upper = count(|row| row.starts_with(" ● ") && row.contains("s ──"));
                let ruler = count(|row| row.ends_with("─ 128k"));
                let lines = (upper, ruler);
                assert_eq!(lines, (1, 1), "{width}x{height} {keys}\n{}", screen.text());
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
    app.main.header = Some(Header {
        context: vec!["~/.ahx/AGENTS.md".into(), "AGENTS.md".into()],
        skills: vec!["review".into()],
        roles: Vec::new(),
        tools: vec!["read".into(), "bash".into(), "todo".into()],
        plugins: Vec::new(),
    });
    app.main.show_entries(&[]);
    assert!(!Screen::of(&mut app, 100, 40).contains("Plugins"));

    let header = app.main.header.as_mut().unwrap();
    header.plugins.push("todo v0.1.0".into());
    app.main.show_entries(&[]);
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
fn the_upper_line_carries_the_time_and_the_session_name() {
    let mut app = marked();
    app.session_name = Some("重构".into());
    let idle = Screen::of(&mut app, 60, 20);
    let (_, upper) = idle.find("重构");
    let row = |screen: &Screen| screen.rows()[upper as usize].clone();
    assert_eq!(row(&idle), format!(" {} 重构", "─".repeat(53)));
    assert_eq!(idle.at(1, upper).fg, color(&app, Token::ScrollbarTrack));

    app.apply_event(AgentEvent::CompactionStarted {
        reason: ahx_core::CompactionReason::Manual,
    });
    app.motion.now += Duration::from_millis(2_300);
    let compacting = row(&Screen::of(&mut app, 60, 20));
    assert!(
        compacting.starts_with(" ● Compacting · 2.3s ──") && compacting.ends_with("── 重构"),
        "{compacting}"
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
        asked: Vec::new(),
        entries: Vec::new(),
    });
    let retrying = Screen::of(&mut app, 60, 20);
    assert!(row(&retrying).starts_with(" ● Retry 2/100 in 9s · 2.3s ──"));
    assert_eq!(retrying.cell("Retry").fg, color(&app, Token::Warning));

    // 平常只有转圈和用时；会话名太长时截短，线至少留几列。
    app.apply_event(AgentEvent::RetryFinished {
        success: true,
        attempt: 2,
        final_error: None,
    });
    app.session_name = Some("很长的会话名".repeat(9));
    let working = row(&Screen::of(&mut app, 60, 20));
    assert!(
        working.starts_with(" ● 2.3s ──────") && working.ends_with('…'),
        "{working}"
    );
}

#[tokio::test]
async fn the_editor_grows_scrolls_and_marks_shell_commands() {
    let mut app = marked();
    app.main.thinking_level = ahx_host::ThinkingLevel::High;
    type_text(&mut app, "ls").await;
    let screen = Screen::of(&mut app, 60, 20);
    assert_eq!(screen.cell("› ls").fg, color(&app, Token::ThinkingHigh));

    // `!` 画在提示符的位置，正文仍从第 3 列开始。
    press(&mut app, KeyCode::Home).await;
    type_text(&mut app, "!").await;
    let screen = Screen::of(&mut app, 60, 20);
    let (x, y) = screen.find("! ls");
    assert_eq!((x, app.cursor), (1, Some((3, y))));
    assert_eq!(screen.cell("! ls").fg, color(&app, Token::BashMode));
    press(&mut app, KeyCode::Home).await;
    Screen::of(&mut app, 60, 20);
    assert_eq!(app.cursor, Some((1, y)), "光标可以停在 `!` 前面");
    type_text(&mut app, "!").await;
    assert_eq!(Screen::of(&mut app, 60, 20).find("!! ls").0, 0);

    let lines: Vec<_> = (0..20).map(|n| format!("第{n}行")).collect();
    app.main.editor.set_text(&lines.join("\n"));
    let screen = Screen::of(&mut app, 60, 20);
    assert!(screen.contains("── ↑ 14 more ──"), "{}", screen.text());
    assert!(screen.contains("第19行") && !screen.contains("第13行"));
    for _ in 0..19 {
        press(&mut app, KeyCode::Up).await;
    }
    let screen = Screen::of(&mut app, 60, 20);
    assert!(screen.contains("── ↓ 14 more ── 128k"), "{}", screen.text());
}

#[test]
fn queued_messages_sit_right_above_the_editor() {
    let mut app = marked();
    app.plugin_views = vec![panel(None, &[("计划", Role::Plain)])];
    app.main.queued_messages.steering = vec!["adjust\nanswer".into()];
    app.main.queued_messages.follow_up = vec!["add tests ".repeat(9)];
    let screen = Screen::of(&mut app, 60, 24);
    let (_, y) = screen.find("adjust answer");
    let rows = &screen.rows()[y as usize - 1..];
    assert_eq!(rows[0], " 计划");
    assert_eq!(
        rows[1],
        format!(" ↳ adjust answer{}steering", " ".repeat(35))
    );
    assert!(rows[2].starts_with(" ↳ add tests add") && rows[2].ends_with("…  follow-up"));
    assert!(rows[3].starts_with(" ──"), "{}", screen.text());
    assert_eq!(screen.cell("adjust").fg, color(&app, Token::Muted));
}

/// 下边线是刻度尺：粗的一段是已用的，右端是窗口大小。
#[test]
fn the_lower_line_measures_the_context() {
    let mut app = marked();
    let ruler = |app: &mut App| Screen::of(app, 60, 24).rows()[22].clone();
    let expected = |thick: usize, used: &str, thin: usize| {
        format!(" {} {used} {} 128k", "━".repeat(thick), "─".repeat(thin))
    };
    usage(&mut app, 32_000, false);
    assert_eq!(ruler(&mut app), expected(13, "32k", 35));
    usage(&mut app, 100, false);
    assert_eq!(ruler(&mut app), expected(1, "100", 47), "用了一点也画一列");
    usage(&mut app, 127_000, false);
    assert_eq!(ruler(&mut app), expected(47, "127k", 0));
    // 刚压缩完，下一次回复之前不知道占用多少。
    usage(&mut app, 32_000, true);
    assert_eq!(ruler(&mut app), expected(0, "?", 50));

    for (percent, token) in [
        (70, None),
        (71, Some(Token::Warning)),
        (90, Some(Token::Warning)),
        (91, Some(Token::Error)),
    ] {
        usage(&mut app, 1_280 * percent, false);
        let screen = Screen::of(&mut app, 100, 24);
        let label = format_tokens(1_280 * percent);
        let colors = [screen.cell("━").fg, screen.cell(&format!("{label} ─")).fg];
        let calm = [Token::Dim, Token::Muted];
        let expected = token.map_or(calm, |token| [token, token]);
        assert_eq!(
            colors,
            expected.map(|token| color(&app, token)),
            "{percent}%"
        );
    }
}

/// 占用变化时刻度尺滑过去，新增的一段先亮后暗，之后不再重画。
#[test]
fn the_ruler_slides_to_the_new_length() {
    let mut app = colorful(false);
    let thick = |app: &mut App| {
        let row = Screen::of(app, 60, 24).rows()[22].clone();
        row.chars().filter(|c| *c == '━').count()
    };
    usage(&mut app, 12_800, false);
    let before = thick(&mut app);
    assert!(!app.animating(), "第一次画时直接到位");
    usage(&mut app, 102_400, false);
    assert_eq!(thick(&mut app), before);
    assert!(app.animating() && app.glowing());
    app.motion.now += Duration::from_millis(200);
    let midway = thick(&mut app);
    app.motion.now += Duration::from_millis(400);
    let settled = thick(&mut app);
    assert!(
        before < midway && midway < settled,
        "{before} {midway} {settled}"
    );
    let screen = Screen::of(&mut app, 60, 24);
    let (x, y) = screen.find(" 102k");
    assert_ne!(screen.at(x - 1, y).fg, screen.at(1, y).fg, "末尾还亮着");
    app.motion.now += Duration::from_secs(1);
    let screen = Screen::of(&mut app, 60, 24);
    assert_eq!(screen.at(x - 1, y).fg, screen.at(1, y).fg);
    assert!(!app.animating());
}

/// 固定一行，放不下时依次去掉插件标签、费用，再从头部省略路径。
#[test]
fn the_status_line_gives_way_from_the_least_important() {
    let mut app = marked();
    let line = |app: &mut App, width: u16| Screen::of(app, width, 24).rows().pop().unwrap();
    let spread = |width: usize, left: &str, right: &str| {
        let between = width - 4 - left.len() - right.chars().count();
        format!("   {left}{}{right}", " ".repeat(between))
    };
    assert_eq!(
        line(&mut app, 80),
        spread(80, "test-model", "/workspace/ahx")
    );

    app.main.thinking_level = ahx_host::ThinkingLevel::Max;
    app.spending.cost = 0.154;
    app.plugin_views = vec![panel(Some("BG 2"), &[])];
    for (width, left, right) in [
        (51, "test-model  max   $0.15   BG 2", "/workspace/ahx"),
        (50, "test-model  max   $0.15", "/workspace/ahx"),
        (43, "test-model  max", "/workspace/ahx"),
        (35, "test-model  max", "…/ahx"),
    ] {
        assert_eq!(line(&mut app, width as u16), spread(width, left, right));
    }
    assert_eq!(line(&mut app, 24), "   test-model  max");

    app.git.show(crate::git::GitStatus {
        branch: Some("main".into()),
        changed: 3,
    });
    assert!(line(&mut app, 80).ends_with("/workspace/ahx  main ±3"));
    let screen = Screen::of(&mut app, 80, 24);
    assert_eq!(screen.cell("max").fg, color(&app, Token::ThinkingMax));
    assert_eq!(screen.cell("±3").fg, color(&app, Token::Warning));
    // 路径省略到放不下时只留分支。
    assert!(line(&mut app, 36).ends_with("…/ahx  main ±3"));
    assert!(line(&mut app, 31).ends_with("max     main ±3"));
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
    // 很矮的终端里输入框和状态栏仍然完整。
    let rows = Screen::of(&mut app, 60, 8).rows();
    assert!(
        rows[4].starts_with(" ──") && rows[6].ends_with("── 128k"),
        "{rows:?}"
    );
    assert!(rows[7].starts_with("   test-model"), "{rows:?}");
}

fn tree(entries: Vec<ahx_core::Entry>) -> App {
    let mut app = marked();
    let leaf = entries.last().map(|entry| entry.id.clone());
    let mut rows = Rows::default();
    for entry in &entries {
        rows.push(entry);
    }
    app.main.dialog = Some(Dialog::Tree(TreePicker::new(
        rows,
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

/// 会话树里的条目，一条一行。
fn tree_rows(app: &mut App) -> Vec<String> {
    let rows = Screen::of(app, 100, 40).rows();
    let search = rows.iter().position(|row| row.contains("Type to search:"));
    let list = rows.into_iter().skip(search.unwrap() + 3);
    list.take_while(|row| !row.is_empty()).collect()
}

/// 在 `after` 后面说一轮，一问一答，最后是平时不显示的状态记录；编号依次是 `甲`、`甲答`、`甲完`。
fn turn(entries: &mut Vec<ahx_core::Entry>, after: Option<&str>, name: &str) {
    use ahx_core::EntryPayload::{Message, TurnStatus};
    let (answer, end) = (format!("{name}答"), format!("{name}完"));
    let status = TurnStatus {
        outcome: "Done".into(),
        ended_at: "12:00".into(),
        duration_ms: 0,
        total_tokens: 0,
        rounds: 1,
    };
    entries.extend([
        test_support::entry(name, after, Message(user(&format!("问{name}")))),
        test_support::entry(&answer, Some(name), Message(reply(&format!("答{name}")))),
        test_support::entry(&end, Some(&answer), status),
    ]);
}

#[tokio::test]
async fn going_back_and_forth_keeps_each_branch_together() {
    // 说完甲，回到第一轮的回答另起乙，再回到甲的回答接着说。
    let mut entries = Vec::new();
    turn(&mut entries, None, "一");
    turn(&mut entries, Some("一完"), "甲");
    turn(&mut entries, Some("一答"), "乙");
    turn(&mut entries, Some("甲答"), "甲二");
    let mut app = tree(entries);
    assert_eq!(
        tree_rows(&mut app),
        [
            "  • user: 问一",
            "  • assistant: 答一",
            "  ├─ • user: 问甲",
            "  │  • assistant: 答甲",
            "  │  • user: 问甲二",
            "› │  • assistant: 答甲二",
            "  └─ user: 问乙",
            "     assistant: 答乙",
        ]
    );

    // 连线只看显示出来的条目：状态记录也列出来时，它才算一支。
    ctrl(&mut app, 'a').await;
    assert_eq!(
        tree_rows(&mut app),
        [
            "  • user: 问一",
            "  • assistant: 答一",
            "  ├─ • [turn: Done · 12:00]",
            "  │  • user: 问甲",
            "  │  • assistant: 答甲",
            "  │  ├─ [turn: Done · 12:00]",
            "  │  └─ • user: 问甲二",
            "  │     • assistant: 答甲二",
            "› │     • [turn: Done · 12:00]",
            "  └─ user: 问乙",
            "     assistant: 答乙",
            "     [turn: Done · 12:00]",
        ]
    );
    ctrl(&mut app, 'u').await;
    assert_eq!(
        tree_rows(&mut app),
        [
            "  • user: 问一",
            "  ├─ • user: 问甲",
            "› │  • user: 问甲二",
            "  └─ user: 问乙",
        ]
    );
    // 搜出来的都在一条线上，就没有分叉。
    type_text(&mut app, "甲").await;
    assert_eq!(tree_rows(&mut app), ["  • user: 问甲", "› • user: 问甲二"]);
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
    let ruler = rows.iter().rposition(|row| row.ends_with(" 128k")).unwrap();
    assert_eq!(rows[ruler + 1], " › glm-5.4          compat");
    assert!(rows.contains(&"   claude-opus-5-5  messages".to_owned()));
    assert_eq!(screen.cell("glm-5.4").fg, color(&app, Token::Text));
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

#[tokio::test]
async fn the_model_picker_shows_the_alias_when_an_id_is_repeated() {
    let settings = r#"{"providers": {"gateway": {
        "baseUrl": "http://gateway.invalid/v1",
        "models": {
            "sol": {"model": "gpt-sol", "name": "GPT Sol", "api": "openai-responses"},
            "sol-chat": {"model": "gpt-sol", "name": "GPT Sol"},
            "luna": {"model": "gpt-luna"}
        }
    }}}"#;
    let mut app = marked();
    app.catalog = test_support::catalog_from_settings(settings).await;
    submit(&mut app, "/model").await;
    let rows = Screen::of(&mut app, 80, 24).rows();
    let listed: Vec<&str> = rows
        .iter()
        .filter(|row| row.contains("[gateway]"))
        .map(|row| row.trim_start_matches(['→', ' ']))
        .collect();
    assert_eq!(
        listed,
        [
            "gpt-luna [gateway]",
            "sol (GPT Sol) [gateway]",
            "sol-chat (GPT Sol) [gateway]",
        ]
    );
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
    app.main.dialog = Some(Dialog::Sessions(picker));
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
    app.main.transcript.push(Item::User(lines.join("\n")));
    app.main.transcript.push(Item::Turn(TurnSummary {
        outcome: "Done".into(),
        ended_at: "12:00:00".into(),
        took: Some(Duration::from_millis(1_300)),
        total_tokens: 42_000,
        rounds: 4,
        ..TurnSummary::default()
    }));
    let screen = Screen::of(&mut app, 80, 24);
    assert!(screen.contains(" ● Completed in 1.3s · 12:00:00 · 42k tokens · 4 rounds"));
    assert_eq!(screen.cell("● Completed").fg, color(&app, Token::Success));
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

/// 执行中的一步左边转圈，光在字上走；一轮结束时结尾那一行扫一次光，然后安静下来。
#[test]
fn light_follows_the_work_and_then_goes_out() {
    let start = |reduced: bool| {
        let mut app = colorful(reduced);
        app.main.busy = true;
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
    app.main.busy = false;
    app.motion.now = ended + Duration::from_millis(400);
    assert_ne!(lit(&mut app, "Completed in 1m 5s", Token::Muted), "");
    assert!(app.animating());
    app.motion.now = ended + Duration::from_secs(1);
    assert_eq!(lit(&mut app, "Completed in 1m 5s", Token::Muted), "");
    assert!(!app.animating());

    // 下一轮结束时只扫它自己的结尾，不再扫上一轮的。
    app.apply_event(AgentEvent::MessageAdded {
        message: user("谢谢"),
    });
    app.apply_event(AgentEvent::TextDelta("不客气。".into()));
    app.apply_event(entry_of_a_finished_turn());
    app.motion.now += Duration::from_millis(400);
    assert!(app.glowing());
    assert_eq!(lit(&mut app, "Completed in 1m 5s", Token::Muted), "");

    // 关掉动画：转圈换成一个点，没有光。
    let mut still = start(true);
    still.motion.now = Duration::from_secs(1);
    assert_eq!(lit(&mut still, "$ cargo", Token::Muted), "");
    assert!(Screen::of(&mut still, 80, 24).contains(" ● $ cargo"));
    assert!(!still.glowing());
}

/// 上边线里变了颜色的列。
fn bright(app: &mut App) -> Vec<u16> {
    let screen = Screen::of(app, 80, 24);
    let rule = app.theme.rule();
    let y = screen.find("s ──").1;
    let lit = |x: &u16| {
        let cell = screen.at(*x, y);
        cell.symbol() == "─" && (Some(cell.fg), cell.modifier) != (rule.fg, rule.add_modifier)
    };
    (0..80).filter(lit).collect()
}

/// 做事时光沿着上边线流过；做完时整条线亮一下再暗下去。
#[test]
fn light_flows_along_the_upper_line_while_working() {
    for true_color in [true, false] {
        let mut app = colorful(false);
        if !true_color {
            app.theme = Theme::system(&Display::default());
        }
        app.apply_event(AgentEvent::CompactionStarted {
            reason: ahx_core::CompactionReason::Manual,
        });
        let start = app.motion.now;
        let mut at = |milliseconds| {
            app.motion.now = start + Duration::from_millis(milliseconds);
            assert!(app.glowing());
            bright(&mut app)
        };
        let (early, late) = (at(800), at(1_600));
        assert!(
            !early.is_empty() && early.last() < late.last(),
            "{early:?} {late:?}"
        );
        assert!(early.first() < late.first(), "{early:?} {late:?}");
        assert_eq!(at(800 + 2_400), early, "一遍遍流过");
    }

    // 等着重试时没有在做事，光停下来。
    let mut app = colorful(false);
    app.apply_event(AgentEvent::RetryStarted {
        attempt: 1,
        max_attempts: 3,
        delay_ms: 9_000,
        error_message: "HTTP 503".into(),
    });
    app.motion.now += Duration::from_millis(1_000);
    assert!(bright(&mut app).is_empty());

    let mut still = colorful(true);
    still.main.busy = true;
    still.motion.now += Duration::from_millis(1_000);
    assert!(bright(&mut still).is_empty());
    assert!(!still.glowing());
}

#[test]
fn the_upper_line_fades_out_after_the_work() {
    let mut app = colorful(false);
    app.apply_event(AgentEvent::MessageAdded {
        message: user("做事"),
    });
    app.apply_event(entry_of_a_finished_turn());
    app.main.busy = false;
    let ended = app.motion.now;
    let mut line = |milliseconds| {
        app.motion.now = ended + Duration::from_millis(milliseconds);
        Screen::of(&mut app, 80, 24).at(40, 20).clone()
    };
    assert_eq!(line(0).symbol(), "─");
    let colors = [100, 500, 1_000].map(|milliseconds| line(milliseconds).fg);
    assert!(colors[0] != colors[1] && colors[1] != colors[2]);
    assert_eq!(colors[2], app.theme.color(Token::ScrollbarTrack));
    assert!(!app.animating());
}

#[test]
fn without_motion_frames_do_not_change_while_idle() {
    let mut app = marked();
    app.main.transcript.push(Item::Reply("内容".into()));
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
