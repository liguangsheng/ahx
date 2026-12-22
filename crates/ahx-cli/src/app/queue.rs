//! 忙时发送的消息先排队：引导消息插进当前这一轮，后续消息等这一轮结束。

use super::*;

impl App {
    /// Alt-Enter：等这一轮结束再发。
    pub(super) fn queue_follow_up(&mut self) {
        let prompt = self.editor.take();
        if prompt.is_empty() {
            return;
        }
        self.editor.remember(&prompt);
        self.completion = None;
        self.queued_messages = self.agent_queue.follow_up(prompt);
        self.transcript.scroll_to_end();
    }

    /// 把排队的消息放回输入框，返回条数。
    pub(crate) fn restore_queued_messages(&mut self) -> usize {
        let pending = self.agent_queue.clear();
        let count = pending.steering.len() + pending.follow_up.len();
        self.queued_messages = QueueSnapshot::default();
        if count == 0 {
            return 0;
        }
        let mut messages = pending.steering;
        messages.extend(pending.follow_up);
        let current = self.editor.expanded();
        if !current.trim().is_empty() {
            messages.push(current);
        }
        self.editor.set_text(&messages.join("\n\n"));
        self.completion = None;
        count
    }

    pub(crate) fn start_queued_turn(&mut self) -> bool {
        if self.busy || self.turn_task.is_some() || !self.agent_queue.has_items() {
            return false;
        }
        let cancellation = self.begin_work();
        let agent = Arc::clone(&self.agent);
        let events = self.event_tx.clone();
        let thinking_level = self.thinking_level;
        let timer = events::Timer::start(self.questions.clone());
        self.turn_task = Some(tokio::spawn(async move {
            let mut agent = agent.lock().await;
            agent.set_thinking_level(thinking_level);
            if let Some(result) = agent
                .run_queued(cancellation, |event| {
                    let _ = events.send(event);
                })
                .await
            {
                let entry = agent.record_turn_status(
                    events::turn_outcome_label(&result.end_reason).into(),
                    events::local_timestamp(),
                    timer.millis(),
                    result.usage.total_tokens,
                    result.rounds,
                );
                let _ = events.send(AgentEvent::EntryAppended { entry });
            }
        }));
        true
    }
}
