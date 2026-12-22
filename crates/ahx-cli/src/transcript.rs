//! 对话流：一项一项的内容，排成终端行后在视口里滚动。
//!
//! 长会话展开后有几十万行，所以只排视口附近的几项，其余等滚动到了再排。

mod block;
mod header;
mod item;
mod shell;
#[cfg(test)]
mod tests;
mod tool;
mod turn;

pub(crate) use block::GUTTER;
use block::INDENT;
pub(crate) use header::Header;
pub(crate) use item::{Fact, Item, NoticeKind, Thought, grouped};
pub(crate) use shell::{ShellRun, ShellStatus};
pub(crate) use tool::{ToolCall, ToolOutput, ToolStatus};
pub(crate) use turn::{ABORTED, CANCELLED, DONE, FAILED, TurnSummary};

use crate::{
    text::{Markdown, width},
    theme::Theme,
};
use item::{Drawn, Key};
use ratatui::text::Line;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::Instant,
};
use turn::Turn;

/// 排版需要的外部条件。
#[derive(Clone, Copy)]
pub(crate) struct Env<'a> {
    pub(crate) theme: &'a Theme,
    pub(crate) width: usize,
    /// 展开收起的过程和工具输出。
    pub(crate) expanded: bool,
    pub(crate) hide_thinking: bool,
    pub(crate) workspace: &'a Path,
    pub(crate) home: Option<&'a Path>,
}

impl Env<'_> {
    /// 工作区里的路径写成相对路径，家目录写成 `~`。
    fn shorten(&self, path: &str) -> String {
        tool::shorten(path, self.workspace, self.home)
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

/// 一项内容显示到什么程度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    /// 没有可显示的，例如只有空白的思考。
    Empty,
    Shown,
    /// 过程收起后仍然显示，例如用户对提问的回答。
    Lasting,
}

/// 与上一个显示出来的项之间的空行。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Gap {
    /// 过程里的步骤一行接一行。
    None,
    #[default]
    Blank,
    /// 空行上接着画过程的竖线。
    Railed,
}

/// 一项在对话流里的位置，决定前面空不空行、左边画不画竖线。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Place {
    gap: Gap,
    railed: bool,
}

struct Entry {
    item: Item,
    markdown: Markdown,
    presence: Presence,
    /// 是哪一轮的过程，记的是收起后那一行的下标；回答、用户消息等为 None。
    step_of: Option<usize>,
    /// 出自第几条助手消息。
    message: usize,
    /// 单独点开或收起过，不随全局开关；thinking 记的是是否隐藏，其他记的是是否展开。
    fold: Option<bool>,
    /// 排好的行，开头包含与上一项之间的空行；内容或条件变了就重排。
    rendered: Option<(Key, Drawn)>,
}

impl Entry {
    /// 内容变了，下次重新排。
    fn changed(&mut self) {
        self.presence = self.item.presence();
        self.rendered = None;
    }

    /// 点一下会不会变样；提示只有在过程里才收成一行。
    fn folds(&self) -> bool {
        match self.item {
            Item::Thinking(_) => true,
            Item::Notice { .. } => self.step_of.is_some(),
            _ => self.item.folds(),
        }
    }

    fn rows(&mut self, env: &Env<'_>, place: Place) -> &[Line<'static>] {
        let mut env = *env;
        match (&self.item, self.fold) {
            (Item::Thinking(_), Some(hidden)) => env.hide_thinking = hidden,
            (_, Some(expanded)) => env.expanded = expanded,
            _ => {}
        }
        let key = self.item.key(&env, place);
        if self.rendered.as_ref().is_none_or(|(old, _)| *old != key) {
            let drawn = self.item.render(&env, place, &mut self.markdown);
            self.rendered = Some((key, drawn));
        }
        self.rendered.as_ref().map_or(&[], |(_, drawn)| &drawn.rows)
    }

    fn size(&self, width: usize) -> usize {
        match &self.rendered {
            Some((_, drawn)) => drawn.rows.len(),
            None if self.presence == Presence::Empty => 0,
            None => self.item.estimated_rows(width),
        }
    }
}

/// 光扫过的地方：一行里的哪几列。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Light {
    /// 正在执行，左边还要画转圈。
    Running(Range<usize>),
    /// 刚收起的过程。
    Folded(Range<usize>),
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
    turn: Option<Turn>,
    /// 已经收到几条完整的助手消息。
    message: usize,
    /// 全局的展开开关，取自上次排版。
    expanded: bool,
    /// 视口顶端固定在哪一行；None 表示跟着末尾走。
    anchor: Option<Position>,
    scroll: Scroll,
    /// 上次排版的结果。
    top: Position,
    height: usize,
    /// 上次排版时视口里最后一项是第几项。
    bottom: usize,
    /// 正在流式追加的那一项。
    live: Option<usize>,
    /// 刚结束的一轮收起的过程是第几项；没有收起时为 None。
    last_fold: Option<usize>,
}

// 内容
impl Transcript {
    pub(crate) fn items(&self) -> impl DoubleEndedIterator<Item = &Item> {
        self.entries.iter().map(|entry| &entry.item)
    }

    /// 这一轮里有工具在执行，要不断重画；正在等用户回答的不算。
    pub(crate) fn ticking(&self) -> bool {
        let from = self.current_work().unwrap_or(self.entries.len());
        let mut turn = self.entries[from..].iter();
        turn.any(|entry| matches!(entry.item, Item::Tool(_)) && entry.item.running())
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
            self.close_live();
        }
        self.arrange(item);
    }

    /// 放在末尾；`step` 表示它是当前这一轮的过程。
    fn add(&mut self, item: Item, step: bool) {
        self.entries.push(Entry {
            presence: item.presence(),
            step_of: self.current_work().filter(|_| step),
            message: self.message,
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
            last.changed();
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

    /// 追加 thinking；换成别的内容后另起一项。正在生成的要计时，从记录里还原的不计。
    pub(crate) fn think(&mut self, delta: &str, generating: bool) {
        if !self.append(delta, |item| matches!(item, Item::Thinking(_))) {
            self.begin(Item::Thinking(Thought {
                text: delta.to_owned(),
                started: generating.then(Instant::now),
                took: None,
            }));
        }
    }

    /// 追加回复正文。
    pub(crate) fn reply(&mut self, delta: &str) {
        if !self.append(delta, |item| matches!(item, Item::Reply(_))) {
            self.begin(Item::Reply(delta.to_owned()));
        }
    }

    /// 一条消息结束，之后的增量属于下一条。
    pub(crate) fn end_message(&mut self) {
        self.close_live();
        self.message += 1;
    }

    fn begin(&mut self, item: Item) {
        self.push(item);
        self.live = Some(self.entries.len() - 1);
    }

    /// 接在正在写的那一项后面；种类不同时返回 false。
    fn append(&mut self, delta: &str, wanted: impl Fn(&Item) -> bool) -> bool {
        let live = self.live.and_then(|live| self.entries.get_mut(live));
        let Some(entry) = live.filter(|entry| wanted(&entry.item)) else {
            return false;
        };
        match &mut entry.item {
            Item::Thinking(Thought { text, .. }) | Item::Reply(text) => text.push_str(delta),
            _ => return false,
        }
        entry.changed();
        true
    }

    /// 正在写的那一项到此为止。
    fn close_live(&mut self) {
        let live = self.live.take();
        if let Some(entry) = live.and_then(|live| self.entries.get_mut(live))
            && let Item::Thinking(thought) = &mut entry.item
        {
            thought.took = thought.started.map(|started| started.elapsed());
            entry.changed();
        }
    }

    /// 修改编号为 `id` 的工具调用。
    pub(crate) fn update_tool(&mut self, id: &str, change: impl FnOnce(&mut ToolCall)) {
        for entry in self.entries.iter_mut().rev() {
            if let Item::Tool(call) = &mut entry.item
                && call.id == id
            {
                change(call);
                entry.changed();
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
                entry.changed();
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
                entry.changed();
                return;
            }
        }
    }
}

// 折叠
impl Transcript {
    /// 点一下单独展开或收起某一项；画面停在原处，展开的内容接在点的那一行下面。
    pub(crate) fn toggle(&mut self, entry: usize, expanded: bool, hide_thinking: bool) {
        if let Some(entry) = self.entries.get_mut(entry) {
            let default = match entry.item {
                Item::Thinking(_) => hide_thinking,
                _ if entry.folds() => expanded,
                _ => return,
            };
            entry.fold = Some(!entry.fold.unwrap_or(default));
            self.anchor = Some(self.top);
        }
    }

    /// 这一行的哪几列点一下能展开或收起：标题从记号到最后一个字。
    /// 空白处和展开的内容不算，那里点了没有反应，双击能选词。
    pub(crate) fn handle(&self, at: Position) -> Option<Range<usize>> {
        let entry = self.entries.get(at.entry).filter(|entry| entry.folds())?;
        let (key, drawn) = entry.rendered.as_ref()?;
        let row = at.row.checked_sub(key.first_row())?;
        if row >= drawn.handle {
            return None;
        }
        // 第一行右端可能还有用时，它不属于标题。
        let end = if row == 0 && !drawn.lit.is_empty() {
            drawn.lit.end
        } else {
            width(drawn.rows.get(at.row)?.to_string().trim_end())
        };
        // 右边多留一列，最右一列是滚动条的。
        Some(1..(end + 1).min(key.width.saturating_sub(1)))
    }

    /// 全部重新跟随全局开关。
    pub(crate) fn reset_folds(&mut self) {
        for entry in &mut self.entries {
            entry.fold = None;
        }
    }
}

// 显示哪些、怎么隔开
impl Transcript {
    fn visible(&self, index: usize) -> bool {
        let entry = &self.entries[index];
        match entry.presence {
            Presence::Empty => false,
            Presence::Lasting => true,
            Presence::Shown => !entry.step_of.is_some_and(|work| self.folded(work)),
        }
    }

    fn place(&self, index: usize) -> Place {
        let railed = |index: usize| {
            let step_of = self.entries[index].step_of;
            step_of.is_some_and(|work| !self.folded(work))
        };
        if !railed(index) {
            return Place::default();
        }
        let gap = match (0..index).rev().find(|before| self.visible(*before)) {
            Some(before) => {
                let title = matches!(self.entries[before].item, Item::Work(_));
                let tight = |index: usize| self.entries[index].item.is_tight();
                match title || railed(before) {
                    true if tight(index) && (title || tight(before)) => Gap::None,
                    true => Gap::Railed,
                    false => Gap::Blank,
                }
            }
            None => Gap::Blank,
        };
        Place { gap, railed: true }
    }

    /// 有步骤正在执行，或者正在思考。
    pub(crate) fn running(&self) -> bool {
        let from = self.current_work().unwrap_or(self.entries.len());
        self.entries[from..]
            .iter()
            .any(|entry| entry.item.running())
    }

    /// 一行里文字从第几列开始，前面是记号和缩进。
    pub(crate) fn text_start(&self, at: Position) -> usize {
        let rendered = self.entries.get(at.entry).map(|entry| &entry.rendered);
        let Some(Some((key, drawn))) = rendered else {
            return GUTTER;
        };
        let nested = drawn.nested_from.map(|from| key.first_row() + from);
        if nested.is_some_and(|from| at.row >= from) {
            GUTTER + INDENT
        } else {
            GUTTER
        }
    }

    /// 这一行上有没有光要画，在哪几列。
    pub(crate) fn light(&self, at: Position) -> Option<Light> {
        let entry = self.entries.get(at.entry)?;
        let (key, drawn) = entry.rendered.as_ref()?;
        if at.row != key.first_row() {
            return None;
        }
        if entry.item.running() {
            return Some(Light::Running(drawn.lit.clone()));
        }
        (self.last_fold == Some(at.entry)).then(|| Light::Folded(drawn.lit.clone()))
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
        self.expanded = env.expanded;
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
        let start = self.skip_hidden(start, env).min(end);
        let was_following = self.anchor.is_none() && scroll == Scroll::Stay;
        self.anchor = (start < end && !was_following).then_some(start);
        self.top = start;
        let rows = self.rows_from(start, height, env);
        self.bottom = rows.last().map_or(0, |last| last.entry);
        rows
    }

    /// 某一行的内容；只有最近一次 `lay_out` 返回的位置保证取得到。
    pub(crate) fn line(&self, at: Position) -> Option<&Line<'static>> {
        let (_, drawn) = self.entries.get(at.entry)?.rendered.as_ref()?;
        drawn.rows.get(at.row)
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
            .filter(|(index, _)| self.visible(*index))
            .filter_map(|(index, entry)| Some((index, &entry.rendered.as_ref()?.1.rows)))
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
        let sizes = (0..self.entries.len()).map(|index| self.size(index, width));
        let above: usize = sizes.clone().take(self.top.entry).sum();
        let hidden = sizes.sum::<usize>().checked_sub(self.height)?;
        (hidden > 0).then_some((hidden, above + self.top.row))
    }

    fn position_of(&self, mut row: usize, width: usize) -> Position {
        for entry in 0..self.entries.len() {
            let size = self.size(entry, width);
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

    fn size(&self, entry: usize, width: usize) -> usize {
        if self.visible(entry) {
            self.entries[entry].size(width)
        } else {
            0
        }
    }

    fn rows(&mut self, entry: usize, env: &Env<'_>) -> usize {
        if entry >= self.entries.len() || !self.visible(entry) {
            return 0;
        }
        let place = self.place(entry);
        self.entries[entry].rows(env, place).len()
    }

    /// 停在收起来的内容上时，换成它后面第一处显示出来的位置。
    fn skip_hidden(&mut self, mut at: Position, env: &Env<'_>) -> Position {
        while at.entry < self.entries.len() && at.row >= self.rows(at.entry, env) {
            at = Position {
                entry: at.entry + 1,
                row: 0,
            };
        }
        at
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
