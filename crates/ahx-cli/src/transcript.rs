//! 对话流：一项一项的内容，排成终端行后在视口里滚动。
//!
//! 长会话展开后有几十万行，所以只排视口附近的几项，其余等滚动到了再排。

mod block;
mod item;
mod shell;
#[cfg(test)]
mod tests;
mod tool;

pub(crate) use item::{Fact, Header, Item, NoticeKind, TurnSummary, grouped};
pub(crate) use shell::{ShellRun, ShellStatus};
pub(crate) use tool::{ToolCall, ToolOutput, ToolStatus};

use crate::{text::Markdown, theme::Theme};
use item::Key;
use ratatui::text::Line;
use std::{
    ops::Range,
    path::{Path, PathBuf},
};

/// 排版需要的外部条件。
#[derive(Clone, Copy)]
pub(crate) struct Env<'a> {
    pub(crate) theme: &'a Theme,
    pub(crate) width: usize,
    /// 展开工具输出。
    pub(crate) expanded: bool,
    pub(crate) hide_thinking: bool,
    pub(crate) workspace: &'a Path,
    pub(crate) home: Option<&'a Path>,
    pub(crate) spinner: &'static str,
    /// 转圈转到第几帧。
    pub(crate) frame: u64,
}

impl Env<'_> {
    fn shorten(&self, path: &str) -> String {
        tool::shorten(path, self.home)
    }

    /// 工具参数里的路径，`~` 和相对路径都换成绝对路径。
    fn absolute(&self, path: &str) -> PathBuf {
        match (path.strip_prefix('~'), self.home) {
            (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
                home.join(rest.trim_start_matches('/'))
            }
            _ => self.workspace.join(path),
        }
    }
}

/// 对话流里的一行：第几项的第几行。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Position {
    pub(crate) entry: usize,
    pub(crate) row: usize,
}

struct Entry {
    item: Item,
    markdown: Markdown,
    /// 单独点开或收起过，不随全局开关；thinking 记的是是否隐藏，其他记的是是否展开。
    fold: Option<bool>,
    /// 排好的行，开头包含与上一项之间的空行；内容或条件变了就重排。
    rendered: Option<(Key, Vec<Line<'static>>)>,
}

impl Entry {
    fn rows(&mut self, env: &Env<'_>) -> &[Line<'static>] {
        let mut env = *env;
        match (&self.item, self.fold) {
            (Item::Thinking(_), Some(hidden)) => env.hide_thinking = hidden,
            (_, Some(expanded)) => env.expanded = expanded,
            _ => {}
        }
        let key = self.item.key(&env);
        if self.rendered.as_ref().is_none_or(|(old, _)| *old != key) {
            let mut rows = self.item.render(&env, &mut self.markdown);
            if !rows.is_empty() {
                rows.insert(0, Line::default());
            }
            self.rendered = Some((key, rows));
        }
        self.rendered.as_ref().map_or(&[], |(_, rows)| rows)
    }
}

impl Entry {
    fn size(&self, width: usize) -> usize {
        match &self.rendered {
            Some((_, rows)) => rows.len(),
            None => self.item.estimated_rows(width),
        }
    }
}

/// 还没画到屏幕上的滚动请求；下次排版时才知道每项多高，到时再落实。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Scroll {
    #[default]
    Stay,
    By(isize),
    Page(isize),
    /// 上一条或下一条用户消息。
    Prompt(isize),
    /// 从头数第几行，没排过的项按估计的行数算。
    Row(usize),
    Start,
    End,
}

#[derive(Default)]
pub(crate) struct Transcript {
    entries: Vec<Entry>,
    /// 视口顶端固定在哪一行；None 表示跟着末尾走。
    anchor: Option<Position>,
    scroll: Scroll,
    /// 上次排版的结果。
    top: Position,
    height: usize,
    /// 正在流式追加的那一项。
    live: Option<usize>,
}

// 内容
impl Transcript {
    pub(crate) fn items(&self) -> impl DoubleEndedIterator<Item = &Item> {
        self.entries.iter().map(|entry| &entry.item)
    }

    /// 这一轮里有工具在计时，要不断重画。
    pub(crate) fn ticking(&self) -> bool {
        let turn = self.items().rev();
        let mut turn = turn.take_while(|item| !matches!(item, Item::User(_)));
        turn.any(|item| matches!(item, Item::Tool(call) if call.ticking()))
    }

    pub(crate) fn clear(&mut self) {
        *self = Self {
            height: self.height,
            ..Self::default()
        };
    }

    pub(crate) fn push(&mut self, item: Item) {
        // 流式输出时插进来的提示不打断正在写的回复，后面的字还接在原来那一项上。
        if !matches!(item, Item::Notice { .. }) {
            self.live = None;
        }
        self.entries.push(Entry {
            item,
            markdown: Markdown::default(),
            fold: None,
            rendered: None,
        });
    }

    /// 一句操作结果；上一项也是这种提示时替换掉它。
    pub(crate) fn status(&mut self, text: impl Into<String>) {
        let item = Item::Notice {
            kind: NoticeKind::Status,
            text: text.into(),
        };
        if let Some(last) = self.entries.last_mut()
            && matches!(
                last.item,
                Item::Notice {
                    kind: NoticeKind::Status,
                    ..
                }
            )
        {
            last.item = item;
            last.rendered = None;
        } else {
            self.push(item);
        }
    }

    /// 请求失败的说明；重试时同样的错误只留一条。
    pub(crate) fn fail(&mut self, item: Item) {
        let same = match (self.entries.last().map(|entry| &entry.item), &item) {
            (Some(Item::Notice { text: last, .. }), Item::Notice { text, .. }) => last == text,
            _ => false,
        };
        if !same {
            self.push(item);
        }
    }

    /// 流式追加 thinking；换成别的内容后另起一项。
    pub(crate) fn think(&mut self, delta: &str) {
        match self.live_text(|item| matches!(item, Item::Thinking(_))) {
            Some(text) => text.push_str(delta),
            None => self.begin(Item::Thinking(delta.to_owned())),
        }
    }

    /// 流式追加回复正文。
    pub(crate) fn reply(&mut self, delta: &str) {
        match self.live_text(|item| matches!(item, Item::Reply(_))) {
            Some(text) => text.push_str(delta),
            None => self.begin(Item::Reply(delta.to_owned())),
        }
    }

    /// 一条消息结束，之后的增量属于下一条。
    pub(crate) fn end_message(&mut self) {
        self.live = None;
    }

    fn begin(&mut self, item: Item) {
        self.push(item);
        self.live = Some(self.entries.len() - 1);
    }

    fn live_text(&mut self, wanted: impl Fn(&Item) -> bool) -> Option<&mut String> {
        let entry = self.entries.get_mut(self.live?)?;
        if !wanted(&entry.item) {
            return None;
        }
        entry.rendered = None;
        match &mut entry.item {
            Item::Thinking(text) | Item::Reply(text) => Some(text),
            _ => None,
        }
    }

    /// 修改编号为 `id` 的工具调用。
    pub(crate) fn update_tool(&mut self, id: &str, change: impl FnOnce(&mut ToolCall)) {
        for entry in self.entries.iter_mut().rev() {
            if let Item::Tool(call) = &mut entry.item
                && call.id == id
            {
                change(call);
                entry.rendered = None;
                return;
            }
        }
    }

    /// 还没有结果的调用一律记为失败，例如被中断时。
    pub(crate) fn fail_running_tools(&mut self, reason: &str) {
        for entry in &mut self.entries {
            if let Item::Tool(call) = &mut entry.item
                && call.status == ToolStatus::Running
            {
                call.fail(reason);
                entry.rendered = None;
            }
        }
    }

    /// 修改正在执行的 `!` 命令，同时只会有一条。
    pub(crate) fn update_shell(&mut self, change: impl FnOnce(&mut ShellRun)) {
        for entry in self.entries.iter_mut().rev() {
            if let Item::Shell(run) = &mut entry.item
                && run.running()
            {
                change(run);
                entry.rendered = None;
                return;
            }
        }
    }
}

// 折叠
impl Transcript {
    /// 点一下单独展开或收起某一项。
    pub(crate) fn toggle(&mut self, entry: usize, expanded: bool, hide_thinking: bool) {
        if let Some(entry) = self.entries.get_mut(entry) {
            let default = match entry.item {
                Item::Thinking(_) => hide_thinking,
                _ if entry.item.folds() => expanded,
                _ => return,
            };
            entry.fold = Some(!entry.fold.unwrap_or(default));
        }
    }

    /// 全部重新跟随全局开关。
    pub(crate) fn reset_folds(&mut self) {
        for entry in &mut self.entries {
            entry.fold = None;
        }
    }
}

// 视口
impl Transcript {
    pub(crate) fn scroll_by(&mut self, rows: isize) {
        self.scroll = match self.scroll {
            Scroll::By(pending) => Scroll::By(pending + rows),
            _ => Scroll::By(rows),
        };
    }

    pub(crate) fn scroll_page(&mut self, pages: isize) {
        self.scroll = Scroll::Page(pages);
    }

    /// 上一条（负数）或下一条用户消息。
    pub(crate) fn scroll_to_prompt(&mut self, step: isize) {
        self.scroll = Scroll::Prompt(step);
    }

    pub(crate) fn scroll_to_start(&mut self) {
        self.scroll = Scroll::Start;
    }

    pub(crate) fn scroll_to_end(&mut self) {
        self.scroll = Scroll::End;
    }

    /// 视口是否停在末尾，跟着新内容走。
    pub(crate) fn following(&self) -> bool {
        self.anchor.is_none()
    }

    /// 落实滚动并排好视口里的行，从上到下返回它们的位置；内容不满一屏时少于 `height`。
    pub(crate) fn lay_out(&mut self, env: &Env<'_>, height: usize) -> Vec<Position> {
        self.height = height;
        let start = match self.anchor {
            Some(anchor) => self.clamp(anchor, env),
            None => self.top_of_end(env, height),
        };
        let scroll = std::mem::take(&mut self.scroll);
        // 翻一页留两行重叠，方便接着读。
        let page = height.saturating_sub(2).max(1).cast_signed();
        let start = match scroll {
            Scroll::Stay => start,
            Scroll::By(rows) => self.moved(start, rows, env),
            Scroll::Page(pages) => self.moved(start, pages * page, env),
            Scroll::Prompt(step) => self.prompt_near(start, step),
            Scroll::Row(row) => self.position_of(row, env.width),
            Scroll::Start => Position::default(),
            Scroll::End => self.top_of_end(env, height),
        };

        // 往下不足一屏时贴住末尾；停在末尾就继续跟着走。
        let end = self.top_of_end(env, height);
        let start = start.min(end);
        let was_following = self.anchor.is_none() && scroll == Scroll::Stay;
        self.anchor = (start < end && !was_following).then_some(start);
        self.top = start;
        self.rows_from(start, height, env)
    }

    /// 某一行的内容；只有最近一次 `lay_out` 返回的位置保证取得到。
    pub(crate) fn line(&self, at: Position) -> Option<&Line<'static>> {
        let (_, rows) = self.entries.get(at.entry)?.rendered.as_ref()?;
        rows.get(at.row)
    }

    /// 两个位置之间（含两端）已经排好的行。
    pub(crate) fn lines_between(
        &self,
        from: Position,
        to: Position,
    ) -> impl Iterator<Item = (Position, &Line<'static>)> {
        let entries = self.entries.iter().enumerate();
        entries
            .skip(from.entry)
            .take((to.entry + 1).saturating_sub(from.entry))
            .filter_map(|(index, entry)| Some((index, &entry.rendered.as_ref()?.1)))
            .flat_map(|(entry, rows)| {
                let rows = rows.iter().enumerate();
                rows.map(move |(row, line)| (Position { entry, row }, line))
            })
            .filter(move |(at, _)| from <= *at && *at <= to)
    }

    /// 滚动条滑块占视口的哪几行；内容不满一屏时没有滚动条。
    pub(crate) fn thumb(&self, width: usize) -> Option<Range<usize>> {
        let (hidden, above) = self.overflow(width)?;
        let height = self.height;
        let size = rounded(height * height, hidden + height).clamp(height.min(2), height);
        let top = rounded(above.min(hidden) * (height - size), hidden);
        Some(top..top + size)
    }

    /// 把滑块顶端拖到视口的第几行。
    pub(crate) fn drag_thumb(&mut self, top: usize, width: usize) {
        let (Some((hidden, _)), Some(thumb)) = (self.overflow(width), self.thumb(width)) else {
            return;
        };
        let track = (self.height - thumb.len()).max(1);
        self.scroll = Scroll::Row(rounded(top.min(track) * hidden, track));
    }

    /// 视口外共有多少行，其中多少行在上方；没排过的项按字数估计。
    fn overflow(&self, width: usize) -> Option<(usize, usize)> {
        let sizes = self.entries.iter().map(|entry| entry.size(width));
        let above: usize = sizes.clone().take(self.top.entry).sum();
        let hidden = sizes.sum::<usize>().checked_sub(self.height)?;
        (hidden > 0).then_some((hidden, above + self.top.row))
    }

    fn position_of(&self, mut row: usize, width: usize) -> Position {
        for (entry, item) in self.entries.iter().enumerate() {
            let size = item.size(width);
            if row < size {
                return Position { entry, row };
            }
            row -= size;
        }
        Position {
            entry: self.entries.len(),
            row: 0,
        }
    }

    fn prompt_near(&self, from: Position, step: isize) -> Position {
        let prompt = |entry: &usize| matches!(self.entries[*entry].item, Item::User(_));
        // 前面有一行空行，停在消息块的第一行。
        let at = |entry| Position { entry, row: 1 };
        if step < 0 {
            let mut before = (0..self.entries.len()).rev().filter(prompt).map(at);
            before.find(|at| *at < from).unwrap_or_default()
        } else {
            let mut after = (0..self.entries.len()).filter(prompt).map(at);
            after.find(|at| *at > from).unwrap_or(Position {
                entry: self.entries.len(),
                row: 0,
            })
        }
    }

    fn rows(&mut self, entry: usize, env: &Env<'_>) -> usize {
        self.entries
            .get_mut(entry)
            .map_or(0, |entry| entry.rows(env).len())
    }

    /// 内容变短后，原来的位置可能已经不存在。
    fn clamp(&mut self, at: Position, env: &Env<'_>) -> Position {
        if self.entries.is_empty() {
            return Position::default();
        }
        let entry = at.entry.min(self.entries.len() - 1);
        let rows = self.rows(entry, env);
        Position {
            entry,
            row: at.row.min(rows.saturating_sub(1)),
        }
    }

    /// 贴住末尾时视口顶端的位置；内容不满一屏时是开头。
    fn top_of_end(&mut self, env: &Env<'_>, height: usize) -> Position {
        let mut need = height;
        for entry in (0..self.entries.len()).rev() {
            let rows = self.rows(entry, env);
            if rows >= need {
                return Position {
                    entry,
                    row: rows - need,
                };
            }
            need -= rows;
        }
        Position::default()
    }

    fn moved(&mut self, from: Position, rows: isize, env: &Env<'_>) -> Position {
        let mut at = from;
        let mut left = rows.unsigned_abs();
        if rows < 0 {
            while left > at.row {
                if at.entry == 0 {
                    return Position::default();
                }
                left -= at.row;
                at.entry -= 1;
                at.row = self.rows(at.entry, env);
            }
            at.row -= left;
            return at;
        }
        while at.entry < self.entries.len() {
            let rows = self.rows(at.entry, env);
            if at.row + left < rows {
                at.row += left;
                return at;
            }
            left -= rows - at.row;
            at = Position {
                entry: at.entry + 1,
                row: 0,
            };
        }
        at
    }

    fn rows_from(&mut self, start: Position, height: usize, env: &Env<'_>) -> Vec<Position> {
        let mut visible = Vec::with_capacity(height);
        let mut row = start.row;
        for entry in start.entry..self.entries.len() {
            let rows = self.rows(entry, env);
            while row < rows && visible.len() < height {
                visible.push(Position { entry, row });
                row += 1;
            }
            if visible.len() == height {
                break;
            }
            row = 0;
        }
        visible
    }
}

/// 四舍五入的除法。
fn rounded(value: usize, divisor: usize) -> usize {
    (value + divisor / 2) / divisor
}
