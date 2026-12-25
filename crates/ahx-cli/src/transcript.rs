//! 对话流：一项一项的内容，排成终端行后在视口里滚动。
//!
//! 长会话展开后有几十万行，所以只排视口附近的几项，其余等滚动到了再排。

mod block;
mod header;
mod item;
mod job;
mod shell;
#[cfg(test)]
mod tests;
mod tool;
mod turn;

pub(crate) use block::GUTTER;
use block::INDENT;
pub(crate) use header::Header;
pub(crate) use item::{Fact, Item, NoticeKind, Thought, grouped};
pub(crate) use job::{Command, Exit};
pub(crate) use shell::{ShellRun, ShellStatus};
pub(crate) use tool::{ToolCall, ToolOutput, ToolStatus, remark};
pub(crate) use turn::{ABORTED, TurnSummary};

use crate::{
    text::{Markdown, width},
    theme::Theme,
};
use ahx_host::{jobs::Past, view::Inside};
use item::{Drawn, Key};
use ratatui::text::Line;
use std::{
    cmp::Ordering,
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
    /// 全局开关打开时全部展开；单独点过的项用自己的。
    pub(crate) fold: Fold,
    pub(crate) hide_thinking: bool,
    pub(crate) workspace: &'a Path,
    pub(crate) home: Option<&'a Path>,
}

impl Env<'_> {
    fn open(&self) -> bool {
        self.fold == Fold::Open
    }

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

/// 一项展开到什么程度。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Fold {
    /// 只有标题。
    Closed,
    /// 没有单独点过：改动直接列出来，其余只有标题。
    #[default]
    Usual,
    /// 全部内容。
    Open,
}

/// 点一下有反应的地方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// 第几项的标题，点了展开或收起。
    Title(usize),
    /// 第几项里写着 `… 110 more lines` 的那一行，点了列出全部。
    More(usize),
    /// 第几项里写着 `… 12 steps`、`… 1.2MB of output` 的那一行，点了进到那个子代理或者命令里。
    Inside(usize),
}

/// 对话流里的一行：第几项的第几行。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Position {
    pub(crate) entry: usize,
    pub(crate) row: usize,
}

/// 一项在一轮里算什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    /// 说的话、用户消息之类，前后空一行。
    Plain,
    /// 零碎的一步，做完后并进第几项那一行。
    Step(usize),
    /// 改动、提问和插件的消息，和步骤画在一起，但一直显示。
    Kept,
}

/// 与上一个显示出来的项之间的空行。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Gap {
    /// 步骤一行接一行。
    None,
    #[default]
    Blank,
    /// 空行上接着画步骤的竖线。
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
    /// 有可显示的内容；例如只有空白的思考就没有。
    shown: bool,
    role: Role,
    /// 单独点开或收起过的不随全局开关；thinking 的内容显不显示也记在这里。
    fold: Fold,
    /// 排好的行，开头包含与上一项之间的空行；内容或条件变了就重排。
    rendered: Option<(Key, Drawn)>,
}

impl Entry {
    /// 内容变了，下次重新排。
    fn changed(&mut self) {
        self.shown = self.item.has_content();
        self.rendered = None;
    }

    /// 点一下会不会变样；提示只有算作一步时才只占一行。
    fn folds(&self) -> bool {
        match self.item {
            Item::Thinking(_) => true,
            Item::Notice { .. } => self.role != Role::Plain,
            _ => self.item.folds(),
        }
    }

    /// 是不是展开着；没有单独点过的随 `usual`。
    fn open(&self, usual: bool) -> bool {
        match self.fold {
            Fold::Usual => usual,
            fold => fold == Fold::Open,
        }
    }

    /// 用户点开过，正在看；这时不并走，免得内容忽然不见。
    fn opened(&self) -> bool {
        self.fold == Fold::Open
    }

    /// 没想多久的思考，内容隐藏时不值得占一行。
    fn brief(&self) -> bool {
        matches!(&self.item, Item::Thinking(thought) if thought.brief())
    }

    fn rows(&mut self, env: &Env<'_>, place: Place) -> &[Line<'static>] {
        let mut env = *env;
        match (&self.item, self.fold) {
            (_, Fold::Usual) => {}
            (Item::Thinking(_), fold) => env.hide_thinking = fold == Fold::Closed,
            (_, fold) => env.fold = fold,
        }
        // 没有可展开的，打开全局开关也不变样。
        if !self.item.folds() {
            env.fold = Fold::Usual;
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
            None if !self.shown => 0,
            None => self.item.estimated_rows(width),
        }
    }
}

/// 光扫过的地方：一行里的哪几列。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Light {
    /// 正在执行，左边还要画转圈。
    Running(Range<usize>),
    /// 刚结束的一轮，扫过结尾那一行。
    Finished(Range<usize>),
}

/// 视口停在哪里；位置是最上面的一行。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum View {
    /// 贴着末尾，跟着新内容走。
    #[default]
    End,
    /// 停在中间，末尾还在下面。
    At(Position),
    /// 刚点过一处，画面不能动；展开或收起了多少行，下次排版才知道。
    Clicked(Position),
    /// 点过之后剩下的不满一屏，末尾先空着，标题才停在原处；新内容写满后再贴着末尾走。
    Loose(Position),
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
    /// 第一项是一条后台命令，钉在最上面，见 [`Transcript::of_command`]。
    headed: bool,
    /// 点开它之前看的是哪里。
    before_opening: Option<View>,
    turn: Option<Turn>,
    /// 全局的展开开关和隐藏思考的开关，取自上次排版。
    expanded: bool,
    hide_thinking: bool,
    view: View,
    scroll: Scroll,
    /// 上次排版的结果：最上面钉住了几行，下面滚动的部分从哪里开始、有几行。
    head: usize,
    top: Position,
    height: usize,
    /// 正在流式追加的那一项。
    live: Option<usize>,
    /// 刚正常结束的一轮，结尾那一行是第几项。
    finished: Option<usize>,
    /// 正在放进来的事是什么时候发生的，思考的用时按它算。
    time: Option<Instant>,
}

// 内容
impl Transcript {
    pub(crate) fn items(&self) -> impl DoubleEndedIterator<Item = &Item> {
        self.entries.iter().map(|entry| &entry.item)
    }

    /// 这一轮里有工具在执行，要不断重画；正在等用户回答的不算。
    pub(crate) fn ticking(&self) -> bool {
        let mut turn = self.current_turn().iter();
        turn.any(|entry| matches!(entry.item, Item::Tool(_)) && entry.item.running())
    }

    /// 正在进行的一轮里的各项。
    fn current_turn(&self) -> &[Entry] {
        let start = self.turn.as_ref().map(|turn| turn.start);
        &self.entries[start.unwrap_or(self.entries.len())..]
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
            self.end_message();
        }
        self.arrange(item);
    }

    /// 放在末尾。
    fn add(&mut self, item: Item, role: Role) {
        self.entries.push(Entry {
            shown: item.has_content(),
            role,
            item,
            markdown: Markdown::default(),
            fold: Fold::Usual,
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

    /// 接下来放进来的事是 `at` 发生的，可能早就过去了，例如刚进到一个子代理里时补上的。
    pub(crate) fn set_time(&mut self, at: Instant) {
        self.time = Some(at);
    }

    fn time(&self) -> Instant {
        self.time.unwrap_or_else(Instant::now)
    }

    /// 追加 thinking；换成别的内容后另起一项。正在生成的要计时，从记录里还原的不计。
    pub(crate) fn think(&mut self, delta: &str, generating: bool) {
        if !self.append(delta, |item| matches!(item, Item::Thinking(_))) {
            self.begin(Item::Thinking(Thought {
                text: delta.to_owned(),
                started: generating.then(|| self.time()),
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

    fn begin(&mut self, item: Item) {
        self.push(item);
        self.live = Some(self.entries.len() - 1);
    }

    /// 接在正在写的那一项后面；种类不同时返回 false。
    fn append(&mut self, delta: &str, wanted: impl Fn(&Item) -> bool) -> bool {
        let Some(live) = self.live else {
            return false;
        };
        let entry = &mut self.entries[live];
        if !wanted(&entry.item) {
            return false;
        }
        match &mut entry.item {
            Item::Thinking(Thought { text, .. }) | Item::Reply(text) => text.push_str(delta),
            _ => return false,
        }
        let shown = entry.shown;
        entry.changed();
        if entry.shown && !shown {
            self.appeared(live);
        }
        true
    }

    /// 正在写的那一项到此为止，之后的增量另起一项。
    pub(crate) fn end_message(&mut self) {
        let Some(live) = self.live.take() else {
            return;
        };
        let time = self.time();
        let entry = &mut self.entries[live];
        if let Item::Thinking(thought) = &mut entry.item {
            thought.took = thought
                .started
                .map(|started| time.saturating_duration_since(started));
            entry.changed();
            if let Role::Step(run) = entry.role {
                self.settle(run);
            }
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
                // 做完了才并进去；执行中的输出一段段地来，不必每次都数。
                if let Role::Step(run) = entry.role
                    && !entry.item.running()
                {
                    self.settle(run);
                }
                return;
            }
        }
    }

    /// 还没有结果的调用一律记为失败，例如被中断时。
    pub(crate) fn fail_running_tools(&mut self, reason: &str) {
        let mut runs = Vec::new();
        for entry in &mut self.entries {
            if let Item::Tool(call) = &mut entry.item
                && call.status == ToolStatus::Running
            {
                call.fail(reason);
                entry.changed();
                if let Role::Step(run) = entry.role {
                    runs.push(run);
                }
            }
        }
        runs.dedup();
        for run in runs {
            self.settle(run);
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
    /// 点一下，画面停在原处，展开的内容接在点的那一行下面。
    pub(crate) fn click(&mut self, target: Target, expanded: bool, hide_thinking: bool) {
        match target {
            Target::Title(index) => self.toggle(index, expanded, hide_thinking),
            Target::More(index) => self.entries[index].fold = Fold::Open,
            Target::Inside(_) => return,
        }
        let before = std::mem::replace(&mut self.view, View::Clicked(self.top));
        self.turn_to_head(target, before);
    }

    /// 单独展开或收起一项；变回平时的样子就算没有点过。
    fn toggle(&mut self, index: usize, expanded: bool, hide_thinking: bool) {
        let entry = &mut self.entries[index];
        let usual = match &entry.item {
            Item::Thinking(_) => !hide_thinking,
            item => expanded || item.starts_open(),
        };
        let open = !entry.open(usual);
        entry.fold = match open {
            _ if open == usual => Fold::Usual,
            true => Fold::Open,
            false => Fold::Closed,
        };
        // 收起并成的一行时，里面点开过的几步一起收起。
        if matches!(entry.item, Item::Work(_)) && !open {
            let after = self.entries[index + 1..].iter_mut();
            for step in after.filter(|step| step.role == Role::Step(index)) {
                step.fold = Fold::Usual;
            }
        }
    }

    /// 这一行点得到什么，在哪几列：标题从记号到最后一个字，省略的说明是它自己的字。
    /// 空白处和展开的内容不算，那里点了没有反应，双击能选词。
    pub(crate) fn target(&self, at: Position) -> Option<(Target, Range<usize>)> {
        let entry = self.entries.get(at.entry).filter(|entry| entry.folds())?;
        let (key, drawn) = entry.rendered.as_ref()?;
        let row = at.row.checked_sub(key.first_row())?;
        let (target, start) = match row {
            _ if row < drawn.handle => (Target::Title(at.entry), 1),
            _ if drawn.more == Some(row) => (Target::More(at.entry), self.text_start(at) - 1),
            _ if drawn.inside.as_ref().is_some_and(|(line, _)| *line == row) => {
                (Target::Inside(at.entry), self.text_start(at) - 1)
            }
            _ => return None,
        };
        // 第一行右端可能还有用时，它不属于标题。
        let end = if row == 0 && !drawn.lit.is_empty() {
            drawn.lit.end
        } else {
            width(drawn.rows.get(at.row)?.to_string().trim_end())
        };
        // 右边多留一列，最右一列是滚动条的。
        Some((target, start..(end + 1).min(key.width.saturating_sub(1))))
    }

    /// 第 `index` 项点了进到哪里，见 [`Target::Inside`]。
    pub(crate) fn inside(&self, index: usize) -> Option<&Inside> {
        let (_, drawn) = self.entries.get(index)?.rendered.as_ref()?;
        drawn.inside.as_ref().map(|(_, there)| there)
    }

    /// 编号是 `id` 的后台命令，这里最后一次记下的是什么样：启动和结束各记一次。
    pub(crate) fn past_command(&self, id: &str) -> Option<Past> {
        let calls = self.items().rev().filter_map(|item| match item {
            Item::Tool(call) => call.output.as_ref(),
            _ => None,
        });
        let mut mentioned = calls.filter_map(|output| Past::read(&output.details));
        mentioned.find(|past| past.id == id)
    }

    /// 全部重新跟随全局开关。
    pub(crate) fn reset_folds(&mut self) {
        for entry in &mut self.entries {
            entry.fold = Fold::Usual;
        }
    }
}

// 显示哪些、怎么隔开
impl Transcript {
    fn visible(&self, index: usize) -> bool {
        let entry = &self.entries[index];
        let Role::Step(run) = entry.role else {
            return entry.shown;
        };
        let head = &self.entries[run];
        let open = head.open(self.expanded) || entry.opened();
        let merged = matches!(&head.item, Item::Work(work) if index < work.until);
        let hidden = entry.brief() && self.hide_thinking;
        entry.shown && (open || !merged && !hidden)
    }

    fn place(&self, index: usize) -> Place {
        // 步骤、改动和并成的那一行连成一串，空行上也画竖线。
        let chained = |index: usize| {
            let entry = &self.entries[index];
            entry.role != Role::Plain || matches!(entry.item, Item::Work(_))
        };
        let tight = |index: usize| self.entries[index].item.is_tight();
        let before = (0..index).rev().find(|before| self.visible(*before));
        // 命令自己下面带着空行；输出是一整份，分段只为了少排几行。
        let item = |index: usize| &self.entries[index].item;
        let joined = match before.map(item) {
            Some(Item::Command(_)) => true,
            Some(Item::Output(_)) => matches!(item(index), Item::Output(_)),
            _ => matches!(item(index), Item::Command(_)),
        };
        let gap = match before.filter(|before| chained(index) && chained(*before)) {
            Some(before) if tight(index) && tight(before) => Gap::None,
            Some(_) => Gap::Railed,
            None if joined => Gap::None,
            None => Gap::Blank,
        };
        Place {
            gap,
            railed: self.entries[index].role != Role::Plain,
        }
    }

    /// 有步骤正在执行，或者正在思考。
    pub(crate) fn running(&self) -> bool {
        self.current_turn().iter().any(|entry| entry.item.running())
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

    /// 这一行是从上一行折过来的时，返回断开处的空格：上一行去掉行尾空格，
    /// 加上这些空格和这一行，才是原来的一行。
    pub(crate) fn continues(&self, at: Position) -> Option<&str> {
        let (key, drawn) = self.entries.get(at.entry)?.rendered.as_ref()?;
        let row = at.row.checked_sub(key.first_row())?;
        let folds = &drawn.continued;
        let fold = folds.binary_search_by_key(&row, |(row, _)| *row).ok()?;
        Some(&folds[fold].1)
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
        (self.finished == Some(at.entry)).then(|| Light::Finished(drawn.lit.clone()))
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

    /// 贴到末尾，空着的地方也不留。
    pub(crate) fn scroll_to_end(&mut self) {
        self.scroll = Scroll::End;
    }

    /// 要看到最新的内容，例如发了消息；末尾已经看得到时画面不动。
    pub(crate) fn follow(&mut self) {
        self.scroll = if self.following() {
            Scroll::Stay
        } else {
            Scroll::End
        };
    }

    /// 看得到末尾，跟着新内容走。
    pub(crate) fn following(&self) -> bool {
        matches!(self.view, View::End | View::Loose(_))
    }

    /// 最上面钉住了几行，不跟着滚动。
    pub(crate) fn head(&self) -> usize {
        self.head
    }

    /// 落实滚动并排好视口里的行，从上到下返回它们的位置，钉住的在最前面；
    /// 内容不满一屏或者末尾空着时少于 `height`。
    pub(crate) fn lay_out(&mut self, env: &Env<'_>, height: usize) -> Vec<Position> {
        self.head = self.head_rows(env, height);
        let height = height - self.head;
        self.height = height;
        self.expanded = env.open();
        self.hide_thinking = env.hide_thinking;
        let end = self.top_of_end(env, height);
        // 现在停在哪一行，以及最多能往下滚到哪一行。
        let (from, last) = match self.view {
            View::End => (end, end),
            View::At(top) => (self.clamp(top, env), end),
            View::Clicked(top) => {
                let top = self.clamp(top, env);
                (top, top.max(end))
            }
            View::Loose(top) => {
                let top = self.clamp(top, env).max(end);
                (top, top)
            }
        };
        // 翻一页留两行重叠，方便接着读。
        let page = height.saturating_sub(2).max(1).cast_signed();
        let start = match std::mem::take(&mut self.scroll) {
            Scroll::Stay => from,
            Scroll::By(rows) => self.moved(from, rows, env),
            Scroll::Page(pages) => self.moved(from, pages * page, env),
            Scroll::Prompt(step) => self.prompt_near(from, step),
            Scroll::Row(row) => self.position_of(row, env.width),
            Scroll::Start => Position::default(),
            Scroll::End => end,
        };
        let start = self.skip_hidden(start, env).min(last);
        self.view = match start.cmp(&end) {
            Ordering::Less => View::At(start),
            Ordering::Equal => View::End,
            Ordering::Greater => View::Loose(start),
        };
        self.top = start;
        let mut visible: Vec<Position> = (0..self.head)
            .map(|row| Position { entry: 0, row })
            .collect();
        visible.extend(self.rows_from(start, height, env));
        visible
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
        let top = rounded(above * (height - size), hidden);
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
        let above = sizes.clone().take(self.top.entry).sum::<usize>() + self.top.row;
        // 末尾空着时，空着的也算在内，视口就在最下面。
        let hidden = sizes.sum::<usize>().saturating_sub(self.height).max(above);
        (hidden > 0).then_some((hidden, above))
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
        let prompt =
            |entry: &usize| matches!(self.entries[*entry].item, Item::User(_) | Item::Told(_));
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

    /// 跟着滚动的，钉住的那一项不算。
    fn scrolls(&self, entry: usize) -> bool {
        self.visible(entry) && !(entry == 0 && self.head > 0)
    }

    fn size(&self, entry: usize, width: usize) -> usize {
        if self.scrolls(entry) {
            self.entries[entry].size(width)
        } else {
            0
        }
    }

    fn rows(&mut self, entry: usize, env: &Env<'_>) -> usize {
        if entry >= self.entries.len() || !self.scrolls(entry) {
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
