//! Agent 事件到界面状态的转换，以及一轮的开始和结束。

use super::*;
use crate::transcript::{
    ABORTED, CANCELLED, DONE, FAILED, ShellRun, ShellStatus, ToolCall, ToolOutput, ToolStatus,
    TurnSummary,
};
use ahx_core::EntryPayload;
use ahx_host::{AssistantMessage, StopReason};
use serde_json::Value;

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
        TurnEndReason::Completed | TurnEndReason::ToolRoundLimit | TurnEndReason::Length => DONE,
        TurnEndReason::Interrupted => CANCELLED,
        TurnEndReason::Error { .. } => FAILED,
    }
}

/// 记下的结束时间在界面上怎么写：今天的只写 `18:10:38`，别的日子写 `12-21 18:10`。
fn shown_time(ended_at: &str, today: &str) -> String {
    let mut parts = ended_at.split(' ');
    match (parts.next(), parts.next()) {
        (Some(date), Some(time)) if date == today => time.to_owned(),
        (Some(date), Some(time)) => {
            let day = date.split_once('-').map_or(date, |(_, day)| day);
            let minutes = time.rsplit_once(':').map_or(time, |(minutes, _)| minutes);
            format!("{day} {minutes}")
        }
        _ => ended_at.to_owned(),
    }
}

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

    pub(super) fn millis(&self) -> u64 {
        let waited = self.questions.waited().saturating_sub(self.waited);
        self.started.elapsed().saturating_sub(waited).as_millis() as u64
    }
}

impl App {
    pub(crate) fn start_turn(&mut self, prompt: String, images: Vec<ImageContent>) {
        if self.busy {
            return;
        }
        let cancellation = self.begin_work();
        let agent = Arc::clone(&self.agent);
        let events = self.event_tx.clone();
        let thinking_level = self.thinking_level;
        let timer = Timer::start(self.questions.clone());
        self.turn_task = Some(tokio::spawn(async move {
            let mut agent = agent.lock().await;
            agent.set_thinking_level(thinking_level);
            let result = agent
                .run_turn_with_images(&prompt, images, cancellation, |event| {
                    let _ = events.send(event);
                })
                .await;
            let entry = agent.record_turn_status(
                turn_outcome_label(&result.end_reason).into(),
                local_timestamp(),
                timer.millis(),
                result.usage.total_tokens,
                result.rounds,
            );
            let _ = events.send(AgentEvent::EntryAppended { entry });
        }));
    }

    /// 进入忙碌状态，返回本次工作的取消开关。
    pub(super) fn begin_work(&mut self) -> CancellationToken {
        let cancellation = CancellationToken::new();
        self.cancel_token = Some(cancellation.clone());
        self.busy = true;
        self.turn_started = Some(self.motion.now);
        self.waited_before = self.questions.waited();
        self.streamed = false;
        self.transcript.begin_turn();
        cancellation
    }

    pub(crate) fn finish(&mut self) {
        let task_running = self
            .turn_task
            .as_ref()
            .is_some_and(|task| !task.is_finished());
        self.busy = task_running;
        self.run_active = false;
        self.turn_started = None;
        self.compacting = None;
        self.retrying = None;
        self.streamed = false;
        self.transcript.end_message();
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
                self.show_turn_status(&entry.payload);
                self.settled_at = Some(self.motion.now);
            }
            AgentEvent::CompactionStarted { reason } => {
                self.busy = true;
                self.compacting = Some(compaction_label(reason).into());
                if self.turn_started.is_none() {
                    self.turn_started = Some(self.motion.now);
                }
            }
            AgentEvent::CompactionFinished {
                reason,
                result,
                aborted,
                error_message,
                entries,
                will_retry,
            } => {
                self.compacting = None;
                let manual = reason == ahx_core::CompactionReason::Manual;
                if result.is_some() {
                    self.rebuild_transcript(&entries);
                } else if aborted && manual {
                    self.transcript.push(Item::error("Compaction cancelled"));
                } else if aborted {
                    self.transcript.status("Auto-compaction cancelled");
                } else if let Some(error) = error_message {
                    self.transcript.push(Item::error(error));
                }
                if !self.run_active && !will_retry {
                    self.finish();
                }
            }
            AgentEvent::SummarizationRetryScheduled {
                attempt,
                max_attempts,
                delay_ms,
                error_message,
            } => {
                self.transcript.status(format!(
                    "Summary failed, retrying ({attempt}/{max_attempts}) in {}s: {error_message}",
                    delay_ms.div_ceil(1000)
                ));
            }
            AgentEvent::SummarizationRetryStarted { .. }
            | AgentEvent::SummarizationRetryFinished
            | AgentEvent::AssistantStarted
            | AgentEvent::ModelThinking { .. } => {}
            AgentEvent::RetryStarted {
                attempt,
                max_attempts,
                delay_ms,
                ..
            } => {
                self.retrying = Some(Retry {
                    attempt,
                    max_attempts,
                    until: Instant::now() + Duration::from_millis(delay_ms),
                });
            }
            AgentEvent::RetryFinished { .. } => self.retrying = None,
            AgentEvent::ThinkingDelta(text) => {
                self.streamed = true;
                self.transcript.think(&text, true);
            }
            AgentEvent::TextDelta(text) => {
                self.streamed = true;
                self.transcript.reply(&text);
            }
            AgentEvent::MessageAdded { message } => self.show_message(&message),
            AgentEvent::ToolCallStarted {
                call_id,
                name,
                arguments,
            } => {
                self.show_tool_call(call_id, name, arguments, Some(Instant::now()));
            }
            AgentEvent::ToolCallUpdated {
                call_id,
                partial_result,
            } => self.transcript.update_tool(&call_id, |call| {
                call.output = Some(ToolOutput {
                    text: partial_result.content,
                    details: partial_result.details.unwrap_or_default(),
                });
            }),
            AgentEvent::ToolCallFinished {
                call_id,
                message,
                duration_ms,
                cancelled,
            } => {
                self.show_message(&message);
                self.transcript.update_tool(&call_id, |call| {
                    call.took = Some(Duration::from_millis(duration_ms as u64));
                    if cancelled {
                        call.status = ToolStatus::Failed;
                    }
                });
                self.git.invalidate();
            }
            AgentEvent::ContextUsageChanged { context_usage } => {
                self.context_usage = context_usage;
            }
            AgentEvent::TurnFinished { reason, .. } => {
                self.streamed = false;
                self.transcript.end_message();
                match reason {
                    TurnEndReason::ToolRoundLimit => self.transcript.push(Item::warning(
                        "达到工具轮数上限，本轮未执行剩余工具，可以继续发消息",
                    )),
                    TurnEndReason::Interrupted => self.transcript.fail_running_tools(ABORTED),
                    _ => {}
                }
            }
        }
    }
}

fn compaction_label(reason: ahx_core::CompactionReason) -> &'static str {
    match reason {
        ahx_core::CompactionReason::Manual => "Compacting context... (escape to cancel)",
        ahx_core::CompactionReason::Threshold => "Auto-compacting... (escape to cancel)",
        ahx_core::CompactionReason::Overflow => {
            "Context overflow detected, Auto-compacting... (escape to cancel)"
        }
    }
}

// 消息到对话流；实时收到和从会话恢复走同一条路
impl App {
    pub(super) fn show_message(&mut self, message: &Message) {
        match message {
            Message::System(_) => {}
            Message::User(user) => self.show_user(&user.content, &[]),
            Message::UserWithImages { content, images } => self.show_user(content, images),
            Message::Assistant(message) => self.show_assistant(message),
            Message::ToolResult(result) => self.show_tool_result(result, &[]),
            Message::ToolResultWithImages { result, images } => {
                self.show_tool_result(result, images);
            }
            Message::BashExecution(bash) => self.transcript.push(Item::Shell(ShellRun {
                output: bash.output.clone(),
                status: if bash.cancelled {
                    ShellStatus::Cancelled
                } else {
                    ShellStatus::Finished(bash.exit_code)
                },
                truncated: bash.truncated.then(|| {
                    truncation_note(
                        bash.full_output_path.as_deref(),
                        bash.full_output_error.as_deref(),
                    )
                }),
                ..ShellRun::new(bash.command.clone(), bash.exclude_from_context)
            })),
            // `display` 为 false 的只给模型看。
            Message::Custom(custom) if custom.display => self.transcript.push(Item::Plugin {
                label: custom.custom_type.clone(),
                text: custom.content.clone(),
            }),
            Message::Custom(_) => {}
            Message::CompactionSummary {
                summary,
                tokens_before,
            } => self.transcript.push(Item::Compaction {
                summary: summary.clone(),
                tokens: *tokens_before,
            }),
        }
    }

    fn show_user(&mut self, content: &str, images: &[ImageContent]) {
        let mut text = content.to_owned();
        if !images.is_empty() {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&image_labels(images));
        }
        self.transcript.push(Item::User(text));
    }

    fn show_assistant(&mut self, message: &AssistantMessage) {
        self.add_usage(message);
        if !std::mem::take(&mut self.streamed) {
            for block in &message.content {
                match block {
                    ahx_core::ContentBlock::Thinking { thinking, .. }
                        if !thinking.trim().is_empty() =>
                    {
                        self.transcript.think(&format!("\n\n{thinking}"), false);
                    }
                    ahx_core::ContentBlock::Text { text, .. } if !text.trim().is_empty() => {
                        self.transcript.reply(&format!("\n\n{text}"));
                    }
                    _ => {}
                }
            }
        }
        self.transcript.end_message();
        match message.stop_reason {
            StopReason::Aborted => self.transcript.push(Item::error(ABORTED)),
            StopReason::Error => {
                let error = message.error_message.as_deref().unwrap_or("Unknown error");
                self.transcript.fail(Item::error(error));
            }
            StopReason::Length => self
                .transcript
                .push(Item::error("Response was truncated before completion.")),
            _ => {}
        }
    }

    pub(super) fn show_tool_call(
        &mut self,
        id: String,
        name: String,
        arguments: Value,
        started: Option<Instant>,
    ) {
        self.transcript.push(Item::Tool(Box::new(ToolCall {
            id,
            name,
            arguments,
            status: ToolStatus::Running,
            output: None,
            started,
            took: None,
        })));
    }

    fn show_tool_result(&mut self, result: &ahx_core::ToolResultMessage, images: &[ImageContent]) {
        let mut text = result.content.clone();
        if !images.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&image_labels(images));
        }
        let output = ToolOutput {
            text,
            details: result.details.clone().unwrap_or_default(),
        };
        self.transcript.update_tool(&result.tool_call_id, |call| {
            call.status = if result.is_error {
                ToolStatus::Failed
            } else {
                ToolStatus::Done
            };
            call.output = Some(output);
        });
    }

    pub(super) fn show_turn_status(&mut self, payload: &EntryPayload) {
        if let EntryPayload::TurnStatus {
            outcome,
            ended_at,
            duration_ms,
            total_tokens,
            rounds,
        } = payload
        {
            let today = local_timestamp();
            let today = today.split(' ').next().unwrap_or_default();
            self.transcript.push(Item::Turn(TurnSummary {
                outcome: outcome.clone(),
                ended_at: shown_time(ended_at, today),
                took: Some(Duration::from_millis(*duration_ms)),
                total_tokens: *total_tokens,
                rounds: *rounds,
            }));
        }
    }

    pub(super) fn add_usage(&mut self, message: &AssistantMessage) {
        let Usage {
            input,
            output,
            cache_read,
            cache_write,
            ..
        } = message.usage;
        self.spending.input += input;
        self.spending.output += output;
        self.spending.cache_read += cache_read;
        self.spending.cache_write += cache_write;
        if let (Some(provider), Some(model)) = (&message.provider, &message.model)
            && let Some(price) = self.catalog.price(provider, model, &message.usage)
        {
            self.spending.cost += price;
        }
    }
}

/// 例如 `[Image: [image/png]]`。
fn image_labels(images: &[ImageContent]) -> String {
    let labels: Vec<String> = images
        .iter()
        .map(|image| format!("[Image: [{}]]", image.mime_type))
        .collect();
    labels.join("\n")
}

pub(super) fn truncation_note(path: Option<&str>, error: Option<&str>) -> String {
    match (path, error) {
        (Some(path), _) => format!("Output truncated. Full output: {path}"),
        (None, Some(error)) => {
            format!("Output truncated. Could not save the full output: {error}")
        }
        (None, None) => "Output truncated".into(),
    }
}
