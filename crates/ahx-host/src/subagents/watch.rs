//! 进到一个子代理里看：先给到现在为止的过程，再接上之后的每件事，中间不漏也不重。
//!
//! 过程写在它的会话记录里，但正在说的话、正在跑的工具还没有写进去。所以记住两样：记录里到哪一条
//! 为止是完整的，和在那之后发生的事。例如它说了一句话、调用了两个工具，两个结果都写进记录之后，
//! 这一段才算完整；在那之前进来的人，从这句话开始看实时的事件。

use crate::{SavedBranch, SessionLog};
use ahx_core::{AgentEvent, ContextUsage, Entry, Message, StopReason, ThinkingLevel, UserMessage};
use std::time::Instant;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

/// 一件事，和它发生的时间。
pub type Moment = (Instant, AgentEvent);

/// 进到一个子代理里看到的。
pub struct Watch {
    /// 显示用的模型名。
    pub model: String,
    pub thinking_level: ThinkingLevel,
    pub context_usage: ContextUsage,
    /// 到现在为止的过程，只有上下文还用得到的。
    pub entries: Vec<Entry>,
    /// 接在后面的：已经发生、还没写进记录的，和以后的。
    pub events: UnboundedReceiver<Moment>,
}

/// 一个子代理的现场。
pub(super) struct Live {
    log: SessionLog,
    /// 记录里到这一条为止是完整的，之后的在 `since` 里。
    leaf: Option<String>,
    since: Vec<Moment>,
    /// 最近那条回复里，还有几个工具调用的结果没写进记录。
    unanswered: usize,
    /// 任务已经放进 `since`，真正开始时不再说一遍。
    announced: bool,
    running: bool,
    watchers: Vec<UnboundedSender<Moment>>,
}

impl Live {
    /// 从 `leaf` 接着往下的记录。
    pub(super) fn new(log: SessionLog, leaf: Option<String>) -> Self {
        Self {
            log,
            leaf,
            since: Vec::new(),
            unanswered: 0,
            announced: false,
            running: false,
            watchers: Vec::new(),
        }
    }

    /// 要开始跑了；上一次就在看着的人接着看。
    pub(super) fn begin(self, before: Option<Self>) -> Self {
        Self {
            running: true,
            watchers: before.map(|before| before.watchers).unwrap_or_default(),
            ..self
        }
    }

    /// 可能还要排队：先把任务说出来，进来的人才知道它要做什么。
    pub(super) fn announce(mut self, task: &str) -> Self {
        let content = task.to_owned();
        let message = Message::User(UserMessage { content });
        let event = AgentEvent::MessageAdded { message };
        self.since.push((Instant::now(), event));
        self.announced = true;
        self
    }

    pub(super) fn end(&mut self) {
        self.running = false;
    }

    /// 还在跑，或者还有人在看。
    pub(super) fn wanted(&mut self) -> bool {
        self.watchers.retain(|watcher| !watcher.is_closed());
        self.running || !self.watchers.is_empty()
    }

    pub(super) fn heard(&mut self, event: &AgentEvent) {
        let at = Instant::now();
        let message = matches!(event, AgentEvent::MessageAdded { .. });
        if !(message && std::mem::take(&mut self.announced)) {
            self.watchers
                .retain(|watcher| watcher.send((at, event.clone())).is_ok());
            self.keep(at, event);
        }
        if self.settles(event) {
            self.since.clear();
            self.leaf = self.log.last().or(self.leaf.take());
        }
    }

    /// 从这里接上：完整的那一段，和之后的事件。
    pub(super) fn watch(&mut self) -> anyhow::Result<(SavedBranch, UnboundedReceiver<Moment>)> {
        let saved = self.log.branch(self.leaf.as_deref(), &[])?;
        let (watcher, events) = mpsc::unbounded_channel();
        for moment in &self.since {
            let _ = watcher.send(moment.clone());
        }
        self.watchers.push(watcher);
        Ok((saved, events))
    }

    /// 留给之后进来的人。一段段来的文字接在一起，只有最新一份有用的只留最新的。
    fn keep(&mut self, at: Instant, event: &AgentEvent) {
        match (self.since.last_mut(), event) {
            (Some((_, AgentEvent::TextDelta(text))), AgentEvent::TextDelta(more))
            | (Some((_, AgentEvent::ThinkingDelta(text))), AgentEvent::ThinkingDelta(more)) => {
                text.push_str(more);
                return;
            }
            _ => {}
        }
        self.since.retain(|(_, known)| !replaces(event, known));
        self.since.push((at, event.clone()));
    }

    /// 到这件事为止，发生过的都在记录里了。
    fn settles(&mut self, event: &AgentEvent) -> bool {
        match event {
            AgentEvent::MessageAdded { message } => match message {
                Message::Assistant(reply) => {
                    // 出错或中断的回复里的调用不会执行。
                    let failed =
                        matches!(reply.stop_reason, StopReason::Error | StopReason::Aborted);
                    self.unanswered = if failed {
                        0
                    } else {
                        reply.tool_calls().count()
                    };
                }
                Message::ToolResult(_) | Message::ToolResultWithImages { .. } => {
                    self.unanswered = self.unanswered.saturating_sub(1);
                }
                _ => {}
            },
            // 没有执行的调用不会再有结果。
            AgentEvent::RunFinished { .. }
            | AgentEvent::CompactionFinished { .. }
            | AgentEvent::EntryAppended { .. } => self.unanswered = 0,
            _ => return false,
        }
        self.unanswered == 0
    }
}

/// `event` 来了之后，`known` 就不必再留。
fn replaces(event: &AgentEvent, known: &AgentEvent) -> bool {
    match (event, known) {
        (
            AgentEvent::ToolCallUpdated { call_id, .. },
            AgentEvent::ToolCallUpdated { call_id: known, .. },
        ) => call_id == known,
        (AgentEvent::ContextUsageChanged { .. }, AgentEvent::ContextUsageChanged { .. })
        | (AgentEvent::Checking(_), AgentEvent::Checking(_)) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
