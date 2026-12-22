//! 输入框：上下两条横线，运行状态嵌在上边线左侧，会话名在右端。

use crate::{
    app::{Activity, App},
    text::{plain, truncate, width as text_width},
    theme::{Theme, Token, thinking_token},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;

/// 文字左边的 ` > `，续行空出同样的宽度。
const PROMPT: &str = " > ";
const INDENT: u16 = 3;
/// 名字左侧至少留这么多横线，右侧留两列。
const NAME_LEAD: usize = 6;
const NAME_TRAIL: usize = 2;

/// 文字行数上限：屏幕的三成，至少 5 行。
fn max_rows(screen: u16) -> u16 {
    (screen * 3 / 10).max(5)
}

/// 需要的高度，含上下边线。
pub(super) fn height(app: &mut App, width: u16, screen: u16) -> u16 {
    let limit = usize::from(max_rows(screen));
    let view = app.editor.view(usize::from(text_columns(width)), limit);
    u16::try_from(view.rows.len()).unwrap_or(1) + 2
}

/// 每行能放多少字；最后一列留给行尾的光标。
fn text_columns(width: u16) -> u16 {
    width.saturating_sub(INDENT + 1).max(1)
}

pub(super) fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    if area.height < 3 {
        return;
    }
    let limit = usize::from(area.height - 2);
    let view = app
        .editor
        .view(usize::from(text_columns(area.width)), limit);
    let shell = app.editor.text().trim_start().starts_with('!');
    let color = app.theme.fg(if shell {
        Token::BashMode
    } else {
        thinking_token(app.thinking_level)
    });

    // 边线左右各缩进一列。
    let inner = usize::from(area.width.saturating_sub(2));
    let top = top_border(app, inner, color, view.above);
    let bottom = scroll_border('↓', view.below, inner, color);
    let row = |y: u16| Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1);
    frame.render_widget(top, row(area.y));
    frame.render_widget(bottom, row(area.y + 1 + view.rows.len() as u16));

    let base = app.theme.fg(Token::Text);
    for (index, text) in view.rows.iter().enumerate() {
        let y = area.y + 1 + index as u16;
        if index == 0 {
            frame.buffer_mut().set_string(area.x, y, PROMPT, base);
        }
        let line = if index == view.cursor.0 {
            with_cursor(text, view.cursor.1, base)
        } else {
            Line::styled(text.clone(), base)
        };
        let place = Rect::new(area.x + INDENT, y, area.width - INDENT, 1);
        frame.render_widget(line, place);
    }
    let (row, column) = view.cursor;
    let offset = text_width(&view.rows[row][..column]) as u16;
    app.cursor = Some((area.x + INDENT + offset, area.y + 1 + row as u16));
    app.regions.editor = Rect::new(
        area.x + INDENT,
        area.y + 1,
        area.width - INDENT,
        view.rows.len() as u16,
    );
}

/// 光标处的字反色显示，在行尾时是一个反色空格。
pub(super) fn with_cursor(text: &str, column: usize, style: Style) -> Line<'static> {
    let (before, after) = text.split_at(column);
    let under = after.graphemes(true).next().unwrap_or(" ");
    Line::from(vec![
        Span::styled(before.to_owned(), style),
        Span::styled(under.to_owned(), style.add_modifier(Modifier::REVERSED)),
        Span::styled(after.get(under.len()..).unwrap_or("").to_owned(), style),
    ])
}

/// `─── ↑ 3 more ───`，没有隐藏的行时是整条横线。
pub(super) fn scroll_border(
    arrow: char,
    hidden: usize,
    width: usize,
    color: Style,
) -> Line<'static> {
    let label = format!(" {arrow} {hidden} more ");
    let size = text_width(&label);
    if hidden == 0 || size + 2 > width {
        return Line::styled("─".repeat(width), color);
    }
    let left = (width - size) / 2;
    Line::styled(
        format!(
            "{}{label}{}",
            "─".repeat(left),
            "─".repeat(width - left - size)
        ),
        color,
    )
}

fn top_border(app: &App, width: usize, color: Style, above: usize) -> Line<'static> {
    let mut line = match app.activity() {
        Some(activity) => {
            let mut spans = vec![Span::styled("── ", color)];
            spans.extend(status(app, &activity, color, &app.theme));
            let status = truncate(&Line::from(spans), width.saturating_sub(2), "");
            let used = crate::text::line_width(&status);
            let rest = format!(" {}", "─".repeat(width.saturating_sub(used + 1)));
            let mut spans = status.spans;
            spans.push(Span::styled(rest, color));
            Line::from(spans)
        }
        None => scroll_border('↑', above, width, color),
    };
    let Some(name) = app.session_name.as_deref().map(plain) else {
        return line;
    };
    let room = width.saturating_sub(NAME_LEAD + NAME_TRAIL);
    if name.trim().is_empty() || room < 4 {
        return line;
    }
    let name = truncate(&Line::from(format!(" {} ", name.trim())), room, "…");
    let size = crate::text::line_width(&name);
    line = truncate(&line, width - size - NAME_TRAIL, "");
    for mut span in name.spans {
        span.style = app.theme.fg(Token::Dim);
        line.push_span(span);
    }
    line.push_span(Span::styled("─".repeat(NAME_TRAIL), color));
    line
}

/// `⠹ Working 12.3s`：图标、在做什么、已经多久。
fn status(app: &App, activity: &Activity, color: Style, theme: &Theme) -> Vec<Span<'static>> {
    let muted = theme.fg(Token::Muted);
    let (icon, style, text) = match activity {
        Activity::Working => (color, color, "Working".to_owned()),
        Activity::Compacting(reason) => (color, color, reason.clone()),
        Activity::Retrying {
            attempt,
            max_attempts,
            seconds,
        } => (
            theme.fg(Token::Warning),
            muted,
            format!("Retrying ({attempt}/{max_attempts}) in {seconds}s... (escape to cancel)"),
        ),
    };
    vec![
        Span::styled(app.motion.spinner(), icon),
        Span::styled(format!(" {text}"), style),
        Span::styled(format!(" {}", format_elapsed(app.elapsed())), muted),
    ]
}

/// 一分钟内写到十分之一秒，之后写 `1m 5s`、`2h 0m 3s`。
pub(super) fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        return format!("{seconds}.{}s", elapsed.subsec_millis() / 100);
    }
    let parts = [
        (seconds / 86_400, 'd'),
        (seconds / 3_600 % 24, 'h'),
        (seconds / 60 % 60, 'm'),
    ];
    let mut output: String = parts
        .into_iter()
        .filter(|(value, _)| *value > 0)
        .map(|(value, unit)| format!("{value}{unit} "))
        .collect();
    output.push_str(&format!("{}s", seconds % 60));
    output
}
