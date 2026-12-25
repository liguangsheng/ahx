//! 对话区：画出视口里的行、滚动条和“回到最新”。

use super::{draw_line, light};
use crate::{
    app::App,
    text::width as text_width,
    theme::{Theme, Token},
    transcript::{Env, Fold, GUTTER, Position},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
};
use std::ops::Range;

const JUMP: &str = " ↓ Jump to latest message · Ctrl+End ";
/// 看命令的输出时。
const JUMP_OUTPUT: &str = " ↓ Jump to latest output · Ctrl+End ";

pub(super) fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    app.regions.chat = area;
    if area.is_empty() {
        return;
    }
    let mut transcript = std::mem::take(app.page_mut());
    let env = Env {
        theme: &app.theme,
        width: usize::from(area.width),
        fold: if app.expanded() {
            Fold::Open
        } else {
            Fold::Usual
        },
        hide_thinking: app.hide_thinking,
        workspace: &app.workspace,
        home: app.home.as_deref(),
    };
    app.visible = transcript.lay_out(&env, usize::from(area.height));
    *app.page_mut() = transcript;
    let transcript = app.page();
    let hovered = app.hovered();
    for (index, at) in app.visible.iter().enumerate() {
        let Some(line) = transcript.line(*at) else {
            continue;
        };
        let row = Rect::new(area.x, area.y + index as u16, area.width, 1);
        draw_line(frame, row, line);
        if let Some((target, columns)) = transcript.target(*at)
            && hovered == Some(target)
        {
            light_up(frame, row, line.style.bg, columns, &app.theme);
        }
        if let Some(light) = transcript.light(*at) {
            light::draw(frame.buffer_mut(), row, light, app);
        }
    }
    highlight_selection(frame, area, app);

    scrollbar(frame, area, app);
    if !app.page().following() {
        let jump = match app.viewed {
            Some(_) => JUMP_OUTPUT,
            None => JUMP,
        };
        let size = (text_width(jump) as u16).min(area.width);
        let place = Rect::new(area.x + (area.width - size) / 2, area.bottom() - 1, size, 1);
        let style = app
            .theme
            .fg(Token::Text)
            .patch(app.theme.bg(Token::SelectedBg));
        frame
            .buffer_mut()
            .set_stringn(place.x, place.y, jump, size.into(), style);
        app.regions.jump = place;
    } else {
        app.regions.jump = Rect::ZERO;
    }
}

/// 提亮能点的标题。与这一行自己的底色相同就看不出来，例如 `!` 命令的色带、
/// 取不到配色的终端，这时给字加下划线。
fn light_up(
    frame: &mut Frame,
    row: Rect,
    own: Option<Color>,
    columns: Range<usize>,
    theme: &Theme,
) {
    let (columns, style) = if own.unwrap_or_default() == theme.color(Token::SelectedBg) {
        let text = GUTTER..columns.end.saturating_sub(1);
        (text, Style::new().add_modifier(Modifier::UNDERLINED))
    } else {
        (columns, theme.bg(Token::SelectedBg))
    };
    let place = Rect {
        x: row.x + columns.start as u16,
        width: columns.len() as u16,
        ..row
    };
    frame.buffer_mut().set_style(place, style);
}

/// 滚动后显示一小会儿，指针移到右边缘时也显示。
fn scrollbar(frame: &mut Frame, area: Rect, app: &mut App) {
    app.regions.scrollbar = Rect::ZERO;
    let Some(thumb) = app.page().thumb(usize::from(area.width)) else {
        return;
    };
    if !app.scrollbar_visible() {
        return;
    }
    // 钉住的几行不滚动。
    let head = app.page().head() as u16;
    let area = Rect {
        y: area.y + head,
        height: area.height - head,
        ..area
    };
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

/// 左边的窄栏不算文字，不标。
fn highlight_selection(frame: &mut Frame, area: Rect, app: &App) {
    let Some(selection) = &app.selection else {
        return;
    };
    let columns = |at: Position| {
        let columns = selection.columns(at, usize::from(area.width))?;
        let start = columns.start.max(GUTTER);
        (start < columns.end).then_some(start..columns.end)
    };
    for (index, at) in app.visible.iter().enumerate() {
        let Some(columns) = columns(*at) else {
            continue;
        };
        let place = Rect::new(
            area.x + columns.start as u16,
            area.y + index as u16,
            columns.len() as u16,
            1,
        );
        frame
            .buffer_mut()
            .set_style(place, Style::new().add_modifier(Modifier::REVERSED));
    }
}
