//! 忙时发送的消息先排队：引导消息插进当前这一轮，后续消息等这一轮结束。

use super::*;

impl App {
    /// Alt-Enter：等这一轮结束再发。命令不排队，和按 Enter 一样。
    pub(super) async fn queue_follow_up(&mut self) {
        let prompt = self.main.editor.take();
        if prompt.is_empty() {
            return;
        }
        self.main.editor.remember(&prompt);
        self.completion = None;
        self.back_unless_stop(&prompt);
        self.main.transcript.follow();
        if !self.run_command(&prompt).await {
            self.main.queued_messages = self.agent_queue.follow_up(prompt);
        }
    }

    /// 把排队的消息放回输入框，返回条数。
    pub(crate) fn restore_queued_messages(&mut self) -> usize {
        let pending = self.agent_queue.clear();
        let count = pending.steering.len() + pending.follow_up.len();
        self.main.queued_messages = QueueSnapshot::default();
        if count == 0 {
            return 0;
        }
        let mut messages = pending.steering;
        messages.extend(pending.follow_up);
        let current = self.main.editor.expanded();
        if !current.trim().is_empty() {
            messages.push(current);
        }
        self.main.editor.set_text(&messages.join("\n\n"));
        self.completion = None;
        count
    }

    /// 主会话空闲时，把不急着送的结果先记进会话：马上看得到，退出也不会丢，模型下次请求时读到。
    pub(crate) async fn settle_notices(&mut self) -> bool {
        // 选着会话或分支时先不动：对话马上可能换掉。
        let idle = !self.main.busy && self.turn_task.is_none() && self.main.dialog.is_none();
        if !idle || !self.agent_queue.has_only_left() {
            return false;
        }
        let mut events = Vec::new();
        let mut agent = self.agent.lock().await;
        agent.settle_notices(|event| events.push(event));
        drop(agent);
        events.into_iter().for_each(|event| self.apply_event(event));
        true
    }

    /// 空闲时为排队的消息，或者后台送来的结果起一轮。
    pub(crate) fn start_queued_turn(&mut self) -> bool {
        // 选着会话或分支时先不动：对话马上可能换掉。
        let notices = self.agent_queue.has_notices() && !self.quiet && self.main.dialog.is_none();
        let waiting = self.agent_queue.has_items() || notices;
        if self.main.busy || self.turn_task.is_some() || !waiting {
            return false;
        }
        self.quiet = false;
        let cancellation = self.begin_work();
        let agent = Arc::clone(&self.agent);
        let events = self.event_tx.clone();
        let thinking_level = self.main.thinking_level;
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
                let entry = ahx_host::record_ending(&mut agent, &result, timer.elapsed());
                let _ = events.send(AgentEvent::EntryAppended { entry });
            }
        }));
        true
    }
}
