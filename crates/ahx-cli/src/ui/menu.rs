//! 输入框下方的补全菜单，没有边框；名字与输入框的文字对齐，选中的一行前面有记号。

use crate::{
    app::Completion,
    text::{line_width, plain, truncate},
    theme::{Theme, Token},
};
use ratatui::text::{Line, Span};

/// `tone` 是输入框提示符的颜色，选中的记号跟它一样。
pub(super) fn lines(
    menu: &Completion,
    width: usize,
    tone: Token,
    theme: &Theme,
) -> Vec<Line<'static>> {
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
            let (mark, name) = match item.usable {
                _ if selected => (" › ", theme.fg(Token::Text)),
                true => ("   ", theme.fg(Token::Muted)),
                false => ("   ", theme.fg(Token::Dim)),
            };
            let note = theme.fg(if selected { Token::Muted } else { Token::Dim });
            let line = Line::from(vec![
                Span::styled(mark, theme.bold(tone)),
                Span::styled(label.to_string(), name),
                Span::styled(format!("{gap}{detail}"), note),
            ]);
            truncate(&line, width.saturating_sub(1), "")
        })
        .collect();
    if shown.len() < total {
        lines.push(Line::styled(
            format!("   {}/{total}", menu.selected + 1),
            theme.fg(Token::Dim),
        ));
    }
    lines
}
