use crate::{
    AgentConfig, AgentEvent, AgentQueue, AssistantMessage, CompletionRequest, ContextUsage, Entry,
    EntryPayload, Message, Model, ModelError, SessionId, StopReason, StreamDelta, SystemMessage,
    ThinkingLevel, ToolCall, ToolContext, ToolError, ToolRegistry, ToolResultMessage,
    TurnEndReason, TurnResult, Usage, UserMessage, estimate_entries_tokens,
    model::is_transient_error, new_entry_id, now_iso8601, now_unix_ms,
};
use futures::{StreamExt, stream::FuturesUnordered};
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
type SystemPromptRenderer = Box<dyn Fn(&dyn Model) -> String + Send + Sync>;
type ToolExecution = Option<(ToolResultMessage, Vec<crate::ImageContent>, u128)>;

const TOOL_CANCEL_GRACE: Duration = Duration::from_secs(5);

pub struct Agent {
    model: Box<dyn Model>,
    tools: ToolRegistry,
    config: AgentConfig,
    session_id: SessionId,
    system_prompt: String,
    system_prompt_renderer: Option<SystemPromptRenderer>,
    thinking_level: ThinkingLevel,
    context_usage: ContextUsage,
    entries: Vec<Entry>,
    active_leaf_id: Option<String>,
    last_entry_id: Option<String>,
    entry_sink: Option<EntrySink>,
    queue: AgentQueue,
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
            system_prompt_renderer: None,
            thinking_level,
            context_usage,
            entries: Vec::new(),
            active_leaf_id: None,
            last_entry_id: None,
            entry_sink: None,
            queue: AgentQueue::default(),
        }
    }

    /// 宿主提供随模型更新的基础提示词；插件说明和追加段继续按原顺序拼接。
    pub fn set_system_prompt_renderer(
        &mut self,
        renderer: impl Fn(&dyn Model) -> String + Send + Sync + 'static,
    ) {
        self.system_prompt_renderer = Some(Box::new(renderer));
        self.refresh_system_prompt();
    }

    fn refresh_system_prompt(&mut self) {
        let Some(renderer) = &self.system_prompt_renderer else {
            return;
        };
        let base = renderer(self.model.as_ref());
        self.system_prompt = std::iter::once(base.as_str())
            .chain(self.tools.system_prompts().iter().map(String::as_str))
            .chain(self.config.append_system_prompt.as_deref())
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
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
        self.context_usage =
            crate::context::context_usage(&self.entries, self.model.context_window());
        self.context_usage.unknown = false;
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
        self.queue.clear();
        let active = crate::context::active_branch_entries(&entries);
        if let Some(system) = active.iter().rev().find_map(|entry| match &entry.payload {
            EntryPayload::Compaction(compaction) => compaction
                .system_message
                .as_ref()
                .map(|system| system.content.clone()),
            EntryPayload::Message(Message::System(system)) => Some(system.content.clone()),
            _ => None,
        }) {
            self.system_prompt = system;
        }
        if let Some(level) = active.iter().rev().find_map(|entry| match &entry.payload {
            EntryPayload::ThinkingLevelChange { level } => Some(*level),
            _ => None,
        }) {
            self.thinking_level = self.model.thinking_settings().clamp(level);
        }
        self.refresh_system_prompt();
        self.session_id = session_id;
        self.active_leaf_id = entries.last().map(|entry| entry.id.clone());
        self.last_entry_id = self.active_leaf_id.clone();
        self.entries = entries;
        self.context_usage = crate::context::context_usage(&active, self.model.context_window());
    }

    pub fn clear_entry_sink(&mut self) {
        self.entry_sink = None;
    }

    pub fn queue_handle(&self) -> AgentQueue {
        self.queue.clone()
    }

    fn emit_queue_update(&self, emit: &mut impl FnMut(AgentEvent)) {
        let snapshot = self.queue.snapshot();
        emit(AgentEvent::QueueUpdated {
            steering: snapshot.steering,
            follow_up: snapshot.follow_up,
        });
    }

    /// 新会话保留模型和工具，清除消息与待发队列。
    pub fn start_new_session(&mut self, session_id: SessionId) {
        self.queue.clear();
        self.session_id = session_id;
        self.entries.clear();
        self.active_leaf_id = None;
        self.last_entry_id = None;
        self.context_usage.used_tokens = 0;
        self.begin_session();
    }

    pub fn record_session_name(&mut self, name: Option<String>) -> Option<String> {
        let name = name.map(normalize_session_name);
        self.push_entry(EntryPayload::SessionInfo { name: name.clone() });
        name.filter(|name| !name.is_empty())
    }

    /// Persist a UI-only turn summary without adding it to model history or context usage.
    pub fn record_turn_status(
        &mut self,
        outcome: String,
        ended_at: String,
        duration_ms: u64,
        total_tokens: u64,
        rounds: usize,
    ) -> Entry {
        self.push_entry(EntryPayload::TurnStatus {
            outcome,
            ended_at,
            duration_ms,
            total_tokens,
            rounds,
        })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn active_entries(&self) -> Vec<Entry> {
        crate::context::branch_entries(&self.entries, self.active_leaf_id.as_deref())
    }

    pub fn active_leaf_id(&self) -> Option<&str> {
        self.active_leaf_id.as_deref()
    }

    pub fn navigate_to(&mut self, leaf_id: Option<&str>) -> Result<(), String> {
        if let Some(id) = leaf_id
            && !self.entries.iter().any(|entry| entry.id == id)
        {
            return Err(format!("Entry {id} not found"));
        }
        self.active_leaf_id = leaf_id.map(str::to_owned);
        self.last_entry_id = self.active_leaf_id.clone();
        let active = self.active_entries();
        if let Some(system) = active.iter().rev().find_map(|entry| match &entry.payload {
            EntryPayload::Compaction(compaction) => compaction
                .system_message
                .as_ref()
                .map(|system| system.content.clone()),
            EntryPayload::Message(Message::System(system)) => Some(system.content.clone()),
            _ => None,
        }) {
            self.system_prompt = system;
        }
        if let Some(level) = active.iter().rev().find_map(|entry| match &entry.payload {
            EntryPayload::ThinkingLevelChange { level } => Some(*level),
            _ => None,
        }) {
            self.thinking_level = self.model.thinking_settings().clamp(level);
        }
        self.refresh_system_prompt();
        self.context_usage = crate::context::context_usage(&active, self.model.context_window());
        Ok(())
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

    pub fn record_thinking_level(&mut self) {
        self.push_entry(EntryPayload::ThinkingLevelChange {
            level: self.thinking_level,
        });
    }

    pub async fn compact(
        &mut self,
        custom_instructions: Option<&str>,
        cancellation: CancellationToken,
        emit: impl FnMut(AgentEvent) + Send,
    ) -> Result<crate::CompactionResult, String> {
        self.compact_with_reason(
            crate::CompactionReason::Manual,
            custom_instructions,
            false,
            cancellation,
            emit,
        )
        .await
    }

    async fn compact_with_reason(
        &mut self,
        reason: crate::CompactionReason,
        custom_instructions: Option<&str>,
        will_retry: bool,
        cancellation: CancellationToken,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> Result<crate::CompactionResult, String> {
        if reason != crate::CompactionReason::Manual
            && (!self.config.compaction.enabled
                || crate::compaction::prepare_compaction(
                    &self.active_entries(),
                    self.config.compaction,
                )
                .is_none())
        {
            return Err("Nothing to compact (session too small)".into());
        }
        emit(AgentEvent::CompactionStarted { reason });
        let result = self
            .generate_compaction(custom_instructions, cancellation.clone(), reason, &mut emit)
            .await
            .and_then(|result| {
                if cancellation.is_cancelled() {
                    Err("Compaction cancelled".into())
                } else {
                    Ok(result)
                }
            });
        match result {
            Ok(mut result) => {
                let system_message = Some(SystemMessage {
                    content: self.system_prompt.clone(),
                });
                self.push_entry(EntryPayload::Compaction(crate::CompactionEntry {
                    summary: result.summary.clone(),
                    first_kept_entry_id: result.first_kept_entry_id.clone(),
                    tokens_before: result.tokens_before,
                    usage: Some(result.usage.clone()),
                    details: Some(result.details.clone()),
                    from_hook: Some(false),
                    system_message,
                }));
                self.context_usage = crate::context::context_usage(
                    &self.active_entries(),
                    self.model.context_window(),
                );
                result.estimated_tokens_after = self.context_usage.used_tokens;
                emit(AgentEvent::ContextUsageChanged {
                    context_usage: self.context_usage,
                });
                emit(AgentEvent::CompactionFinished {
                    reason,
                    result: Some(result.clone()),
                    aborted: false,
                    will_retry,
                    error_message: None,
                    entries: self.active_entries(),
                });
                Ok(result)
            }
            Err(error) => {
                let aborted = cancellation.is_cancelled() || error == "Compaction cancelled";
                let error_message = (!aborted).then(|| {
                    if reason == crate::CompactionReason::Overflow {
                        format!("Context overflow recovery failed: {error}")
                    } else if reason == crate::CompactionReason::Threshold {
                        format!("Auto-compaction failed: {error}")
                    } else {
                        format!("Compaction failed: {error}")
                    }
                });
                emit(AgentEvent::CompactionFinished {
                    reason,
                    result: None,
                    aborted,
                    will_retry: false,
                    error_message,
                    entries: Vec::new(),
                });
                Err(error)
            }
        }
    }

    async fn generate_compaction(
        &self,
        custom_instructions: Option<&str>,
        cancellation: CancellationToken,
        reason: crate::CompactionReason,
        emit: &mut (impl FnMut(AgentEvent) + Send),
    ) -> Result<crate::CompactionResult, String> {
        if cancellation.is_cancelled() {
            return Err("Compaction cancelled".into());
        }
        let active = self.active_entries();
        let preparation = crate::compaction::prepare_compaction(&active, self.config.compaction)
            .ok_or_else(|| {
                if matches!(
                    active.last().map(|entry| &entry.payload),
                    Some(EntryPayload::Compaction(_))
                ) {
                    "Already compacted".to_owned()
                } else {
                    "Nothing to compact (session too small)".to_owned()
                }
            })?;
        let mut usage = Usage::default();
        let history_summary = if preparation.is_split_turn {
            if preparation.messages_to_summarize.is_empty() {
                preparation
                    .previous_summary
                    .clone()
                    .unwrap_or_else(|| "No prior history.".into())
            } else {
                let prompt = crate::compaction::summary_prompt(
                    &preparation.messages_to_summarize,
                    preparation.previous_summary.as_deref(),
                    custom_instructions,
                    false,
                );
                let (summary, summary_usage) = crate::compaction::summarize_request(
                    self.model.as_ref(),
                    &prompt,
                    crate::compaction::SummaryOptions {
                        turn_prefix: false,
                        thinking_level: self.thinking_level,
                        reason,
                        session_id: self.session_id,
                    },
                    &self.config.retry,
                    &cancellation,
                    emit,
                )
                .await?;
                usage = summary_usage;
                summary
            }
        } else {
            let prompt = crate::compaction::summary_prompt(
                &preparation.messages_to_summarize,
                preparation.previous_summary.as_deref(),
                custom_instructions,
                false,
            );
            let (summary, summary_usage) = crate::compaction::summarize_request(
                self.model.as_ref(),
                &prompt,
                crate::compaction::SummaryOptions {
                    turn_prefix: false,
                    thinking_level: self.thinking_level,
                    reason,
                    session_id: self.session_id,
                },
                &self.config.retry,
                &cancellation,
                emit,
            )
            .await?;
            usage = summary_usage;
            summary
        };
        let summary = if preparation.is_split_turn {
            let prompt = crate::compaction::summary_prompt(
                &preparation.turn_prefix_messages,
                None,
                custom_instructions,
                true,
            );
            let (prefix_summary, prefix_usage) = crate::compaction::summarize_request(
                self.model.as_ref(),
                &prompt,
                crate::compaction::SummaryOptions {
                    turn_prefix: true,
                    thinking_level: self.thinking_level,
                    reason,
                    session_id: self.session_id,
                },
                &self.config.retry,
                &cancellation,
                emit,
            )
            .await?;
            usage.input = usage.input.saturating_add(prefix_usage.input);
            usage.output = usage.output.saturating_add(prefix_usage.output);
            usage.cache_read = usage.cache_read.saturating_add(prefix_usage.cache_read);
            usage.cache_write = usage.cache_write.saturating_add(prefix_usage.cache_write);
            usage.total_tokens = usage.total_tokens.saturating_add(prefix_usage.total_tokens);
            format!(
                "{history_summary}\n\n---\n\n**Turn Context (split turn):**\n\n{prefix_summary}"
            )
        } else {
            history_summary
        };
        let mut summary = summary;
        summary.push_str(&crate::compaction::format_file_operations(
            &preparation.read_files,
            &preparation.modified_files,
        ));
        let details = serde_json::json!({
            "readFiles": preparation.read_files,
            "modifiedFiles": preparation.modified_files,
        });
        Ok(crate::CompactionResult {
            summary,
            first_kept_entry_id: preparation.first_kept_entry_id,
            tokens_before: preparation.tokens_before,
            estimated_tokens_after: 0,
            usage,
            details,
        })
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
        max_tool_rounds: Option<usize>,
    ) {
        self.model = Box::new(model);
        self.refresh_system_prompt();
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
        self.active_entries()
            .iter()
            .filter_map(|entry| match &entry.payload {
                EntryPayload::Message(Message::System(_)) => None,
                EntryPayload::Message(message) => Some(message.clone()),
                EntryPayload::ModelChange { .. }
                | EntryPayload::ThinkingLevelChange { .. }
                | EntryPayload::SessionInfo { .. }
                | EntryPayload::Compaction(_)
                | EntryPayload::ContextOmission { .. }
                | EntryPayload::TurnStatus { .. } => None,
            })
            .collect()
    }

    /// 记录一条不来自模型回合的消息（例如用户 `!` 命令）；下一轮投影时按规则带入。
    pub fn record_message(&mut self, mut message: Message) {
        self.stamp_message_metadata(&mut message);
        self.push_entry(EntryPayload::Message(message));
    }

    fn stamp_message_metadata(&self, message: &mut Message) {
        let Message::Assistant(assistant) = message else {
            return;
        };
        if assistant.api.is_none() {
            assistant.api = self.model.api().map(str::to_owned);
        }
        if assistant.provider.is_none() {
            assistant.provider = self.model.provider().map(str::to_owned);
        }
        if assistant.model.is_none() {
            assistant.model = self.model.model_id().map(str::to_owned);
        }
    }

    fn push_entry(&mut self, payload: EntryPayload) -> Entry {
        let entry = Entry {
            id: new_entry_id(),
            parent_id: self.active_leaf_id.clone(),
            timestamp: now_iso8601(),
            timestamp_ms: now_unix_ms(),
            payload,
        };
        self.last_entry_id = Some(entry.id.clone());
        self.active_leaf_id = self.last_entry_id.clone();
        self.entries.push(entry.clone());
        if let Some(sink) = &self.entry_sink {
            sink(&entry);
        }
        entry
    }

    pub fn clear_history(&mut self) {
        self.queue.clear();
        self.entries.clear();
        self.active_leaf_id = None;
        self.last_entry_id = None;
        self.session_id = SessionId::new_v4();
        self.context_usage.used_tokens = estimate_entries_tokens(&self.active_entries());
        self.context_usage.unknown = false;
    }

    fn omit_entry(&mut self, target_id: &str, emit: &mut impl FnMut(AgentEvent)) {
        let entry = self.push_entry(EntryPayload::ContextOmission {
            target_id: target_id.to_owned(),
        });
        emit(AgentEvent::EntryAppended { entry });
        self.context_usage =
            crate::context::context_usage(&self.active_entries(), self.model.context_window());
    }

    pub async fn run_queued(
        &mut self,
        cancellation: CancellationToken,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> Option<TurnResult> {
        if cancellation.is_cancelled() {
            return None;
        }
        let (input, skip_initial_steering) = if let Some(message) = self.queue.pop_steering() {
            (message, true)
        } else {
            (self.queue.pop_follow_up()?, false)
        };
        self.emit_queue_update(&mut emit);
        Some(
            self.run_prompt(
                &input,
                Vec::new(),
                skip_initial_steering,
                cancellation,
                emit,
            )
            .await,
        )
    }

    /// 追加所有完成的消息；取消只停止等待，不回滚日志或工具副作用。
    pub async fn run_turn(
        &mut self,
        input: &str,
        cancellation: CancellationToken,
        emit: impl FnMut(AgentEvent) + Send,
    ) -> TurnResult {
        self.run_turn_with_images(input, Vec::new(), cancellation, emit)
            .await
    }

    pub async fn run_turn_with_images(
        &mut self,
        input: &str,
        images: Vec<crate::ImageContent>,
        cancellation: CancellationToken,
        emit: impl FnMut(AgentEvent) + Send,
    ) -> TurnResult {
        self.run_prompt(input, images, false, cancellation, emit)
            .await
    }

    async fn run_prompt(
        &mut self,
        input: &str,
        images: Vec<crate::ImageContent>,
        mut skip_initial_steering: bool,
        cancellation: CancellationToken,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> TurnResult {
        if input.trim().is_empty() {
            emit(AgentEvent::RunStarted);
            return finish_run(
                String::new(),
                Usage::default(),
                0,
                TurnEndReason::Error {
                    message: "input is empty".into(),
                },
                &mut emit,
            );
        }
        if !self.active_entries().is_empty()
            && !self.context_usage.unknown
            && crate::compaction::should_compact(
                self.context_usage.used_tokens,
                self.model.context_window(),
                self.config.compaction,
            )
        {
            let _ = self
                .compact_with_reason(
                    crate::CompactionReason::Threshold,
                    None,
                    false,
                    cancellation.clone(),
                    &mut emit,
                )
                .await;
        }
        let mut overflow_recovery_attempted = false;
        emit(AgentEvent::RunStarted);
        let user_message = if images.is_empty() {
            Message::User(UserMessage {
                content: input.to_owned(),
            })
        } else {
            Message::UserWithImages {
                content: input.to_owned(),
                images,
            }
        };
        self.append_message(user_message, &mut emit);
        if let Some(message) = self.image_input_error() {
            self.append_message(
                Message::Assistant(error_assistant(Vec::new(), message.clone())),
                &mut emit,
            );
            return finish_run(
                String::new(),
                Usage::default(),
                0,
                TurnEndReason::Error { message },
                &mut emit,
            );
        }

        'agent_run: loop {
            let mut usage = Usage::default();
            let mut round = 0;
            let mut pending_input = None;
            loop {
                let queued_input = pending_input.take().or_else(|| {
                    if skip_initial_steering || cancellation.is_cancelled() {
                        None
                    } else {
                        self.queue.pop_steering()
                    }
                });
                skip_initial_steering = false;
                if let Some(input) = queued_input {
                    self.emit_queue_update(&mut emit);
                    self.append_message(Message::User(UserMessage { content: input }), &mut emit);
                    overflow_recovery_attempted = false;
                    round = 0;
                }
                let mut retry_attempt = 0;
                let mut message = loop {
                    emit(AgentEvent::AssistantStarted);
                    emit(AgentEvent::ModelThinking { round: round + 1 });
                    let active = self.active_entries();
                    let adapter_identity = self.model.adapter_identity();
                    let context = crate::context::project_entries_for_model(
                        &active,
                        &adapter_identity,
                        |id, source| self.model.normalize_tool_call_id(id, source),
                    );
                    let request = CompletionRequest {
                        system_prompt: &self.system_prompt,
                        messages: &context,
                        tools: self.tools.definitions(),
                        temperature: self.config.temperature,
                        thinking_level: self.thinking_level,
                        max_output_tokens: None,
                        session_id: Some(self.session_id.to_string()),
                    };
                    let mut streamed_text = String::new();
                    let mut streamed_content = Vec::new();
                    let mut on_delta = |delta: StreamDelta| match delta {
                        StreamDelta::Thinking(text) => {
                            append_streamed_content(
                                &mut streamed_content,
                                crate::ContentBlock::Thinking {
                                    thinking_signature: None,
                                    redacted: false,

                                    thinking: text.clone(),
                                },
                            );
                            emit(AgentEvent::ThinkingDelta(text));
                        }
                        StreamDelta::Text(text) => {
                            streamed_text.push_str(&text);
                            append_streamed_content(
                                &mut streamed_content,
                                crate::ContentBlock::Text {
                                    text: text.clone(),
                                    text_signature: None,
                                },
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
                        return finish_run(
                            streamed_text,
                            usage,
                            round + 1,
                            TurnEndReason::Interrupted,
                            &mut emit,
                        );
                    };
                    match response {
                        Ok(mut message) => {
                            let error = if message.stop_reason == StopReason::Error {
                                Some(message.error_message.clone().unwrap_or_else(|| {
                                    "assistant message stopped with an error".into()
                                }))
                            } else {
                                validate(&message).err().map(|error| error.to_string())
                            };
                            if let Some(error) = error {
                                let overflow = self.config.compaction.enabled
                                    && crate::compaction::is_context_overflow(
                                        &message,
                                        self.model.context_window(),
                                    );
                                if !overflow
                                    && self.config.retry.should_retry(is_transient_error(&error))
                                    && retry_attempt < self.config.retry.max_retries
                                {
                                    if message.stop_reason != StopReason::Error {
                                        message.stop_reason = StopReason::Error;
                                        message.error_message = Some(error.clone());
                                    }
                                    self.append_message(Message::Assistant(message), &mut emit);
                                    let next_attempt = retry_attempt + 1;
                                    let delay_ms = self.config.retry.delay_ms(next_attempt, None);
                                    emit(AgentEvent::RetryStarted {
                                        attempt: next_attempt,
                                        max_attempts: self.config.retry.max_retries,
                                        delay_ms,
                                        error_message: error,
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
                                            return finish_run(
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
                            break message;
                        }
                        Err(error) => {
                            let error_text = error.to_string();
                            let retry_info = error.retry_info();
                            let failed = error_assistant(streamed_content, error_text.clone());
                            let overflow = self.config.compaction.enabled
                                && crate::compaction::is_context_overflow(
                                    &failed,
                                    self.model.context_window(),
                                );
                            self.append_message(Message::Assistant(failed), &mut emit);
                            if overflow && !overflow_recovery_attempted {
                                overflow_recovery_attempted = true;
                                let failed_turn = finish_run(
                                    String::new(),
                                    usage,
                                    round + 1,
                                    TurnEndReason::Error {
                                        message: error_text.clone(),
                                    },
                                    &mut emit,
                                );
                                if let Some(target_id) = self.last_entry_id.clone() {
                                    self.omit_entry(&target_id, &mut emit);
                                }
                                if self
                                    .compact_with_reason(
                                        crate::CompactionReason::Overflow,
                                        None,
                                        true,
                                        cancellation.clone(),
                                        &mut emit,
                                    )
                                    .await
                                    .is_ok()
                                {
                                    emit(AgentEvent::RunStarted);
                                    continue 'agent_run;
                                }
                                return failed_turn;
                            }
                            let can_retry = self.config.retry.should_retry(retry_info.is_some())
                                && retry_attempt < self.config.retry.max_retries;
                            if !can_retry {
                                if retry_attempt > 0 {
                                    emit(AgentEvent::RetryFinished {
                                        success: false,
                                        attempt: retry_attempt,
                                        final_error: Some(error_text.clone()),
                                    });
                                }
                                return finish_run(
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
                                    return finish_run(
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
                    let overflow = self.config.compaction.enabled
                        && crate::compaction::is_context_overflow(
                            &message,
                            self.model.context_window(),
                        );
                    let text = message.text();
                    self.append_message(Message::Assistant(message), &mut emit);
                    if overflow && !overflow_recovery_attempted {
                        overflow_recovery_attempted = true;
                        let failed_turn = finish_run(
                            text,
                            usage,
                            round + 1,
                            TurnEndReason::Error {
                                message: error.clone(),
                            },
                            &mut emit,
                        );
                        if let Some(target_id) = self.last_entry_id.clone() {
                            self.omit_entry(&target_id, &mut emit);
                        }
                        if self
                            .compact_with_reason(
                                crate::CompactionReason::Overflow,
                                None,
                                true,
                                cancellation.clone(),
                                &mut emit,
                            )
                            .await
                            .is_ok()
                        {
                            emit(AgentEvent::RunStarted);
                            continue 'agent_run;
                        }
                        return failed_turn;
                    }
                    if retry_attempt > 0 {
                        emit(AgentEvent::RetryFinished {
                            success: false,
                            attempt: retry_attempt,
                            final_error: Some(error.clone()),
                        });
                    }
                    return finish_run(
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
                    return finish_run(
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
                usage.cache_read += message.usage.cache_read;
                usage.cache_write += message.usage.cache_write;
                usage.total_tokens += message.usage.total_tokens;
                let text = message.text();
                let stop_reason = message.stop_reason;
                let calls: Vec<_> = message.tool_calls().cloned().collect();
                let overflow = self.config.compaction.enabled
                    && crate::compaction::is_context_overflow(
                        &message,
                        self.model.context_window(),
                    );
                self.append_message(Message::Assistant(message), &mut emit);
                if retry_attempt > 0 {
                    emit(AgentEvent::RetryFinished {
                        success: true,
                        attempt: retry_attempt,
                        final_error: None,
                    });
                }

                if stop_reason == StopReason::Length {
                    if overflow && calls.is_empty() && !overflow_recovery_attempted {
                        overflow_recovery_attempted = true;
                        let failed_turn =
                            finish_run(text, usage, round + 1, TurnEndReason::Length, &mut emit);
                        if let Some(target_id) = self.last_entry_id.clone() {
                            self.omit_entry(&target_id, &mut emit);
                        }
                        if self
                            .compact_with_reason(
                                crate::CompactionReason::Overflow,
                                None,
                                true,
                                cancellation.clone(),
                                &mut emit,
                            )
                            .await
                            .is_ok()
                        {
                            emit(AgentEvent::RunStarted);
                            continue 'agent_run;
                        }
                        return failed_turn;
                    }
                    return finish_run(text, usage, round + 1, TurnEndReason::Length, &mut emit);
                }
                if calls.is_empty() {
                    if !cancellation.is_cancelled() && !self.queue.snapshot().steering.is_empty() {
                        if crate::compaction::should_compact(
                            self.context_usage.used_tokens,
                            self.model.context_window(),
                            self.config.compaction,
                        ) {
                            let _ = self
                                .compact_with_reason(
                                    crate::CompactionReason::Threshold,
                                    None,
                                    false,
                                    cancellation.clone(),
                                    &mut emit,
                                )
                                .await;
                        }
                        if !cancellation.is_cancelled() {
                            pending_input = self.queue.pop_steering();
                            if pending_input.is_some() {
                                continue;
                            }
                        }
                    }
                    let should_compact = (overflow
                        || crate::compaction::should_compact(
                            self.context_usage.used_tokens,
                            self.model.context_window(),
                            self.config.compaction,
                        ))
                        && {
                            let active = self.active_entries();
                            crate::compaction::prepare_compaction(&active, self.config.compaction)
                                .is_some()
                        };
                    if should_compact {
                        let completed_run =
                            finish_run(text, usage, round + 1, TurnEndReason::Completed, &mut emit);
                        let reason = if overflow {
                            crate::CompactionReason::Overflow
                        } else {
                            crate::CompactionReason::Threshold
                        };
                        let _ = self
                            .compact_with_reason(
                                reason,
                                None,
                                false,
                                cancellation.clone(),
                                &mut emit,
                            )
                            .await;
                        return completed_run;
                    }
                    return finish_run(text, usage, round + 1, TurnEndReason::Completed, &mut emit);
                }
                if self.config.max_tool_rounds == Some(round) {
                    for call in &calls {
                        self.reject_tool_call(
                            call,
                            "Maximum tool rounds reached; tool call was not executed.",
                            true,
                            false,
                            &mut emit,
                        );
                    }
                    return finish_run(
                        text,
                        usage,
                        round + 1,
                        TurnEndReason::ToolRoundLimit,
                        &mut emit,
                    );
                }

                if cancellation.is_cancelled() {
                    for call in &calls {
                        self.reject_tool_call(
                            call,
                            "Tool execution cancelled.",
                            true,
                            true,
                            &mut emit,
                        );
                    }
                    return finish_run(
                        text,
                        usage,
                        round + 1,
                        TurnEndReason::Interrupted,
                        &mut emit,
                    );
                }
                let tool_results = self
                    .execute_tool_batch(&calls, &cancellation, &mut emit)
                    .await;
                let interrupted =
                    cancellation.is_cancelled() || tool_results.iter().any(Option::is_none);
                for (call, result) in calls.iter().zip(tool_results) {
                    match result {
                        Some((result, images, duration_ms)) => {
                            let message = if images.is_empty() {
                                Message::ToolResult(result)
                            } else {
                                Message::ToolResultWithImages { result, images }
                            };
                            self.append_message(message, &mut emit);
                            emit(AgentEvent::ToolCallFinished {
                                call_id: call.id.clone(),
                                duration_ms,
                                cancelled: false,
                            });
                        }
                        None => self.reject_tool_call(
                            call,
                            "Tool execution cancelled.",
                            false,
                            true,
                            &mut emit,
                        ),
                    }
                }
                if interrupted {
                    return finish_run(
                        text,
                        usage,
                        round + 1,
                        TurnEndReason::Interrupted,
                        &mut emit,
                    );
                }
                if let Some(message) = self.image_input_error() {
                    self.append_message(
                        Message::Assistant(error_assistant(Vec::new(), message.clone())),
                        &mut emit,
                    );
                    return finish_run(
                        text,
                        usage,
                        round + 1,
                        TurnEndReason::Error { message },
                        &mut emit,
                    );
                }
                if crate::compaction::should_compact(
                    self.context_usage.used_tokens,
                    self.model.context_window(),
                    self.config.compaction,
                ) {
                    let _ = self
                        .compact_with_reason(
                            crate::CompactionReason::Threshold,
                            None,
                            false,
                            cancellation.clone(),
                            &mut emit,
                        )
                        .await;
                }
                round += 1;
            }
        }
    }

    fn image_input_error(&self) -> Option<String> {
        let active = self.active_entries();
        let has_images = crate::context::projected_entries(&active)
            .into_iter()
            .flat_map(|(_, messages)| messages)
            .any(|message| {
                matches!(
                    message,
                    Message::UserWithImages { images, .. }
                        | Message::ToolResultWithImages { images, .. }
                        if !images.is_empty()
                )
            });
        (has_images && !self.model.supports_images()).then(|| {
            format!(
                "model '{}' is not configured to accept images; add `\"image\"` to this model's input modalities",
                self.model.name()
            )
        })
    }

    fn append_message(&mut self, mut message: Message, emit: &mut impl FnMut(AgentEvent)) {
        self.stamp_message_metadata(&mut message);
        self.push_entry(EntryPayload::Message(message.clone()));
        self.context_usage =
            crate::context::context_usage(&self.active_entries(), self.model.context_window());
        emit(AgentEvent::MessageAdded { message });
        emit(AgentEvent::ContextUsageChanged {
            context_usage: self.context_usage,
        });
    }

    async fn execute_tool_batch(
        &self,
        calls: &[ToolCall],
        cancellation: &CancellationToken,
        emit: &mut impl FnMut(AgentEvent),
    ) -> Vec<ToolExecution> {
        for call in calls {
            emit(AgentEvent::ToolCallStarted {
                call_id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            });
        }

        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let mut executions = FuturesUnordered::new();
        for (index, call) in calls.iter().cloned().enumerate() {
            let cancellation = cancellation.clone();
            let event_tx = event_tx.clone();
            executions.push(async move {
                let result = self
                    .execute(&call, &cancellation, &mut |event| {
                        let _ = event_tx.send(event);
                    })
                    .await;
                (index, result)
            });
        }
        drop(event_tx);

        let mut results: Vec<Option<ToolExecution>> =
            std::iter::repeat_with(|| None).take(calls.len()).collect();
        while !executions.is_empty() {
            tokio::select! {
                Some(event) = event_rx.recv() => emit(event),
                Some((index, result)) = executions.next() => {
                    results[index] = Some(if cancellation.is_cancelled() { None } else { result });
                }
            }
        }
        while let Some(event) = event_rx.recv().await {
            emit(event);
        }
        results.into_iter().map(Option::flatten).collect()
    }

    async fn execute(
        &self,
        call: &ToolCall,
        cancellation: &CancellationToken,
        emit: &mut impl FnMut(AgentEvent),
    ) -> ToolExecution {
        let started = Instant::now();
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let mut queue_updates = self.queue.subscribe();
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
                _ = queue_updates.changed() => {
                    self.emit_queue_update(emit);
                }
                Some(partial_result) = progress_rx.recv() => {
                    emit(AgentEvent::ToolCallUpdated {
                        call_id: call.id.clone(),
                        partial_result,
                    });
                }
            }
        }?;
        let (result, images) = match response {
            Ok(output) => (
                ToolResultMessage {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: output.content,
                    details: output.details,
                    is_error: false,
                },
                output.images,
            ),
            Err(error) => (
                ToolResultMessage {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: error.to_string(),
                    details: None,
                    is_error: true,
                },
                Vec::new(),
            ),
        };
        Some((result, images, started.elapsed().as_millis()))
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
    config.delay_ms(attempt, retry_after_ms)
}

fn finish_run(
    response: String,
    usage: Usage,
    rounds: usize,
    reason: TurnEndReason,
    emit: &mut impl FnMut(AgentEvent),
) -> TurnResult {
    finish_turn(response, usage, rounds, reason, emit)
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
    emit(AgentEvent::RunFinished {
        reason: reason.clone(),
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
        api: None,
        provider: None,
        model: None,

        content,
        usage: Usage::default(),
        stop_reason: StopReason::Aborted,
        error_message: None,
    }
}

fn error_assistant(content: Vec<crate::ContentBlock>, error: String) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,

        content,
        usage: Usage::default(),
        stop_reason: StopReason::Error,
        error_message: Some(error),
    }
}

fn append_streamed_content(content: &mut Vec<crate::ContentBlock>, block: crate::ContentBlock) {
    match (content.last_mut(), block) {
        (
            Some(crate::ContentBlock::Thinking {
                thinking_signature: None,
                redacted: false,
                thinking,
            }),
            crate::ContentBlock::Thinking {
                thinking_signature: None,
                redacted: false,
                thinking: delta,
            },
        ) => {
            thinking.push_str(&delta);
        }
        (
            Some(crate::ContentBlock::Text { text, .. }),
            crate::ContentBlock::Text { text: delta, .. },
        ) => {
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
