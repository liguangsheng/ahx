//! 对话流的版面：左边一条窄栏画记号，右边排正文。
//!
//! ```text
//! ▌  用户消息           ← 色带
//!  │ Read src/main.rs   ← 步骤，竖线把它们连起来
//!    回答
//! ```

use crate::{
    text::{line_width, truncate, wrap},
    theme::{Theme, Token},
};
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};

/// 窄栏的列数，记号画在中间一列；正文与输入框里的文字对齐。
pub(crate) const GUTTER: usize = 3;
/// 右边空出的列数，滚动条画在这里。
const MARGIN: usize = 1;
/// 步骤展开后，内容比标题多缩进的列数。
pub(super) const INDENT: usize = 2;

/// 一项内容的正文。文字按 `width` 折行，最后用 [`Block::finish`] 或 [`Block::band`] 补上窄栏。
pub(super) struct Block<'a> {
    pub(super) theme: &'a Theme,
    width: usize,
    rows: Vec<Line<'static>>,
    /// 从第几行起是缩进的内容。
    nested_from: Option<usize>,
}

impl<'a> Block<'a> {
    /// `width` 是对话区的宽度，包括窄栏。
    pub(super) fn new(theme: &'a Theme, width: usize) -> Self {
        Self {
            theme,
            width: width.saturating_sub(GUTTER + MARGIN).max(1),
            rows: Vec::new(),
            nested_from: None,
        }
    }

    pub(super) fn width(&self) -> usize {
        self.width
    }

    /// 已经有几行。
    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn nested_from(&self) -> Option<usize> {
        self.nested_from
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

    /// 缩进后接在下面的内容。
    pub(super) fn nested(&mut self, fill: impl FnOnce(&mut Block<'a>)) -> &mut Self {
        let mut inner = Block {
            theme: self.theme,
            width: self.width.saturating_sub(INDENT).max(1),
            rows: Vec::new(),
            nested_from: None,
        };
        fill(&mut inner);
        self.nested_from.get_or_insert(self.rows.len());
        self.rows.extend(inner.rows.into_iter().map(|mut row| {
            row.spans.insert(0, Span::raw(" ".repeat(INDENT)));
            row
        }));
        self
    }

    /// 同 [`nested`](Self::nested)，第一行缩进的地方写 `sign`，占两列，例如 `$ `。
    pub(super) fn signed(
        &mut self,
        sign: Span<'static>,
        fill: impl FnOnce(&mut Block<'a>),
    ) -> &mut Self {
        let first = self.rows.len();
        self.nested(fill);
        if let Some(row) = self.rows.get_mut(first) {
            row.spans[0] = sign;
        }
        self
    }

    /// 只留末尾几行，按折行后的行数算；一行很长的输出也不会占满屏幕。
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
            self.note(format!("… {hidden} earlier lines"));
        }
        self.rows.extend(shown.into_iter().rev());
        self
    }

    /// 只留开头 `limit` 行，按折行后的行数算；一共有 `total` 行，`lines` 至少给出前 `limit + 1` 行。
    /// 返回末尾有没有说明省略了多少的一行。
    pub(super) fn head(&mut self, lines: &[Line<'static>], total: usize, limit: usize) -> bool {
        let mut rows = Vec::new();
        // 从头到尾都列出来的有几行。
        let mut whole = 0;
        for line in lines {
            rows.extend(wrap(line, self.width));
            whole += usize::from(rows.len() <= limit);
        }
        // 说明也占一行，只多出一行时不如写出来。
        let fits = lines.len() == total && rows.len() <= limit + 1;
        if !fits {
            rows.truncate(limit);
        }
        self.rows.extend(rows);
        if !fits {
            let hidden = total - whole;
            let plural = if hidden == 1 { "" } else { "s" };
            self.note(format!("… {hidden} more line{plural}"));
        }
        !fits
    }

    /// 说明省略了多少，只占一行。
    fn note(&mut self, text: String) {
        let note = Line::styled(text, self.theme.fg(Token::Dim));
        self.rows.push(truncate(&note, self.width, "…"));
    }

    /// 补上窄栏。带底色的行（代码块）铺满正文的宽度，再往窄栏里伸出一列，里面的字仍与正文对齐。
    pub(super) fn finish(self, gutter: &Gutter) -> Vec<Line<'static>> {
        let rows = self.rows.into_iter().map(flattened).enumerate();
        rows.map(|(index, row)| {
            let mark = if index == 0 {
                &gutter.first
            } else {
                &gutter.rest
            };
            let mut spans = vec![Span::raw(" "), mark.clone()];
            match row.style.bg {
                Some(color) => spans.extend(filled(row, self.width, 1, color)),
                None => {
                    spans.push(Span::raw(" "));
                    spans.extend(row.spans);
                }
            }
            Line::from(spans)
        })
        .collect()
    }

    /// 整行铺底色，最左边画一条 `bar` 颜色的边。
    pub(super) fn band(self, background: Token, bar: Style) -> Vec<Line<'static>> {
        let color = self.theme.color(background);
        let rows = self.rows.into_iter().map(flattened);
        rows.map(|row| {
            let bar = Span::styled("▌", bar.bg(color));
            let mut line = Line::from(vec![bar]).style(Style::new().bg(color));
            line.spans
                .extend(filled(row, self.width, GUTTER - 1, color));
            line
        })
        .collect()
    }
}

/// 行的样式落到各段文字上，只留底色。
fn flattened(mut row: Line<'static>) -> Line<'static> {
    let background = row.style.bg;
    let style = Style {
        bg: None,
        ..row.style
    };
    for span in &mut row.spans {
        span.style = style.patch(span.style);
    }
    row.style = Style {
        bg: background,
        ..Style::new()
    };
    row
}

/// 一行文字铺上底色：左边补 `before` 列，右边补到 `width` 列。
fn filled(row: Line<'static>, width: usize, before: usize, color: Color) -> Vec<Span<'static>> {
    let blank = |columns| Span::styled(" ".repeat(columns), Style::new().bg(color));
    let missing = width.saturating_sub(line_width(&row));
    let mut spans = vec![blank(before)];
    spans.extend(row.spans.into_iter().map(|mut span| {
        span.style = Style::new().bg(color).patch(span.style);
        span
    }));
    spans.push(blank(missing));
    spans
}

/// 窄栏里画什么：第一行的记号，和其余各行的。
pub(super) struct Gutter {
    first: Span<'static>,
    rest: Span<'static>,
}

impl Gutter {
    pub(super) fn blank() -> Self {
        Self::mark(" ", Style::new())
    }

    /// 只在第一行画记号，要占一列。
    pub(super) fn mark(symbol: &'static str, style: Style) -> Self {
        Self {
            first: Span::styled(symbol, style),
            rest: Span::raw(" "),
        }
    }

    /// 第一行画记号，下面各行画竖线。
    pub(super) fn marked_rail(symbol: &'static str, mark: Style, rail: Style) -> Self {
        Self {
            first: Span::styled(symbol, mark),
            rest: Span::styled("│", rail),
        }
    }

    /// 每行都画竖线。
    pub(super) fn rail(style: Style) -> Self {
        let line = Span::styled("│", style);
        Self {
            first: line.clone(),
            rest: line,
        }
    }
}
