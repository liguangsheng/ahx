//! 选项的预览：够宽时放在选项右边，否则放在下面；高度不够时选项滚动、预览框缩短。

use super::*;
use crate::text::Format;

/// 左右并排至少要这么宽。
const SPLIT_WIDTH: usize = 100;
const GAP: usize = 2;
/// 预览框左边空出的一列。
const PADDING: usize = 1;
const MIN_LEFT: usize = 30;
const MIN_RIGHT: usize = 45;
/// 边框和框内左右留白占去的列数。
const FRAME: usize = 4;
const MIN_CONTENT: usize = 40;
/// 上下边框，以及框下面的空行和备注提示。
const BORDERS: usize = 2;
const HINT: usize = 2;
/// 预览连同边框和提示最多占多少行。
const MAX_BESIDE: usize = 20;
const MAX_BELOW: usize = 15;

/// 每题各选项排好的预览；没有预览的选项是 None。
pub(super) struct Previews {
    rows: Vec<Vec<Option<Vec<Line<'static>>>>>,
    /// 并排时左栏的宽度，各题相同，翻页时栏宽不变。
    left: Option<usize>,
}

impl Previews {
    pub(super) fn render(ask: &mut AskDialog, theme: &Theme, width: usize) -> Self {
        let left = (width >= SPLIT_WIDTH).then(|| left_width(&ask.questions, width));
        let block = left.map_or(width, |left| width.saturating_sub(left + GAP + PADDING));
        let content = block.saturating_sub(FRAME).max(1);
        let questions = ask.questions.iter().zip(&mut ask.pages);
        let rows = questions
            .map(|(question, page)| {
                let options = question.options.iter().zip(&mut page.previews);
                options
                    .map(|(option, markdown)| {
                        let text = option.preview.as_ref().filter(|_| !question.multiple)?;
                        let mut rows = markdown.render(text, content, Format::default(), theme);
                        // 代码块的 ``` 两行不用显示，外面已经有框了。
                        rows.retain(|row| !row.to_string().starts_with("```"));
                        Some(rows)
                    })
                    .collect()
            })
            .collect();
        Self { rows, left }
    }

    pub(super) fn any(&self, page: usize) -> bool {
        self.rows[page].iter().any(Option::is_some)
    }

    fn most_rows(&self) -> usize {
        let most = if self.left.is_some() {
            MAX_BESIDE
        } else {
            MAX_BELOW
        };
        most - BORDERS - HINT
    }
}

/// 左栏放得下最长的选项名；预览都很窄时把余下的宽度也给它，但不超过一半。
fn left_width(questions: &[Question], width: usize) -> usize {
    let mut names = MIN_LEFT;
    let mut preview = MIN_RIGHT;
    for question in questions {
        let labels = question.options.iter().map(|option| option.label.as_str());
        let longest = labels.chain([OWN_LABEL]).map(crate::text::width).max();
        let own_and_next = question.options.len() + 1 + usize::from(question.multiple);
        // 光标、编号，以及选定后的 ` ✔`。
        let wanted = longest.unwrap_or(0) + digits(own_and_next) + 4 + 2;
        names = names.max(wanted.min(width / 2).min(width - GAP - MIN_RIGHT));

        let previews = question.options.iter().filter_map(|o| o.preview.as_deref());
        let widest = previews
            .flat_map(|text| text.split('\n'))
            .map(crate::text::width);
        let widest = widest.max().unwrap_or(0).min(width - GAP - MIN_LEFT);
        preview = preview.max(widest + FRAME + PADDING);
    }
    let spare = width.saturating_sub(GAP + preview);
    names.max(spare).min(width - GAP - MIN_RIGHT).min(width / 2)
}

impl Painter<'_> {
    pub(super) fn beside_preview(&self, page: usize, room: Option<usize>) -> Body {
        match self.previews.left {
            Some(left) => self.side_by_side(page, left, room),
            None => self.stacked(page, room),
        }
    }

    /// 换到别的选项时预览最长能到多少行，据此给对话框留出固定的高度。
    pub(super) fn tallest_preview(&self, page: usize, room: Option<usize>) -> usize {
        let rows = self.previews.rows[page].iter();
        let content = rows.map(|rows| rows.as_ref().map_or(1, Vec::len)).max();
        let block = content.unwrap_or(0).min(self.previews.most_rows()) + BORDERS + HINT;
        let tallest = match self.previews.left {
            Some(left) => self.single_choice(page, left).lines.len().max(block),
            None => self.single_choice(page, self.width).lines.len() + 1 + block,
        };
        room.map_or(tallest, |room| tallest.min(room))
    }

    fn side_by_side(&self, page: usize, left: usize, room: Option<usize>) -> Body {
        let mut options = self.single_choice(page, left);
        if let Some(room) = room {
            options = self.window(options.lines, room, options.focus);
        }
        let right = self.width - left - GAP;
        let block = self.preview(page, right - PADDING, room);
        // 框靠右放，比框长的提示往左让。
        let frame = block.first().map_or(1, line_width).max(1);
        let rows = options.lines.len().max(block.len());
        options.lines.resize(rows, Line::default());
        for (line, preview) in options.lines.iter_mut().zip(block) {
            if preview.spans.is_empty() {
                continue;
            }
            let clipped = truncate(line, left, "");
            let lead = left - line_width(&clipped) + GAP;
            let room = right.saturating_sub(line_width(&preview));
            let pad = right
                .saturating_sub(frame)
                .max(PADDING)
                .min(room)
                .max(PADDING);
            *line = clipped;
            line.spans.push(Span::raw(" ".repeat(lead + pad)));
            line.spans.extend(truncate(&preview, right - pad, "").spans);
        }
        options
    }

    /// 选项在上，预览在下。放不下时先保证光标所在的选项和一个最小的预览框。
    fn stacked(&self, page: usize, room: Option<usize>) -> Body {
        let mut options = self.single_choice(page, self.width);
        let full = self.preview(page, self.width, None);
        let Some(room) = room.filter(|room| options.lines.len() + 1 + full.len() > *room) else {
            options.lines.push(Line::default());
            options.lines.extend(full);
            return options;
        };
        let focus = options.focus.as_ref().map_or(1, ExactSizeIterator::len);
        let left_over = |options_rows: usize| {
            let shown = options.lines.len().min(options_rows);
            full.len().min(room.saturating_sub(1 + shown))
        };
        // 光标上下各留一行画箭头；连最小的框都放不下时才放弃这两行。
        let mut rows = left_over(focus + 2);
        if rows < BORDERS + 1 {
            rows = left_over(focus);
        }
        let block = self.preview(page, self.width, Some(rows));
        let below = if block.is_empty() { 0 } else { 1 + block.len() };
        let mut body = self.window(
            options.lines,
            room.saturating_sub(below).max(1),
            options.focus,
        );
        if !block.is_empty() {
            body.lines.push(Line::default());
            body.lines.extend(block);
        }
        body
    }

    /// 带框的预览，下面空一行再写备注的提示。放不下时先去掉提示，再缩短内容；
    /// 连一行内容都放不下时整个不显示。
    fn preview(&self, page: usize, width: usize, room: Option<usize>) -> Vec<Line<'static>> {
        let option = self.ask.row;
        let rows = self.previews.rows[page]
            .get(option)
            .and_then(Option::as_ref);
        let missing = Span::styled("No preview available", self.theme.fg(Token::Dim));
        let missing = [Line::from(missing)];
        let content = rows.map_or(&missing[..], Vec::as_slice);
        let mut shown = content.len().min(self.previews.most_rows());
        let hint = room.is_none_or(|room| shown + BORDERS + HINT <= room);
        if let Some(room) = room
            && !hint
        {
            shown = shown.min(room.saturating_sub(BORDERS));
            if shown == 0 {
                return Vec::new();
            }
        }
        let mut lines = self.framed(&content[..shown], content.len() - shown, width);
        if hint {
            let text = match &self.ask.pages[page].note {
                _ if rows.is_none() || self.ask.note.is_some() => "",
                Some(_) => "Note saved: press n to edit",
                None => "Notes: press n to add notes",
            };
            lines.push(Line::default());
            lines.push(if text.is_empty() {
                Line::default()
            } else {
                Line::from(Span::styled(text, self.theme.fg(Token::Muted)))
            });
        }
        lines
    }

    /// 四边画框；`hidden` 是没显示的行数，写在下边线上。
    fn framed(&self, content: &[Line<'static>], hidden: usize, width: usize) -> Vec<Line<'static>> {
        let room = width.saturating_sub(FRAME).max(1);
        let widest = content.iter().map(|line| line_width(&trimmed(line))).max();
        let inner = widest.unwrap_or(0).max(MIN_CONTENT).min(room);
        let accent = self.theme.fg(Token::Accent);
        let dashes = inner + 2;
        let mut lines = vec![Line::from(Span::styled(
            format!("┌{}┐", "─".repeat(dashes)),
            accent,
        ))];
        lines.extend(content.iter().map(|line| {
            let mut line = truncate(line, inner, "");
            let pad = " ".repeat(inner - line_width(&line) + 1);
            line.spans.insert(0, Span::styled("│", accent));
            line.spans.insert(1, Span::raw(" "));
            line.spans.push(Span::raw(pad));
            line.spans.push(Span::styled("│", accent));
            line
        }));
        let bottom = if hidden == 0 {
            "─".repeat(dashes)
        } else {
            let label = format!(" ✂ ── {hidden} lines hidden ── ");
            let spare = dashes.saturating_sub(label.chars().count());
            format!(
                "{}{label}{}",
                "─".repeat(spare / 2),
                "─".repeat(spare - spare / 2)
            )
        };
        lines.push(Line::from(Span::styled(format!("└{bottom}┘"), accent)));
        lines
    }
}

fn trimmed(line: &Line<'static>) -> Line<'static> {
    let text = line.to_string();
    let width = crate::text::width(text.trim_end());
    truncate(line, width, "")
}
