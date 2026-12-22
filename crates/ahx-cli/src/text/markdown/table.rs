//! 表格：每行之间都画分隔线，放不下时按各列需要的宽度分配，单元格内换行。

use super::Layout;
use crate::text::{line_width, width as text_width, wrap};
use comrak::nodes::AstNode;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

/// 收窄时尽量不拆开的最长单词。
const MAX_WORD: usize = 30;

impl Layout<'_> {
    pub(super) fn table<'n>(
        &mut self,
        node: &'n AstNode<'n>,
        width: usize,
        style: Style,
    ) -> Vec<Line<'static>> {
        let rows: Vec<Vec<Line<'static>>> = node
            .children()
            .map(|row| {
                row.children()
                    .map(|cell| {
                        self.inline(cell, style)
                            .into_iter()
                            .next()
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .collect();
        let columns = rows.first().map_or(0, Vec::len);
        // 左右边框和内边距，加上列之间的 ` │ `。
        let borders = 3 * columns + 1;
        let Some(room) = width
            .checked_sub(borders)
            .filter(|room| columns > 0 && *room >= columns)
        else {
            let position = node.data.borrow().sourcepos;
            return (position.start.line..=position.end.line)
                .map(|line| Line::from(self.inside(line).to_owned()))
                .collect();
        };

        let widths = column_widths(&rows, columns, room);
        let rule = |left: &str, middle: &str, right: &str| {
            let cells: Vec<String> = widths.iter().map(|width| "─".repeat(*width)).collect();
            Line::from(format!(
                "{left}─{}─{right}",
                cells.join(&format!("─{middle}─"))
            ))
        };
        let mut output = vec![rule("┌", "┬", "┐")];
        for (index, row) in rows.iter().enumerate() {
            if index > 0 {
                output.push(rule("├", "┼", "┤"));
            }
            output.extend(row_lines(row, &widths, index == 0));
        }
        output.push(rule("└", "┴", "┘"));
        output
    }
}

fn row_lines(row: &[Line<'static>], widths: &[usize], header: bool) -> Vec<Line<'static>> {
    let cells: Vec<_> = row
        .iter()
        .zip(widths)
        .map(|(cell, width)| wrap(cell, *width))
        .collect();
    let height = cells.iter().map(Vec::len).max().unwrap_or(1);
    (0..height)
        .map(|index| {
            let mut line = Line::from("│ ");
            for (column, (cell, width)) in cells.iter().zip(widths).enumerate() {
                if column > 0 {
                    line.push_span(" │ ");
                }
                let from = line.spans.len();
                let used = cell.get(index).map_or(0, |part| {
                    line.spans.extend(part.spans.iter().cloned());
                    line_width(part)
                });
                line.push_span(Span::raw(" ".repeat(width.saturating_sub(used))));
                if header {
                    for span in &mut line.spans[from..] {
                        span.style = span.style.add_modifier(Modifier::BOLD);
                    }
                }
            }
            line.push_span(" │");
            line
        })
        .collect()
}

/// 放得下时用自然宽度；放不下时先保证每列能放下最长的单词，剩余的按各列还缺多少来分。
fn column_widths(rows: &[Vec<Line<'static>>], columns: usize, room: usize) -> Vec<usize> {
    let mut natural = vec![0; columns];
    let mut words = vec![1; columns];
    for (column, cell) in rows.iter().flat_map(|row| row.iter().enumerate()) {
        let text: String = cell.spans.iter().map(|span| &*span.content).collect();
        natural[column] = natural[column].max(text_width(&text));
        let longest = text.split_whitespace().map(text_width).max().unwrap_or(0);
        words[column] = words[column].max(longest.min(MAX_WORD));
    }

    let mut least = words.clone();
    if least.iter().sum::<usize>() > room {
        let spare = room - columns;
        let weights: Vec<usize> = words.iter().map(|word| word - 1).collect();
        least = share(&weights, spare)
            .iter()
            .map(|extra| 1 + extra)
            .collect();
        let mut left = spare - (least.iter().sum::<usize>() - columns);
        for width in &mut least {
            if left == 0 {
                break;
            }
            *width += 1;
            left -= 1;
        }
    }
    if natural.iter().sum::<usize>() <= room {
        return natural
            .iter()
            .zip(&least)
            .map(|(natural, least)| *natural.max(least))
            .collect();
    }

    let missing: Vec<usize> = natural
        .iter()
        .zip(&least)
        .map(|(natural, least)| natural.saturating_sub(*least))
        .collect();
    let extra = share(&missing, room - least.iter().sum::<usize>());
    let mut widths: Vec<usize> = least.iter().zip(&extra).map(|(a, b)| a + b).collect();
    let mut left = room - widths.iter().sum::<usize>();
    while left > 0 {
        let before = left;
        for (width, natural) in widths.iter_mut().zip(&natural) {
            if left > 0 && *width < *natural {
                *width += 1;
                left -= 1;
            }
        }
        if left == before {
            break;
        }
    }
    widths
}

/// 按权重分配，向下取整。
fn share(weights: &[usize], total: usize) -> Vec<usize> {
    let sum = weights.iter().sum::<usize>().max(1);
    weights.iter().map(|weight| weight * total / sum).collect()
}
