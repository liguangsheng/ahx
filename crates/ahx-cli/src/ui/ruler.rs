//! 输入框的下边线，也是上下文的刻度尺：粗的一段是已用的，右端是窗口大小。
//!
//! ```text
//!  ━━━━━━━━━━ 34k ──────────────────────────────── 200k
//! ```

use super::format_tokens;
use crate::{
    app::App,
    text::width as text_width,
    theme::{Theme, Token},
};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};

/// 新增的一段亮在末尾几列。
const TIP: usize = 7;

/// `below` 是输入框下方没显示出来的行数，大于 0 时写在右端的数字前面。
pub(super) fn line(app: &App, width: usize, below: usize) -> Line<'static> {
    let theme = &app.theme;
    let usage = app.here().context_usage;
    let dim = theme.fg(Token::Dim);
    let total = format!(" {}", format_tokens(usage.context_window));
    let track = width.saturating_sub(text_width(&total));

    // 刚压缩完，下一次回复之前不知道占用多少。
    let (used, calm) = if usage.unknown {
        (" ? ".to_owned(), Token::Dim)
    } else {
        (
            format!(" {} ", format_tokens(usage.used_tokens)),
            Token::Muted,
        )
    };
    let alarm = alarm(app.here().meter.shown(app.motion.now));
    let label = theme.fg(alarm.unwrap_or(calm));
    let filled = filled(app, track);
    // 快满时数字停在右端之前，粗线画到它左边为止。
    let at = filled.min(track.saturating_sub(text_width(&used)));
    let rest = track.saturating_sub(at + text_width(&used));

    let mut spans = thick(app, at, theme.color(alarm.unwrap_or(Token::Dim)));
    let hidden = format!(" ↓ {below} more ");
    let fits = below > 0 && text_width(&hidden) + 4 <= rest;
    spans.push(Span::styled(used, label));
    if fits {
        let thin = rest - text_width(&hidden) - 2;
        spans.push(Span::styled("─".repeat(thin), theme.rule()));
        spans.push(Span::styled(hidden, dim));
        spans.push(Span::styled("──", theme.rule()));
    } else {
        spans.push(Span::styled("─".repeat(rest), theme.rule()));
    }
    spans.push(Span::styled(total, dim));
    Line::from(spans)
}

/// 占窗口的比例。
#[allow(clippy::cast_precision_loss)]
pub(super) fn share(app: &App) -> f64 {
    let usage = app.here().context_usage;
    if usage.unknown {
        return 0.0;
    }
    (usage.used_tokens as f64 / usage.context_window.max(1) as f64).min(1.0)
}

/// 快满时用什么颜色提醒。
fn alarm(share: f64) -> Option<Token> {
    match share * 100.0 {
        percent if percent > 90.0 => Some(Token::Error),
        percent if percent > 70.0 => Some(Token::Warning),
        _ => None,
    }
}

/// 粗线画几列；用了一点也画一列。
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn filled(app: &App, track: usize) -> usize {
    let share = app.here().meter.shown(app.motion.now);
    let columns = (share * track as f64).round() as usize;
    columns.max(usize::from(share > 0.0)).min(track)
}

fn thick(app: &App, columns: usize, color: Color) -> Vec<Span<'static>> {
    let fresh = app.here().meter.fresh(app.motion.now);
    if fresh == 0.0 {
        return vec![Span::styled("━".repeat(columns), Style::new().fg(color))];
    }
    let cells = (0..columns).map(|index| {
        let from_tip = columns - 1 - index;
        let color = brightened(&app.theme, color, fresh, from_tip);
        Span::styled("━", Style::new().fg(color))
    });
    cells.collect()
}

/// 离末尾越近越亮。
#[allow(clippy::cast_precision_loss)]
fn brightened(theme: &Theme, color: Color, fresh: f64, from_tip: usize) -> Color {
    let strength = fresh * (1.0 - from_tip as f64 / TIP as f64).max(0.0);
    theme.lit(color, strength).unwrap_or(color)
}
