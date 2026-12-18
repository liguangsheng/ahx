use super::theme::*;
use crate::app::{App, COMPLETION_ROWS, Suggestion};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

/// 输入框下方的补全菜单：选中项居中滚动，标签列对齐。
pub(super) fn height(app: &App, available: u16) -> u16 {
    if app.show_help || app.picker.is_some() || app.thinking_picker.is_some() {
        return 0;
    }
    let Some(completion) = &app.completion else {
        return 0;
    };
    if completion.items.is_empty() {
        return 0;
    }
    let rows = completion.items.len().min(COMPLETION_ROWS) as u16;
    let height = (rows + 2).min(available);
    if height >= 3 { height } else { 0 }
}

pub(super) fn draw(frame: &mut Frame, composer: Rect, area: Rect, app: &App) {
    let Some(completion) = &app.completion else {
        return;
    };
    if area.height < 3 || app.show_help || app.picker.is_some() || app.thinking_picker.is_some() {
        return;
    }
    let area = Rect::new(composer.x, area.y, composer.width.min(72), area.height);
    frame.render_widget(Clear, area);
    let card = panel().border_style(style(BORDER));
    let inside = card.inner(area);
    frame.render_widget(card, area);

    let visible = inside.height as usize;
    let start = completion
        .selected
        .saturating_sub(visible / 2)
        .min(completion.items.len().saturating_sub(visible));
    let shown = &completion.items[start..(start + visible).min(completion.items.len())];
    let column = shown
        .iter()
        .map(|item| Span::raw(item.label.as_str()).width())
        .max()
        .unwrap_or(0)
        .min(36);
    let lines: Vec<Line> = shown
        .iter()
        .enumerate()
        .map(|(offset, item)| {
            let selected = start + offset == completion.selected;
            row(item, selected, !completion.command, column)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inside);
}

// 命令菜单没有“当前”的概念，省掉 ✓ 列。
fn row(item: &Suggestion, selected: bool, marks: bool, column: usize) -> Line<'static> {
    let main = if !item.usable {
        style(DIM)
    } else if selected {
        bold(MINT)
    } else {
        style(TEXT)
    };
    let pad = column.saturating_sub(Span::raw(item.label.as_str()).width()) + 2;
    let mut spans = vec![Span::styled(if selected { "› " } else { "  " }, bold(MINT))];
    if marks {
        spans.push(Span::styled(
            if item.current { "✓ " } else { "  " },
            bold(MINT),
        ));
    }
    spans.extend([
        Span::styled(item.label.clone(), main),
        Span::raw(" ".repeat(pad)),
        Span::styled(item.detail.clone(), style(DIM)),
    ]);
    if !item.usable {
        spans.push(Span::styled(" · 不可用", style(RED)));
    }
    let line = Line::from(spans);
    if selected {
        line.style(Style::default().bg(RAISED))
    } else {
        line
    }
}
