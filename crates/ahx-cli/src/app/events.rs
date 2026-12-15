use super::*;

impl App {
    pub(super) fn start_turn(&mut self, prompt: String) {
        if self.busy {
            return;
        }
        self.push(LineKind::User, "YOU", prompt.clone());
        self.busy = true;
        self.outcome = Outcome::Done;
        self.turn_started = Some(self.motion.now);
        self.scroll.offset = None;
        let agent = Arc::clone(&self.agent);
        let events = self.event_tx.clone();
        self.turn_task = Some(tokio::spawn(async move {
            let result = agent
                .lock()
                .await
                .run_turn(&prompt, |event| {
                    let _ = events.send(event);
                })
                .await;
            let event = match result {
                Ok(result) => AgentEvent::TurnFinished {
                    usage: result.usage,
                    rounds: result.rounds,
                    notice: result.notice,
                },
                Err(error) => AgentEvent::Failed {
                    message: error.to_string(),
                },
            };
            let _ = events.send(event);
        }));
    }

    pub(crate) fn apply_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::ModelThinking { .. } => {}
            AgentEvent::TextDelta(text) => {
                let index = match self.streaming_line {
                    Some(index) => index,
                    None => {
                        let index = self.push(LineKind::Assistant, "AHX", String::new());
                        self.streaming_line = Some(index);
                        index
                    }
                };
                self.lines[index].text.push_str(&text);
                self.lines[index].rendered = None;
            }
            AgentEvent::AssistantMessage { content } => {
                if let Some(index) = self.streaming_line.take() {
                    self.lines[index].text = content;
                    self.lines[index].rendered = None;
                } else {
                    self.push(LineKind::Assistant, "AHX", content);
                }
            }
            AgentEvent::ToolCallStarted {
                call_id,
                name,
                arguments,
            } => {
                let text = serde_json::to_string_pretty(&arguments).unwrap_or_default();
                let index = self.push(LineKind::Tool, tool_title(&name, &arguments), text);
                self.lines[index].tool_id = Some(call_id.clone());
                self.tool_states.push(ToolState {
                    id: call_id,
                    status: ToolStatus::Running,
                    duration_ms: 0,
                });
            }
            AgentEvent::ToolCallFinished {
                call_id,
                content,
                success,
                duration_ms,
                ..
            } => {
                if let Some(tool) = self.tool_states.iter_mut().rev().find(|t| t.id == call_id) {
                    tool.status = if success {
                        ToolStatus::Done
                    } else {
                        ToolStatus::Failed
                    };
                    tool.duration_ms = duration_ms;
                }
                if let Some(line) = self
                    .lines
                    .iter_mut()
                    .rev()
                    .find(|line| line.tool_id.as_ref() == Some(&call_id))
                {
                    line.text = content;
                    line.rendered = None;
                }
            }
            AgentEvent::TurnFinished { usage, notice, .. } => {
                self.finish();
                self.usage.input += usage.input;
                self.usage.output += usage.output;
                self.usage.total_tokens += usage.total_tokens;
                if let Some(notice) = notice {
                    self.push(LineKind::System, "", notice);
                }
            }
            AgentEvent::Failed { message } => {
                self.mark_failed(&message);
                self.finish();
                self.outcome = Outcome::Failed;
            }
        }
    }

    pub(super) async fn cancel_turn(&mut self) {
        if let Some(task) = self.turn_task.take() {
            task.abort();
            let _ = task.await;
        }
        // 先收完终止前已入队的事件，避免下一轮混入旧回复。
        while let Ok(event) = self.event_rx.try_recv() {
            self.apply_event(event);
        }
        if !self.busy {
            return;
        }
        self.mark_interrupted(CANCELLED);
        self.finish();
        self.outcome = Outcome::Cancelled;
        self.notify("已取消");
    }

    fn mark_failed(&mut self, message: &str) {
        if let Some(index) = self.streaming_line.take() {
            let line = &mut self.lines[index];
            line.label = FAILED.into();
            if !line.text.is_empty() {
                line.text.push_str("\n\n");
            }
            line.text.push_str(message);
            line.rendered = None;
        } else {
            self.push(LineKind::Error, "ERROR", message.to_owned());
        }
        for tool in &mut self.tool_states {
            if tool.status == ToolStatus::Running {
                tool.status = ToolStatus::Failed;
            }
        }
    }

    fn mark_interrupted(&mut self, label: &str) {
        if let Some(index) = self.streaming_line.take() {
            self.lines[index].label = label.into();
        }
        for tool in &mut self.tool_states {
            if tool.status == ToolStatus::Running {
                tool.status = ToolStatus::Cancelled;
            }
        }
    }

    fn finish(&mut self) {
        self.busy = false;
        self.turn_started = None;
        self.streaming_line = None;
    }
}

/// 工具卡片的一行标题：工具名加最能说明意图的参数，例如 "read  README.md"。
fn tool_title(name: &str, arguments: &serde_json::Value) -> String {
    let fields = arguments.as_object();
    let summary = ["path", "query", "pattern", "command", "url"]
        .iter()
        .find_map(|key| fields?.get(*key)?.as_str())
        .or_else(|| fields?.values().find_map(serde_json::Value::as_str));
    match summary {
        Some(text) => format!("{name}  {text}"),
        None => name.to_owned(),
    }
}
