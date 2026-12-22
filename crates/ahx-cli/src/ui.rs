mod complete;
mod conversation;
mod models;
mod panels;
#[cfg(test)]
mod tests;
mod theme;
pub(crate) mod trust;

use crate::app::App;
use ahx_host::Tone;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use std::{path::Path, time::Duration};
use theme::*;
use unicode_width::UnicodeWidthStr;

/// 对话、排队消息、输入框和底部状态行；顶部不设标题栏。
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
    // 主内容区随终端宽度伸缩，保留边距，避免内容贴边。
    let width = screen.width.saturating_sub(margin * 2);
    let column = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y,
        width,
        screen.height,
    );
    let input_height = (app.input.lines().len() as u16).clamp(1, 5) + 2;
    let pending_count = app.queued_messages.steering.len() + app.queued_messages.follow_up.len();
    let queue_height = if pending_count == 0 {
        0
    } else {
        pending_count
            .saturating_add(1)
            .min(usize::from(screen.height / 3)) as u16
    };
    let available = screen.height.saturating_sub(
        input_height.saturating_add(queue_height).saturating_add(3), // 对话区至少一行、间隔一行、底部状态一行。
    );
    let completion_height = complete::height(app, available);
    // 插件面板最多占三分之一屏；空间不够时让给补全菜单。
    let panel_lines: usize = app.plugin_views.iter().map(|view| view.panel.len()).sum();
    let panel_height = panel_lines
        .min(usize::from(screen.height / 3))
        .min(usize::from(available.saturating_sub(completion_height)))
        as u16;
    let [chat, _, plugins, queued, input, completion, status] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(panel_height),
        Constraint::Length(queue_height),
        Constraint::Length(input_height),
        Constraint::Length(completion_height),
        Constraint::Length(1),
    ])
    .areas(column);
    conversation::draw(frame, chat, app);
    plugin_panel(frame, plugins, app);
    queued_messages(frame, queued, app);
    composer(frame, input, app);
    complete::draw(frame, input, completion, app);
    status_bar(frame, status, app);
    if app.show_help {
        panels::help(frame, app);
    }
    if let Some(picker) = &app.session_picker {
        panels::sessions(frame, picker);
    }
    if let Some(picker) = &app.tree_picker {
        panels::tree(frame, picker);
    }
    if app.thinking_picker.is_some() {
        panels::thinking(frame, app);
    }
    models::draw(frame, app);
}

fn plugin_panel(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 {
        return;
    }
    let all: Vec<_> = app
        .plugin_views
        .iter()
        .flat_map(|view| &view.panel)
        .collect();
    let room = usize::from(area.height);
    // 放不下时最后一行说明省略了多少。
    let shown = if all.len() > room {
        room - 1
    } else {
        all.len()
    };
    let mut lines: Vec<_> = all[..shown]
        .iter()
        .map(|line| Line::styled(fit(&line.text, area.width), style(tone_color(line.tone))))
        .collect();
    if shown < all.len() {
        lines.push(Line::styled(
            format!("… 还有 {} 行", all.len() - shown),
            style(DIM),
        ));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn tone_color(tone: Tone) -> Color {
    match tone {
        Tone::Normal => TEXT,
        Tone::Active => MINT,
        Tone::Done => DIM,
        Tone::Failed => RED,
        Tone::Muted => MUTED,
    }
}

fn queued_messages(frame: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 {
        return;
    }
    let mut lines: Vec<_> = app
        .queued_messages
        .steering
        .iter()
        .map(|message| ("Steering", message))
        .chain(
            app.queued_messages
                .follow_up
                .iter()
                .map(|message| ("Follow-up", message)),
        )
        .take(area.height.saturating_sub(1) as usize)
        .map(|(label, message)| {
            Line::styled(
                fit(
                    &format!("{label}: {}", message.replace(['\r', '\n'], " ")),
                    area.width,
                ),
                style(DIM),
            )
        })
        .collect();
    lines.push(Line::styled(
        fit("↳ Alt+Up to edit all queued messages", area.width),
        style(DIM),
    ));
    frame.render_widget(Paragraph::new(lines), area);
}

/// 输入框下方始终显示工作区路径、上下文用量、模型和 thinking 档位，最后是插件的标签。
fn status_bar(frame: &mut Frame, area: Rect, app: &App) {
    let (meter, meter_color) = if app.context_usage.unknown {
        (
            format!("?/{}", format_tokens(app.context_usage.context_window)),
            DIM,
        )
    } else {
        (
            context_meter(app),
            context_color(
                app.context_usage.used_tokens,
                app.context_usage.context_window,
            ),
        )
    };
    let thinking = app.thinking_level.to_string();
    let plugins: String = app
        .plugin_views
        .iter()
        .filter_map(|view| view.status.as_deref())
        .map(|status| format!(" · {}", clean(status)))
        .collect();
    let fixed_width = UnicodeWidthStr::width(meter.as_str()) as u16
        + 3 // meter 后间隔
        + 3 // thinking 前的分隔符
        + UnicodeWidthStr::width(thinking.as_str()) as u16
        + UnicodeWidthStr::width(plugins.as_str()) as u16;
    let path_text = status_path(&app.workspace);
    let path_limit = area
        .width
        .saturating_div(4)
        .min(32)
        .min(area.width.saturating_sub(fixed_width + 3));
    let path = fit(&path_text, path_limit);
    let path_width = UnicodeWidthStr::width(path.as_str()) as u16;
    let path_gap = if path.is_empty() { 0 } else { 2 };
    let model_width = area
        .width
        .saturating_sub(path_width + path_gap + fixed_width);

    let mut right = Vec::new();
    if !path.is_empty() {
        right.extend([Span::styled(path, style(DIM)), Span::raw("  ")]);
    }
    right.extend([
        Span::styled(meter, style(meter_color)),
        Span::raw("   "),
        Span::styled(fit(&app.model, model_width), style(MUTED)),
        Span::raw(" · "),
        Span::styled(thinking, style(DIM)),
        Span::styled(plugins, style(AMBER)),
    ]);
    frame.render_widget(Paragraph::new(Line::from(right)), area);
}

fn status_path(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| {
        path.strip_prefix(&home)
            .ok()
            .map(|relative| relative.to_path_buf())
    }) {
        Some(relative) if relative.as_os_str().is_empty() => "~".into(),
        Some(relative) => format!("~/{}", relative.display()),
        None => path.display().to_string(),
    }
}

/// 圆角输入框：运行状态显示在顶边，提示嵌在底边，历史阅读时右上角一个 ↓。
fn composer(frame: &mut Frame, area: Rect, app: &mut App) {
    let overlay = app.show_help
        || app.picker.is_some()
        || app.tree_picker.is_some()
        || app.thinking_picker.is_some();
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
    if app.busy {
        let mut status = vec![
            Span::styled("─", style(color)),
            Span::raw("  "),
            Span::styled(app.motion.spinner(), style(MINT)),
        ];
        if app.compacting {
            status.extend([Span::raw("  "), Span::styled("压缩中", style(AMBER))]);
        }
        status.push(Span::styled(
            format!(" {} ", format_elapsed(app.elapsed())),
            style(MUTED),
        ));
        card = card.title_top(Line::from(status));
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

fn format_elapsed(elapsed: Duration) -> String {
    if elapsed < Duration::from_secs(60) {
        let tenths = elapsed.as_millis() / 100;
        return format!("{}.{:01}s", tenths / 10, tenths % 10);
    }

    let mut seconds = elapsed.as_secs();
    let days = seconds / 86_400;
    seconds %= 86_400;
    let hours = seconds / 3_600;
    seconds %= 3_600;
    let minutes = seconds / 60;
    seconds %= 60;
    let mut parts = Vec::with_capacity(4);
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    parts.push(format!("{seconds}s"));
    parts.join(" ")
}

fn context_meter(app: &App) -> String {
    let percent =
        app.context_usage.used_tokens as f64 / app.context_usage.context_window as f64 * 100.0;
    format!(
        "{}/{} ({percent:.1}%)",
        format_tokens(app.context_usage.used_tokens),
        format_tokens(app.context_usage.context_window)
    )
}

fn context_color(used_tokens: u64, context_window: u64) -> ratatui::style::Color {
    let percent = used_tokens as f64 / context_window as f64 * 100.0;
    if percent > 90.0 {
        RED
    } else if percent > 70.0 {
        AMBER
    } else {
        DIM
    }
}

pub(crate) fn format_tokens(value: u64) -> String {
    match value {
        0..1_000 => value.to_string(),
        1_000..10_000 => format!("{:.1}k", value as f64 / 1_000.0),
        10_000..1_000_000 => format!("{}k", value / 1_000 + u64::from(value % 1_000 >= 500)),
        1_000_000..10_000_000 => format!("{:.1}M", value as f64 / 1_000_000.0),
        _ => format!(
            "{}M",
            value / 1_000_000 + u64::from(value % 1_000_000 >= 500_000)
        ),
    }
}
