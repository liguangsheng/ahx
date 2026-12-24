use crate::AdapterIdentity;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt,
    ops::AddAssign,
    path::PathBuf,
    str::FromStr,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum ThinkingLevel {
    Off,
    Minimal,
    Low,
    #[default]
    Medium,
    High,
    XHigh,
    Max,
}

impl ThinkingLevel {
    pub const ALL: [Self; 7] = [
        Self::Off,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::XHigh,
        Self::Max,
    ];

    pub fn is_enabled(self) -> bool {
        self != Self::Off
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|level| *level == self)
            .expect("all thinking levels are listed")
    }

    pub fn clamp(self, supported: &[Self]) -> Self {
        supported
            .iter()
            .copied()
            .min_by_key(|level| (level.index().abs_diff(self.index()), level.index()))
            .unwrap_or(Self::Off)
    }
}

impl FromStr for ThinkingLevel {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|level| level.as_str() == value)
            .ok_or_else(|| {
                format!(
                    "未知 thinking 档位：{value}；可选 off、minimal、low、medium、high、xhigh、max"
                )
            })
    }
}

impl std::fmt::Display for ThinkingLevel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThinkingFormat {
    OpenAi,
    Zai,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThinkingSettings {
    pub reasoning: bool,
    /// `Some(value)` sends the provider value; `None` means the configured level is hidden.
    pub level_map: BTreeMap<ThinkingLevel, Option<String>>,
    /// 模型自己决定想多久，档位作为 effort 发送（Claude 4.6 及以后）；否则按 token 预算。
    pub adaptive: bool,
    pub format: ThinkingFormat,
    pub supports_reasoning_effort: bool,
    pub requires_reasoning_content_on_assistant_messages: bool,
}

impl Default for ThinkingSettings {
    fn default() -> Self {
        Self {
            reasoning: false,
            level_map: BTreeMap::new(),
            adaptive: false,
            format: ThinkingFormat::OpenAi,
            supports_reasoning_effort: true,
            requires_reasoning_content_on_assistant_messages: false,
        }
    }
}

impl ThinkingSettings {
    pub fn supported_levels(&self) -> Vec<ThinkingLevel> {
        if !self.reasoning {
            return vec![ThinkingLevel::Off];
        }
        ThinkingLevel::ALL
            .into_iter()
            .filter(|level| {
                self.level_map.get(level).is_some_and(Option::is_some)
                    || (!self.level_map.contains_key(level) && *level <= ThinkingLevel::High)
            })
            .collect()
    }

    pub fn clamp(&self, requested: ThinkingLevel) -> ThinkingLevel {
        requested.clamp(&self.supported_levels())
    }

    pub fn provider_value(&self, level: ThinkingLevel) -> Option<String> {
        match self.level_map.get(&level) {
            Some(value) => value.clone(),
            None if level == ThinkingLevel::Off => None,
            None => Some(level.to_string()),
        }
    }
}

pub type SessionId = Uuid;

/// 会话日志条目：消息、模型切换、thinking 档位切换和界面状态。parentId 形成分支树，时间用 ISO 8601。
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub parent_id: Option<String>,
    pub timestamp: String,
    /// 同一条目的 Unix 毫秒时间，供嵌套消息的 timestamp 使用（会话文件里只写 ISO 时间）。
    pub timestamp_ms: u64,
    pub payload: EntryPayload,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EntryPayload {
    Message(Message),
    ModelChange {
        provider: String,
        model_id: String,
        /// 在设置里的名字，和模型 ID 不同才有；同一个 ID 配了几种参数时靠它分清。
        alias: Option<String>,
    },
    ThinkingLevelChange {
        level: ThinkingLevel,
    },
    SessionInfo {
        /// 没有写的不改名字，例如自动起名没有起成。
        name: Option<String>,
        /// 为起名另发的请求各用了多少。
        asked: Vec<ReplyUsage>,
    },
    Compaction(crate::CompactionEntry),
    ContextOmission {
        target_id: String,
    },
    /// 压缩失败的原因，仅供界面和排查；不进入模型上下文。
    CompactionFailure {
        reason: crate::CompactionReason,
        error_message: String,
        /// 见 [`crate::CompactionEntry::asked`]。
        asked: Vec<ReplyUsage>,
    },
    /// 仅用于界面历史展示；上下文投影和消息历史都必须忽略它。
    TurnStatus {
        outcome: String,
        ended_at: String,
        duration_ms: u64,
        total_tokens: u64,
        rounds: usize,
    },
}

/// 条目 id：8 位十六进制，同 Pi 的常见形状。
/// 位数少，长会话里会碰巧重复：和祖先重复时父子链绕成一圈，更早的历史就不再发给模型。
/// 所以避开已经用过的；`taken` 要看整个会话，各条分支都算。
pub fn new_entry_id(taken: impl Fn(&str) -> bool) -> String {
    unused_id(taken, || {
        let hex = Uuid::new_v4().simple().to_string();
        hex[..8].to_owned()
    })
}

fn unused_id(taken: impl Fn(&str) -> bool, mut random: impl FnMut() -> String) -> String {
    loop {
        let id = random();
        if !taken(&id) {
            return id;
        }
    }
}

/// 当前时间的 ISO 8601 UTC 表示，精确到毫秒，例如 2026-12-16T05:38:39.424Z。
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn now_iso8601() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = now.as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60,
        now.subsec_millis()
    )
}

/// Howard Hinnant 的 civil_from_days。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod entry_tests {
    use super::*;

    #[test]
    fn iso_timestamps_are_utc_with_milliseconds() {
        let text = now_iso8601();
        assert_eq!(text.len(), 24, "{text}");
        assert!(text.ends_with('Z'), "{text}");
        assert_eq!(&text[4..5], "-");
        assert_eq!(&text[10..11], "T");
        assert_eq!(&text[19..20], ".");
    }

    #[test]
    fn entry_ids_are_eight_hex_characters() {
        let id = new_entry_id(|_| false);
        assert_eq!(id.len(), 8);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn entry_ids_skip_the_ones_in_use() {
        let used = ["aaaaaaaa", "bbbbbbbb"];
        let mut candidates = ["bbbbbbbb", "aaaaaaaa", "cccccccc"].into_iter();
        let id = unused_id(
            |id| used.contains(&id),
            || candidates.next().unwrap().into(),
        );
        assert_eq!(id, "cccccccc");
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImageContent {
    pub mime_type: String,
    pub data: String,
}

impl ImageContent {
    pub const MAX_INPUT_BYTES: usize = 3_500_000;

    pub fn from_bytes(bytes: &[u8]) -> Result<Option<Self>, String> {
        let mime_type = if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
            Some("image/jpeg")
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some("image/png")
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some("image/gif")
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            Some("image/webp")
        } else if bytes.starts_with(b"BM") {
            return Err("BMP images are not supported yet; use PNG, JPEG, GIF, or WebP".into());
        } else {
            None
        };
        let Some(mime_type) = mime_type else {
            return Ok(None);
        };
        if bytes.len() > Self::MAX_INPUT_BYTES {
            return Err(format!(
                "image is {} bytes; the inline image limit is {} bytes",
                bytes.len(),
                Self::MAX_INPUT_BYTES
            ));
        }
        Ok(Some(Self {
            mime_type: mime_type.to_owned(),
            data: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes),
        }))
    }
}

#[cfg(test)]
mod image_content_tests {
    use super::ImageContent;

    #[test]
    fn detects_supported_image_formats_and_rejects_bmp() {
        for (bytes, mime_type) in [
            (&b"\x89PNG\r\n\x1a\npayload"[..], "image/png"),
            (&b"\xff\xd8\xffpayload"[..], "image/jpeg"),
            (&b"GIF89apayload"[..], "image/gif"),
            (&b"RIFF\x00\x00\x00\x00WEBPpayload"[..], "image/webp"),
        ] {
            let image = ImageContent::from_bytes(bytes).unwrap().unwrap();
            assert_eq!(image.mime_type, mime_type);
            assert!(!image.data.is_empty());
        }
        assert!(
            ImageContent::from_bytes(b"ordinary text")
                .unwrap()
                .is_none()
        );
        assert!(ImageContent::from_bytes(b"BMnot supported").is_err());
    }

    #[test]
    fn rejects_oversized_inline_images() {
        let mut bytes = vec![0; ImageContent::MAX_INPUT_BYTES + 1];
        bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");

        let error = ImageContent::from_bytes(&bytes).unwrap_err();
        assert!(error.contains("inline image limit"), "{error}");
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    User(UserMessage),
    UserWithImages {
        content: String,
        images: Vec<ImageContent>,
    },
    Assistant(AssistantMessage),
    ToolResult(ToolResultMessage),
    ToolResultWithImages {
        result: ToolResultMessage,
        images: Vec<ImageContent>,
    },
    /// 用户直接执行的 shell 命令（`!` / `!!`），不是模型发起的工具调用。
    BashExecution(BashExecutionMessage),
    /// 会话开始时的系统提示词条目；请求里作为 system 单独发送，不进入消息投影。
    System(SystemMessage),
    CompactionSummary {
        summary: String,
        tokens_before: u64,
    },
    Custom(CustomMessage),
}

/// 插件写进会话的消息，形状同 Pi 的 custom_message；对模型表现为 user 消息。
#[derive(Clone, Debug, PartialEq)]
pub struct CustomMessage {
    /// 来源标识，例如 "background-task"；不发给模型。
    pub custom_type: String,
    pub content: String,
    /// false 表示只给模型看的提醒：界面不显示，压缩时也不进摘要。
    pub display: bool,
    /// 界面用的结构化数据；不发给模型。
    pub details: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SystemMessage {
    pub content: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BashExecutionMessage {
    pub command: String,
    pub output: String,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub truncated: bool,
    pub full_output_path: Option<String>,
    pub full_output_error: Option<String>,
    /// `!!`：只显示，不进模型上下文。
    pub exclude_from_context: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UserMessage {
    pub content: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssistantMessage {
    pub api: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub content: Vec<ContentBlock>,
    pub usage: Usage,
    pub stop_reason: StopReason,
    pub error_message: Option<String>,
}

impl AssistantMessage {
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                ContentBlock::Thinking { .. } | ContentBlock::ToolCall(_) => None,
            })
            .collect()
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.content.iter().filter_map(|block| match block {
            ContentBlock::Text { .. } | ContentBlock::Thinking { .. } => None,
            ContentBlock::ToolCall(call) => Some(call),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StreamDelta {
    Thinking(String),
    Text(String),
    /// 到这时为止用了多少，一知道就报。断在半路的回复同样计费，只有靠它才知道花了多少。
    Usage(Usage),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContentBlock {
    Text {
        text: String,
        text_signature: Option<String>,
    },
    Thinking {
        thinking: String,
        thinking_signature: Option<String>,
        redacted: bool,
    },
    ToolCall(ToolCall),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopReason {
    Stop,
    ToolUse,
    Length,
    Error,
    Aborted,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub tool_name: String,
    pub content: String,
    pub details: Option<Value>,
    pub is_error: bool,
    /// 工具自己另发过的请求各用了多少，见 [`ToolContext::count`]。
    pub asked: Vec<ReplyUsage>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    pub thought_signature: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

pub const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextUsage {
    pub used_tokens: u64,
    pub context_window: u64,
    pub unknown: bool,
}

impl ContextUsage {
    pub fn new(context_window: u64) -> Self {
        Self {
            used_tokens: 0,
            context_window,
            unknown: false,
        }
    }
}

impl Default for ContextUsage {
    fn default() -> Self {
        Self::new(DEFAULT_CONTEXT_WINDOW)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total_tokens: u64,
}

impl AddAssign<&Usage> for Usage {
    fn add_assign(&mut self, other: &Usage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.total_tokens += other.total_tokens;
    }
}

/// 一条回复用了多少，以及按哪个模型算钱。价格可能按一次请求的大小分档，所以逐条记，不要先加起来。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplyUsage {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
}

impl From<&AssistantMessage> for ReplyUsage {
    fn from(reply: &AssistantMessage) -> Self {
        Self {
            provider: reply.provider.clone(),
            model: reply.model.clone(),
            usage: reply.usage.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CompletionRequest<'a> {
    pub system_prompt: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolDefinition],
    pub temperature: Option<f32>,
    pub thinking_level: ThinkingLevel,
    pub max_output_tokens: Option<u64>,
    /// 属于哪个会话。没有的是只发一次的请求，不会有下一次来用它的缓存。
    pub session_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RetryStrategy {
    All,
    None,
    #[default]
    Partial,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryConfig {
    pub strategy: RetryStrategy,
    pub max_retries: usize,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
    /// Legacy `baseDelayMs` configurations keep exponential backoff; a configured
    /// `intervalSeconds` uses a fixed interval instead.
    pub exponential_backoff: bool,
}

impl RetryConfig {
    pub fn delay_ms(&self, attempt: usize, retry_after_ms: Option<u64>) -> u64 {
        let requested = if self.exponential_backoff {
            let shift = attempt.saturating_sub(1).min(63) as u32;
            self.base_delay_ms
                .saturating_mul(1_u64.checked_shl(shift).unwrap_or(u64::MAX))
        } else {
            self.base_delay_ms
        }
        .max(retry_after_ms.unwrap_or_default());
        requested.min(self.max_delay_ms)
    }
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            strategy: RetryStrategy::Partial,
            max_retries: 3,
            base_delay_ms: 2_000,
            max_delay_ms: 60_000,
            exponential_backoff: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub system_prompt: String,
    /// 拼在插件说明之后，用户可以覆盖前面的约定。
    pub append_system_prompt: Option<String>,
    pub working_dir: PathBuf,
    pub max_tool_rounds: Option<usize>,
    pub temperature: Option<f32>,
    pub thinking_level: ThinkingLevel,
    pub retry: RetryConfig,
    pub compaction: crate::CompactionSettings,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            system_prompt:
                "You are a concise, reliable coding assistant. Use tools when they are useful."
                    .to_owned(),
            append_system_prompt: None,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            max_tool_rounds: None,
            temperature: None,
            thinking_level: ThinkingLevel::default(),
            retry: RetryConfig::default(),
            compaction: crate::CompactionSettings::default(),
        }
    }
}

/// 一次工具调用另发过的请求各用了多少。
pub(crate) type Asked = Arc<Mutex<Vec<ReplyUsage>>>;

#[derive(Clone)]
pub struct ToolContext {
    pub session_id: SessionId,
    pub working_dir: PathBuf,
    /// 在用这个工具的模型。
    pub model: AdapterIdentity,
    cancellation: CancellationToken,
    progress: Arc<dyn Fn(crate::ToolOutput) + Send + Sync>,
    asked: Asked,
}

impl ToolContext {
    pub fn new(session_id: SessionId, working_dir: PathBuf) -> Self {
        Self::with_cancellation(session_id, working_dir, CancellationToken::new())
    }

    /// 带外部取消令牌的上下文；插件测试用它模拟 Esc。
    pub fn with_cancellation(
        session_id: SessionId,
        working_dir: PathBuf,
        cancellation: CancellationToken,
    ) -> Self {
        Self {
            session_id,
            working_dir,
            model: AdapterIdentity::default(),
            cancellation,
            progress: Arc::new(|_| {}),
            asked: Asked::default(),
        }
    }

    pub fn cancellation_token(&self) -> &CancellationToken {
        &self.cancellation
    }

    pub fn report_progress(&self, partial_result: crate::ToolOutput) {
        (self.progress)(partial_result);
    }

    /// 工具自己另发了一次模型请求，用了这么多。记在这次调用的结果里，失败和中断的也算。
    pub fn count(&self, used: ReplyUsage) {
        self.asked.lock().expect("tool bill poisoned").push(used);
    }

    /// 由 Agent 执行时：进度和花费交给谁。
    pub(crate) fn reporting(
        self,
        model: AdapterIdentity,
        progress: impl Fn(crate::ToolOutput) + Send + Sync + 'static,
        asked: Asked,
    ) -> Self {
        Self {
            model,
            progress: Arc::new(progress),
            asked,
            ..self
        }
    }
}

impl fmt::Debug for ToolContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolContext")
            .field("session_id", &self.session_id)
            .field("working_dir", &self.working_dir)
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TurnEndReason {
    Completed,
    ToolRoundLimit,
    Length,
    Error { message: String },
    Interrupted,
}

#[derive(Clone, Debug)]
pub enum AgentEvent {
    QueueUpdated {
        steering: Vec<String>,
        follow_up: Vec<String>,
    },
    RunStarted,
    RunFinished {
        reason: TurnEndReason,
    },
    EntryAppended {
        entry: Entry,
    },
    CompactionStarted {
        reason: crate::CompactionReason,
    },
    CompactionFinished {
        reason: crate::CompactionReason,
        result: Option<crate::CompactionResult>,
        aborted: bool,
        will_retry: bool,
        error_message: Option<String>,
        /// 见 [`crate::CompactionEntry::asked`]；没有做成的也算。
        asked: Vec<ReplyUsage>,
        /// 压缩后还在上下文里的条目；没有压缩成功时为空。
        entries: Vec<Entry>,
    },
    SummarizationRetryScheduled {
        attempt: usize,
        max_attempts: usize,
        delay_ms: u64,
        error_message: String,
    },
    SummarizationRetryStarted {
        reason: crate::CompactionReason,
    },
    SummarizationRetryFinished,
    AssistantStarted,
    RetryStarted {
        attempt: usize,
        max_attempts: usize,
        delay_ms: u64,
        error_message: String,
    },
    RetryFinished {
        success: bool,
        attempt: usize,
        final_error: Option<String>,
    },
    ModelThinking {
        round: usize,
    },
    ThinkingDelta(String),
    TextDelta(String),
    MessageAdded {
        message: Message,
    },
    ToolCallStarted {
        call_id: String,
        name: String,
        arguments: Value,
    },
    ToolCallUpdated {
        call_id: String,
        partial_result: crate::ToolOutput,
    },
    /// 一次调用结束，同一轮的多次调用谁先结束谁先发；结果随后按调用顺序写入会话。
    ToolCallFinished {
        call_id: String,
        /// 将要写入会话的结果。
        message: Message,
        duration_ms: u128,
        cancelled: bool,
    },
    ContextUsageChanged {
        context_usage: ContextUsage,
    },
    /// 一轮要结束时插件在做的事，例如核对目标达成了没有；还没写进会话，每次都是最新的样子。
    /// None 表示做完了，或者放下了。
    Checking(Option<CustomMessage>),
    TurnFinished {
        reason: TurnEndReason,
        usage: Usage,
        rounds: usize,
    },
}

impl AgentEvent {
    /// 发生这件事时，模型的哪些回复要计费。
    pub fn replies(&self) -> Vec<ReplyUsage> {
        match self {
            Self::MessageAdded {
                message: Message::Assistant(reply),
            } => vec![reply.into()],
            Self::MessageAdded {
                message: Message::ToolResult(result) | Message::ToolResultWithImages { result, .. },
            } => result.asked.clone(),
            Self::CompactionFinished { asked, .. } => asked.clone(),
            Self::EntryAppended { entry } => match &entry.payload {
                EntryPayload::SessionInfo { asked, .. } => asked.clone(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod thinking_tests {
    use super::*;

    #[test]
    fn thinking_levels_parse_clamp_and_hide_mapped_levels() {
        let settings = ThinkingSettings {
            reasoning: true,
            level_map: BTreeMap::from([
                (ThinkingLevel::Minimal, None),
                (ThinkingLevel::XHigh, Some("extended".into())),
            ]),
            ..ThinkingSettings::default()
        };
        assert_eq!(
            settings.supported_levels(),
            [
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::XHigh,
            ]
        );
        assert_eq!(settings.clamp(ThinkingLevel::Minimal), ThinkingLevel::Off);
        assert_eq!("max".parse::<ThinkingLevel>().unwrap(), ThinkingLevel::Max);
        assert!("urgent".parse::<ThinkingLevel>().is_err());
        assert_eq!(
            ThinkingSettings::default().supported_levels(),
            [ThinkingLevel::Off]
        );
    }
}

/// 一轮的结果。`usage` 和 `rounds` 是整轮的合计，含插话之前和压缩之前的部分；
/// `usage` 也含没用上的回复和工具另发的请求，不含压缩自己的请求。
#[derive(Clone, Debug)]
pub struct TurnResult {
    pub response: String,
    pub usage: Usage,
    /// 请求了几次模型，失败后重发的只算一次。
    pub rounds: usize,
    pub end_reason: TurnEndReason,
}
