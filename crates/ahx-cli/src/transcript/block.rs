//! 把带样式的文字排成一块定宽的行，对应 Pi 的 Text、Box 和 VisualLinePreview。

use crate::{
    text::{truncate, wrap},
    theme::{Theme, Token},
};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

/// 展开折叠内容的快捷键，写在各处的提示里。
pub(crate) const EXPAND_KEY: &str = "ctrl+o";

/// 正文左右各留的列数。
pub(super) const PADDING: usize = 1;

/// 一块内容。文字按 `width` 折行；`finish` 时补上左右边距。
pub(super) struct Block<'a> {
    pub(super) theme: &'a Theme,
    width: usize,
    rows: Vec<Line<'static>>,
}

impl<'a> Block<'a> {
    /// `width` 是整块的宽度，包括边距。
    pub(super) fn new(theme: &'a Theme, width: usize) -> Self {
        Self {
            theme,
            width: width.saturating_sub(PADDING * 2).max(1),
            rows: Vec::new(),
        }
    }

    pub(super) fn width(&self) -> usize {
        self.width
    }

    pub(super) fn gap(&mut self) -> &mut Self {
        self.rows.push(Line::default());
        self
    }

    /// 加一行，折行放下。
    pub(super) fn line(&mut self, spans: Vec<Span<'static>>) -> &mut Self {
        self.rows.extend(wrap(&Line::from(spans), self.width));
        self
    }

    /// 加多行同样式的文字。
    pub(super) fn text(&mut self, text: &str, token: Token) -> &mut Self {
        let style = self.theme.fg(token);
        for line in text.split('\n') {
            self.line(vec![Span::styled(line.to_owned(), style)]);
        }
        self
    }

    pub(super) fn lines(&mut self, lines: impl IntoIterator<Item = Line<'static>>) -> &mut Self {
        for line in lines {
            self.rows.extend(wrap(&line, self.width));
        }
        self
    }

    /// 已经按 `width()` 排好的行，原样放进来。
    pub(super) fn rows(&mut self, rows: impl IntoIterator<Item = Line<'static>>) -> &mut Self {
        self.rows.extend(rows);
        self
    }

    /// 输出的开头几行，`hidden` 是没列出的行数；`total` 有值时说明里带上总行数。
    pub(super) fn head(
        &mut self,
        lines: Vec<Line<'static>>,
        hidden: usize,
        total: Option<usize>,
    ) -> &mut Self {
        self.lines(lines);
        if hidden > 0 {
            let total = total.map_or(String::new(), |total| format!(" {total} total,"));
            let lead = format!("... ({hidden} more lines,{total} ");
            self.line(expand_hint(self.theme, &lead));
        }
        self
    }

    /// 工具输出的末尾几行，按折行后的行数算；一行很长的输出也不会占满屏幕。
    pub(super) fn tail(&mut self, lines: Vec<Line<'static>>, limit: Option<usize>) -> &mut Self {
        let Some(limit) = limit else {
            return self.lines(lines);
        };
        // 从后往前折，够了就停；前面的只数行数，不必真的保留。
        let mut shown = Vec::new();
        let mut hidden = 0;
        for line in lines.iter().rev() {
            let rows = wrap(line, self.width);
            for row in rows.into_iter().rev() {
                if shown.len() < limit {
                    shown.push(row);
                } else {
                    hidden += 1;
                }
            }
        }
        if hidden > 0 {
            let hint = expand_hint(self.theme, &format!("... ({hidden} earlier lines, "));
            self.rows
                .push(truncate(&Line::from(hint), self.width, "..."));
        }
        self.rows.extend(shown.into_iter().rev());
        self
    }

    /// 排好的行，不加边距。
    pub(super) fn into_rows(self) -> Vec<Line<'static>> {
        self.rows
    }

    /// 没有底色的一块，只补左边距。
    pub(super) fn plain(self) -> Vec<Line<'static>> {
        self.rows.into_iter().map(indent).collect()
    }

    /// 整块铺底色，上下各留一行。
    pub(super) fn filled(self, background: Token) -> Vec<Line<'static>> {
        fill(self.rows, self.theme.color(background))
    }
}

pub(super) fn fill(rows: Vec<Line<'static>>, color: Color) -> Vec<Line<'static>> {
    let style = Style::new().bg(color);
    let blank = || Line::default().style(style);
    std::iter::once(blank())
        .chain(rows.into_iter().map(|row| indent(row).style(style)))
        .chain(std::iter::once(blank()))
        .collect()
}

fn indent(mut row: Line<'static>) -> Line<'static> {
    if !row.spans.is_empty() {
        row.spans.insert(0, Span::raw(" ".repeat(PADDING)));
    }
    row
}

/// `... (12 more lines, ctrl+o to expand)`，`lead` 是括号里快捷键之前的部分。
pub(super) fn expand_hint(theme: &Theme, lead: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(lead.to_owned(), theme.fg(Token::Muted)),
        Span::styled(EXPAND_KEY, theme.fg(Token::Dim)),
        Span::styled(" to expand)", theme.fg(Token::Muted)),
    ]
}

/// 粗体的 `[标签]`。
pub(super) fn label(theme: &Theme, text: &str) -> Span<'static> {
    let style = theme
        .fg(Token::CustomMessageLabel)
        .add_modifier(Modifier::BOLD);
    Span::styled(format!("[{text}]"), style)
}
