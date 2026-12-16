mod complete;
mod conversation;
mod models;
mod panels;
#[cfg(test)]
mod tests;
mod theme;
pub(crate) mod trust;

use crate::app::{App, Outcome};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use theme::*;

// 内容列的最大宽度：宽屏上居中，一行字不会拉得太长。
const COLUMN: u16 = 112;

/// 三段：一行顶栏、对话、输入框。没有侧栏和底栏。
pub(crate) fn draw(frame: &mut Frame, app: &mut App) {
    let screen = frame.area();
    frame.render_widget(Block::default().style(style(TEXT).bg(BG)), screen);
    if screen.width < 40 || screen.height < 12 {
        frame.render_widget(
            Paragraph::new("ahx · 终端至少 40 × 12").style(style(MUTED)),
            screen,
        );
        return;
    }
    let margin = if screen.width >= 80 { 2 } else { 1 };
    let width = screen.width.saturating_sub(margin * 2).min(COLUMN);
    let column = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y,
        width,
        screen.height,
    );
    let input_height = (app.input.lines().len() as u16).clamp(1, 5) + 2;
    let [top, _, chat, _, input] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(input_height),
    ])
    .areas(column);
    top_bar(frame, top, app);
    conversation::draw(frame, chat, app);
    composer(frame, input, app);
    complete::draw(frame, input, app);
    if app.show_help {
        panels::help(frame, app);
    }
    if app.thinking_picker.is_some() {
        panels::thinking(frame, app);
    }
    models::draw(frame, app);
}

/// 左边品牌；右边只放会变的东西：可写（例外状态才显示）、耗时或上下文占用、模型、状态点。
fn top_bar(frame: &mut Frame, area: Rect, app: &App) {
    let fade = app.motion.reveal(std::time::Duration::ZERO, 0.6);
    let mut right = Vec::new();
    if app.allow_write {
        right.extend([Span::styled("可写", bold(AMBER)), Span::raw("   ")]);
    }
    let meter = if app.busy {
        format!("{:.1}s", app.elapsed().as_secs_f32())
    } else {
        context_meter(app)
    };
    if !meter.is_empty() {
        right.extend([Span::styled(meter, style(DIM)), Span::raw("   ")]);
    }
    right.extend([
        Span::styled(fit(&app.model, area.width / 2), style(MUTED)),
        Span::raw(" · "),
        Span::styled(app.thinking_level.to_string(), style(DIM)),
        Span::raw("  "),
        status_dot(app),
    ]);
    let right = Line::from(right);
    let [brand, status] =
        Layout::horizontal([Constraint::Min(3), Constraint::Length(right.width() as u16)])
            .areas(area);
    frame.render_widget(
        Paragraph::new(Span::styled("ahx", bold(mix(BG, TEXT, fade)))),
        brand,
    );
    frame.render_widget(Paragraph::new(right).right_aligned(), status);
}

fn status_dot(app: &App) -> Span<'static> {
    if app.busy {
        return Span::styled(app.motion.spinner(), style(MINT));
    }
    let color = match app.outcome {
        Outcome::Done => MINT,
        Outcome::Cancelled => AMBER,
        Outcome::Failed => RED,
    };
    Span::styled("●", style(color))
}

/// 圆角输入框：没有标题和占位说明。提示嵌在底边，历史阅读时右上角一个 ↓。
fn composer(frame: &mut Frame, area: Rect, app: &mut App) {
    let overlay = app.show_help || app.picker.is_some() || app.thinking_picker.is_some();
    let color = if app.busy {
        mix(BORDER, MINT, 0.25 + app.motion.pulse(0.0) * 0.45)
    } else if app.input.is_empty() || overlay {
        BORDER
    } else {
        mix(BORDER, MINT, 0.6)
    };
    let mut card = panel().border_style(style(color));
    if let Some((message, _)) = &app.toast {
        let text = format!(" {} ", fit(message, area.width.saturating_sub(8)));
        card = card.title_bottom(Line::styled(text, style(MUTED)).right_aligned());
    }
    if app.scroll.offset.is_some() {
        card = card.title_top(Line::styled(" ↓ ", style(MUTED)).right_aligned());
    }
    let inside = card.inner(area);
    frame.render_widget(card, area);
    let [prompt, text] =
        Layout::horizontal([Constraint::Length(2), Constraint::Min(1)]).areas(inside);
    frame.render_widget(
        Paragraph::new(Span::styled("›", bold(if overlay { DIM } else { MINT }))),
        prompt,
    );
    app.input.set_style(style(TEXT).bg(PANEL));
    app.input.set_cursor_line_style(Style::default());
    // 弹层打开时输入框不接收按键，光标变暗。
    app.input.set_cursor_style(if overlay {
        style(TEXT)
    } else {
        style(BG).bg(MINT)
    });
    frame.render_widget(&app.input, text);
}

fn context_meter(app: &App) -> String {
    let Some(used_tokens) = app.context_usage.used_tokens else {
        return String::new();
    };
    let window = app.context_usage.context_window;
    if window == 0 {
        return String::new();
    }
    let percent = (u128::from(used_tokens) * 100 + u128::from(window) / 2) / u128::from(window);
    format!("{}/{} {percent}%", count(used_tokens), count(window))
}

// 例如 1234 → 1.2k，2500000 → 2.5M。
fn count(value: u64) -> String {
    match value {
        0..1_000 => value.to_string(),
        1_000..1_000_000 => format!("{:.1}k", value as f64 / 1_000.0),
        _ => format!("{:.1}M", value as f64 / 1_000_000.0),
    }
}
