//! 输入框。上边线左端是转圈和用时，做事时有光沿着线流过；下边线是上下文的刻度尺，见 [`super::ruler`]。
//! 记号在第 1 列、文字在第 3 列，与对话流对齐。
//!
//! ```text
//!  ⠹ 15.3s ───────────────────────────────── 导出功能
//!  › 把导出改成流式写入
//!  ━━━━━━━━━━ 34k ──────────────────────────────── 200k
//! ```

use super::{light, ruler};
use crate::{
    app::{Activity, App},
    text::{line_width, plain, truncate, width as text_width},
    theme::Token,
    transcript::GUTTER,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;

const INDENT: u16 = GUTTER as u16;
/// 用时和会话名之间至少留几列横线。
const LEAST_RULE: usize = 6;

/// 文字行数上限：屏幕的三成，至少 5 行。
fn max_rows(screen: u16) -> u16 {
    (screen * 3 / 10).max(5)
}

/// 需要的高度，含上下边线。
pub(super) fn height(app: &mut App, width: u16, screen: u16) -> u16 {
    let limit = usize::from(max_rows(screen));
    let columns = usize::from(text_columns(width));
    let view = app.here_mut().editor.view(columns, limit);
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
    let columns = usize::from(text_columns(area.width));
    let view = app.here_mut().editor.view(columns, limit);
    let sign = if view.above == 0 {
        shell_sign(&view.rows[0])
    } else {
        0
    };
    let tone = app.here().tone();

    // 边线左右各缩进一列。
    let inner = usize::from(area.width.saturating_sub(2));
    let row = |y: u16| Rect::new(area.x + 1, y, area.width.saturating_sub(2), 1);
    frame.render_widget(upper(app, inner, view.above), row(area.y));
    light::along(frame.buffer_mut(), row(area.y), tone, app);
    let bottom = row(area.y + 1 + view.rows.len() as u16);
    frame.render_widget(ruler::line(app, inner, view.below), bottom);

    let prompt = if sign > 0 {
        &view.rows[0][..sign]
    } else {
        "›"
    };
    let place = area.x + INDENT - 1 - prompt.chars().count() as u16;
    let style = app.theme.bold(tone);
    frame
        .buffer_mut()
        .set_string(place, area.y + 1, prompt, style);

    let text = app.theme.fg(Token::Text);
    for (index, words) in view.rows.iter().enumerate() {
        let words = if index == 0 { &words[sign..] } else { words };
        let place = Rect::new(
            area.x + INDENT,
            area.y + 1 + index as u16,
            area.width - INDENT,
            1,
        );
        frame.render_widget(Line::styled(words.to_owned(), text), place);
    }

    let (index, column) = view.cursor;
    let hidden = if index == 0 { sign } else { 0 };
    // 光标可以停在提示符上，例如 `!` 前面。
    let x = match column.checked_sub(hidden) {
        Some(_) => INDENT + text_width(&view.rows[index][hidden..column]) as u16,
        None => INDENT - 1 - (hidden - column) as u16,
    };
    app.cursor = Some((area.x + x, area.y + 1 + index as u16));
    app.regions.sign = sign;
    app.regions.editor = Rect::new(
        area.x + INDENT,
        area.y + 1,
        area.width - INDENT,
        view.rows.len() as u16,
    );
}

/// `!` 命令开头的 `!` 画在提示符的位置，不给模型看的 `!!` 画两个；返回占几个字。
fn shell_sign(first: &str) -> usize {
    first.chars().take(2).take_while(|c| *c == '!').count()
}

/// `⠹ 15.3s ─────── ↑ 3 more ── 会话名`，空闲时只有线和会话名。
fn upper(app: &App, width: usize, above: usize) -> Line<'static> {
    let dim = app.theme.fg(Token::Dim);
    let left = truncate(
        &Line::from(status(app)),
        width.saturating_sub(LEAST_RULE),
        "…",
    );
    let mut room = width.saturating_sub(line_width(&left) + LEAST_RULE);

    let mut right = Vec::new();
    let name = name(app);
    let hidden = format!(" ↑ {above} more ");
    if above > 0 && text_width(&hidden) + 2 <= room {
        room -= text_width(&hidden) + 2;
        right.push(Span::styled(hidden, dim));
        right.push(Span::styled("──", app.theme.rule()));
    }
    if line_width(&name) > 0 && room >= 4 {
        right.push(Span::raw(" "));
        right.extend(truncate(&name, room - 1, "…").spans);
    }

    let used = line_width(&left)
        + right
            .iter()
            .map(|span| text_width(&span.content))
            .sum::<usize>();
    let rule = "─".repeat(width.saturating_sub(used));
    let mut spans = left.spans;
    spans.push(Span::styled(rule, app.theme.rule()));
    spans.extend(right);
    Line::from(spans)
}

/// 在跟谁说话：主会话的名字，或者正在看的子代理。
fn name(app: &App) -> Line<'static> {
    let theme = &app.theme;
    let shown = |text: &str| plain(text).trim().replace('\n', " ");
    if let Some(visit) = &app.visit {
        let mut roster = app.roster.iter();
        let member = roster.find(|member| member.id == visit.id);
        let parts = member.map(|member| {
            let role = format!("{}  ", shown(&member.role));
            vec![
                Span::styled(role, theme.fg(Token::Muted)),
                Span::styled(shown(&member.label), theme.fg(Token::Text)),
            ]
        });
        return Line::from(parts.unwrap_or_default());
    }
    let name = app.session_name.as_deref().map(shown).unwrap_or_default();
    Line::styled(name, theme.fg(Token::Dim))
}

/// `⠹ 15.3s `；压缩和等着重试时写明在做什么，例如 `⠹ Retry 2/5 in 8s · 18.2s `。空闲时为空。
fn status(app: &App) -> Vec<Span<'static>> {
    let theme = &app.theme;
    let muted = theme.fg(Token::Muted);
    let tone = theme.fg(app.here().tone());
    let (icon, label) = match app.here().activity() {
        None => return Vec::new(),
        Some(Activity::Working) => (tone, None),
        Some(Activity::Compacting(label)) => (tone, Some((label, muted))),
        Some(Activity::Retrying {
            attempt,
            max_attempts,
            seconds,
        }) => {
            let warning = theme.fg(Token::Warning);
            let label = format!("Retry {attempt}/{max_attempts} in {seconds}s");
            (warning, Some((label, warning)))
        }
    };
    let mut spans = vec![Span::styled(app.motion.spinner(), icon), Span::raw(" ")];
    if let Some((label, style)) = label {
        spans.push(Span::styled(label, style));
        spans.push(Span::styled(" · ", theme.fg(Token::Dim)));
    }
    spans.push(Span::styled(
        format!("{} ", format_elapsed(app.elapsed())),
        muted,
    ));
    spans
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
