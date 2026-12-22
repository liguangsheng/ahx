//! 对话区：画出视口里的行、滚动条和“回到最新”。

use super::draw_line;
use crate::{
    app::App,
    text::width as text_width,
    theme::Token,
    transcript::{Env, Position},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
};

const JUMP: &str = " ↓ Jump to latest message · Ctrl+End ";

pub(super) fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    app.regions.chat = area;
    if area.is_empty() {
        return;
    }
    let home = app.home.clone();
    let env = Env {
        theme: &app.theme,
        width: usize::from(area.width),
        expanded: app.expand_tools,
        hide_thinking: app.hide_thinking,
        workspace: &app.workspace,
        home: home.as_deref(),
        spinner: app.motion.spinner(),
        frame: app.motion.frame(),
    };
    let rows = app.transcript.lay_out(&env, usize::from(area.height));
    for (index, at) in rows.iter().enumerate() {
        let Some(line) = app.transcript.line(*at) else {
            continue;
        };
        let row = Rect::new(area.x, area.y + index as u16, area.width, 1);
        draw_line(frame, row, line);
    }
    highlight_selection(frame, area, app, &rows);
    app.visible = rows;

    scrollbar(frame, area, app);
    if !app.transcript.following() {
        let size = (text_width(JUMP) as u16).min(area.width);
        let place = Rect::new(area.x + (area.width - size) / 2, area.bottom() - 1, size, 1);
        let style = app
            .theme
            .fg(Token::Text)
            .patch(app.theme.bg(Token::SelectedBg));
        frame
            .buffer_mut()
            .set_stringn(place.x, place.y, JUMP, size.into(), style);
        app.regions.jump = place;
    } else {
        app.regions.jump = Rect::ZERO;
    }
}

/// 滚动后显示一小会儿，指针移到右边缘时也显示。
fn scrollbar(frame: &mut Frame, area: Rect, app: &mut App) {
    app.regions.scrollbar = Rect::ZERO;
    let Some(thumb) = app.transcript.thumb(usize::from(area.width)) else {
        return;
    };
    if !app.scrollbar_visible() {
        return;
    }
    let x = area.right() - 1;
    app.regions.scrollbar = Rect::new(x, area.y, 1, area.height);
    let handle = if app.scrollbar_active() { "█" } else { "┃" };
    for row in 0..usize::from(area.height) {
        let (symbol, token) = if thumb.contains(&row) {
            (handle, Token::ScrollbarThumb)
        } else {
            ("│", Token::ScrollbarTrack)
        };
        let cell = &mut frame.buffer_mut()[(x, area.y + row as u16)];
        let background = cell.bg;
        cell.set_symbol(symbol)
            .set_style(Style::new().fg(app.theme.color(token)).bg(background));
    }
}

fn highlight_selection(frame: &mut Frame, area: Rect, app: &App, rows: &[Position]) {
    let Some(selection) = &app.selection else {
        return;
    };
    for (index, at) in rows.iter().enumerate() {
        let Some(columns) = selection.columns(*at, usize::from(area.width)) else {
            continue;
        };
        let place = Rect::new(
            area.x + columns.start as u16,
            area.y + index as u16,
            (columns.end - columns.start) as u16,
            1,
        );
        frame
            .buffer_mut()
            .set_style(place, Style::new().add_modifier(Modifier::REVERSED));
    }
}
