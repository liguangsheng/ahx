use super::*;

pub(super) fn local_timestamp() -> String {
    let format = time::format_description::parse_borrowed::<3>(
        "[year]-[month]-[day] [hour]:[minute]:[second] [offset_hour sign:mandatory]:[offset_minute]",
    )
    .expect("valid timestamp format");
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    time::OffsetDateTime::now_utc()
        .to_offset(offset)
        .format(&format)
        .unwrap_or_else(|_| "unknown time".to_owned())
}

pub(super) fn turn_outcome_label(reason: &TurnEndReason) -> &'static str {
    match reason {
        TurnEndReason::Completed | TurnEndReason::ToolRoundLimit | TurnEndReason::Length => "Done",
        TurnEndReason::Interrupted => "Cancelled",
        TurnEndReason::Error { .. } => "Failed",
    }
}

impl App {
    pub(crate) fn start_turn(&mut self, prompt: String) {
        self.start_turn_with_images(prompt, Vec::new());
    }

    pub(crate) fn start_turn_with_images(
        &mut self,
        prompt: String,
        images: Vec<ahx_host::ImageContent>,
    ) {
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
            let started = std::time::Instant::now();
            let result = agent
                .run_turn_with_images(&prompt, images, cancellation, |event| {
                    let _ = events.send(event);
                })
                .await;
            let entry = agent.record_turn_status(
                turn_outcome_label(&result.end_reason).into(),
                local_timestamp(),
                started.elapsed().as_millis() as u64,
                result.usage.total_tokens,
                result.rounds,
            );
            let _ = events.send(AgentEvent::EntryAppended { entry });
        }));
    }

    pub(crate) fn apply_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::QueueUpdated { .. } => {
                self.queued_messages = self.agent_queue.snapshot();
            }
            AgentEvent::RunStarted => {
                self.run_active = true;
                self.busy = true;
            }
            AgentEvent::RunFinished { .. } => self.run_active = false,
            AgentEvent::EntryAppended { entry } => {
                if let ahx_core::EntryPayload::TurnStatus {
                    outcome,
                    ended_at,
                    duration_ms,
                    total_tokens,
                    rounds,
                } = entry.payload
                {
                    self.push_turn_status_line(
                        outcome,
                        ended_at,
                        duration_ms,
                        total_tokens,
                        rounds,
                    );
                }
            }
            AgentEvent::CompactionStarted { reason } => {
                self.compacting = true;
                self.busy = true;
                self.outcome = Outcome::Done;
                if self.turn_started.is_none() {
                    self.turn_started = Some(self.motion.now);
                }
                self.notify(format!("Compacting context ({})…", reason.as_str()));
            }
            AgentEvent::CompactionFinished {
                reason: _,
                result,
                aborted,
                error_message,
                entries,
                will_retry,
            } => {
                self.compacting = false;
                if result.is_some() {
                    self.rebuild_session_lines(&entries);
                } else if aborted {
                    self.notify("Compaction cancelled");
                } else if let Some(error) = error_message {
                    self.push(LineKind::Error, "COMPACTION", error);
                }
                if !self.run_active && !will_retry {
                    self.finish();
                }
            }
            AgentEvent::SummarizationRetryScheduled { error_message, .. } => {
                self.notify(error_message)
            }
            AgentEvent::SummarizationRetryStarted { .. }
            | AgentEvent::SummarizationRetryFinished => {}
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
                Message::CompactionSummary {
                    summary,
                    tokens_before,
                } => {
                    self.push_compaction(&summary, tokens_before);
                }
                Message::User(user) => {
                    self.push(LineKind::User, "YOU", user.content);
                }
                Message::UserWithImages { content, images } => {
                    let labels = images
                        .iter()
                        .map(|image| format!("[image: {}]", image.mime_type))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let text = if content.is_empty() {
                        labels
                    } else {
                        format!("{content}\n{labels}")
                    };
                    self.push(LineKind::User, "YOU", text);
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
                        StopReason::Aborted => {
                            if !text.is_empty() {
                                text.push_str("\n\n");
                            }
                            text.push_str("Operation aborted");
                            CANCELLED
                        }
                        _ => "AHX",
                    };
                    let streamed = self.streaming_line.take();
                    let had_stream = std::mem::take(&mut self.streaming_started);
                    self.streaming_thinking_line = None;
                    if let Some(index) = streamed {
                        self.lines[index].label = label.into();
                        if matches!(stop_reason, StopReason::Error | StopReason::Aborted) {
                            self.lines[index].text = text;
                        }
                        self.lines[index].rendered = None;
                    } else if (!had_stream && !text.is_empty())
                        || matches!(stop_reason, StopReason::Error | StopReason::Aborted)
                    {
                        self.push(LineKind::Assistant, label, text);
                    }
                }
                Message::System(_) => {}
                Message::Custom(custom) => self.push_custom(&custom),
                Message::BashExecution(bash) => {
                    let index =
                        self.push(LineKind::Bash, bash.command.clone(), bash.output.clone());
                    self.lines[index].bash = Some(BashInfo {
                        exit_code: bash.exit_code,
                        cancelled: bash.cancelled,
                        truncated: bash.truncated,
                        failed: false,
                        duration_ms: 0,
                    });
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
                Message::ToolResultWithImages { result, images } => {
                    let labels = images
                        .iter()
                        .map(|image| format!("[image: {}]", image.mime_type))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let text = if result.content.is_empty() {
                        labels
                    } else if labels.is_empty() {
                        result.content
                    } else {
                        format!("{}\n{labels}", result.content)
                    };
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
                        line.text = text;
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
                self.lines[index].call_arguments = Some(arguments.clone());
                self.tool_states.push(ToolState {
                    id: call_id,
                    status: ToolStatus::Running,
                    duration_ms: 0,
                    latest_progress: None,
                    write_bytes: (name == "write").then(|| {
                        arguments
                            .get("content")
                            .and_then(serde_json::Value::as_str)
                            .map(str::len)
                            .unwrap_or(0)
                    }),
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
                self.turn_started = None;
                self.streaming_line = None;
                self.streaming_thinking_line = None;
                self.streaming_started = false;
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

    pub(crate) fn finish(&mut self) {
        let task_running = self
            .turn_task
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        self.busy = task_running;
        self.run_active = false;
        self.turn_started = None;
        self.streaming_line = None;
        self.streaming_thinking_line = None;
        self.streaming_started = false;
        if !task_running {
            self.cancel_token = None;
        }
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

impl App {
    /// `!command` / `!!command`：用与 bash 工具相同的 shell、前缀和截断规则直接执行。
    pub(crate) async fn execute_bash(&mut self, command: String, exclude: bool) {
        if self.bash_task.is_some() {
            self.notify("已有 shell 命令在运行；按 Esc 取消");
            return;
        }
        let cancellation = CancellationToken::new();
        self.bash_cancel = Some(cancellation.clone());
        let index = self.push(LineKind::Bash, command.clone(), String::new());
        self.lines[index].bash = Some(BashInfo {
            exit_code: None,
            cancelled: false,
            truncated: false,
            failed: false,
            duration_ms: 0,
        });
        self.bash_line = Some(index);
        self.bash_started = Some(std::time::Instant::now());
        self.bash_command = Some(command.clone());
        self.bash_excluded = exclude;
        let (sender, receiver) = mpsc::unbounded_channel();
        self.bash_events = Some(receiver);
        let shell_path = self.shell_path.clone();
        let prefix = self.shell_command_prefix.clone();
        let cwd = self.workspace.clone();
        self.bash_task = Some(tokio::spawn(async move {
            let chunk_sender = sender.clone();
            let mut on_chunk = |chunk: &str| {
                let _ = chunk_sender.send(BashEvent::Chunk(chunk.to_owned()));
            };
            let result = ahx_shell::execute_bash(
                shell_path.as_deref(),
                prefix.as_deref(),
                &cwd,
                &command,
                Some(&cancellation),
                &mut on_chunk,
            )
            .await;
            let _ = sender.send(BashEvent::Done(result));
        }));
    }

    /// 取走本轮到达的输出块；命令结束时落成一条 BashExecution 消息。
    pub(crate) async fn poll_bash(&mut self) -> bool {
        let Some(mut receiver) = self.bash_events.take() else {
            return false;
        };
        let mut changed = false;
        let mut finished = None;
        loop {
            match receiver.try_recv() {
                Ok(BashEvent::Chunk(text)) => {
                    if let Some(index) = self.bash_line {
                        self.lines[index].text.push_str(&text);
                        self.lines[index].rendered = None;
                    }
                    changed = true;
                }
                Ok(BashEvent::Done(result)) => {
                    finished = Some(result);
                    changed = true;
                    break;
                }
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    finished = Some(Err("shell 任务异常退出".into()));
                    changed = true;
                    break;
                }
            }
        }
        match finished {
            Some(result) => self.finish_bash(result).await,
            None => self.bash_events = Some(receiver),
        }
        changed
    }

    async fn finish_bash(&mut self, result: Result<ahx_shell::BashRun, String>) {
        let duration_ms = self
            .bash_started
            .take()
            .map_or(0, |started| started.elapsed().as_millis());
        self.bash_task = None;
        self.bash_cancel = None;
        self.bash_events = None;
        let excluded = std::mem::take(&mut self.bash_excluded);
        let command = self.bash_command.take().unwrap_or_default();
        let Some(index) = self.bash_line.take() else {
            return;
        };
        match result {
            Ok(run) => {
                self.lines[index].text = run.output.clone();
                self.lines[index].bash = Some(BashInfo {
                    exit_code: run.exit_code,
                    cancelled: run.cancelled,
                    truncated: run.truncated,
                    failed: false,
                    duration_ms,
                });
                let message = BashExecutionMessage {
                    command,
                    output: run.output,
                    exit_code: run.exit_code,
                    cancelled: run.cancelled,
                    truncated: run.truncated,
                    full_output_path: run.full_output_path,
                    full_output_error: run.full_output_error,
                    exclude_from_context: excluded,
                };
                if self.busy {
                    self.pending_bash.push(message);
                } else {
                    self.agent
                        .lock()
                        .await
                        .record_message(Message::BashExecution(message));
                }
            }
            Err(error) => {
                self.lines[index].text = error;
                self.lines[index].bash = Some(BashInfo {
                    exit_code: None,
                    cancelled: false,
                    truncated: false,
                    failed: true,
                    duration_ms,
                });
            }
        }
        self.lines[index].rendered = None;
    }

    /// 忙时执行的 `!` 命令等整轮结束后再落进日志，避免打断工具调用与结果的对位。
    pub(crate) async fn flush_pending_bash(&mut self) {
        if self.busy || self.pending_bash.is_empty() {
            return;
        }
        let mut agent = self.agent.lock().await;
        for message in self.pending_bash.drain(..) {
            agent.record_message(Message::BashExecution(message));
        }
    }

    pub(crate) fn cancel_bash(&mut self) {
        if let Some(cancellation) = &self.bash_cancel {
            cancellation.cancel();
        }
    }

    pub(crate) fn bash_running(&self) -> bool {
        self.bash_task.is_some()
    }
}
