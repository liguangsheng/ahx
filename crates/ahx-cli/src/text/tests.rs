//! 与 Pi 的排版结果逐字比较，样本由 `scripts/pi_ui_fixtures.mjs` 生成。

use super::*;
use crate::{
    test_support::{describe, fixture_lines},
    theme::{Theme, Token},
};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use serde_json::Value;

#[test]
fn wraps_like_pi() {
    let cases: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/pi_wrap.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let text = case["text"].as_str().unwrap();
        let width = usize::try_from(case["width"].as_u64().unwrap()).unwrap();
        let rows: Vec<String> = wrap(&Line::from(text), width)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(serde_json::json!(rows), case["lines"], "{text:?} @ {width}");
    }
}

#[test]
fn wrapping_keeps_styles() {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let line = Line::from(vec![Span::raw("aa "), Span::styled("bb cc", bold)]);
    assert_eq!(
        wrap(&line, 5),
        [
            Line::from(vec![Span::raw("aa "), Span::styled("bb", bold)]),
            Line::from(Span::styled("cc", bold)),
        ]
    );
}

#[test]
fn truncates_to_width() {
    for (text, limit, expected) in [
        ("short", 5, "short"),
        ("too long", 6, "too..."),
        ("中文标题", 6, "中..."),
        ("abc", 2, "ab"),
    ] {
        let ellipsis = if limit > 3 { "..." } else { "" };
        let result = truncate(&Line::from(text), limit, ellipsis);
        assert_eq!(result.to_string(), expected, "{text}");
    }
}

#[test]
fn markdown_matches_pi() {
    let theme = Theme::markers();
    let cases: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/pi_markdown.json")).unwrap();
    let mut failures = Vec::new();
    for case in cases.as_array().unwrap() {
        let format = match case["style"].as_str().unwrap() {
            "user" => Format {
                text: theme.fg(Token::UserMessageText),
                ..Format::LITERAL
            },
            "thinking" => Format {
                text: theme.fg(Token::ThinkingText).add_modifier(Modifier::ITALIC),
                ..Format::MARKED
            },
            _ => Format::MARKED,
        };
        let width = usize::try_from(case["width"].as_u64().unwrap()).unwrap();
        let text = case["text"].as_str().unwrap();
        let ours = Markdown::default().render(text, width, format, &theme);
        if let Some(difference) = first_difference(&ours, &case["lines"]) {
            failures.push(format!(
                "{} / {} / {width}\n{difference}",
                case["name"], case["style"]
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// 默认不显示记号：代码块铺底色，标题没有 `###`，列表用圆点。
#[test]
fn markdown_hides_its_marks() {
    let theme = Theme::markers();
    let text =
        "### 标题\n\n- 一\n  - 二\n1. 三\n\n```rust\nlet a = 1;\n\nb\n```\n\n```\nplain\n```";
    let rows = Markdown::default().render(text, 40, Format::default(), &theme);
    let band = theme.bg(Token::ToolPendingBg).bg;
    let shown: Vec<(String, bool)> = rows
        .iter()
        .map(|row| (row.to_string(), row.style.bg == band))
        .collect();
    let expected = [
        ("标题", false),
        ("", false),
        ("• 一", false),
        ("    • 二", false),
        ("1. 三", false),
        ("", false),
        ("rust", true),
        ("let a = 1;", true),
        ("", true),
        ("b", true),
        ("", false),
        ("plain", true),
    ];
    assert_eq!(shown, expected.map(|(text, code)| (text.to_owned(), code)));

    // 窄窗口里代码折行，底色跟着折出来的行。
    let rows = Markdown::default().render("```\none two three\n```", 8, Format::default(), &theme);
    assert!(rows.len() == 2 && rows.iter().all(|row| row.style.bg == band));
}

#[test]
fn diffs_match_pi() {
    let theme = Theme::markers();
    let cases: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/pi_diff.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let ours = render_diff(case["diff"].as_str().unwrap(), usize::MAX, &theme);
        if let Some(difference) = first_difference(&ours, &case["lines"]) {
            panic!("{}\n{difference}", case["diff"]);
        }
    }
}

/// 折出来的行对齐到行号后面，行号那一列只有行号。
#[test]
fn a_wrapped_diff_keeps_its_line_numbers_apart() {
    let theme = Theme::markers();
    let diff = "  9 let short = 1;\n-10     let name = old_value.trim();\n+10     let name = 新的值.trim();";
    let rows = |width| -> Vec<String> {
        let rows = render_diff(diff, width, &theme);
        rows.iter().map(ToString::to_string).collect()
    };
    assert_eq!(
        rows(20),
        [
            "  9 let short = 1;",
            "-10     let name =",
            "    old_value.trim()",
            "    ;",
            "+10     let name =",
            "    新的值.trim();",
        ]
    );
    assert_eq!(rows(7)[..3], ["  9 let", "short =", "1;"], "太窄时不缩进");

    // 折开后颜色不变，对齐的空白不上色。
    let wrapped = render_diff(diff, 20, &theme);
    let run = |text: &str, style: &str| (text.to_owned(), style.to_owned());
    assert_eq!(
        describe(&wrapped[2]),
        [
            run("    ", ""),
            run("old_value", "toolDiffRemoved|r"),
            run(".trim()", "toolDiffRemoved")
        ]
    );
}

/// 很长的一行整个换掉时，不逐词比较：几万个词要比好几秒。
#[test]
fn a_rewritten_long_line_is_not_marked_word_by_word() {
    let theme = Theme::markers();
    let words = |name: &str| {
        (0..40_000)
            .map(|n| format!("{name}{n} "))
            .collect::<String>()
    };
    let diff = format!("-1 {}\n+1 {}", words("old"), words("new"));
    let started = std::time::Instant::now();
    let rows = render_diff(&diff, usize::MAX, &theme);
    assert!(started.elapsed().as_secs() < 5);
    let styles: Vec<_> = rows.iter().map(|row| describe(row)[0].1.clone()).collect();
    assert_eq!(styles, ["toolDiffRemoved", "toolDiffAdded"]);
}

fn first_difference(ours: &[Line<'_>], theirs: &Value) -> Option<String> {
    let ours: Vec<_> = ours.iter().map(describe).collect();
    let mut theirs = fixture_lines(theirs);
    // Pi 给末尾的链接定义留了一个空行，这里不留。
    while theirs.last().is_some_and(Vec::is_empty) {
        theirs.pop();
    }
    let row = (0..ours.len().max(theirs.len())).find(|row| ours.get(*row) != theirs.get(*row))?;
    Some(format!(
        "  row {row}\n  ahx {:?}\n  pi  {:?}",
        ours.get(row),
        theirs.get(row)
    ))
}

#[test]
fn wrapping_anywhere_loses_nothing() {
    let rows = |text: &str, limit| -> Vec<String> {
        let rows = wrap::wrap_anywhere(&Line::raw(text), limit);
        rows.iter().map(ToString::to_string).collect()
    };
    assert_eq!(rows("", 4), [""]);
    assert_eq!(rows("abcd", 4), ["abcd"]);
    assert_eq!(rows("ab  cd  ", 3), ["ab ", " cd", "  "]);
    // 汉字放不下半个；窗口比一个字还窄时也不会停在原地。
    assert_eq!(rows("a汉字", 3), ["a汉", "字"]);
    assert_eq!(rows("汉字", 1), ["汉", "字"]);
}
