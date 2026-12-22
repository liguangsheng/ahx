//! 输入框下方的补全菜单，没有边框，选中的一行整行用强调色。

use crate::{
    app::Completion,
    text::{line_width, plain, truncate},
    theme::{Theme, Token},
};
use ratatui::text::{Line, Span};

pub(super) fn lines(menu: &Completion, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let total = menu.items.len();
    let shown = menu.shown();
    let column = menu.column();
    let mut lines: Vec<Line<'static>> = shown
        .clone()
        .map(|index| {
            let item = &menu.items[index];
            let label = truncate(&Line::from(plain(&item.label)), column - 2, "");
            let gap = " ".repeat(column - line_width(&label));
            let detail = plain(&item.detail).replace('\n', " ");
            let selected = index == menu.selected;
            let accent = theme.fg(Token::Accent);
            let (mark, name, note) = if selected {
                ("→ ", accent, accent)
            } else if item.usable {
                ("  ", theme.fg(Token::Text), theme.fg(Token::Muted))
            } else {
                ("  ", theme.fg(Token::Dim), theme.fg(Token::Dim))
            };
            let line = Line::from(vec![
                Span::styled(mark, name),
                Span::styled(label.to_string(), name),
                Span::styled(format!("{gap}{detail}"), note),
            ]);
            truncate(&line, width.saturating_sub(2), "")
        })
        .collect();
    if shown.len() < total {
        lines.push(Line::styled(
            format!("  ({}/{total})", menu.selected + 1),
            theme.fg(Token::Muted),
        ));
    }
    lines
}
