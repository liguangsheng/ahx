use super::*;

impl App {
    pub(crate) fn queue_input(&mut self, follow_up: bool) {
        let prompt = self.input.lines().join("\n");
        if prompt.trim().is_empty() {
            return;
        }
        self.record_input_history(&prompt);
        self.input = editor();
        self.completion = None;
        self.queued_messages = if follow_up {
            self.agent_queue.follow_up(prompt)
        } else {
            self.agent_queue.steer(prompt)
        };
    }

    pub(crate) fn restore_queued_messages(&mut self) -> usize {
        let pending = self.agent_queue.clear();
        let count = pending.steering.len() + pending.follow_up.len();
        self.queued_messages = QueueSnapshot::default();
        if count == 0 {
            return 0;
        }
        let mut messages = pending.steering;
        messages.extend(pending.follow_up);
        let current = self.input.lines().join("\n");
        if !current.trim().is_empty() {
            messages.push(current);
        }
        self.input = editor();
        self.input.insert_str(messages.join("\n\n"));
        self.reset_input_history_navigation();
        self.completion = None;
        count
    }

    pub(crate) fn start_queued_turn(&mut self) -> bool {
        if self.busy || self.turn_task.is_some() || !self.agent_queue.has_items() {
            return false;
        }
        let cancellation = CancellationToken::new();
        self.cancel_token = Some(cancellation.clone());
        self.busy = true;
        self.outcome = Outcome::Done;
        self.turn_started = Some(self.motion.now);
        let agent = Arc::clone(&self.agent);
        let events = self.event_tx.clone();
        let thinking_level = self.thinking_level;
        self.turn_task = Some(tokio::spawn(async move {
            let mut agent = agent.lock().await;
            agent.set_thinking_level(thinking_level);
            let started = std::time::Instant::now();
            if let Some(result) = agent
                .run_queued(cancellation, |event| {
                    let _ = events.send(event);
                })
                .await
            {
                let entry = agent.record_turn_status(
                    events::turn_outcome_label(&result.end_reason).into(),
                    events::local_timestamp(),
                    started.elapsed().as_millis() as u64,
                    result.usage.total_tokens,
                    result.rounds,
                );
                let _ = events.send(AgentEvent::EntryAppended { entry });
            }
        }));
        true
    }
}
