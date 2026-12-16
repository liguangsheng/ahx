use super::*;

impl App {
    pub(crate) fn start_turn(&mut self, prompt: String) {
        if self.busy {
            return;
        }
        let cancellation = CancellationToken::new();
        self.cancel_token = Some(cancellation.clone());
        self.busy = true;
        self.outcome = Outcome::Done;
        self.turn_started = Some(self.motion.now);
        self.streaming_started = false;
        let agent = Arc::clone(&self.agent);
        let events = self.event_tx.clone();
        let thinking_level = self.thinking_level;
        self.turn_task = Some(tokio::spawn(async move {
            let mut agent = agent.lock().await;
            agent.set_thinking_level(thinking_level);
            let _ = agent
                .run_turn(&prompt, cancellation, |event| {
                    let _ = events.send(event);
                })
                .await;
        }));
    }

    pub(crate) fn apply_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::AssistantStarted | AgentEvent::ModelThinking { .. } => {}
            AgentEvent::RetryStarted {
                attempt,
                max_attempts,
                delay_ms,
                error_message,
            } => {
                self.notify(format!(
                    "重试 {attempt}/{max_attempts}：{delay_ms} ms 后重试：{error_message}"
                ));
            }
            AgentEvent::RetryFinished { .. } => {
                if self
                    .toast
                    .as_ref()
                    .is_some_and(|(message, _)| message.starts_with("重试"))
                {
                    self.toast = None;
                }
            }
            AgentEvent::ThinkingDelta(text) => {
                self.streaming_started = true;
                self.streaming_line = None;
                let index = match self.streaming_thinking_line {
                    Some(index) => index,
                    None => {
                        let index = self.push(LineKind::Thinking, "THINKING", String::new());
                        self.streaming_thinking_line = Some(index);
                        index
                    }
                };
                self.lines[index].text.push_str(&text);
                self.lines[index].rendered = None;
            }
            AgentEvent::TextDelta(text) => {
                self.streaming_started = true;
                self.streaming_thinking_line = None;
                if self
                    .lines
                    .last()
                    .is_some_and(|line| line.kind == LineKind::Thinking)
                {
                    self.streaming_line = None;
                }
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
            AgentEvent::MessageAdded { message } => match message {
                Message::User(user) => {
                    self.push(LineKind::User, "YOU", user.content);
                }
                Message::Assistant(message) => {
                    let stop_reason = message.stop_reason;
                    let mut text = message.text();
                    let label = match stop_reason {
                        StopReason::Error => {
                            let error = message
                                .error_message
                                .clone()
                                .unwrap_or_else(|| "assistant reply failed".into());
                            if !text.is_empty() {
                                text.push_str("\n\n");
                            }
                            text.push_str(&error);
                            FAILED
                        }
                        StopReason::Aborted => CANCELLED,
                        _ => "AHX",
                    };
                    let streamed = self.streaming_line.take();
                    let had_stream = std::mem::take(&mut self.streaming_started);
                    if let Some(index) = streamed {
                        self.lines[index].label = label.into();
                        if stop_reason == StopReason::Error {
                            self.lines[index].text = text;
                        }
                        self.lines[index].rendered = None;
                    } else if (!had_stream && !text.is_empty())
                        || matches!(stop_reason, StopReason::Error | StopReason::Aborted)
                    {
                        self.push(LineKind::Assistant, label, text);
                    }
                }
                Message::ToolResult(result) => {
                    if let Some(tool) = self
                        .tool_states
                        .iter_mut()
                        .rev()
                        .find(|tool| tool.id == result.tool_call_id)
                    {
                        tool.status = if result.is_error {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        };
                        tool.latest_progress = None;
                    }
                    if let Some(line) = self
                        .lines
                        .iter_mut()
                        .rev()
                        .find(|line| line.tool_id.as_ref() == Some(&result.tool_call_id))
                    {
                        line.text = result.content;
                        line.details = result.details;
                        line.rendered = None;
                    }
                }
            },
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
                    latest_progress: None,
                    read_start_line: (name == "read").then(|| {
                        arguments
                            .get("offset")
                            .and_then(serde_json::Value::as_u64)
                            .map(|offset| offset.max(1) as usize)
                            .unwrap_or(1)
                    }),
                });
            }
            AgentEvent::ToolCallUpdated {
                call_id,
                partial_result,
            } => {
                if let Some(tool) = self
                    .tool_states
                    .iter_mut()
                    .rev()
                    .find(|tool| tool.id == call_id)
                {
                    tool.latest_progress = Some(partial_result.content);
                }
                if let Some(line) = self
                    .lines
                    .iter_mut()
                    .rev()
                    .find(|line| line.tool_id.as_ref() == Some(&call_id))
                {
                    line.rendered = None;
                }
            }
            AgentEvent::ToolCallFinished {
                call_id,
                duration_ms,
                cancelled,
            } => {
                if let Some(tool) = self
                    .tool_states
                    .iter_mut()
                    .rev()
                    .find(|tool| tool.id == call_id)
                {
                    if cancelled {
                        tool.status = ToolStatus::Cancelled;
                    }
                    tool.duration_ms = duration_ms;
                    tool.latest_progress = None;
                }
            }
            AgentEvent::ContextUsageChanged { context_usage } => {
                self.context_usage = context_usage;
            }
            AgentEvent::TurnFinished { reason, .. } => {
                self.finish();
                match reason {
                    TurnEndReason::Completed => self.outcome = Outcome::Done,
                    TurnEndReason::ToolRoundLimit => {
                        self.outcome = Outcome::Done;
                        self.push(
                            LineKind::System,
                            "",
                            "达到工具轮数上限；本轮未执行剩余工具，可继续发送消息。".into(),
                        );
                    }
                    TurnEndReason::Length => {
                        self.outcome = Outcome::Done;
                        self.push(
                            LineKind::System,
                            "",
                            "回复达到长度上限；可以继续发送消息。".into(),
                        );
                    }
                    TurnEndReason::Error { .. } => self.outcome = Outcome::Failed,
                    TurnEndReason::Interrupted => {
                        self.outcome = Outcome::Cancelled;
                        for tool in &mut self.tool_states {
                            if tool.status == ToolStatus::Running {
                                tool.status = ToolStatus::Cancelled;
                            }
                        }
                        self.notify("已取消");
                    }
                }
            }
        }
    }

    pub(super) async fn cancel_turn(&mut self) {
        if let Some(cancellation) = &self.cancel_token {
            cancellation.cancel();
        }
        if let Some(task) = self.turn_task.take() {
            let _ = task.await;
        }
        while let Ok(event) = self.event_rx.try_recv() {
            self.apply_event(event);
        }
    }

    pub(crate) fn finish(&mut self) {
        self.busy = false;
        self.turn_started = None;
        self.streaming_line = None;
        self.streaming_thinking_line = None;
        self.streaming_started = false;
        self.cancel_token = None;
    }
}

/// 工具卡片的一行标题：工具名加关键参数，例如 "read  README.md"。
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
