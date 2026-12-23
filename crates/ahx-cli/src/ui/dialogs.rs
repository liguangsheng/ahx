//! 选择器：占用输入框的位置，上下两条整宽横线，中间是标题、搜索框和列表。

use super::composer::with_cursor;
use crate::{
    app::{App, ModelPicker, PAGE, SessionPicker, ThinkingPicker, window},
    editor::Editor,
    text::{line_width, plain, truncate},
    theme::{Theme, Token},
};
use ahx_host::ThinkingLevel;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::time::Duration;

/// 选择器要画的行，以及搜索光标在第几行第几列。
pub(super) struct Panel {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) cursor: Option<(usize, usize)>,
}

pub(super) fn rule(width: usize, style: Style) -> Line<'static> {
    Line::styled("─".repeat(width), style)
}

fn count(selected: usize, total: usize, theme: &Theme) -> Line<'static> {
    Line::styled(
        format!("  ({}/{total})", if total == 0 { 0 } else { selected + 1 }),
        theme.fg(Token::Muted),
    )
}

/// `> 搜索词`，光标反色。
fn search_line(search: &mut Editor, width: usize, theme: &Theme) -> (Line<'static>, usize) {
    let view = search.view(width.saturating_sub(3).max(1), 1);
    let text = view.rows.first().cloned().unwrap_or_default();
    let mut line = with_cursor(&text, view.cursor.1, theme.fg(Token::Text));
    line.spans.insert(0, Span::raw("> "));
    let column = 2 + crate::text::width(&text[..view.cursor.1]);
    (line, column)
}

pub(super) fn model(picker: &mut ModelPicker, app: &Sources<'_>, width: usize) -> Panel {
    let theme = app.theme;
    let accent = theme.fg(Token::Accent);
    let muted = theme.fg(Token::Muted);
    let (search, column) = search_line(&mut picker.search, width, theme);
    let mut lines = vec![
        rule(width, theme.fg(Token::Border)),
        Line::default(),
        search,
        Line::default(),
    ];
    let total = picker.matches.len();
    let shown = window(picker.selected, total, PAGE);
    for index in shown.clone() {
        let id = picker.matches[index];
        let entry = &app.catalog.entries()[id];
        let label = app.catalog.label(id);
        let selected = index == picker.selected;
        let usable = entry.problem.is_none();
        let name = if selected {
            accent
        } else if usable {
            theme.fg(Token::Text)
        } else {
            theme.fg(Token::Dim)
        };
        let mut line = Line::from(vec![
            Span::styled(if selected { "→ " } else { "  " }, accent),
            Span::styled(
                if app.current_model == Some(id) {
                    "✓ "
                } else {
                    "  "
                },
                accent,
            ),
            Span::styled(plain(label), name),
        ]);
        if adds_words(&entry.name, label) {
            line.push_span(Span::styled(format!(" ({})", plain(&entry.name)), muted));
        }
        if !entry.provider.is_empty() {
            line.push_span(Span::styled(
                format!(" [{}]", plain(&entry.provider)),
                muted,
            ));
        }
        if app.catalog.is_default(id) {
            line.push_span(Span::styled(" · default", muted));
        }
        lines.push(truncate(&line, width, ""));
    }
    if shown.len() < total {
        lines.push(count(picker.selected, total, theme));
    }
    let problem = picker
        .matches
        .get(picker.selected)
        .and_then(|id| app.catalog.entries()[*id].problem.as_deref());
    if total == 0 {
        lines.push(Line::styled("  No matching models", muted));
    } else if let Some(problem) = problem {
        let line = Line::styled(format!("  {}", plain(problem)), theme.fg(Token::Warning));
        lines.extend([Line::default(), truncate(&line, width, "…")]);
    }
    lines.extend([Line::default(), rule(width, theme.fg(Token::Border))]);
    Panel {
        lines,
        cursor: Some((2, column)),
    }
}

/// 名字里有 ID 没有的词才值得显示。
/// 例如 `Claude Opus 5.6` 只是 `claude-opus-5-6` 换个写法，`Claude Opus 5.6 (公司网关)` 不是。
pub(super) fn adds_words(name: &str, id: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let known = words(id);
    let joined = known.concat();
    words(name).iter().any(|word| {
        // 单个字符只认整词，`mistral-small-2603` 里不算有 `6`。
        let single = word.chars().nth(1).is_none();
        !known.contains(word) && (single || !joined.contains(word.as_str()))
    })
}

/// 模型选择器要从 App 里取的内容；picker 本身另外借用。
pub(super) struct Sources<'a> {
    pub(super) theme: &'a Theme,
    pub(super) catalog: &'a ahx_host::ModelCatalog,
    pub(super) current_model: Option<usize>,
}

pub(super) fn thinking(picker: &ThinkingPicker, app: &App, width: usize) -> Panel {
    let theme = &app.theme;
    let mut lines = vec![
        rule(width, theme.fg(Token::Border)),
        Line::default(),
        Line::styled("Thinking Level", theme.fg(Token::Text)),
        Line::default(),
    ];
    for (index, level) in picker.levels.iter().enumerate() {
        let selected = index == picker.selected;
        let mark = if *level == app.main.thinking_level {
            "✓ "
        } else {
            "  "
        };
        let accent = theme.fg(Token::Accent);
        let (name, note) = if selected {
            (accent, accent)
        } else {
            (theme.fg(Token::Text), theme.fg(Token::Muted))
        };
        let arrow = if selected { "→ " } else { "  " };
        lines.push(Line::from(vec![
            Span::styled(format!("{arrow}{mark}{:<10}", level.as_str()), name),
            Span::styled(describe(*level), note),
        ]));
    }
    lines.extend([Line::default(), rule(width, theme.fg(Token::Border))]);
    Panel {
        lines,
        cursor: None,
    }
}

fn describe(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off => "No reasoning",
        ThinkingLevel::Minimal => "Very brief reasoning",
        ThinkingLevel::Low => "Light reasoning",
        ThinkingLevel::Medium => "Moderate reasoning",
        ThinkingLevel::High => "Deep reasoning",
        ThinkingLevel::XHigh => "Extra-high reasoning",
        ThinkingLevel::Max => "Maximum reasoning",
    }
}

pub(super) fn sessions(
    picker: &mut SessionPicker,
    theme: &Theme,
    current: Option<&std::path::Path>,
    width: usize,
    rows: usize,
) -> Panel {
    let accent = theme.fg(Token::Accent);
    let muted = theme.fg(Token::Muted);
    let (search, column) = search_line(&mut picker.search, width, theme);
    let (scope, here, all) = if picker.everywhere {
        ("All", muted, accent)
    } else {
        ("Current Folder", accent, muted)
    };
    let title = Span::styled(format!("Resume Session ({scope})"), theme.bold(Token::Text));
    let scopes = Line::from(vec![
        Span::styled(if picker.everywhere { "○ " } else { "◉ " }, here),
        Span::styled("Current Folder", here),
        Span::styled(" | ", muted),
        Span::styled(if picker.everywhere { "◉ " } else { "○ " }, all),
        Span::styled("All", all),
        Span::styled("  tab", theme.fg(Token::Dim)),
    ]);
    let mut lines = vec![
        rule(width, accent),
        Line::default(),
        spread(Line::from(title), scopes, width),
        Line::default(),
        search,
        Line::default(),
    ];

    let sessions = picker.visible();
    let shown = window(picker.selected, sessions.len(), rows);
    for index in shown.clone() {
        let session = sessions[index];
        let selected = index == picker.selected;
        let name = session.name.as_deref().filter(|name| !name.is_empty());
        let title = plain(name.unwrap_or(&session.first_message)).replace('\n', " ");
        let mut style = if Some(session.path.as_path()) == current {
            accent
        } else if name.is_some() {
            theme.fg(Token::Warning)
        } else {
            theme.fg(Token::Text)
        };
        if selected {
            style = style.add_modifier(Modifier::BOLD);
        }
        let age = age(session.modified.elapsed().unwrap_or_default());
        let mut right = format!("{} {age}", session.message_count);
        if picker.everywhere {
            right = format!("{}  {right}", plain(&session.cwd));
        }
        let right = Line::styled(right, theme.fg(Token::Dim));
        let room = width.saturating_sub(line_width(&right) + 4);
        let mut left = truncate(&Line::from(Span::styled(title, style)), room, "…");
        left.spans
            .insert(0, Span::styled(if selected { "› " } else { "  " }, accent));
        let mut line = spread(left, right, width);
        if selected {
            line = line.style(theme.bg(Token::SelectedBg));
        }
        lines.push(line);
    }
    if sessions.is_empty() {
        lines.push(Line::styled("  No sessions found", muted));
    } else if shown.len() < sessions.len() {
        lines.push(count(picker.selected, sessions.len(), theme));
    }
    lines.extend([Line::default(), rule(width, accent)]);
    Panel {
        lines,
        cursor: Some((4, column)),
    }
}

/// 左右两段分别靠边，放不下时去掉右边。
fn spread(mut left: Line<'static>, right: Line<'static>, width: usize) -> Line<'static> {
    let used = line_width(&left) + line_width(&right);
    if used < width {
        left.push_span(" ".repeat(width - used));
        left.spans.extend(
            right
                .spans
                .into_iter()
                .map(|span| Span::styled(span.content, right.style.patch(span.style))),
        );
    }
    left
}

/// `now`、`5m`、`3h`、`2d`。
fn age(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    match minutes {
        0 => "now".into(),
        1..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}
