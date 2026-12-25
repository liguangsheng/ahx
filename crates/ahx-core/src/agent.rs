mod stop;

pub use stop::{Stop, Unanswered};

use crate::{
    AgentConfig, AgentEvent, AgentQueue, AssistantMessage, Branch, CompletionRequest, ContextUsage,
    Entry, EntryPayload, Message, Model, ModelError, ReplyUsage, SessionId, StopReason,
    StreamDelta, SystemMessage, ThinkingLevel, ToolCall, ToolContext, ToolError, ToolRegistry,
    ToolResultMessage, TurnEndReason, TurnResult, Usage, UserMessage,
    compaction::{CompactionError, SummaryOptions, summarize_request, summary_prompt},
    model::stamp,
    new_entry_id, now_iso8601, now_unix_ms,
    queue::Choices,
    retry::{self, CallFailure, RetrySchedule},
    types::Asked,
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

/// 模型停下来之后怎么办。
enum Halt {
    /// 有话要送，接着跑。
    Deliver,
    /// 插件不让停，接着跑，相当于重新开始数轮数。
    Resume,
    Finish,
    /// 问插件的时候取消了。
    Interrupted,
}

/// 上次请求模型之后发生的事，在下一个边界交给插件。
#[derive(Default)]
struct SinceRequest {
    output_tokens: u64,
    compacted: bool,
}

/// 会话的全部条目存在哪里，由宿主提供，例如会话文件。`Agent` 自己只留上下文用得到的。
pub trait EntryLog: Send + Sync {
    /// 记下一条新条目。
    fn append(&self, entry: &Entry);

    /// 会话里已经用过这个编号，各条分支都算。
    fn contains(&self, id: &str) -> bool;
}

type SystemPromptRenderer = Box<dyn Fn(&dyn Model) -> String + Send + Sync>;
const CANCELLED: &str = "Tool execution cancelled.";

/// 一次工具调用的结果。
struct ToolExecution {
    message: Message,
    duration_ms: u128,
    cancelled: bool,
}

impl ToolExecution {
    /// 记上这次调用另发过的请求。
    fn billed(mut self, asked: Vec<ReplyUsage>) -> Self {
        if let Message::ToolResult(result) | Message::ToolResultWithImages { result, .. } =
            &mut self.message
        {
            result.asked = asked;
        }
        self
    }

    fn finished(&self, call: &ToolCall) -> AgentEvent {
        AgentEvent::ToolCallFinished {
            call_id: call.id.clone(),
            message: self.message.clone(),
            duration_ms: self.duration_ms,
            cancelled: self.cancelled,
        }
    }
}

/// 没有执行的调用也要有结果，否则下一次请求里它会悬空。
fn not_executed(call: &ToolCall, reason: &str, cancelled: bool) -> ToolExecution {
    ToolExecution {
        message: Message::ToolResult(ToolResultMessage {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            content: reason.into(),
            details: None,
            is_error: true,
            asked: Vec::new(),
        }),
        duration_ms: 0,
        cancelled,
    }
}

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
    /// 活动分支上、上下文用得到的条目，从前往后。更早的和别的分支只在 `log` 里：
    /// 跑了几天的会话有几百 MB，不能都留在内存里。
    entries: Vec<Entry>,
    log: Option<Box<dyn EntryLog>>,
    queue: AgentQueue,
    plugins: crate::Plugins,
    since_request: SinceRequest,
}

impl Agent {
    pub fn new(model: impl Model + 'static, tools: ToolRegistry, config: AgentConfig) -> Self {
        let thinking_level = model.thinking_settings().clamp(config.thinking_level);
        let context_usage = ContextUsage::new(model.context_window());
        let plugins = tools.active_plugins();
        let mut agent = Self {
            model: Box::new(model),
            tools,
            config,
            session_id: uuid::Uuid::now_v7(),
            system_prompt: String::new(),
            system_prompt_renderer: None,
            thinking_level,
            context_usage,
            entries: Vec::new(),
            log: None,
            queue: AgentQueue::default(),
            plugins,
            since_request: SinceRequest::default(),
        };
        agent.system_prompt = agent.compose_system_prompt(&agent.config.system_prompt);
        agent
    }

    /// 已启用的插件。
    pub fn plugins(&self) -> &crate::Plugins {
        &self.plugins
    }

    /// 活动分支变了：让插件重建状态。
    fn load_plugins(&mut self, earlier: &[Entry]) {
        // 分支停在压缩条目上，之后还没有请求过模型。
        let compacted = self
            .entries
            .iter()
            .rev()
            .find_map(|entry| match &entry.payload {
                EntryPayload::Compaction(_) => Some(true),
                EntryPayload::Message(Message::Assistant(_)) => Some(false),
                _ => None,
            })
            .unwrap_or(false);
        self.since_request = SinceRequest {
            output_tokens: 0,
            compacted,
        };
        self.plugins.load_branch(crate::History {
            session: self.session_id,
            earlier,
            context: &self.entries,
        });
    }

    /// 空闲时把 [`leave`](AgentQueue::leave) 留下的通知先记进会话，不请求模型，下一次请求自然带上。
    /// 前面还有值得起一轮的在排队时不动，免得次序颠倒。自动起的会话名也在这时记下。
    pub fn settle_notices(&mut self, mut emit: impl FnMut(AgentEvent)) {
        self.settle_naming(&mut emit);
        for notice in self.queue.take_left() {
            self.append_message(Message::Custom(notice), &mut emit);
        }
    }

    fn settle_naming(&mut self, emit: &mut impl FnMut(AgentEvent)) {
        if let Some(crate::Naming { name, asked }) = self.queue.take_naming() {
            let name = name.map(normalize_session_name);
            let entry = self.push_entry(EntryPayload::SessionInfo { name, asked });
            emit(AgentEvent::EntryAppended { entry });
        }
    }

    /// 请求模型之前先送到后台的事的结果，再让插件插话；都写入日志，随这次请求发出。
    fn append_custom_messages(&mut self, round: usize, emit: &mut impl FnMut(AgentEvent)) {
        self.settle_naming(emit);
        for notice in self.queue.take_notices() {
            self.append_message(Message::Custom(notice), emit);
        }
        let SinceRequest {
            output_tokens,
            compacted,
        } = std::mem::take(&mut self.since_request);
        let boundary = crate::Boundary::Request {
            round,
            output_tokens,
            compacted,
        };
        for message in self.plugins.on_boundary(&boundary) {
            self.append_message(Message::Custom(message), emit);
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
        self.system_prompt = self.compose_system_prompt(&base);
    }

    /// 基础提示词，接上插件的说明和追加段。
    fn compose_system_prompt(&self, base: &str) -> String {
        let plugins = self.plugins.system_prompts();
        std::iter::once(base)
            .chain(plugins.iter().map(String::as_str))
            .chain(self.config.append_system_prompt.as_deref())
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// 之后每条新条目都记进 `log`；已有的条目应当已经在里面。
    pub fn set_log(&mut self, log: impl EntryLog + 'static) {
        self.log = Some(Box::new(log));
    }

    /// 会话开始：把当前系统提示词记成一条 system 消息条目，占用随条目计算。
    pub fn begin_session(&mut self) {
        self.push_entry(EntryPayload::Message(Message::System(SystemMessage {
            content: self.system_prompt.clone(),
        })));
        self.count_context();
        self.context_usage.unknown = false;
        self.load_plugins(&[]);
    }

    pub fn restore_with_session(
        session_id: SessionId,
        model: impl Model + 'static,
        tools: ToolRegistry,
        config: AgentConfig,
        branch: impl Into<Branch>,
    ) -> Self {
        let mut agent = Self::new(model, tools, config);
        agent.replace_session(session_id, branch);
        agent
    }

    /// 从条目恢复：历史、thinking 档位与占用；模型和工具由调用方提供。
    pub fn restore(
        model: impl Model + 'static,
        tools: ToolRegistry,
        config: AgentConfig,
        branch: impl Into<Branch>,
    ) -> Self {
        Self::restore_with_session(uuid::Uuid::now_v7(), model, tools, config, branch)
    }

    /// 换到另一个会话的一条分支；`set_log` 由调用方另外设。
    pub fn replace_session(&mut self, session_id: SessionId, branch: impl Into<Branch>) {
        self.queue.reset();
        self.session_id = session_id;
        self.open_branch(branch);
    }

    /// 切到一条分支，之后从它的末尾接着写。
    pub fn open_branch(&mut self, branch: impl Into<Branch>) {
        let Branch {
            context,
            earlier,
            thinking_level,
        } = branch.into();
        if let Some(system) = context.iter().rev().find_map(|entry| match &entry.payload {
            EntryPayload::Compaction(compaction) => compaction
                .system_message
                .as_ref()
                .map(|system| system.content.clone()),
            EntryPayload::Message(Message::System(system)) => Some(system.content.clone()),
            _ => None,
        }) {
            self.system_prompt = system;
        }
        if let Some(level) = thinking_level {
            self.thinking_level = self.model.thinking_settings().clamp(level);
        }
        self.refresh_system_prompt();
        self.entries = context;
        self.count_context();
        self.load_plugins(&earlier);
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
        self.queue.reset();
        self.session_id = session_id;
        self.entries.clear();
        self.context_usage.used_tokens = 0;
        self.begin_session();
    }

    /// 记下用户起的名字。还没记下的自动起的名字不要了，它花的照记。
    pub fn record_session_name(&mut self, name: Option<String>) -> Option<String> {
        let name = name.map(normalize_session_name);
        let naming = self.queue.take_naming().unwrap_or_default();
        self.push_entry(EntryPayload::SessionInfo {
            name: name.clone(),
            asked: naming.asked,
        });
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

    /// 活动分支上、上下文用得到的条目；压缩掉的和别的分支不在里面。
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// 压缩之后，放掉上下文不再用到的条目。
    fn release_compacted(&mut self) {
        let start = crate::context::entries_start(&self.entries);
        self.entries.drain(..start);
    }

    /// 重新估算上下文占用。
    fn count_context(&mut self) {
        self.context_usage =
            crate::context::context_usage(&self.entries, self.model.context_window());
    }

    fn can_compact(&self) -> bool {
        crate::compaction::prepare_compaction(&self.entries, self.config.compaction).is_some()
    }

    /// 活动分支的最后一条，新条目接在它后面。
    pub fn active_leaf_id(&self) -> Option<&str> {
        self.entries.last().map(|entry| entry.id.as_str())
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
        .map_err(|error| error.to_string())
    }

    async fn compact_with_reason(
        &mut self,
        reason: crate::CompactionReason,
        custom_instructions: Option<&str>,
        will_retry: bool,
        cancellation: CancellationToken,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> Result<crate::CompactionResult, CompactionError> {
        if reason != crate::CompactionReason::Manual
            && (!self.config.compaction.enabled || !self.can_compact())
        {
            return Err(CompactionError::NothingToCompact(
                "Nothing to compact (session too small)",
            ));
        }
        emit(AgentEvent::CompactionStarted { reason });
        let mut asked = Vec::new();
        let result = self
            .generate_compaction(
                custom_instructions,
                &cancellation,
                reason,
                &mut asked,
                &mut emit,
            )
            .await
            .and_then(|result| {
                if cancellation.is_cancelled() {
                    Err(CompactionError::Cancelled)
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
                    asked: asked.clone(),
                    details: Some(result.details.clone()),
                    from_hook: Some(false),
                    system_message,
                }));
                self.since_request.compacted = true;
                self.release_compacted();
                self.count_context();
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
                    asked,
                    entries: self.entries.clone(),
                });
                Ok(result)
            }
            Err(error) => {
                let aborted =
                    cancellation.is_cancelled() || matches!(error, CompactionError::Cancelled);
                let error_message = (!aborted).then(|| {
                    if reason == crate::CompactionReason::Overflow {
                        format!("Context overflow recovery failed: {error}")
                    } else if reason == crate::CompactionReason::Threshold {
                        format!("Auto-compaction failed: {error}")
                    } else {
                        format!("Compaction failed: {error}")
                    }
                });
                if let (Some(message), CompactionError::Failed(_)) = (&error_message, &error) {
                    self.push_entry(EntryPayload::CompactionFailure {
                        reason,
                        error_message: message.clone(),
                        asked: asked.clone(),
                    });
                }
                emit(AgentEvent::CompactionFinished {
                    reason,
                    result: None,
                    aborted,
                    will_retry: false,
                    error_message,
                    asked,
                    entries: Vec::new(),
                });
                Err(error)
            }
        }
    }

    /// `asked` 里记下收到的每条回复，没有做成的也在。
    async fn generate_compaction(
        &self,
        custom_instructions: Option<&str>,
        cancellation: &CancellationToken,
        reason: crate::CompactionReason,
        asked: &mut Vec<ReplyUsage>,
        emit: &mut (impl FnMut(AgentEvent) + Send),
    ) -> Result<crate::CompactionResult, CompactionError> {
        if cancellation.is_cancelled() {
            return Err(CompactionError::Cancelled);
        }
        let preparation =
            crate::compaction::prepare_compaction(&self.entries, self.config.compaction)
                .ok_or_else(|| {
                    CompactionError::NothingToCompact(
                        if matches!(
                            self.entries.last().map(|entry| &entry.payload),
                            Some(EntryPayload::Compaction(_))
                        ) {
                            "Already compacted"
                        } else {
                            "Nothing to compact (session too small)"
                        },
                    )
                })?;
        let options = |turn_prefix| SummaryOptions {
            turn_prefix,
            thinking_level: self.thinking_level,
            reason,
            session_id: self.session_id,
        };
        let (model, retry) = (self.model.as_ref(), &self.config.retry);
        let history = &preparation.messages_to_summarize;
        let previous = preparation.previous_summary.as_deref();

        // 从一轮的中间切开时，之前的历史和这一轮的开头分开写。
        let mut summary = if preparation.is_split_turn && history.is_empty() {
            previous.unwrap_or("No prior history.").to_owned()
        } else {
            let prompt = summary_prompt(history, previous, custom_instructions, false);
            let options = options(false);
            summarize_request(model, &prompt, options, retry, cancellation, asked, emit).await?
        };
        if preparation.is_split_turn {
            let begun = &preparation.turn_prefix_messages;
            let prompt = summary_prompt(begun, None, custom_instructions, true);
            let options = options(true);
            let begun =
                summarize_request(model, &prompt, options, retry, cancellation, asked, emit)
                    .await?;
            summary.push_str("\n\n---\n\n**Turn Context (split turn):**\n\n");
            summary.push_str(&begun);
        }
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
            details,
        })
    }

    /// 记录一次模型切换；投影时忽略这条条目。
    pub fn record_model_change(&mut self, provider: &str, model_id: &str, alias: Option<&str>) {
        self.push_entry(EntryPayload::ModelChange {
            provider: provider.to_owned(),
            model_id: model_id.to_owned(),
            alias: alias.map(str::to_owned),
        });
    }

    /// 换模型不清历史：已提交的对话原样交给新模型。`&mut self` 保证只在两轮之间发生。
    pub fn set_model(
        &mut self,
        model: impl Model + 'static,
        temperature: Option<f32>,
        max_tool_rounds: Option<usize>,
    ) {
        self.replace_model(Box::new(model), temperature, max_tool_rounds);
    }

    fn replace_model(
        &mut self,
        model: Box<dyn Model>,
        temperature: Option<f32>,
        max_tool_rounds: Option<usize>,
    ) {
        self.model = model;
        self.refresh_system_prompt();
        self.config.temperature = temperature;
        self.config.max_tool_rounds = max_tool_rounds;
        self.thinking_level = self.model.thinking_settings().clamp(self.thinking_level);
        self.context_usage.context_window = self.model.context_window();
    }

    /// 换上用户选的模型和 thinking 档位，记进会话，见 [`AgentQueue::choose_model`]。
    /// 一轮开始时，和插件让它接着跑时会自己换；空闲时宿主调用它，不必等到下一轮。
    pub fn settle_choices(&mut self, mut emit: impl FnMut(AgentEvent)) {
        let Choices {
            model,
            thinking_level,
        } = self.queue.take_choices();
        if let Some(chosen) = model {
            let alias = chosen.alias.as_deref();
            self.replace_model(chosen.model, chosen.temperature, chosen.max_tool_rounds);
            self.record_model_change(&chosen.provider, &chosen.model_id, alias);
            emit(AgentEvent::ContextUsageChanged {
                context_usage: self.context_usage,
            });
        }
        if let Some(level) = thinking_level {
            self.set_thinking_level(level);
        }
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    /// 现在的对话发给模型是什么样子。
    fn context(&self) -> Vec<Message> {
        crate::context::project_branch(
            &self.entries,
            Some(&self.model.adapter_identity()),
            |id, source| self.model.normalize_tool_call_id(id, source),
        )
    }

    /// 除了消息，每次请求都一样：前面的部分有一点不同，服务端的缓存就用不上了。
    fn request<'a>(&'a self, messages: &'a [Message]) -> CompletionRequest<'a> {
        CompletionRequest {
            system_prompt: &self.system_prompt,
            messages,
            tools: self.tools.definitions(),
            temperature: self.config.temperature,
            thinking_level: self.thinking_level,
            max_output_tokens: None,
            session_id: Some(self.session_id.to_string()),
        }
    }

    /// 上下文里的消息（不含模型/档位切换条目），供界面与测试使用。
    pub fn history(&self) -> Vec<Message> {
        self.entries
            .iter()
            .filter_map(|entry| match &entry.payload {
                EntryPayload::Message(Message::System(_)) => None,
                EntryPayload::Message(message) => Some(message.clone()),
                EntryPayload::ModelChange { .. }
                | EntryPayload::ThinkingLevelChange { .. }
                | EntryPayload::SessionInfo { .. }
                | EntryPayload::Compaction(_)
                | EntryPayload::ContextOmission { .. }
                | EntryPayload::CompactionFailure { .. }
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
        if let Message::Assistant(assistant) = message {
            stamp(assistant, self.model.as_ref());
        }
    }

    fn push_entry(&mut self, payload: EntryPayload) -> Entry {
        let taken = |id: &str| match &self.log {
            Some(log) => log.contains(id),
            None => self.entries.iter().any(|entry| entry.id == id),
        };
        let entry = Entry {
            id: new_entry_id(taken),
            parent_id: self.active_leaf_id().map(str::to_owned),
            timestamp: now_iso8601(),
            timestamp_ms: now_unix_ms(),
            payload,
        };
        self.entries.push(entry.clone());
        if let Some(log) = &self.log {
            log.append(&entry);
        }
        self.plugins.on_entry(&entry);
        entry
    }

    pub fn clear_history(&mut self) {
        self.queue.reset();
        self.entries.clear();
        self.session_id = SessionId::new_v4();
        self.count_context();
        self.load_plugins(&[]);
    }

    fn omit_entry(&mut self, target_id: &str, emit: &mut impl FnMut(AgentEvent)) {
        let entry = self.push_entry(EntryPayload::ContextOmission {
            target_id: target_id.to_owned(),
        });
        emit(AgentEvent::EntryAppended { entry });
        self.count_context();
    }

    /// 溢出后的恢复：把失败的回复移出上下文，再压缩；返回是否可以重发请求。
    async fn recover_from_overflow(
        &mut self,
        cancellation: &CancellationToken,
        emit: &mut (impl FnMut(AgentEvent) + Send),
    ) -> bool {
        if let Some(target_id) = self.active_leaf_id().map(str::to_owned) {
            self.omit_entry(&target_id, emit);
        }
        self.compact_with_reason(
            crate::CompactionReason::Overflow,
            None,
            true,
            cancellation.clone(),
            emit,
        )
        .await
        .is_ok()
    }

    /// 上下文快满时先压缩。
    async fn compact_if_full(
        &mut self,
        cancellation: &CancellationToken,
        emit: &mut (impl FnMut(AgentEvent) + Send),
    ) {
        let full = crate::compaction::should_compact(
            self.context_usage.used_tokens,
            self.model.context_window(),
            self.config.compaction,
        );
        if full {
            let reason = crate::CompactionReason::Threshold;
            let _ = self
                .compact_with_reason(reason, None, false, cancellation.clone(), emit)
                .await;
        }
    }

    /// 模型停下来了：有话要送，或者插件不让停时，接着跑。用户插的话放进 `input`。
    async fn halt(
        &mut self,
        input: &mut Option<Message>,
        usage: &mut Usage,
        cancellation: &CancellationToken,
        emit: &mut (impl FnMut(AgentEvent) + Send),
    ) -> Halt {
        while !cancellation.is_cancelled() {
            if self.queue.has_notices() || !self.queue.snapshot().steering.is_empty() {
                self.compact_if_full(cancellation, emit).await;
                if cancellation.is_cancelled() {
                    break;
                }
                *input = self.queue.pop_steering();
                if input.is_some() || self.queue.has_notices() {
                    return Halt::Deliver;
                }
            }
            match self.consult_plugins(usage, cancellation, emit).await {
                Some(true) => return Halt::Resume,
                Some(false) => return Halt::Finish,
                None if cancellation.is_cancelled() => return Halt::Interrupted,
                // 又有话要送了。
                None => {}
            }
        }
        Halt::Finish
    }

    /// 问插件能不能停，把它们的话写进会话。返回是不是接着跑；取消了，或者有话要送、放下不问了时为 None。
    async fn consult_plugins(
        &mut self,
        usage: &mut Usage,
        cancellation: &CancellationToken,
        emit: &mut (impl FnMut(AgentEvent) + Send),
    ) -> Option<bool> {
        let mut compacted = false;
        loop {
            let (events, mut heard) = mpsc::unbounded_channel();
            let stop = Stop::new(self, cancellation, events);
            let mut showing = false;
            let mut pass = |event: AgentEvent| {
                showing |= matches!(event, AgentEvent::Checking(_));
                emit(event);
            };
            let answer = {
                let asking = self.plugins.before_stop(&stop);
                tokio::pin!(asking);
                loop {
                    tokio::select! {
                        biased;
                        () = cancellation.cancelled() => break None,
                        () = self.queue.due() => break None,
                        Some(event) = heard.recv() => pass(event),
                        answer = &mut asking => break Some(answer),
                    }
                }
            };
            while let Ok(event) = heard.try_recv() {
                pass(event);
            }
            let asked = stop.asked();
            if showing {
                emit(AgentEvent::Checking(None));
            }
            *usage += &asked.usage;

            let (messages, goes_on) = answer?;
            if asked.overflowed && !compacted {
                // 上下文太长没有问成，压缩后再问一次。
                let reason = crate::CompactionReason::Overflow;
                let result = self
                    .compact_with_reason(reason, None, true, cancellation.clone(), &mut *emit)
                    .await;
                compacted = true;
                if result.is_ok() {
                    continue;
                }
            }
            if goes_on {
                // 接着跑的算下一轮。先换模型再看要不要压缩：窗口可能变小了。
                self.settle_choices(&mut *emit);
                // 先压缩再写进它的话，免得刚写就被压掉。
                self.compact_if_full(cancellation, emit).await;
            }
            for message in messages {
                self.append_message(Message::Custom(message), emit);
            }
            return Some(goes_on);
        }
    }

    /// 为排队的内容起一轮：先是用户的话，没有时为后台的事的结果，都没有时返回 None。
    pub async fn run_queued(
        &mut self,
        cancellation: CancellationToken,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> Option<TurnResult> {
        if cancellation.is_cancelled() {
            return None;
        }
        let (input, skip_initial_steering) = if let Some(message) = self.queue.pop_steering() {
            (Some(message), true)
        } else if let Some(message) = self.queue.pop_follow_up() {
            (Some(message), false)
        } else {
            self.queue.has_notices().then_some((None, false))?
        };
        self.emit_queue_update(&mut emit);
        Some(
            self.run_prompt(input, skip_initial_steering, cancellation, emit)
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
        let content = input.to_owned();
        let input = if images.is_empty() {
            Message::User(UserMessage { content })
        } else {
            Message::UserWithImages { content, images }
        };
        self.run_prompt(Some(input), false, cancellation, emit)
            .await
    }

    /// `input` 为 None 时没有用户的话，这一轮是为后台的事的结果起的。
    async fn run_prompt(
        &mut self,
        input: Option<Message>,
        mut skip_initial_steering: bool,
        cancellation: CancellationToken,
        mut emit: impl FnMut(AgentEvent) + Send,
    ) -> TurnResult {
        self.settle_choices(&mut emit);
        let blank = match &input {
            Some(
                Message::User(UserMessage { content }) | Message::UserWithImages { content, .. },
            ) => content.trim().is_empty(),
            _ => false,
        };
        if blank {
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
        if !self.entries.is_empty()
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
        // 排在用户消息之前：模型看到的最后一条仍是用户的话。
        self.append_custom_messages(1, &mut emit);
        let mut boundary_done = true;
        if let Some(input) = input {
            self.append_message(input, &mut emit);
        }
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

        // 整轮的合计，插话和压缩后重来都接着算。
        let mut usage = Usage::default();
        let mut rounds = 0;
        'agent_run: loop {
            // 上限和插件用的轮数，插话和压缩后重来都重新数。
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
                if queued_input.is_some() {
                    self.emit_queue_update(&mut emit);
                    overflow_recovery_attempted = false;
                    round = 0;
                }
                if !std::mem::take(&mut boundary_done) && !cancellation.is_cancelled() {
                    self.append_custom_messages(round + 1, &mut emit);
                }
                if let Some(input) = queued_input {
                    self.append_message(input, &mut emit);
                }
                let mut retries = RetrySchedule::new(&self.config.retry);
                let message = loop {
                    emit(AgentEvent::AssistantStarted);
                    emit(AgentEvent::ModelThinking { round: round + 1 });
                    let context = self.context();
                    let request = self.request(&context);
                    let mut streamed_text = String::new();
                    let mut streamed_content = Vec::new();
                    let mut streamed_usage = Usage::default();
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
                        StreamDelta::Usage(used) => streamed_usage = used,
                    };
                    let response = tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => None,
                        response = self.model.complete_with_deltas(request, &mut on_delta) => Some(response),
                    };
                    let Some(response) = response else {
                        usage += &streamed_usage;
                        let aborted = aborted_assistant(streamed_content.clone(), streamed_usage);
                        self.append_message(Message::Assistant(aborted), &mut emit);
                        if retries.attempt() > 0 {
                            emit(AgentEvent::RetryFinished {
                                success: false,
                                attempt: retries.attempt(),
                                final_error: Some("Retry cancelled".into()),
                            });
                        }
                        return finish_run(
                            streamed_text,
                            usage,
                            rounds + 1,
                            TurnEndReason::Interrupted,
                            &mut emit,
                        );
                    };

                    // 适配器报错和不可用的回复同样处理：先记入日志，再决定重试、压缩或结束。
                    let (failed, failure, text) = match response {
                        Ok(mut reply) => {
                            let Some(failure) = reply_failure(&reply, self.model.context_window())
                            else {
                                break reply;
                            };
                            let text = reply.text();
                            reply.stop_reason = StopReason::Error;
                            reply.error_message = Some(failure.message().to_owned());
                            (reply, failure, text)
                        }
                        Err(error) => {
                            let failure = CallFailure::from_error(&error);
                            let mut failed =
                                error_assistant(streamed_content, failure.message().to_owned());
                            failed.usage = streamed_usage;
                            (failed, failure, String::new())
                        }
                    };
                    usage += &failed.usage;
                    self.append_message(Message::Assistant(failed), &mut emit);

                    if let Some(next) = retries.next(&failure) {
                        emit(AgentEvent::RetryStarted {
                            attempt: next.attempt,
                            max_attempts: next.max_attempts,
                            delay_ms: next.delay_ms,
                            error_message: failure.message().to_owned(),
                        });
                        if retry::wait(next.delay_ms, &cancellation).await {
                            continue;
                        }
                        self.append_message(
                            Message::Assistant(aborted_assistant(Vec::new(), Usage::default())),
                            &mut emit,
                        );
                        emit(AgentEvent::RetryFinished {
                            success: false,
                            attempt: retries.attempt(),
                            final_error: Some("Retry cancelled".into()),
                        });
                        return finish_run(
                            String::new(),
                            usage,
                            rounds + 1,
                            TurnEndReason::Interrupted,
                            &mut emit,
                        );
                    }

                    if retries.attempt() > 0 {
                        emit(AgentEvent::RetryFinished {
                            success: false,
                            attempt: retries.attempt(),
                            final_error: Some(failure.message().to_owned()),
                        });
                    }
                    let failed_turn = finish_run(
                        text,
                        usage.clone(),
                        rounds + 1,
                        TurnEndReason::Error {
                            message: failure.message().to_owned(),
                        },
                        &mut emit,
                    );
                    if failure.is_overflow()
                        && self.config.compaction.enabled
                        && !overflow_recovery_attempted
                    {
                        overflow_recovery_attempted = true;
                        if self.recover_from_overflow(&cancellation, &mut emit).await {
                            emit(AgentEvent::RunStarted);
                            continue 'agent_run;
                        }
                    }
                    return failed_turn;
                };

                self.since_request.output_tokens = message.usage.output;
                usage += &message.usage;
                rounds += 1;
                let text = message.text();
                let stop_reason = message.stop_reason;
                let calls: Vec<_> = message.tool_calls().cloned().collect();
                let overflow = self.config.compaction.enabled
                    && crate::compaction::is_context_overflow(
                        &message,
                        self.model.context_window(),
                    );
                self.append_message(Message::Assistant(message), &mut emit);
                if retries.attempt() > 0 {
                    emit(AgentEvent::RetryFinished {
                        success: true,
                        attempt: retries.attempt(),
                        final_error: None,
                    });
                }

                if stop_reason == StopReason::Length {
                    if overflow && calls.is_empty() && !overflow_recovery_attempted {
                        overflow_recovery_attempted = true;
                        let failed_turn = finish_run(
                            text,
                            usage.clone(),
                            rounds,
                            TurnEndReason::Length,
                            &mut emit,
                        );
                        if self.recover_from_overflow(&cancellation, &mut emit).await {
                            emit(AgentEvent::RunStarted);
                            continue 'agent_run;
                        }
                        return failed_turn;
                    }
                    let goes_on = self.consult_plugins(&mut usage, &cancellation, &mut emit);
                    let reason = match goes_on.await {
                        Some(true) => {
                            round = 0;
                            continue;
                        }
                        None if cancellation.is_cancelled() => TurnEndReason::Interrupted,
                        _ => TurnEndReason::Length,
                    };
                    return finish_run(text, usage, rounds, reason, &mut emit);
                }

                // 压缩后已有成功回复，说明任务在推进；之后再溢出可以重新压缩，同 Pi。
                overflow_recovery_attempted = false;
                if calls.is_empty() {
                    let halt = self.halt(&mut pending_input, &mut usage, &cancellation, &mut emit);
                    match halt.await {
                        Halt::Deliver => continue,
                        Halt::Resume => {
                            round = 0;
                            continue;
                        }
                        Halt::Finish => {}
                        Halt::Interrupted => {
                            let reason = TurnEndReason::Interrupted;
                            return finish_run(text, usage, rounds, reason, &mut emit);
                        }
                    }
                    let should_compact = (overflow
                        || crate::compaction::should_compact(
                            self.context_usage.used_tokens,
                            self.model.context_window(),
                            self.config.compaction,
                        ))
                        && self.can_compact();
                    if should_compact {
                        let completed_run =
                            finish_run(text, usage, rounds, TurnEndReason::Completed, &mut emit);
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
                    return finish_run(text, usage, rounds, TurnEndReason::Completed, &mut emit);
                }
                if self.config.max_tool_rounds == Some(round) {
                    for call in &calls {
                        self.reject_tool_call(
                            call,
                            "Maximum tool rounds reached; tool call was not executed.",
                            false,
                            &mut emit,
                        );
                    }
                    return finish_run(
                        text,
                        usage,
                        rounds,
                        TurnEndReason::ToolRoundLimit,
                        &mut emit,
                    );
                }

                if cancellation.is_cancelled() {
                    for call in &calls {
                        self.reject_tool_call(call, CANCELLED, true, &mut emit);
                    }
                    return finish_run(text, usage, rounds, TurnEndReason::Interrupted, &mut emit);
                }
                let results = self
                    .execute_tool_batch(&calls, &cancellation, &mut emit)
                    .await;
                let interrupted =
                    cancellation.is_cancelled() || results.iter().any(|result| result.cancelled);
                for result in results {
                    if let Message::ToolResult(result)
                    | Message::ToolResultWithImages { result, .. } = &result.message
                    {
                        for used in &result.asked {
                            usage += &used.usage;
                        }
                    }
                    self.append_message(result.message, &mut emit);
                }
                if interrupted {
                    return finish_run(text, usage, rounds, TurnEndReason::Interrupted, &mut emit);
                }
                if let Some(message) = self.image_input_error() {
                    self.append_message(
                        Message::Assistant(error_assistant(Vec::new(), message.clone())),
                        &mut emit,
                    );
                    return finish_run(
                        text,
                        usage,
                        rounds,
                        TurnEndReason::Error { message },
                        &mut emit,
                    );
                }
                self.compact_if_full(&cancellation, &mut emit).await;
                round += 1;
            }
        }
    }

    fn image_input_error(&self) -> Option<String> {
        let has_images = crate::context::projected_entries(&self.entries)
            .iter()
            .flat_map(|(_, messages)| messages)
            .any(|message| {
                matches!(
                    message.as_ref(),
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
        self.count_context();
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
        for (index, call) in calls.iter().enumerate() {
            let event_tx = event_tx.clone();
            executions.push(async move {
                let asked = Asked::default();
                let result = self
                    .execute(call, cancellation, Asked::clone(&asked), &mut |event| {
                        let _ = event_tx.send(event);
                    })
                    .await
                    .filter(|_| !cancellation.is_cancelled())
                    .unwrap_or_else(|| not_executed(call, CANCELLED, true));
                // 工具这时已经放下，中途停掉的请求也报过账了。
                let asked = std::mem::take(&mut *asked.lock().expect("tool bill poisoned"));
                let result = result.billed(asked);
                // 与进度走同一条通道，保证排在自己的进度之后。
                let _ = event_tx.send(result.finished(call));
                (index, result)
            });
        }
        drop(event_tx);

        let mut results: Vec<Option<ToolExecution>> =
            std::iter::repeat_with(|| None).take(calls.len()).collect();
        while !executions.is_empty() {
            tokio::select! {
                Some(event) = event_rx.recv() => emit(event),
                Some((index, result)) = executions.next() => results[index] = Some(result),
            }
        }
        drop(executions);
        while let Some(event) = event_rx.recv().await {
            emit(event);
        }
        results.into_iter().flatten().collect()
    }

    async fn execute(
        &self,
        call: &ToolCall,
        cancellation: &CancellationToken,
        asked: Asked,
        emit: &mut impl FnMut(AgentEvent),
    ) -> Option<ToolExecution> {
        let started = Instant::now();
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        let mut queue_updates = self.queue.subscribe();
        let working_dir = self.config.working_dir.clone();
        let context =
            ToolContext::with_cancellation(self.session_id, working_dir, cancellation.clone())
                .reporting(
                    self.model.adapter_identity(),
                    move |partial_result| {
                        let _ = progress_tx.send(partial_result);
                    },
                    asked,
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
                    asked: Vec::new(),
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
                    asked: Vec::new(),
                },
                Vec::new(),
            ),
        };
        Some(ToolExecution {
            message: if images.is_empty() {
                Message::ToolResult(result)
            } else {
                Message::ToolResultWithImages { result, images }
            },
            duration_ms: started.elapsed().as_millis(),
            cancelled: false,
        })
    }

    fn reject_tool_call(
        &mut self,
        call: &ToolCall,
        reason: &str,
        cancelled: bool,
        emit: &mut impl FnMut(AgentEvent),
    ) {
        emit(AgentEvent::ToolCallStarted {
            call_id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        });
        let result = not_executed(call, reason, cancelled);
        emit(result.finished(call));
        self.append_message(result.message, emit);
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

fn aborted_assistant(content: Vec<crate::ContentBlock>, usage: Usage) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,

        content,
        usage,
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

/// 回复不可用时的失败原因：模型标记出错，或内容不合法；可用的回复得到 `None`。
fn reply_failure(reply: &AssistantMessage, context_window: u64) -> Option<CallFailure> {
    CallFailure::from_reply(reply).or_else(|| {
        let error = validate(reply).err()?;
        // 输入占满窗口时模型可能返回空回复，例如 stop_reason 为 length、输出 0 token。
        Some(
            if crate::compaction::is_context_overflow(reply, context_window) {
                CallFailure::overflow(error.to_string())
            } else {
                CallFailure::from_error(&error)
            },
        )
    })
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
