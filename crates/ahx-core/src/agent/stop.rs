//! 一轮要结束时问插件还能不能停。插件可以借现在的对话另问模型，问和答都不进历史。

use super::{Agent, reply_failure};
use crate::{
    AgentEvent, AssistantMessage, CancellationToken, CustomMessage, Entry, Message, ReplyUsage,
    Usage,
    model::ask_aside,
    retry::{self, CallFailure, RetrySchedule},
};
use std::sync::Mutex;
use tokio::sync::mpsc;

/// 一轮要结束时，插件能看到的和能做的。
pub struct Stop<'a> {
    agent: &'a Agent,
    cancellation: &'a CancellationToken,
    events: mpsc::UnboundedSender<AgentEvent>,
    asked: Mutex<Asked>,
}

/// 没有问成。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Unanswered {
    pub message: String,
    /// 试过的几次多半都计了费，例如每次都拒绝回答：再问只会接着花钱。
    pub costly: bool,
}

/// 另问模型的情况。
#[derive(Clone, Debug, Default)]
pub(super) struct Asked {
    pub(super) usage: Usage,
    /// 上下文太长，没有问成。
    pub(super) overflowed: bool,
}

impl<'a> Stop<'a> {
    pub(super) fn new(
        agent: &'a Agent,
        cancellation: &'a CancellationToken,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Self {
        Self {
            agent,
            cancellation,
            events,
            asked: Mutex::default(),
        }
    }

    pub(super) fn asked(&self) -> Asked {
        self.asked.lock().expect("stop poisoned").clone()
    }

    /// 还在上下文里的条目，从前往后。
    pub fn entries(&self) -> &[Entry] {
        self.agent.entries()
    }

    /// 让界面显示正在做什么；之后写进会话的那条会接替它。
    pub fn show(&self, doing: CustomMessage) {
        self.emit(AgentEvent::Checking(Some(doing)));
    }

    /// 接着现在的对话另问模型，`tail` 接在末尾。前面的部分和平常的请求完全一样，用得上已有的缓存。
    /// 失败时照 `retry` 的设置重试。每次请求用了多少都告诉 `count`，没用上的也计费；
    /// 它们也算在这一轮里。
    pub async fn ask(
        &self,
        tail: &[Message],
        count: impl Fn(ReplyUsage) + Send + Sync,
    ) -> Result<AssistantMessage, Unanswered> {
        let agent = self.agent;
        let mut messages = agent.context();
        messages.extend_from_slice(tail);

        let mut retries = RetrySchedule::new(&agent.config.retry);
        let mut billed = 0;
        loop {
            let request = agent.request(&messages);
            let bill = |used: ReplyUsage| {
                billed += 1;
                self.asked.lock().expect("stop poisoned").usage += &used.usage;
                count(used);
            };
            let failure = match ask_aside(agent.model.as_ref(), request, bill).await {
                Err(error) => CallFailure::from_error(&error),
                Ok(reply) => match reply_failure(&reply, agent.model.context_window()) {
                    Some(failure) => failure,
                    None => {
                        self.retried(&retries, None);
                        return Ok(reply);
                    }
                },
            };

            let message = failure.message().to_owned();
            let costly = billed * 2 > retries.attempt() + 1;
            let Some(delay_ms) = retries.next_delay_ms(&failure) else {
                self.asked.lock().expect("stop poisoned").overflowed |= failure.is_overflow();
                self.retried(&retries, Some(&message));
                return Err(Unanswered { message, costly });
            };
            self.emit(AgentEvent::RetryStarted {
                attempt: retries.attempt(),
                max_attempts: retries.max_attempts(),
                delay_ms,
                error_message: message.clone(),
            });
            if !retry::wait(delay_ms, self.cancellation).await {
                return Err(Unanswered { message, costly });
            }
        }
    }

    /// 重试过的话，说一声结果如何。
    fn retried(&self, retries: &RetrySchedule, error: Option<&str>) {
        if retries.attempt() > 0 {
            self.emit(AgentEvent::RetryFinished {
                success: error.is_none(),
                attempt: retries.attempt(),
                final_error: error.map(str::to_owned),
            });
        }
    }

    fn emit(&self, event: AgentEvent) {
        // 收的一方不在了，说明已经放下，不用再告诉它。
        let _ = self.events.send(event);
    }
}
