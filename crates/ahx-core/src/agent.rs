use crate::{
    AgentConfig, AgentEvent, AssistantMessage, CompletionRequest, ContextUsage, Entry,
    EntryPayload, Message, Model, ModelError, SessionId, StopReason, StreamDelta, SystemMessage,
    ThinkingLevel, ToolCall, ToolContext, ToolError, ToolRegistry, ToolResultMessage,
    TurnEndReason, TurnResult, Usage, UserMessage, estimate_entries_tokens, new_entry_id,
    now_iso8601, now_unix_ms, project_entries,
};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn normalize_session_name(name: String) -> String {
    let mut normalized = String::with_capacity(name.len());
    let mut in_newline = false;
    for character in name.chars() {
        if matches!(character, '\r' | '\n') {
            if !in_newline {
                normalized.push(' ');
            }
            in_newline = true;
        } else {
            normalized.push(character);
            in_newline = false;
        }
    }
    normalized.trim().to_owned()
}

type EntrySink = Box<dyn Fn(&Entry) + Send + Sync>;

const TOOL_CANCEL_GRACE: Duration = Duration::from_secs(5);

pub struct Agent {
    model: Box<dyn Model>,
    tools: ToolRegistry,
    config: AgentConfig,
    session_id: SessionId,
    system_prompt: String,
    thinking_level: ThinkingLevel,
    context_usage: ContextUsage,
    entries: Vec<Entry>,
    last_entry_id: Option<String>,
    entry_sink: Option<EntrySink>,
}

impl Agent {
    pub fn new(model: impl Model + 'static, tools: ToolRegistry, config: AgentConfig) -> Self {
        let system_prompt = std::iter::once(config.system_prompt.as_str())
            .chain(tools.system_prompts().iter().map(String::as_str))
            .chain(config.append_system_prompt.as_deref())
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let thinking_level = model.thinking_settings().clamp(config.thinking_level);
        let context_usage = ContextUsage::new(model.context_window());
        Self {
            model: Box::new(model),
            tools,
            config,
            session_id: uuid::Uuid::now_v7(),
            system_prompt,
            thinking_level,
            context_usage,
            entries: Vec::new(),
            last_entry_id: None,
            entry_sink: None,
        }
    }

    /// 挂上条目写入回调（会话落盘）；之后每条新条目都会交出去。
    pub fn set_entry_sink(&mut self, sink: impl Fn(&Entry) + Send + Sync + 'static) {
        self.entry_sink = Some(Box::new(sink));
    }

    /// 会话开始：把当前系统提示词记成一条 system 消息条目，占用随条目计算。
    pub fn begin_session(&mut self) {
        self.push_entry(EntryPayload::Message(Message::System(SystemMessage {
            content: self.system_prompt.clone(),
        })));
        self.context_usage.used_tokens = estimate_entries_tokens(&self.entries);
        self.context_usage.context_window = self.model.context_window();
    }

    pub fn restore_with_session(
        session_id: SessionId,
        model: impl Model + 'static,
        tools: ToolRegistry,
        config: AgentConfig,
        entries: Vec<Entry>,
    ) -> Self {
        let mut agent = Self::new(model, tools, config);
        agent.entry_sink = None;
        agent.replace_session(session_id, entries);
        agent
    }

    /// 从条目恢复：历史、thinking 档位与占用；模型和工具由调用方提供。
    pub fn restore(
        model: impl Model + 'static,
        tools: ToolRegistry,
        config: AgentConfig,
        entries: Vec<Entry>,
    ) -> Self {
        Self::restore_with_session(uuid::Uuid::now_v7(), model, tools, config, entries)
    }

    /// 同 `restore`，并沿用会话文件里的 id。
    pub fn replace_session(&mut self, session_id: SessionId, entries: Vec<Entry>) {
        if let Some(system) = entries.iter().find_map(|entry| match &entry.payload {
            EntryPayload::Message(Message::System(system)) => Some(system.content.clone()),
            _ => None,
        }) {
            self.system_prompt = system;
        }
        if let Some(level) = entries.iter().rev().find_map(|entry| match &entry.payload {
            EntryPayload::ThinkingLevelChange { level } => Some(*level),
            _ => None,
        }) {
            self.thinking_level = self.model.thinking_settings().clamp(level);
        }
        self.session_id = session_id;
        self.last_entry_id = entries.last().map(|entry| entry.id.clone());
        self.entries = entries;
        self.context_usage.used_tokens = estimate_entries_tokens(&self.entries);
        self.context_usage.context_window = self.model.context_window();
    }

    pub fn clear_entry_sink(&mut self) {
        self.entry_sink = None;
    }

    /// 清空当前会话的条目，保留模型和工具；调用方负责建立新的 header/recorder。
    pub fn start_new_session(&mut self, session_id: SessionId) {
        self.session_id = session_id;
        self.entries.clear();
        self.last_entry_id = None;
        self.context_usage.used_tokens = 0;
        self.begin_session();
    }

    pub fn record_session_name(&mut self, name: Option<String>) -> Option<String> {
        let name = name.map(normalize_session_name);
        self.push_entry(EntryPayload::SessionInfo { name: name.clone() });
        name.filter(|name| !name.is_empty())
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn model_name(&self) -> &str {
        self.model.name()
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn thinking_level(&self) -> ThinkingLevel {
        self.thinking_level
    }

    pub fn thinking_settings(&self) -> crate::ThinkingSettings {
        self.model.thinking_settings()
    }

    pub fn context_usage(&self) -> ContextUsage {
        self.context_usage
    }

    pub fn set_thinking_level(&mut self, requested: ThinkingLevel) -> ThinkingLevel {
        let level = self.model.thinking_settings().clamp(requested);
        if level != self.thinking_level {
            self.thinking_level = level;
            self.push_entry(EntryPayload::ThinkingLevelChange { level });
        }
        self.thinking_level
    }

    /// 显式记录当前档位（会话开始时使用）。
    pub fn record_thinking_level(&mut self) {
        self.push_entry(EntryPayload::ThinkingLevelChange {
            level: self.thinking_level,
        });
    }

    /// 记录一次模型切换；投影时忽略这条条目。
    pub fn record_model_change(&mut self, provider: &str, model_id: &str) {
        self.push_entry(EntryPayload::ModelChange {
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
        });
    }

    /// 换模型不清历史：已提交的对话原样交给新模型。`&mut self` 保证只在两轮之间发生。
    pub fn set_model(
        &mut self,
        model: impl Model + 'static,
        temperature: Option<f32>,
        max_tool_rounds: usize,
    ) {
        self.model = Box::new(model);
        self.config.temperature = temperature;
        self.config.max_tool_rounds = max_tool_rounds;
        self.thinking_level = self.model.thinking_settings().clamp(self.thinking_level);
        self.context_usage.context_window = self.model.context_window();
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    /// 日志里的消息（不含模型/档位切换条目），供界面与测试使用。
    pub fn history(&self) -> Vec<Message> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.payload {
                EntryPayload::Message(Message::System(_)) => None,
                EntryPayload::Message(message) => Some(message.clone()),
                EntryPayload::ModelChange { .. }
                | EntryPayload::ThinkingLevelChange { .. }
                | EntryPayload::SessionInfo { .. } => None,
            })
            .collect()
    }

    /// 记录一条不来自模型回合的消息（例如用户 `!` 命令）；下一轮投影时按规则带入。
    pub fn record_message(&mut self, message: Message) {
        self.push_entry(EntryPayload::Message(message));
    }

    fn push_entry(&mut self, payload: EntryPayload) -> Entry {
        let entry = Entry {
            id: new_entry_id(),
            parent_id: self.last_entry_id.clone(),
            timestamp: now_iso8601(),
            timestamp_ms: now_unix_ms(),
            payload,
        };
        self.last_entry_id = Some(entry.id.clone());
        self.entries.push(entry.clone());
        if let Some(sink) = &self.entry_sink {
            sink(&entry);
        }
        entry
    }

    pub fn clear_history(&mut self) {
        self.entries.clear();
        self.last_entry_id = None;
        self.session_id = SessionId::new_v4();
        self.context_usage.used_tokens = 0;
    }

    /// 追加所有完成的消息；取消只停止等待，不回滚日志或工具副作用。
    pub async fn run_turn(
        &mut self,
        input: &str,
        cancellation: CancellationToken,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> TurnResult {
        let mut usage = Usage::default();
        if input.trim().is_empty() {
            return finish_turn(
                String::new(),
                usage,
                0,
                TurnEndReason::Error {
                    message: "input is empty".into(),
                },
                &mut emit,
            );
        }
        self.append_message(
            Message::User(UserMessage {
                content: input.to_owned(),
            }),
            &mut emit,
        );

        for round in 0..=self.config.max_tool_rounds {
            let mut retry_attempt = 0;
            let mut message = loop {
                emit(AgentEvent::AssistantStarted);
                emit(AgentEvent::ModelThinking { round: round + 1 });
                let context = project_entries(&self.entries);
                let request = CompletionRequest {
                    system_prompt: &self.system_prompt,
                    messages: &context,
                    tools: self.tools.definitions(),
                    temperature: self.config.temperature,
                    thinking_level: self.thinking_level,
                };
                let mut streamed_text = String::new();
                let mut streamed_content = Vec::new();
                let mut on_delta = |delta: StreamDelta| match delta {
                    StreamDelta::Thinking(text) => {
                        append_streamed_content(
                            &mut streamed_content,
                            crate::ContentBlock::Thinking {
                                thinking: text.clone(),
                            },
                        );
                        emit(AgentEvent::ThinkingDelta(text));
                    }
                    StreamDelta::Text(text) => {
                        streamed_text.push_str(&text);
                        append_streamed_content(
                            &mut streamed_content,
                            crate::ContentBlock::Text { text: text.clone() },
                        );
                        emit(AgentEvent::TextDelta(text));
                    }
                };
                let response = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => None,
                    response = self.model.complete_with_deltas(request, &mut on_delta) => Some(response),
                };
                let Some(response) = response else {
                    self.append_message(
                        Message::Assistant(aborted_assistant(streamed_content.clone())),
                        &mut emit,
                    );
                    if retry_attempt > 0 {
                        emit(AgentEvent::RetryFinished {
                            success: false,
                            attempt: retry_attempt,
                            final_error: Some("Retry cancelled".into()),
                        });
                    }
                    return finish_turn(
                        streamed_text,
                        usage,
                        round + 1,
                        TurnEndReason::Interrupted,
                        &mut emit,
                    );
                };
                match response {
                    Ok(message) => break message,
                    Err(error) => {
                        let error_text = error.to_string();
                        let retry_info = error.retry_info();
                        self.append_message(
                            Message::Assistant(error_assistant(
                                streamed_content,
                                error_text.clone(),
                            )),
                            &mut emit,
                        );
                        let can_retry = retry_info.is_some()
                            && self.config.retry.enabled
                            && retry_attempt < self.config.retry.max_retries;
                        if !can_retry {
                            if retry_attempt > 0 {
                                emit(AgentEvent::RetryFinished {
                                    success: false,
                                    attempt: retry_attempt,
                                    final_error: Some(error_text.clone()),
                                });
                            }
                            return finish_turn(
                                String::new(),
                                usage,
                                round + 1,
                                TurnEndReason::Error {
                                    message: error_text,
                                },
                                &mut emit,
                            );
                        }

                        let next_attempt = retry_attempt + 1;
                        let delay_ms = retry_delay(
                            &self.config.retry,
                            next_attempt,
                            retry_info.and_then(|info| info.retry_after_ms),
                        );
                        emit(AgentEvent::RetryStarted {
                            attempt: next_attempt,
                            max_attempts: self.config.retry.max_retries,
                            delay_ms,
                            error_message: error_text,
                        });
                        let delay = tokio::time::sleep(Duration::from_millis(delay_ms));
                        tokio::pin!(delay);
                        tokio::select! {
                            biased;
                            _ = cancellation.cancelled() => {
                                self.append_message(
                                    Message::Assistant(aborted_assistant(Vec::new())),
                                    &mut emit,
                                );
                                emit(AgentEvent::RetryFinished {
                                    success: false,
                                    attempt: next_attempt,
                                    final_error: Some("Retry cancelled".into()),
                                });
                                return finish_turn(
                                    String::new(),
                                    usage,
                                    round + 1,
                                    TurnEndReason::Interrupted,
                                    &mut emit,
                                );
                            }
                            _ = &mut delay => {}
                        }
                        retry_attempt = next_attempt;
                        continue;
                    }
                }
            };
            if message.stop_reason == StopReason::Error {
                let error = message
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "assistant message stopped with an error".into());
                message.error_message = Some(error.clone());
                let text = message.text();
                self.append_message(Message::Assistant(message), &mut emit);
                if retry_attempt > 0 {
                    emit(AgentEvent::RetryFinished {
                        success: false,
                        attempt: retry_attempt,
                        final_error: Some(error.clone()),
                    });
                }
                return finish_turn(
                    text,
                    usage,
                    round + 1,
                    TurnEndReason::Error { message: error },
                    &mut emit,
                );
            }
            if let Err(error) = validate(&message) {
                let error_text = error.to_string();
                message.stop_reason = StopReason::Error;
                message.error_message = Some(error_text.clone());
                let text = message.text();
                self.append_message(Message::Assistant(message), &mut emit);
                if retry_attempt > 0 {
                    emit(AgentEvent::RetryFinished {
                        success: false,
                        attempt: retry_attempt,
                        final_error: Some(error_text.clone()),
                    });
                }
                return finish_turn(
                    text,
                    usage,
                    round + 1,
                    TurnEndReason::Error {
                        message: error_text,
                    },
                    &mut emit,
                );
            }

            usage.input += message.usage.input;
            usage.output += message.usage.output;
            usage.total_tokens += message.usage.total_tokens;
            let text = message.text();
            let stop_reason = message.stop_reason;
            let calls: Vec<_> = message.tool_calls().cloned().collect();
            self.append_message(Message::Assistant(message), &mut emit);
            if retry_attempt > 0 {
                emit(AgentEvent::RetryFinished {
                    success: true,
                    attempt: retry_attempt,
                    final_error: None,
                });
            }

            if stop_reason == StopReason::Length {
                return finish_turn(text, usage, round + 1, TurnEndReason::Length, &mut emit);
            }
            if calls.is_empty() {
                return finish_turn(text, usage, round + 1, TurnEndReason::Completed, &mut emit);
            }
            if round == self.config.max_tool_rounds {
                for call in &calls {
                    self.reject_tool_call(
                        call,
                        "Maximum tool rounds reached; tool call was not executed.",
                        true,
                        false,
                        &mut emit,
                    );
                }
                return finish_turn(
                    text,
                    usage,
                    round + 1,
                    TurnEndReason::ToolRoundLimit,
                    &mut emit,
                );
            }

            for (index, call) in calls.iter().enumerate() {
                if cancellation.is_cancelled() {
                    for pending in &calls[index..] {
                        self.reject_tool_call(
                            pending,
                            "Tool execution cancelled.",
                            true,
                            true,
                            &mut emit,
                        );
                    }
                    return finish_turn(
                        text,
                        usage,
                        round + 1,
                        TurnEndReason::Interrupted,
                        &mut emit,
                    );
                }
                match self.execute(call, &cancellation, &mut emit).await {
                    Some((result, duration_ms)) => {
                        if cancellation.is_cancelled() {
                            for (pending_index, pending) in calls[index..].iter().enumerate() {
                                self.reject_tool_call(
                                    pending,
                                    "Tool execution cancelled.",
                                    pending_index > 0,
                                    true,
                                    &mut emit,
                                );
                            }
                            return finish_turn(
                                text,
                                usage,
                                round + 1,
                                TurnEndReason::Interrupted,
                                &mut emit,
                            );
                        }
                        self.append_message(Message::ToolResult(result.clone()), &mut emit);
                        emit(AgentEvent::ToolCallFinished {
                            call_id: result.tool_call_id.clone(),
                            duration_ms,
                            cancelled: false,
                        });
                    }
                    None => {
                        for (pending_index, pending) in calls[index..].iter().enumerate() {
                            self.reject_tool_call(
                                pending,
                                "Tool execution cancelled.",
                                pending_index > 0,
                                true,
                                &mut emit,
                            );
                        }
                        return finish_turn(
                            text,
                            usage,
                            round + 1,
                            TurnEndReason::Interrupted,
                            &mut emit,
                        );
                    }
                }
            }
        }
        unreachable!("the final model request handles the round limit")
    }

    fn append_message(&mut self, message: Message, emit: &mut impl FnMut(AgentEvent)) {
        self.push_entry(EntryPayload::Message(message.clone()));
        self.context_usage.used_tokens = estimate_entries_tokens(&self.entries);
        self.context_usage.context_window = self.model.context_window();
        emit(AgentEvent::MessageAdded { message });
        emit(AgentEvent::ContextUsageChanged {
            context_usage: self.context_usage,
        });
    }

    async fn execute(
        &self,
        call: &ToolCall,
        cancellation: &CancellationToken,
        emit: &mut impl FnMut(AgentEvent),
    ) -> Option<(ToolResultMessage, u128)> {
        emit(AgentEvent::ToolCallStarted {
            call_id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        });
        let started = Instant::now();
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let context = ToolContext::with_runtime(
            self.session_id,
            self.config.working_dir.clone(),
            cancellation.clone(),
            move |partial_result| {
                let _ = progress_tx.send(partial_result);
            },
        );
        let operation = async {
            match self.tools.get(&call.name) {
                Some(tool) => tool.execute(call.arguments.clone(), context).await,
                None => Err(ToolError::InvalidInput(format!(
                    "unknown tool '{}'",
                    call.name
                ))),
            }
        };
        tokio::pin!(operation);
        let response = loop {
            tokio::select! {
                biased;
                response = &mut operation => {
                    emit_tool_updates(call, &mut progress_rx, emit);
                    break Some(response);
                }
                _ = cancellation.cancelled() => {
                    let grace = tokio::time::sleep(TOOL_CANCEL_GRACE);
                    tokio::pin!(grace);
                    loop {
                        tokio::select! {
                            biased;
                            _ = &mut grace => break,
                            _ = &mut operation => break,
                            Some(partial_result) = progress_rx.recv() => {
                                emit(AgentEvent::ToolCallUpdated {
                                    call_id: call.id.clone(),
                                    partial_result,
                                });
                            }
                        }
                    }
                    emit_tool_updates(call, &mut progress_rx, emit);
                    break None;
                }
                Some(partial_result) = progress_rx.recv() => {
                    emit(AgentEvent::ToolCallUpdated {
                        call_id: call.id.clone(),
                        partial_result,
                    });
                }
            }
        }?;
        let result = match response {
            Ok(output) => ToolResultMessage {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content: output.content,
                details: output.details,
                is_error: false,
            },
            Err(error) => ToolResultMessage {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content: error.to_string(),
                details: None,
                is_error: true,
            },
        };
        Some((result, started.elapsed().as_millis()))
    }

    fn reject_tool_call(
        &mut self,
        call: &ToolCall,
        reason: &str,
        emit_start: bool,
        cancelled: bool,
        emit: &mut impl FnMut(AgentEvent),
    ) {
        if emit_start {
            emit(AgentEvent::ToolCallStarted {
                call_id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            });
        }
        self.append_message(
            Message::ToolResult(ToolResultMessage {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content: reason.into(),
                details: None,
                is_error: true,
            }),
            emit,
        );
        emit(AgentEvent::ToolCallFinished {
            call_id: call.id.clone(),
            duration_ms: 0,
            cancelled,
        });
    }
}

fn emit_tool_updates(
    call: &ToolCall,
    progress: &mut mpsc::UnboundedReceiver<crate::ToolOutput>,
    emit: &mut impl FnMut(AgentEvent),
) {
    while let Ok(partial_result) = progress.try_recv() {
        emit(AgentEvent::ToolCallUpdated {
            call_id: call.id.clone(),
            partial_result,
        });
    }
}

fn retry_delay(config: &crate::RetryConfig, attempt: usize, retry_after_ms: Option<u64>) -> u64 {
    let shift = attempt.saturating_sub(1).min(63) as u32;
    let exponential = config
        .base_delay_ms
        .saturating_mul(1_u64.checked_shl(shift).unwrap_or(u64::MAX));
    let requested = exponential.max(retry_after_ms.unwrap_or_default());
    requested.min(config.max_delay_ms)
}

fn finish_turn(
    response: String,
    usage: Usage,
    rounds: usize,
    reason: TurnEndReason,
    emit: &mut impl FnMut(AgentEvent),
) -> TurnResult {
    emit(AgentEvent::TurnFinished {
        reason: reason.clone(),
        usage: usage.clone(),
        rounds,
    });
    TurnResult {
        response,
        usage,
        rounds,
        end_reason: reason,
    }
}

fn aborted_assistant(content: Vec<crate::ContentBlock>) -> AssistantMessage {
    AssistantMessage {
        content,
        usage: Usage::default(),
        stop_reason: StopReason::Aborted,
        error_message: None,
    }
}

fn error_assistant(content: Vec<crate::ContentBlock>, error: String) -> AssistantMessage {
    AssistantMessage {
        content,
        usage: Usage::default(),
        stop_reason: StopReason::Error,
        error_message: Some(error),
    }
}

fn append_streamed_content(content: &mut Vec<crate::ContentBlock>, block: crate::ContentBlock) {
    match (content.last_mut(), block) {
        (
            Some(crate::ContentBlock::Thinking { thinking }),
            crate::ContentBlock::Thinking { thinking: delta },
        ) => {
            thinking.push_str(&delta);
        }
        (Some(crate::ContentBlock::Text { text }), crate::ContentBlock::Text { text: delta }) => {
            text.push_str(&delta);
        }
        (_, block) => content.push(block),
    }
}

fn validate(message: &AssistantMessage) -> Result<(), ModelError> {
    if message.tool_calls().next().is_none()
        && message.text().trim().is_empty()
        && !message
            .content
            .iter()
            .any(|block| matches!(block, crate::ContentBlock::Thinking { .. }))
    {
        return Err(ModelError::Response(
            "expected an assistant reply or tool call".into(),
        ));
    }
    let mut ids = HashSet::new();
    for call in message.tool_calls() {
        if call.id.trim().is_empty() || call.name.trim().is_empty() || !ids.insert(&call.id) {
            return Err(ModelError::Response(
                "invalid or duplicate tool call".into(),
            ));
        }
    }
    if message.stop_reason == StopReason::ToolUse && message.tool_calls().next().is_none() {
        return Err(ModelError::Response(
            "tool-use stop reason without a tool call".into(),
        ));
    }
    Ok(())
}
