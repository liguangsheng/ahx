//! 一轮里零碎的步骤怎么并成一行，以及结尾的一行。归并的规则照 Claude Code：
//! 说的话、改动和用户做的事一直显示，它们之间的思考、读、搜索和命令做完就并进一行。
//!
//! ```text
//! ▌  用户消息
//!
//!    先看代码。
//!
//!  ▸ Thought for 3.2s, read 4 files    ← 做完的并在这里，点一下展开
//!  ⠹ $ cargo test                      ← 正在做的单独一行
//!  │ Edit src/config.rs  +1 −1         ← 改动一直显示
//!
//!    回答
//!
//!  ● Completed in 2m 13s · 1 file +1 −1 · 18:10:38 · 42k tokens
//! ```

mod work;

pub(super) use work::{Changes, Work};

use super::{Entry, Env, Item, Role, Transcript, tool::duration};
use crate::{
    text::truncate,
    theme::{Theme, Token},
    ui::format_tokens,
};
use ahx_host::{CANCELLED, DONE, FAILED, STOPPED};
use ratatui::text::{Line, Span};
use std::time::Duration;

/// 回复说到一半被中断。
pub(crate) const ABORTED: &str = "Operation aborted";

/// 正在进行的一轮。
pub(super) struct Turn {
    /// 从第几项开始。
    pub(super) start: usize,
    /// 还会接着长的一段步骤，记的是它并成的那一行是第几项。
    run: Option<usize>,
}

/// 一轮结束时的状态，例如 `● Completed in 2m 13s · 18:10:38 · 42k tokens · 4 rounds`。
#[derive(Clone, Debug, Default)]
pub(crate) struct TurnSummary {
    pub(crate) outcome: String,
    pub(crate) ended_at: String,
    pub(crate) took: Option<Duration>,
    pub(crate) total_tokens: u64,
    pub(crate) rounds: usize,
    /// 这一轮改了哪些文件，放进对话流时填上。
    pub(crate) changes: Changes,
}

// 一轮的范围
impl Transcript {
    /// 新的一轮要开始了；上次没能正常结束的那一轮就此打住。
    pub(crate) fn begin_turn(&mut self) {
        self.turn = None;
    }

    /// 放进一项，并定下它是单独显示，还是和前后的步骤并成一行。
    pub(super) fn arrange(&mut self, item: Item) {
        match item {
            Item::Turn(summary) => self.end_turn(summary),
            // 出错重试之类的提示先单独显示，后面接着做事时才算一步。
            Item::Notice { .. } => {
                if self.turn.is_some() {
                    self.open_run();
                }
                self.add(item, Role::Plain);
            }
            _ if item.remarks() => {
                self.close_run();
                self.turn();
                self.add(item, Role::Plain);
            }
            _ if item.stays() => {
                self.close_run();
                self.turn();
                self.add(item, Role::Kept);
            }
            Item::Thinking(_) | Item::Tool(_) => {
                let run = self.open_run();
                self.adopt_notices(run);
                self.add(item, Role::Step(run));
                self.settle(run);
            }
            Item::User(_) | Item::Told(_) | Item::Reply(_) => {
                self.turn();
                // 开头只有空白的回复还看不见，等写出字来再说。
                if item.has_content() {
                    self.close_run();
                }
                self.add(item, Role::Plain);
            }
            _ => {
                self.close_run();
                self.add(item, Role::Plain);
            }
        }
    }

    /// 第 `index` 项刚有了可显示的内容。
    pub(super) fn appeared(&mut self, index: usize) {
        match self.entries[index].role {
            Role::Step(run) => self.settle(run),
            Role::Plain => self.close_run(),
            Role::Kept => {}
        }
    }

    fn turn(&mut self) -> &mut Turn {
        let start = self.entries.len();
        self.turn.get_or_insert(Turn { start, run: None })
    }

    /// 步骤要并进哪一行；没有时先占个位置。
    fn open_run(&mut self) -> usize {
        let next = self.entries.len();
        let turn = self.turn();
        if let Some(run) = turn.run {
            return run;
        }
        turn.run = Some(next);
        self.add(Item::Work(Work::default()), Role::Plain);
        next
    }

    /// 后面有了别的内容，这一段到此为止。
    fn close_run(&mut self) {
        if let Some(run) = self.turn.as_mut().and_then(|turn| turn.run.take()) {
            self.adopt_notices(run);
            self.finish_run(run);
        }
    }

    fn finish_run(&mut self, run: usize) {
        if let Item::Work(work) = &mut self.entries[run].item {
            work.closed = true;
        }
        self.settle(run);
    }

    /// 提示后面又有了别的，就算这一段里的一步；留在一轮结尾的说的是结果，单独显示。
    fn adopt_notices(&mut self, run: usize) {
        for entry in &mut self.entries[run + 1..] {
            if matches!(entry.item, Item::Notice { .. }) {
                entry.role = Role::Step(run);
            }
        }
    }

    /// 把第 `run` 项那一段里做完的步骤并进去。只有一步时不并，它自己那行看得到更多；
    /// 还会接着长的一段里，最近的一步单独显示。
    pub(super) fn settle(&mut self, run: usize) {
        let Item::Work(work) = &self.entries[run].item else {
            return;
        };
        let (mut until, closed) = (work.until, work.closed);
        let counts = |entry: &Entry| entry.role == Role::Step(run) && entry.shown && !entry.brief();
        let after = self.entries.iter().enumerate().skip(run + 1);
        let steps: Vec<usize> = after
            .filter(|(_, entry)| counts(entry))
            .map(|(index, _)| index)
            .collect();
        let running = |index: &usize| self.entries[*index].item.running();
        let mut done = steps.iter().take_while(|index| !running(index)).count();
        if done == steps.len() && !closed {
            done = done.saturating_sub(1);
        }
        // 夹在中间的短思考一起并进去；并进去的不再拿出来，免得来回跳。
        if done >= 2 {
            let next = steps.get(done).copied();
            until = until.max(next.unwrap_or(self.entries.len()));
        }

        let mut merged = Work::new(until, closed);
        for index in steps.into_iter().take_while(|index| *index < until) {
            merged.count(&self.entries[index].item);
        }
        let entry = &mut self.entries[run];
        entry.item = Item::Work(merged);
        entry.changed();
    }

    fn end_turn(&mut self, mut summary: TurnSummary) {
        // 内容已经压缩掉的旧轮次只剩结尾这条记录，不显示。
        let Some(turn) = self.turn.take() else {
            return;
        };
        // 失败或中断时停在哪一步要看得见，不并进去。
        let done = summary.outcome == DONE;
        if let Some(run) = turn.run.filter(|_| done) {
            self.finish_run(run);
        }
        // 结尾写着 Cancelled 或 Stopped，前面那句不必再说一遍。
        let aborted =
            |entry: &Entry| matches!(&entry.item, Item::Notice { text, .. } if text == ABORTED);
        let interrupted = [CANCELLED, STOPPED].contains(&summary.outcome.as_str());
        if interrupted && self.entries.last().is_some_and(aborted) {
            self.entries.pop();
        }
        for entry in &self.entries[turn.start..] {
            summary.changes.count(&entry.item);
        }
        self.finished = done.then_some(self.entries.len());
        self.add(Item::Turn(summary), Role::Plain);
    }
}

impl TurnSummary {
    pub(super) fn token(&self) -> Token {
        match self.outcome.as_str() {
            DONE => Token::Success,
            CANCELLED | STOPPED => Token::Warning,
            FAILED => Token::Error,
            _ => Token::Muted,
        }
    }

    /// 只占一行，放不下时从后往前去掉轮数、token 和时间。
    pub(super) fn line(&self, env: &Env<'_>, width: usize) -> Line<'static> {
        let theme = env.theme;
        let took = self.took.filter(|took| !took.is_zero()).map(duration);
        let mut notes = Vec::new();
        let title = match took {
            Some(took) if self.outcome == DONE => format!("Completed in {took}"),
            took => {
                notes.extend(took);
                self.outcome.clone()
            }
        };
        if !self.ended_at.is_empty() {
            notes.push(self.ended_at.clone());
        }
        if self.total_tokens > 0 {
            notes.push(format!("{} tokens", format_tokens(self.total_tokens)));
        }
        if self.rounds > 1 {
            notes.push(counted(self.rounds, "round"));
        }

        let mut line = Line::styled(title, theme.fg(Token::Muted));
        line.spans.extend(self.changes.spans(env));
        for note in notes {
            let note = Span::styled(format!(" · {note}"), theme.fg(Token::Dim));
            if line.width() + note.width() > width {
                break;
            }
            line.push_span(note);
        }
        truncate(&line, width, "…")
    }
}

/// ` +14 −1`，没有的一边不写。
pub(super) fn change_counts(added: usize, removed: usize, theme: &Theme) -> Vec<Span<'static>> {
    [("+", added, Token::Success), ("−", removed, Token::Error)]
        .into_iter()
        .filter(|(_, count, _)| *count > 0)
        .map(|(sign, count, token)| Span::styled(format!(" {sign}{count}"), theme.fg(token)))
        .collect()
}

/// `1 file`、`12 files`。
pub(super) fn counted(count: usize, unit: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}
