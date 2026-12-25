//! 一段对话在界面上的样子：内容、正在做什么、输入框里的草稿。主会话是一段，进去看的子代理也是一段。
//! 这里只管显示，请求由别处发。

use super::*;
use crate::transcript::{
    ABORTED, ShellRun, ShellStatus, ToolCall, ToolOutput, ToolStatus, TurnSummary,
};
use ahx_core::{
    CompactionReason, ContentBlock, Entry, EntryPayload, ToolResultMessage, UserMessage,
};
use ahx_host::{
    AssistantMessage, CustomMessage, StopReason, Watch, local_timestamp, local_timestamp_at,
    said_by_user, tool_view,
};
use serde_json::Value;

/// 没有等到结果的工具调用这样写。
const NO_RESULT: &str = "No result recorded";

/// 一轮要结束时插件在做的事，用这个编号放在对话流里；同时只会有一件。
const CHECKING: &str = "checking";

struct Retry {
    attempt: usize,
    max_attempts: usize,
    until: Instant,
}

pub(crate) struct Conversation {
    /// 这是子代理的：里面的 user 消息是派活的一方说的，用户直接说的另有写法。
    delegated: bool,
    /// 放在最前面的启动画面，只有主会话有。
    pub(crate) header: Option<Header>,
    pub(crate) transcript: Transcript,
    pub(crate) editor: Editor,
    /// 占着输入框位置的选择器或者提问。
    pub(crate) dialog: Option<Dialog>,
    pub(crate) queued_messages: QueueSnapshot,

    pub(crate) model: String,
    pub(crate) thinking_level: ThinkingLevel,
    pub(crate) context_usage: ContextUsage,
    pub(crate) meter: Meter,

    pub(crate) busy: bool,
    run_active: bool,
    turn_started: Option<Duration>,
    compacting: Option<String>,
    retrying: Option<Retry>,
    /// 当前这条回复已经流式显示过内容，收到完整消息时不再重复。
    streamed: bool,
    /// 最近一轮结束的时间，结尾那一行上有光扫过一次。
    settled_at: Option<Duration>,
}

impl Conversation {
    pub(super) fn new(
        model: String,
        thinking_level: ThinkingLevel,
        context_usage: ContextUsage,
    ) -> Self {
        Self {
            delegated: false,
            header: None,
            transcript: Transcript::default(),
            editor: Editor::default(),
            dialog: None,
            queued_messages: QueueSnapshot::default(),
            model,
            thinking_level,
            context_usage,
            meter: Meter::default(),
            busy: false,
            run_active: false,
            turn_started: None,
            compacting: None,
            retrying: None,
            streamed: false,
            settled_at: None,
        }
    }

    /// 进到一个子代理里看到的。
    pub(super) fn inside(watch: &Watch) -> Self {
        let mut conversation = Self::new(
            watch.model.clone(),
            watch.thinking_level,
            watch.context_usage,
        );
        conversation.delegated = true;
        conversation.show_entries(&watch.entries);
        conversation
    }

    /// 一轮从 `now` 开始。
    pub(super) fn begin(&mut self, now: Duration) {
        self.busy = true;
        self.turn_started = Some(now);
        self.streamed = false;
        self.transcript.begin_turn();
    }

    pub(super) fn finish(&mut self) {
        // 正常结束时每个调用都有结果；它异常退出时没有，不能一直转下去。
        self.transcript.fail_running_tools(NO_RESULT);
        self.busy = false;
        self.run_active = false;
        self.turn_started = None;
        self.compacting = None;
        self.retrying = None;
        self.streamed = false;
        self.transcript.end_message();
    }

    /// 正在做什么；空闲时为 None。`!` 命令的进度显示在它自己的块里。
    pub(crate) fn activity(&self) -> Option<Activity> {
        if let Some(reason) = &self.compacting {
            return Some(Activity::Compacting(reason.clone()));
        }
        if let Some(retry) = &self.retrying {
            let left = retry.until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                return Some(Activity::Retrying {
                    attempt: retry.attempt,
                    max_attempts: retry.max_attempts,
                    seconds: left.as_secs() + u64::from(left.subsec_nanos() > 0),
                });
            }
        }
        self.busy.then_some(Activity::Working)
    }

    /// 它在不在跑由登记处说了算；`since` 是从什么时候跑起来的。
    pub(super) fn follow(&mut self, since: Option<Duration>) {
        match since {
            Some(since) => {
                self.busy = true;
                self.turn_started = Some(since);
            }
            None if self.busy => self.finish(),
            None => {}
        }
    }

    pub(super) fn compacting(&self) -> bool {
        self.compacting.is_some()
    }

    /// 这一轮到 `now` 为止用了多久。
    pub(super) fn elapsed(&self, now: Duration) -> Duration {
        self.turn_started
            .map_or(Duration::ZERO, |started| now.saturating_sub(started))
    }

    /// 最近一轮结束到 `now` 有多久。
    pub(super) fn since_settled(&self, now: Duration) -> Option<Duration> {
        self.settled_at.map(|at| now.saturating_sub(at))
    }

    /// 输入框现在的颜色：跟着思考档位，写 `!` 命令时另用一种。不思考时没有自己的颜色。
    pub(crate) fn tone(&self) -> Token {
        match self.thinking_level {
            _ if self.editor.is_shell_command() => Token::BashMode,
            ThinkingLevel::Off => Token::Muted,
            level => thinking_token(level),
        }
    }

    /// 正在编辑的输入框：主输入框，或者提问对话框里自己写的回答。
    pub(crate) fn editing(&mut self) -> &mut Editor {
        match &mut self.dialog {
            Some(Dialog::Ask(ask)) => &mut ask.own,
            _ => &mut self.editor,
        }
    }
}

// 事件到界面状态的转换
impl Conversation {
    /// `at` 是这件事发生的时间，`now` 是界面的时钟。返回是不是到此就空闲了。
    pub(super) fn apply(&mut self, event: AgentEvent, at: Instant, now: Duration) -> bool {
        self.transcript.set_time(at);
        match event {
            AgentEvent::RunStarted => {
                self.run_active = true;
                self.busy = true;
                self.turn_started.get_or_insert(now);
            }
            AgentEvent::RunFinished { .. } => self.run_active = false,
            AgentEvent::EntryAppended { entry } => {
                self.show_turn_status(&entry.payload);
                self.settled_at = Some(now);
            }
            AgentEvent::CompactionStarted { reason } => {
                self.busy = true;
                self.compacting = Some(compaction_label(reason).into());
                self.turn_started.get_or_insert(now);
            }
            AgentEvent::CompactionFinished {
                reason,
                result,
                aborted,
                error_message,
                entries,
                will_retry,
                ..
            } => {
                self.compacting = None;
                let manual = reason == CompactionReason::Manual;
                if result.is_some() {
                    self.rebuild(&entries);
                } else if aborted && manual {
                    self.transcript.push(Item::error("Compaction cancelled"));
                } else if aborted {
                    self.transcript.status("Auto-compaction cancelled");
                } else if let Some(error) = error_message {
                    self.transcript.push(Item::error(error));
                }
                // 自动压缩的前后还有这一轮的事，结束由那一轮说了算。
                return manual && !self.run_active && !will_retry;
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
            // 排队的话从队列里看。
            AgentEvent::QueueUpdated { .. }
            | AgentEvent::SummarizationRetryStarted { .. }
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
                    until: at + Duration::from_millis(delay_ms),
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
                self.show_tool_call(call_id, name, arguments, Some(at));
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
            }
            AgentEvent::Checking(doing) => self.show_checking(doing, at),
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
        false
    }
}

/// 插件的消息，写成一次没有参数、已经结束的调用。
fn late(message: &CustomMessage) -> ToolCall {
    ToolCall {
        status: ToolStatus::Done,
        output: Some(ToolOutput {
            text: message.content.clone(),
            details: message.details.clone().unwrap_or_default(),
        }),
        ..ToolCall::new(message.custom_type.clone(), Value::Null)
    }
}

fn compaction_label(reason: CompactionReason) -> &'static str {
    match reason {
        CompactionReason::Manual => "Compacting",
        CompactionReason::Threshold => "Auto-compacting",
        CompactionReason::Overflow => "Context overflow, compacting",
    }
}

// 消息到对话流；实时收到和从会话恢复走同一条路
impl Conversation {
    fn show_message(&mut self, message: &Message) {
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
            Message::Custom(custom) if custom.display => self.show_custom(custom),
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

    /// 插件给的一条，只在这里显示，不在会话里。
    pub(super) fn show_aside(&mut self, message: &CustomMessage) {
        self.transcript.push(Item::Tool(Box::new(late(message))));
        self.transcript.follow();
    }

    /// 插件的消息；它的工具有自己的写法时，当作一次晚到的结果来画。
    fn show_custom(&mut self, message: &CustomMessage) {
        if let Some(text) = said_by_user(message) {
            // 读到了，不再排着。
            let queued = &mut self.queued_messages.steering;
            if let Some(at) = queued.iter().position(|said| said == text) {
                queued.remove(at);
            }
            self.transcript.push(Item::User(text.to_owned()));
            return;
        }
        let label = message.custom_type.clone();
        self.transcript.push(if tool_view(&label).is_some() {
            Item::Tool(Box::new(late(message)))
        } else {
            let text = message.content.clone();
            Item::Plugin { label, text }
        });
    }

    /// 插件正在做的事，做的时候转圈；做完或者放下后不再显示，结论会作为它的消息接在同一处。
    fn show_checking(&mut self, doing: Option<CustomMessage>, at: Instant) {
        let Some(doing) = doing else {
            self.transcript.update_tool(CHECKING, |call| {
                call.id.clear();
                call.status = ToolStatus::Done;
                call.output = None;
            });
            return;
        };
        let call = ToolCall {
            id: CHECKING.into(),
            status: ToolStatus::Running,
            started: Some(at),
            ..late(&doing)
        };
        let mut known = false;
        self.transcript.update_tool(CHECKING, |shown| {
            known = true;
            shown.output.clone_from(&call.output);
        });
        if !known {
            self.transcript.push(Item::Tool(Box::new(call)));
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
        self.transcript.push(if self.delegated {
            Item::Told(text)
        } else {
            Item::User(text)
        });
    }

    fn show_assistant(&mut self, message: &AssistantMessage) {
        if !std::mem::take(&mut self.streamed) {
            for block in &message.content {
                match block {
                    ContentBlock::Thinking { thinking, .. } if !thinking.trim().is_empty() => {
                        self.transcript.think(&format!("\n\n{thinking}"), false);
                    }
                    ContentBlock::Text { text, .. } if !text.trim().is_empty() => {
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

    fn show_tool_call(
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

    fn show_tool_result(&mut self, result: &ToolResultMessage, images: &[ImageContent]) {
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

    fn show_turn_status(&mut self, payload: &EntryPayload) {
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
                ..TurnSummary::default()
            }));
        }
    }
}

// 从会话记录还原
impl Conversation {
    pub(super) fn clear(&mut self) {
        self.transcript.clear();
        if let Some(header) = &self.header {
            self.transcript.push(Item::Header(header.clone()));
        }
    }

    /// 重建对话流和输入历史，例如换过会话或分支之后。
    pub(crate) fn show_entries(&mut self, entries: &[Entry]) {
        self.rebuild(entries);
        self.editor.forget_history();
        for entry in entries {
            let EntryPayload::Message(message) = &entry.payload else {
                continue;
            };
            let said = match message {
                Message::User(UserMessage { content })
                | Message::UserWithImages { content, .. } => {
                    (!self.delegated).then_some(content.as_str())
                }
                Message::Custom(custom) => said_by_user(custom),
                _ => None,
            };
            if let Some(said) = said {
                self.editor.remember(said);
            }
        }
    }

    /// 只重建对话流，例如压缩之后。`entries` 是上下文用得到的条目。
    pub(super) fn rebuild(&mut self, entries: &[Entry]) {
        self.clear();
        self.streamed = false;

        let last_compaction = entries
            .iter()
            .rposition(|entry| matches!(entry.payload, EntryPayload::Compaction(_)));
        if let Some(index) = last_compaction
            && let EntryPayload::Compaction(compaction) = &entries[index].payload
        {
            self.transcript.push(Item::Compacted {
                tokens: compaction.tokens_before,
                browsable: !self.delegated,
            });
        }
        for (index, entry) in entries.iter().enumerate() {
            match &entry.payload {
                EntryPayload::TurnStatus { .. } => self.show_turn_status(&entry.payload),
                EntryPayload::Compaction(compaction) if Some(index) == last_compaction => {
                    self.transcript.push(Item::Compaction {
                        summary: compaction.summary.clone(),
                        tokens: compaction.tokens_before,
                    });
                }
                EntryPayload::CompactionFailure { error_message, .. } => {
                    self.transcript.push(Item::error(error_message));
                }
                EntryPayload::Message(message) => {
                    self.show_message(message);
                    if let Message::Assistant(message) = message {
                        for call in message.tool_calls() {
                            self.show_tool_call(
                                call.id.clone(),
                                call.name.clone(),
                                call.arguments.clone(),
                                None,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        self.transcript.fail_running_tools(NO_RESULT);
    }
}

/// 一个时刻在界面上怎么写，见 [`shown_time`]。
pub(super) fn clock_time(unix_ms: u64) -> String {
    let today = local_timestamp();
    let today = today.split(' ').next().unwrap_or_default();
    shown_time(&local_timestamp_at(unix_ms), today)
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
