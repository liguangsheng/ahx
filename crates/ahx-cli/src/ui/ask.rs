//! 提问对话框的画面，排版照 Pi 的扩展 @juicesharp/rpiv-ask-user-question 2.16.0。

mod options;
mod preview;
#[cfg(test)]
mod tests;

use super::{
    composer::{scroll_border, with_cursor},
    dialogs::{Panel, rule},
};
use crate::{
    app::AskDialog,
    text::{line_width, truncate, wrap, wrap_spans},
    theme::{Theme, Token},
};
use ahx_host::view::question::{Answer, Question};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

const POINTER: &str = "❯ ";
const NO_POINTER: &str = "  ";
const POINTER_WIDTH: usize = 2;
const OWN_LABEL: &str = "Type something.";
/// 光标在行尾或空格上时占的一格，折行之后再换成空格；直接用空格会在折行时被去掉。
const CURSOR_CELL: &str = "\u{e000}";
/// 正文至少有这么多行可以滚动时，问题才固定在上面。
const MIN_BODY: usize = 3;
/// 题目页和提交页最下面的行数。
const FOOTER: usize = 2;
const SUBMIT_FOOTER: usize = 5;

/// 一段内容，以及光标所在的几行。
#[derive(Clone, Default)]
struct Body {
    lines: Vec<Line<'static>>,
    focus: Option<Range<usize>>,
}

impl From<Vec<Line<'static>>> for Body {
    fn from(lines: Vec<Line<'static>>) -> Self {
        Self { lines, focus: None }
    }
}

struct Painter<'a> {
    ask: &'a AskDialog,
    theme: &'a Theme,
    width: usize,
    previews: preview::Previews,
}

/// `room` 是最多能占的行数；窗口够高时也只占七成，至少 12 行，再长就滚动。
pub(super) fn panel(ask: &mut AskDialog, theme: &Theme, screen: Rect, room: u16) -> Panel {
    let width = usize::from(screen.width);
    let mut lines = if ask.collapsed {
        let hint = " Ctrl+] to expand · Esc to cancel ";
        vec![truncate(
            &Line::styled(hint, theme.fg(Token::Dim)),
            width,
            "…",
        )]
    } else {
        let limit = usize::from((screen.height * 7 / 10).max(12).min(room));
        let note = note_editor(ask, theme, screen);
        // 上下移动按显示的行算，要先告诉编辑器每行多宽。
        let prefix = ask.question().map_or(0, own_prefix);
        ask.own
            .view(width.saturating_sub(prefix).max(1), usize::MAX);
        let previews = preview::Previews::render(ask, theme, width);
        let painter = Painter {
            ask,
            theme,
            width,
            previews,
        };
        painter.dialog(note, limit)
    };
    let cursor = take_cursor(&mut lines);
    Panel { lines, cursor }
}

/// 打开着的备注：标题、上下两条线中间的编辑器、一行空行。
fn note_editor(ask: &mut AskDialog, theme: &Theme, screen: Rect) -> Option<Vec<Line<'static>>> {
    let width = usize::from(screen.width);
    let rows = usize::from(screen.height * 3 / 10).max(5);
    let title = if ask.question().is_some() {
        " Notes:"
    } else {
        " Global note:"
    };
    let view = ask
        .note
        .as_mut()?
        .view(width.saturating_sub(1).max(1), rows);
    let border = theme.fg(Token::BorderMuted);
    let mut lines = vec![
        Line::styled(title, theme.fg(Token::Muted)),
        scroll_border('↑', view.above, width, border),
    ];
    lines.extend(view.rows.iter().enumerate().map(|(row, text)| {
        if row == view.cursor.0 {
            with_cursor(text, view.cursor.1, Style::new())
        } else {
            Line::raw(text.clone())
        }
    }));
    lines.push(scroll_border('↓', view.below, width, border));
    lines.push(Line::default());
    Some(lines)
}

/// 选项文字前面占去的列数，例如 `❯ 1. ` 或 `❯ 1. [ ] `。
fn own_prefix(question: &Question) -> usize {
    let number = digits(question.options.len() + 1);
    POINTER_WIDTH + number + if question.multiple { 6 } else { 2 }
}

fn digits(number: usize) -> usize {
    number.to_string().len()
}

/// 回答写成一行，例如 `搜索, 导出, 自己写的`。
fn summary(question: &Question, answer: &Answer) -> String {
    let options = &question.options;
    let chosen = answer.chosen.iter().filter_map(|index| options.get(*index));
    let mut parts: Vec<&str> = chosen.map(|option| option.label.as_str()).collect();
    parts.extend(answer.text.as_deref());
    if parts.is_empty() {
        "(no input)".into()
    } else {
        parts.join(", ")
    }
}

fn cursor_span(line: &Line<'_>) -> Option<usize> {
    let mut spans = line.spans.iter();
    spans.position(|span| span.style.add_modifier.contains(Modifier::REVERSED))
}

/// 找到反色的光标格子，返回它的行列，并把占位字符换成空格。
fn take_cursor(lines: &mut [Line<'static>]) -> Option<(usize, usize)> {
    for (row, line) in lines.iter_mut().enumerate() {
        if let Some(at) = cursor_span(line) {
            let column = line.spans[..at].iter().map(Span::width).sum();
            if line.spans[at].content == CURSOR_CELL {
                line.spans[at].content = " ".into();
            }
            return Some((row, column));
        }
    }
    None
}

impl Painter<'_> {
    /// 从上到下：边线和标签页、问题、正文、备注、边线和按键提示。
    fn dialog(&self, note: Option<Vec<Line<'static>>>, limit: usize) -> Vec<Line<'static>> {
        let editing = note.is_some();
        let border = rule(self.width, self.theme.fg(Token::Accent));
        let mut lines = vec![border.clone()];
        if self.ask.several() {
            lines.extend([self.tabs(), Line::default()]);
        }
        lines.push(Line::default());
        let heading = self.heading();
        let mut bottom = vec![border];
        bottom.extend(self.footer());
        let mut after = vec![Line::default()];
        after.extend(if editing { None } else { self.saved_note() });
        after.extend(note.into_iter().flatten());

        let fixed = lines.len() + heading.len() + bottom.len();
        let room = limit.saturating_sub(fixed);
        // 题目页的正文先按剩下的高度收缩；太矮时不收缩，由下面整体滚动。
        let fit = Some(room.saturating_sub(after.len())).filter(|rows| *rows >= MIN_BODY);
        let body = match self.ask.question() {
            Some(_) => self.body(self.ask.page, fit),
            None => Body::from(self.review(editing)),
        };
        let spare = self.spare(&body, fit, bottom.len(), after.len(), editing);

        let mut focus = body.focus;
        let mut middle = body.lines;
        if editing {
            focus = Some(middle.len() + 1..middle.len() + after.len());
        }
        middle.extend(after);
        if middle.len() <= room {
            lines.extend(heading);
            lines.extend(middle);
            lines.extend(bottom);
            let blank = spare.min(limit - lines.len());
            lines.extend(std::iter::repeat_n(Line::default(), blank));
            return lines;
        }

        // 放不下：两端固定，中间滚动。连问题都固定不下时，问题跟着一起滚。
        if room >= MIN_BODY {
            lines.extend(heading);
        } else {
            focus = focus.map(|rows| rows.start + heading.len()..rows.end + heading.len());
            middle.splice(0..0, heading);
        }
        let room = limit.saturating_sub(lines.len() + bottom.len());
        if editing && focus.as_ref().is_some_and(|rows| rows.len() > room) {
            let row = middle.iter().position(|line| cursor_span(line).is_some());
            focus = row.map(|row| row..row + 1);
        }
        lines.extend(self.window(middle, room, focus).lines);
        lines.extend(bottom);
        lines.truncate(limit);
        lines
    }

    /// 要补几行空行，各页才一样高；翻页、移动光标时对话框不会忽高忽低。
    fn spare(
        &self,
        body: &Body,
        fit: Option<usize>,
        bottom: usize,
        after: usize,
        editing: bool,
    ) -> usize {
        let pages = 0..self.ask.questions.len();
        let heights = pages.map(|page| self.tallest(page, fit.filter(|_| page == self.ask.page)));
        let body_height = heights.max().unwrap_or(0).max(1);
        let bottom_height = if self.ask.several() {
            1 + SUBMIT_FOOTER
        } else {
            1 + FOOTER
        };
        // 写备注时让对话框长高，其余时候备注的那一行从空行里出。
        let note = if editing { 0 } else { after - 1 };
        (body_height + bottom_height).saturating_sub(body.lines.len() + bottom + note)
    }

    /// ` ←  ■ Layout   □ Features   ✓ Submit  →`：已答的实心，当前页有底色。
    fn tabs(&self) -> Line<'static> {
        let current = self
            .theme
            .fg(Token::Text)
            .patch(self.theme.bg(Token::SelectedBg));
        let mut spans = vec![Span::raw(" ← ")];
        for (index, page) in self.ask.pages[..self.ask.questions.len()]
            .iter()
            .enumerate()
        {
            let answered = page.answer.is_some();
            let style = if index == self.ask.page {
                current
            } else {
                self.theme.fg(if answered {
                    Token::Success
                } else {
                    Token::Muted
                })
            };
            let mark = if answered { "■" } else { "□" };
            spans.push(Span::styled(
                format!(" {mark} {} ", self.name(index)),
                style,
            ));
            spans.push(Span::raw(" "));
        }
        let style = if self.ask.question().is_none() {
            current
        } else if self.missing().is_empty() {
            self.theme.fg(Token::Success)
        } else {
            self.theme.fg(Token::Dim)
        };
        spans.extend([Span::styled(" ✓ Submit ", style), Span::raw(" →")]);
        truncate(&Line::from(spans), self.width, "")
    }

    /// 标签页上的名字，没写时用题号。
    fn name(&self, page: usize) -> String {
        match self.ask.questions[page].header.as_str() {
            "" => format!("Q{}", page + 1),
            header => header.to_owned(),
        }
    }

    /// 还没答的题。
    fn missing(&self) -> Vec<String> {
        (0..self.ask.questions.len())
            .filter(|page| self.ask.pages[*page].answer.is_none())
            .map(|page| self.name(page))
            .collect()
    }

    fn heading(&self) -> Vec<Line<'static>> {
        let Some(question) = self.ask.question() else {
            let mut lines = self.paragraph("Review your answers", self.theme.bold(Token::Accent));
            lines.push(Line::default());
            return lines;
        };
        let mut lines = Vec::new();
        // 有标签页时标签已经在上面了。
        if !self.ask.several() && !question.header.is_empty() {
            let badge = format!(" {} ", question.header);
            lines.extend(self.paragraph(&badge, self.theme.bg(Token::SelectedBg)));
            lines.push(Line::default());
        }
        let bold = Style::new().add_modifier(Modifier::BOLD);
        lines.extend(self.paragraph(&question.text, bold));
        lines.push(Line::default());
        lines
    }

    /// 左右各空一列，折行放下。
    fn paragraph(&self, text: &str, style: Style) -> Vec<Line<'static>> {
        self.padded(&[Span::styled(text.to_owned(), style)])
    }

    fn padded(&self, spans: &[Span<'static>]) -> Vec<Line<'static>> {
        let mut rows = wrap_spans(spans, self.width.saturating_sub(2));
        for row in &mut rows {
            row.spans.insert(0, Span::raw(" "));
        }
        rows
    }

    /// 靠左空一列，只占一行，放不下时截断。
    fn clipped(&self, text: &str, style: Style) -> Line<'static> {
        let line = Line::from(Span::styled(text.to_owned(), style));
        let mut line = truncate(&line, self.width.saturating_sub(1), "…");
        line.spans.insert(0, Span::raw(" "));
        line
    }

    /// 写过的备注留一行提示，例如 `Note for this answer: 只在开发环境 …`。
    fn saved_note(&self) -> Option<Line<'static>> {
        self.ask.question()?;
        let note = self.ask.pages[self.ask.page].note.as_deref()?;
        let (first, more) = match note.split_once('\n') {
            Some((first, _)) => (first, " …"),
            None => (note, ""),
        };
        let text = format!("Note for this answer: {first}{more}");
        Some(self.clipped(&text, self.theme.fg(Token::Dim)))
    }

    /// 提交页：答过的题和回答，最后是写给整组问题的备注。
    fn review(&self, editing: bool) -> Vec<Line<'static>> {
        let muted = self.theme.fg(Token::Muted);
        let text = self.theme.fg(Token::Text);
        let entry = |name: &str, answer: String| {
            let mut lines = self.paragraph(&format!(" ● {name}"), muted);
            lines.extend(self.padded(&[
                Span::raw("   "),
                Span::styled("→", muted),
                Span::raw(" "),
                Span::styled(answer, text),
            ]));
            lines
        };
        let mut lines = Vec::new();
        for (index, question) in self.ask.questions.iter().enumerate() {
            let page = &self.ask.pages[index];
            let Some(answer) = &page.answer else {
                continue;
            };
            lines.extend(entry(&self.name(index), summary(question, answer)));
            if let Some(note) = &page.note {
                let note = format!("     Note for this answer: {note}");
                lines.extend(self.paragraph(&note, self.theme.fg(Token::Dim)));
            }
        }
        if let Some(note) = &self.ask.pages[self.ask.page].note
            && !editing
        {
            lines.extend(entry("Note", note.clone()));
        }
        lines
    }

    fn footer(&self) -> Vec<Line<'static>> {
        let (typing, noting) = (self.ask.writing(), self.ask.note.is_some());
        let mut hints = vec!["Enter to select", "↑/↓ to navigate"];
        let mut lines = vec![Line::default()];
        if let Some(question) = self.ask.question() {
            if question.multiple {
                hints.push("Space to toggle");
            }
            if !typing && !noting {
                hints.push("n to add notes");
            }
            if self.ask.several() {
                hints.push("Tab to switch questions");
            }
            hints.extend(["Esc to cancel", "Ctrl+] to collapse"]);
        } else {
            if !noting {
                hints.push("n to add a note");
            }
            hints.push("Esc to cancel");
            let missing = self.missing();
            lines.push(if missing.is_empty() {
                self.clipped("Ready to submit your answers?", self.theme.fg(Token::Muted))
            } else {
                let text = format!(
                    "⚠ Answer remaining questions before submitting: {}",
                    missing.join(", ")
                );
                self.clipped(&text, self.theme.fg(Token::Warning))
            });
            for (index, label) in ["Submit answers", "Cancel"].into_iter().enumerate() {
                let active = !noting && self.ask.row == index;
                let style = if active {
                    self.theme.bold(Token::Accent)
                } else {
                    self.theme.fg(Token::Text)
                };
                let pointer = if active { POINTER } else { NO_POINTER };
                let line = Line::from(vec![
                    Span::raw(format!("{pointer}{}. ", index + 1)),
                    Span::styled(label, style),
                ]);
                lines.push(truncate(&line, self.width, ""));
            }
        }
        if typing || noting {
            hints.push("Shift+Enter for newline");
        }
        if typing {
            hints.push("Ctrl+U to clear");
        }
        lines.push(self.clipped(&hints.join(" · "), self.theme.fg(Token::Dim)));
        lines
    }

    /// 取出光标附近的 `rows` 行，两端还有内容时画上箭头；箭头不盖住光标所在的行。
    fn window(
        &self,
        mut lines: Vec<Line<'static>>,
        rows: usize,
        focus: Option<Range<usize>>,
    ) -> Body {
        let total = lines.len();
        if total <= rows {
            return Body { lines, focus };
        }
        if rows == 0 {
            return Body::default();
        }
        let start = focus.as_ref().map_or(0, |focus| {
            let lead = rows.saturating_sub(focus.len()) / 2;
            focus.start.saturating_sub(lead).min(total - rows)
        });
        lines.drain(..start);
        lines.truncate(rows);
        let focus =
            focus.map(|focus| focus.start.saturating_sub(start)..focus.end.saturating_sub(start));
        let (up, down) = (start > 0, start + rows < total);
        let mut mark = |row: usize, arrow: &'static str| {
            if !focus.as_ref().is_some_and(|focus| focus.contains(&row)) {
                lines[row] = Line::styled(arrow, self.theme.fg(Token::Dim));
            }
        };
        if up && down && rows == 1 {
            mark(0, "↕");
        } else {
            if up {
                mark(0, "↑");
            }
            if down && rows > 1 {
                mark(rows - 1, "↓");
            }
        }
        Body { lines, focus }
    }
}
