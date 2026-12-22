//! 输入框的文本编辑器：多行文字、撤销、剪切环、历史和大段粘贴。键位与行为同 Pi。

mod history;
mod keys;
mod layout;
mod segment;
#[cfg(test)]
mod tests;

pub(crate) use keys::Outcome;

use history::History;
use layout::{Row, layout};
use segment::{Pastes, next_marker, segments, word_left, word_right};

const UNDO_LIMIT: usize = 1000;
/// 粘贴超过这么多行或字，就用 `[paste #1 +123 lines]` 代替原文。
const PASTE_LINES: usize = 10;
const PASTE_CHARS: usize = 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cursor {
    line: usize,
    /// 行内的字节位置，总在字形边界上。
    column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Content {
    lines: Vec<String>,
    cursor: Cursor,
    pastes: Pastes,
}

impl Default for Content {
    fn default() -> Self {
        Self {
            lines: vec![String::new()],
            cursor: Cursor::default(),
            pastes: Pastes::new(),
        }
    }
}

/// 上一个动作的种类：连续剪切并成一条，连续打字并成一次撤销。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Last {
    #[default]
    Other,
    Typing,
    Kill,
    Yank,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Backward,
    Forward,
}

#[derive(Default)]
pub(crate) struct Editor {
    content: Content,
    undo: Vec<Content>,
    kills: Vec<String>,
    history: History,
    last: Last,
    /// 上下移动时想停在的显示列；经过短行后还能回来。
    goal: Option<usize>,
    /// 等待输入要跳到的字符。
    jump: Option<Direction>,
    /// 上次显示的宽度、行数上限和滚动位置，上下移动按显示的行计算。
    width: usize,
    page: usize,
    scroll: usize,
}

/// 输入框要显示的几行。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) rows: Vec<String>,
    /// 光标在第几行、哪个字节位置。
    pub(crate) cursor: (usize, usize),
    /// 上方和下方没显示出来的行数。
    pub(crate) above: usize,
    pub(crate) below: usize,
}

// 读取与整体替换
impl Editor {
    pub(crate) fn text(&self) -> String {
        self.content.lines.join("\n")
    }

    /// 写的是不是 `!` 命令；开头的空白不算。
    pub(crate) fn is_shell_command(&self) -> bool {
        let mut chars = self.content.lines.iter().flat_map(|line| line.chars());
        chars.find(|c| !c.is_whitespace()) == Some('!')
    }

    /// 粘贴标记换回原文后的内容。
    pub(crate) fn expanded(&self) -> String {
        let mut output = String::new();
        for (index, line) in self.content.lines.iter().enumerate() {
            if index > 0 {
                output.push('\n');
            }
            let mut done = 0;
            let mut search = 0;
            while let Some((start, end, id)) = next_marker(line, search) {
                search = end;
                if let Some(paste) = self.content.pastes.get(&id) {
                    output.push_str(&line[done..start]);
                    output.push_str(paste);
                    done = end;
                }
            }
            output.push_str(&line[done..]);
        }
        output
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.content.lines == [""]
    }

    /// 光标在第几行，以及这一行光标前的文字；补全只看这一段。
    pub(crate) fn before_cursor(&self) -> (usize, &str) {
        let Cursor { line, column } = self.content.cursor;
        (line, &self.content.lines[line][..column])
    }

    /// 换掉全部内容，光标放在末尾；可以撤销。
    pub(crate) fn set_text(&mut self, text: &str) {
        let text = normalize(text);
        if self.text() != text {
            self.snapshot();
        }
        self.leave_history();
        self.replace(&text, Direction::Forward);
    }

    /// 把光标前最后 `length` 个字节换成 `text`，用于补全。
    pub(crate) fn complete(&mut self, length: usize, text: &str) {
        self.snapshot();
        self.leave_history();
        let Cursor { line, column } = self.content.cursor;
        let from = column.saturating_sub(length);
        self.content.lines[line].replace_range(from..column, "");
        self.move_to(line, from);
        self.insert(text);
    }

    /// 取走内容准备发送，粘贴标记换回原文。
    pub(crate) fn take(&mut self) -> String {
        let text = self.expanded().trim().to_owned();
        self.content = Content::default();
        self.undo.clear();
        self.leave_history();
        self.goal = None;
        self.scroll = 0;
        text
    }

    pub(crate) fn remember(&mut self, prompt: &str) {
        self.history.add(prompt);
    }

    pub(crate) fn forget_history(&mut self) {
        self.history.clear();
    }

    /// 粘贴。大段文字只留一个标记，发送时换回原文。
    pub(crate) fn paste(&mut self, text: &str) {
        self.snapshot();
        self.leave_history();
        let mut text: String = normalize(text)
            .chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .collect();
        // 紧跟在单词后面粘贴路径时补一个空格。
        let after_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if text.starts_with(['/', '~', '.']) && self.before_cursor().1.ends_with(after_word) {
            text.insert(0, ' ');
        }
        let lines = text.split('\n').count();
        let chars = text.chars().count();
        if lines > PASTE_LINES || chars > PASTE_CHARS {
            let id = self.content.pastes.keys().last().map_or(1, |id| id + 1);
            let size = if lines > PASTE_LINES {
                format!("+{lines} lines")
            } else {
                format!("{chars} chars")
            };
            self.content.pastes.insert(id, text.into());
            text = format!("[paste #{id} {size}]");
        }
        self.insert(&text);
    }

    fn replace(&mut self, text: &str, end: Direction) {
        self.content = Content {
            lines: text.split('\n').map(str::to_owned).collect(),
            ..Content::default()
        };
        if end == Direction::Forward {
            let line = self.content.lines.len() - 1;
            self.move_to(line, self.content.lines[line].len());
        } else {
            self.move_to(0, 0);
        }
        self.scroll = 0;
    }

    fn leave_history(&mut self) {
        self.history.leave();
        self.last = Last::Other;
    }

    fn snapshot(&mut self) {
        if self.undo.len() == UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.undo.push(self.content.clone());
    }
}

/// 统一换行符，制表符换成 4 个空格。
fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
}

// 编辑
impl Editor {
    /// 在光标处插入，不记撤销。
    fn insert(&mut self, text: &str) {
        let Cursor { line, column } = self.content.cursor;
        let tail = self.content.lines[line].split_off(column);
        let mut parts = text.split('\n');
        self.content.lines[line].push_str(parts.next().unwrap_or_default());
        let mut at = line;
        for part in parts {
            at += 1;
            self.content.lines.insert(at, part.to_owned());
        }
        let column = self.content.lines[at].len();
        self.content.lines[at].push_str(&tail);
        self.move_to(at, column);
    }

    fn type_char(&mut self, c: char) {
        // 一个词连同前面的空格算一次撤销。
        if c.is_whitespace() || self.last != Last::Typing {
            self.snapshot();
        }
        self.history.leave();
        self.insert(c.encode_utf8(&mut [0; 4]));
        self.last = Last::Typing;
    }

    fn new_line(&mut self) {
        self.snapshot();
        self.leave_history();
        self.insert("\n");
    }

    /// 删掉光标与 `to` 之间的文字并返回它。
    fn remove_to(&mut self, to: Cursor) -> String {
        let cursor = self.content.cursor;
        let (from, to) = if (to.line, to.column) < (cursor.line, cursor.column) {
            (to, cursor)
        } else {
            (cursor, to)
        };
        let removed = if from.line == to.line {
            self.content.lines[from.line]
                .drain(from.column..to.column)
                .collect()
        } else {
            // 只会跨一个换行符。
            let next = self.content.lines.remove(to.line);
            self.content.lines[from.line].push_str(&next);
            "\n".to_owned()
        };
        self.move_to(from.line, from.column);
        removed
    }

    fn delete(&mut self, direction: Direction) {
        let Some(to) = self.step(direction) else {
            self.last = Last::Other;
            return;
        };
        self.snapshot();
        self.leave_history();
        let removed = self.remove_to(to);
        if let Some((0, end, id)) = next_marker(&removed, 0)
            && end == removed.len()
            && self.content.pastes.remove(&id).is_some()
        {
            self.renumber_pastes(id);
        }
    }

    /// 删掉一个标记后，后面的编号往前补：`[paste #3]` 变成 `[paste #2]`。
    fn renumber_pastes(&mut self, removed: usize) {
        let pastes = std::mem::take(&mut self.content.pastes);
        for line in &mut self.content.lines {
            let mut search = 0;
            while let Some((start, end, id)) = next_marker(line, search) {
                search = end;
                if id > removed && pastes.contains_key(&id) {
                    let number = start + "[paste #".len();
                    let digits = id.to_string().len();
                    let new = (id - 1).to_string();
                    search = end + new.len() - digits;
                    line.replace_range(number..number + digits, &new);
                }
            }
        }
        self.content.pastes = pastes
            .into_iter()
            .map(|(id, text)| (if id > removed { id - 1 } else { id }, text))
            .collect();
    }

    /// 剪切到 `to`；连续剪切并进同一条。
    fn kill(&mut self, to: Option<Cursor>, direction: Direction) {
        let Some(to) = to else {
            return;
        };
        self.snapshot();
        self.history.leave();
        let text = self.remove_to(to);
        match self.kills.last_mut().filter(|_| self.last == Last::Kill) {
            Some(last) if direction == Direction::Backward => last.insert_str(0, &text),
            Some(last) => last.push_str(&text),
            None => self.kills.push(text),
        }
        self.last = Last::Kill;
    }

    fn yank(&mut self) {
        let Some(text) = self.kills.last().cloned() else {
            return;
        };
        self.snapshot();
        self.history.leave();
        self.insert(&text);
        self.last = Last::Yank;
    }

    /// 紧接着粘贴之后，换成更早剪切的一条。
    fn yank_older(&mut self) {
        if self.last != Last::Yank || self.kills.len() < 2 {
            return;
        }
        // 粘贴前的内容正好是最近一次撤销记录。
        let Some(before) = self.undo.last().cloned() else {
            return;
        };
        self.content = before;
        self.kills.rotate_right(1);
        let text = self.kills[self.kills.len() - 1].clone();
        self.insert(&text);
        self.last = Last::Yank;
    }

    fn undo(&mut self) {
        self.history.leave();
        if let Some(content) = self.undo.pop() {
            self.content = content;
            self.last = Last::Other;
            self.goal = None;
        }
    }
}

// 光标
impl Editor {
    fn move_to(&mut self, line: usize, column: usize) {
        self.content.cursor = Cursor { line, column };
        self.goal = None;
    }

    fn line(&self) -> &str {
        &self.content.lines[self.content.cursor.line]
    }

    /// 左右一个字的位置，行首行尾跨到相邻的行；到头时返回 None。
    fn step(&self, direction: Direction) -> Option<Cursor> {
        let Cursor { line, column } = self.content.cursor;
        let text = self.line();
        match direction {
            Direction::Backward if column > 0 => {
                let before = segments(&text[..column], &self.content.pastes);
                let start = before.last().map_or(0, |segment| segment.start);
                Some(Cursor {
                    line,
                    column: start,
                })
            }
            Direction::Forward if column < text.len() => {
                let after = segments(&text[column..], &self.content.pastes);
                let length = after.first().map_or(0, segment::Segment::end);
                Some(Cursor {
                    line,
                    column: column + length,
                })
            }
            _ => self.over_line_break(direction),
        }
    }

    fn over_line_break(&self, direction: Direction) -> Option<Cursor> {
        let line = self.content.cursor.line;
        match direction {
            Direction::Backward => {
                let line = line.checked_sub(1)?;
                Some(Cursor {
                    line,
                    column: self.content.lines[line].len(),
                })
            }
            Direction::Forward => (line + 1 < self.content.lines.len()).then_some(Cursor {
                line: line + 1,
                column: 0,
            }),
        }
    }

    /// 左右一个词的位置。
    fn step_word(&self, direction: Direction) -> Option<Cursor> {
        let Cursor { line, column } = self.content.cursor;
        let (text, pastes) = (self.line(), &self.content.pastes);
        let column = match direction {
            Direction::Backward if column > 0 => word_left(text, column, pastes),
            Direction::Forward if column < text.len() => word_right(text, column, pastes),
            _ => return self.over_line_break(direction),
        };
        Some(Cursor { line, column })
    }

    /// 行首或行尾；已经在那里时返回跨过换行符的位置，剪切时会把两行接起来。
    fn line_end(&self, direction: Direction) -> Option<Cursor> {
        let Cursor { line, column } = self.content.cursor;
        let end = match direction {
            Direction::Backward => 0,
            Direction::Forward => self.line().len(),
        };
        if column == end {
            self.over_line_break(direction)
        } else {
            Some(Cursor { line, column: end })
        }
    }

    fn go(&mut self, to: Option<Cursor>) {
        self.last = Last::Other;
        if let Some(to) = to {
            self.move_to(to.line, to.column);
        }
    }

    fn rows(&self) -> Vec<Row> {
        layout(&self.content.lines, self.width.max(1), &self.content.pastes)
    }

    fn current_row(&self, rows: &[Row]) -> usize {
        let Cursor { line, column } = self.content.cursor;
        rows.iter()
            .rposition(|row| row.line == line && row.start <= column)
            .unwrap_or(0)
    }

    /// 上下移动若干显示行，尽量停在原来的列。
    fn move_rows(&mut self, delta: isize) {
        self.last = Last::Other;
        let rows = self.rows();
        let current = self.current_row(&rows);
        let target = current.saturating_add_signed(delta).min(rows.len() - 1);
        if target == current {
            return;
        }
        let row = rows[current];
        let column = self.content.cursor.column;
        let goal = self
            .goal
            .unwrap_or_else(|| crate::text::width(&self.line()[row.start..column]));
        self.content.cursor = self.column_at(&rows, target, goal);
        self.goal = Some(goal);
    }

    /// 某一显示行里第 `goal` 列对应的位置。
    fn column_at(&self, rows: &[Row], index: usize, goal: usize) -> Cursor {
        let row = rows[index];
        let line = &self.content.lines[row.line];
        // 折行处的末尾属于下一行，只能停在最后一个字之前。
        let continues = rows
            .get(index + 1)
            .is_some_and(|next| next.line == row.line);
        let mut column = row.start;
        let mut used = 0;
        for segment in segments(line, &self.content.pastes) {
            if segment.end() <= row.start {
                continue;
            }
            // 被折到这一行的标记从上一行开始，光标只能停在它的开头。
            if segment.start < row.start {
                column = segment.start;
                used += segment.width();
                if used > goal {
                    break;
                }
                continue;
            }
            if segment.start >= row.end {
                break;
            }
            column = segment.start;
            if used + segment.width() > goal {
                break;
            }
            used += segment.width();
            if !(continues && segment.end() >= row.end) {
                column = segment.end();
            }
        }
        Cursor {
            line: row.line,
            column,
        }
    }

    fn jump_to(&mut self, target: char, direction: Direction) {
        self.last = Last::Other;
        let Cursor { line, column } = self.content.cursor;
        let lines = &self.content.lines;
        let found = match direction {
            Direction::Forward => {
                let after = lines[line][column..]
                    .chars()
                    .next()
                    .map_or(column, |c| column + c.len_utf8());
                lines[line][after..]
                    .find(target)
                    .map(|at| (line, after + at))
                    .or_else(|| {
                        (line + 1..lines.len())
                            .find_map(|line| Some((line, lines[line].find(target)?)))
                    })
            }
            Direction::Backward => lines[line][..column]
                .rfind(target)
                .map(|at| (line, at))
                .or_else(|| {
                    (0..line)
                        .rev()
                        .find_map(|line| Some((line, lines[line].rfind(target)?)))
                }),
        };
        if let Some((line, column)) = found {
            self.move_to(line, column);
        }
    }
}

// 显示
impl Editor {
    /// 折成 `width` 列，最多取 `limit` 行，保证看得到光标。
    pub(crate) fn view(&mut self, width: usize, limit: usize) -> View {
        self.width = width;
        self.page = limit;
        let rows = self.rows();
        let current = self.current_row(&rows);
        let limit = limit.max(1);
        self.scroll = self
            .scroll
            .min(current)
            .max((current + 1).saturating_sub(limit))
            .min(rows.len().saturating_sub(limit));
        let shown = &rows[self.scroll..rows.len().min(self.scroll + limit)];
        View {
            rows: shown
                .iter()
                .map(|row| self.content.lines[row.line][row.start..row.end].to_owned())
                .collect(),
            cursor: (
                current - self.scroll,
                self.content.cursor.column - rows[current].start,
            ),
            above: self.scroll,
            below: rows.len() - self.scroll - shown.len(),
        }
    }

    /// 点击显示出来的第 `row` 行、第 `column` 列，把光标移过去。
    pub(crate) fn click(&mut self, row: usize, column: usize) {
        let rows = self.rows();
        let index = self.scroll + row;
        if index < rows.len() {
            self.leave_history();
            let to = self.column_at(&rows, index, column);
            self.move_to(to.line, to.column);
        }
    }
}
