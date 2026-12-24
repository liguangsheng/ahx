//! 主会话一轮的开始和结束，以及 Agent 的事件。

use super::*;
use ahx_core::EntryPayload;
use ahx_host::{ReplyUsage, asked, record_ending};

/// 计一轮用了多久，等用户回答提问的时间不算。
pub(super) struct Timer {
    started: Instant,
    questions: Questions,
    waited: Duration,
}

impl Timer {
    pub(super) fn start(questions: Questions) -> Self {
        Self {
            started: Instant::now(),
            waited: questions.waited(),
            questions,
        }
    }

    pub(super) fn elapsed(&self) -> Duration {
        let waited = self.questions.waited().saturating_sub(self.waited);
        self.started.elapsed().saturating_sub(waited)
    }
}

impl App {
    pub(crate) fn start_turn(&mut self, prompt: String, images: Vec<ImageContent>) {
        if self.main.busy {
            return;
        }
        self.quiet = false;
        self.name_after(&prompt);
        let cancellation = self.begin_work();
        let agent = Arc::clone(&self.agent);
        let events = self.event_tx.clone();
        let thinking_level = self.main.thinking_level;
        let timer = Timer::start(self.questions.clone());
        self.turn_task = Some(tokio::spawn(async move {
            let mut agent = agent.lock().await;
            agent.set_thinking_level(thinking_level);
            let result = agent
                .run_turn_with_images(&prompt, images, cancellation, |event| {
                    let _ = events.send(event);
                })
                .await;
            let entry = record_ending(&mut agent, &result, timer.elapsed());
            let _ = events.send(AgentEvent::EntryAppended { entry });
        }));
    }

    /// 进入忙碌状态，返回本次工作的取消开关。
    pub(super) fn begin_work(&mut self) -> CancellationToken {
        let cancellation = CancellationToken::new();
        self.cancel_token = Some(cancellation.clone());
        self.waited_before = self.questions.waited();
        self.main.begin(self.motion.now);
        cancellation
    }

    pub(crate) fn finish(&mut self) {
        let task_running = self
            .turn_task
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        self.main.finish();
        self.main.busy = task_running;
        self.git.invalidate();
        if !task_running {
            self.cancel_token = None;
        }
    }

    pub(super) async fn cancel_turn(&mut self) {
        self.restore_queued_messages();
        if let Some(cancellation) = &self.cancel_token {
            cancellation.cancel();
        }
        if let Some(task) = self.turn_task.take() {
            let _ = task.await;
        }
        while let Ok(event) = self.event_rx.try_recv() {
            self.apply_event(event);
        }
        self.finish();
        self.flush_pending_bash().await;
    }

    pub(crate) fn apply_event(&mut self, event: AgentEvent) {
        let mut rebuilds = false;
        for reply in event.replies() {
            self.add_usage(&reply);
        }
        match &event {
            AgentEvent::QueueUpdated { .. } => {
                self.main.queued_messages = self.agent_queue.snapshot();
            }
            // 插件为它另发过请求。
            AgentEvent::MessageAdded {
                message: Message::Custom(message),
            } => {
                for reply in asked(message) {
                    self.add_usage(&reply);
                }
            }
            AgentEvent::EntryAppended { entry } => {
                if let EntryPayload::SessionInfo { name, .. } = &entry.payload
                    && name.is_some()
                {
                    self.session_name.clone_from(name);
                }
            }
            AgentEvent::ToolCallFinished { .. } => self.git.invalidate(),
            AgentEvent::CompactionFinished { result, .. } => rebuilds = result.is_some(),
            _ => {}
        }
        if self.main.apply(event, Instant::now(), self.motion.now) {
            self.finish();
        }
        if rebuilds && self.visit.is_none() {
            self.selection = None;
        }
    }

    pub(super) fn add_usage(&mut self, reply: &ReplyUsage) {
        let Usage {
            input,
            output,
            cache_read,
            cache_write,
            ..
        } = reply.usage;
        self.spending.input += input;
        self.spending.output += output;
        self.spending.cache_read += cache_read;
        self.spending.cache_write += cache_write;
        if let (Some(provider), Some(model)) = (&reply.provider, &reply.model)
            && let Some(price) = self.catalog.price(provider, model, &reply.usage)
        {
            self.spending.cost += price;
        }
    }
}
