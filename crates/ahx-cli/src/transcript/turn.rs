//! 一轮里哪些是过程、哪些是回答，以及正常结束后把过程收成一行。
//!
//! ```text
//! ▌  用户消息
//!  ▸ Completed in 2m 13s · 12 tools   ← 思考、工具和中间说的话都收在这里，点一下展开
//!    回答
//!  ● Done · 18:10:38 · 42k tokens
//! ```

use super::{Entry, Env, Item, Presence, Transcript, tool::duration};
use crate::{
    theme::{Theme, Token},
    ui::format_tokens,
};
use ratatui::text::Span;
use std::{collections::HashSet, path::PathBuf, time::Duration};

/// 一轮的结局，记在会话里的写法。
pub(crate) const DONE: &str = "Done";
pub(crate) const CANCELLED: &str = "Cancelled";
pub(crate) const FAILED: &str = "Failed";

/// 回复说到一半被中断。
pub(crate) const ABORTED: &str = "Operation aborted";

/// 正在进行的一轮。回答完之后又插话时分成几段，各段的过程分别收起。
pub(super) struct Turn {
    /// 过程收成的那一行是第几项。
    work: usize,
    /// 从第几项起还没定下来：后面接着做事就算过程，否则是回答。
    undecided: usize,
    /// 前面还有别的段。
    continued: bool,
}

/// 过程收成的一行。还在进行、失败或者中断时没有内容，也不显示。
#[derive(Clone, Debug, Default)]
pub(crate) struct Work(Option<Tally>);

/// 过程里做了多少事。
#[derive(Clone, Debug, Default)]
struct Tally {
    /// 没有记录，或者记录的是几段合计时为 None。
    took: Option<Duration>,
    tools: usize,
    /// 改过的文件，路径是模型写的原样，同一个文件可能有几种写法。
    files: Vec<String>,
    added: usize,
    removed: usize,
}

/// 一轮结束时的状态，例如 `● Done · 18:10:38 · 42k tokens · 4 rounds`。
#[derive(Clone, Debug)]
pub(crate) struct TurnSummary {
    pub(crate) outcome: String,
    pub(crate) ended_at: String,
    /// 已经写在过程收成的那一行上时为 None。
    pub(crate) took: Option<Duration>,
    pub(crate) total_tokens: u64,
    pub(crate) rounds: usize,
}

// 一轮的范围
impl Transcript {
    /// 新的一轮要开始了；上次没能正常结束的那一轮就此打住，过程照常显示。
    pub(crate) fn begin_turn(&mut self) {
        self.turn = None;
    }

    /// 放进一项，并定下它和前面几项算不算过程。
    pub(super) fn arrange(&mut self, item: Item) {
        match item {
            Item::Turn(summary) => self.end_turn(summary),
            Item::User(_) => {
                // 回答完之后的消息另起一段；还在做事时插进来的属于当前这一段。
                let continued = self.answered();
                if continued {
                    self.fold_work(None);
                    self.turn = None;
                }
                self.add(item, false);
                self.open_turn();
                if let Some(turn) = &mut self.turn {
                    turn.continued |= continued;
                }
            }
            Item::Thinking(_) | Item::Tool(_) | Item::Plugin { .. } => {
                self.open_turn();
                self.decide(matches!(item, Item::Tool(_)));
                self.add(item, true);
            }
            Item::Reply(_) => {
                self.open_turn();
                self.decide(false);
                self.add(item, false);
            }
            _ => self.add(item, false),
        }
    }

    /// 先给收起的那一行占个位置。
    fn open_turn(&mut self) {
        if self.turn.is_none() {
            let work = self.entries.len();
            self.add(Item::Work(Work::default()), false);
            self.turn = Some(Turn {
                work,
                undecided: work + 1,
                continued: false,
            });
        }
    }

    pub(super) fn current_work(&self) -> Option<usize> {
        self.turn.as_ref().map(|turn| turn.work)
    }

    /// 又做了新的一步：前面没定下来的都算过程。同一条消息里的几段正文除外，后面跟着工具调用时才算。
    fn decide(&mut self, by_tool: bool) {
        let Some(turn) = &mut self.turn else {
            return;
        };
        let mut undecided = None;
        for (index, entry) in self.entries.iter_mut().enumerate().skip(turn.undecided) {
            if entry.step_of.is_some() {
                continue;
            }
            let step = match entry.item {
                Item::Reply(_) => by_tool || entry.message != self.message,
                Item::Notice { .. } => true,
                _ => continue,
            };
            if step {
                entry.step_of = Some(turn.work);
            } else {
                undecided.get_or_insert(index);
            }
        }
        turn.undecided = undecided.unwrap_or(self.entries.len());
    }

    /// 当前这一段是否已经有了回答。
    fn answered(&self) -> bool {
        self.turn.as_ref().is_some_and(|turn| {
            self.entries[turn.undecided..].iter().any(|entry| {
                matches!(entry.item, Item::Reply(_))
                    && entry.step_of.is_none()
                    && entry.presence != Presence::Empty
            })
        })
    }

    fn end_turn(&mut self, mut summary: TurnSummary) {
        // 内容已经压缩掉的旧轮次只剩结尾这条记录，不显示。
        let Some(turn) = &self.turn else {
            return;
        };
        // 分成几段时，用时是各段合计的，留在结尾。
        let took = summary.took.filter(|_| !turn.continued);
        self.last_fold = None;
        if summary.outcome == DONE && self.fold_work(took) && took.is_some() {
            summary.took = None;
        }
        // 结尾写着 Cancelled，前面那句不必再说一遍。
        let aborted =
            |entry: &Entry| matches!(&entry.item, Item::Notice { text, .. } if text == ABORTED);
        if summary.outcome == CANCELLED && self.entries.last().is_some_and(aborted) {
            self.entries.pop();
        }
        self.turn = None;
        self.add(Item::Turn(summary), false);
    }

    /// 收起当前这一段的过程；没有过程时返回 false。
    fn fold_work(&mut self, took: Option<Duration>) -> bool {
        let Some(work) = self.current_work() else {
            return false;
        };
        let steps = || {
            let entries = self.entries[work..].iter();
            entries.filter(|entry| entry.step_of == Some(work) && entry.presence != Presence::Empty)
        };
        if steps().next().is_none() {
            return false;
        }

        let mut tally = Tally {
            took,
            ..Tally::default()
        };
        for entry in steps() {
            let Item::Tool(call) = &entry.item else {
                continue;
            };
            tally.tools += 1;
            if let Some(change) = call.change() {
                tally.files.push(change.path);
                tally.added += change.added;
                tally.removed += change.removed;
            }
        }

        // 翻上去看着这一轮的步骤时先不收，免得眼前的内容跳走。
        let reading = self.anchor.is_some() && self.bottom > work;
        let entry = &mut self.entries[work];
        entry.item = Item::Work(Work(Some(tally)));
        entry.fold = reading.then_some(true);
        entry.changed();
        self.last_fold = Some(work);
        true
    }

    /// 第 `work` 项代表的过程现在是否收着。
    pub(super) fn folded(&self, work: usize) -> bool {
        let entry = &self.entries[work];
        matches!(entry.item, Item::Work(Work(Some(_)))) && !entry.fold.unwrap_or(self.expanded)
    }
}

impl Work {
    pub(super) fn is_done(&self) -> bool {
        self.0.is_some()
    }

    /// 例如 `Completed in 2m 13s · 12 tools · 2 files +14 −1`。
    pub(super) fn spans(&self, env: &Env<'_>) -> Vec<Span<'static>> {
        let Some(tally) = &self.0 else {
            return Vec::new();
        };
        let theme = env.theme;
        // `a.rs`、`./a.rs` 和它的绝对路径是同一个文件。
        let place = |path: &String| env.absolute(path).components().collect::<PathBuf>();
        let files: HashSet<PathBuf> = tally.files.iter().map(place).collect();
        let title = match tally.took {
            Some(took) => format!("Completed in {}", duration(took)),
            None => "Completed".to_owned(),
        };
        let mut spans = vec![Span::styled(title, theme.fg(Token::Muted))];
        let mut note = |text: String| spans.push(Span::styled(text, theme.fg(Token::Dim)));
        if tally.tools > 0 {
            note(format!(" · {}", counted(tally.tools, "tool")));
        }
        if !files.is_empty() {
            note(format!(" · {}", counted(files.len(), "file")));
            spans.extend(change_counts(tally.added, tally.removed, theme));
        }
        spans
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

/// `1 tool`、`12 tools`。
pub(super) fn counted(count: usize, unit: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

impl TurnSummary {
    pub(super) fn token(&self) -> Token {
        match self.outcome.as_str() {
            DONE => Token::Success,
            CANCELLED => Token::Warning,
            FAILED => Token::Error,
            _ => Token::Muted,
        }
    }

    pub(super) fn spans(&self, theme: &Theme) -> Vec<Span<'static>> {
        let mut notes = Vec::new();
        if let Some(took) = self.took.filter(|took| !took.is_zero()) {
            notes.push(duration(took));
        }
        if !self.ended_at.is_empty() {
            notes.push(self.ended_at.clone());
        }
        if self.total_tokens > 0 {
            notes.push(format!("{} tokens", format_tokens(self.total_tokens)));
        }
        if self.rounds > 1 {
            notes.push(counted(self.rounds, "round"));
        }
        let notes: String = notes.iter().map(|note| format!(" · {note}")).collect();
        vec![
            Span::styled(self.outcome.clone(), theme.fg(Token::Muted)),
            Span::styled(notes, theme.fg(Token::Dim)),
        ]
    }
}
