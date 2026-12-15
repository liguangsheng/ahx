use serde_json::Value;
use std::path::PathBuf;
use uuid::Uuid;

pub type SessionId = Uuid;

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    User(UserMessage),
    Assistant(AssistantMessage),
    ToolResult(ToolResultMessage),
}

#[derive(Clone, Debug, PartialEq)]
pub struct UserMessage {
    pub content: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssistantMessage {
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
                ContentBlock::Text { text } => Some(text.as_str()),
                ContentBlock::ToolCall(_) => None,
            })
            .collect()
    }

    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.content.iter().filter_map(|block| match block {
            ContentBlock::Text { .. } => None,
            ContentBlock::ToolCall(call) => Some(call),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ContentBlock {
    Text { text: String },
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
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub total_tokens: u64,
}

#[derive(Clone, Debug)]
pub struct CompletionRequest<'a> {
    pub system_prompt: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolDefinition],
    pub temperature: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryConfig {
    pub enabled: bool,
    pub max_retries: usize,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_retries: 3,
            base_delay_ms: 2_000,
            max_delay_ms: 60_000,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub system_prompt: String,
    /// 拼在插件说明之后，用户可以覆盖前面的约定。
    pub append_system_prompt: Option<String>,
    pub working_dir: PathBuf,
    pub max_tool_rounds: usize,
    pub temperature: Option<f32>,
    pub retry: RetryConfig,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            system_prompt:
                "You are a concise, reliable coding assistant. Use tools when they are useful."
                    .to_owned(),
            append_system_prompt: None,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            max_tool_rounds: 8,
            temperature: None,
            retry: RetryConfig::default(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ToolContext {
    pub session_id: SessionId,
    pub working_dir: PathBuf,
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
    TextDelta(String),
    MessageAdded {
        message: Message,
    },
    ToolCallStarted {
        call_id: String,
        name: String,
        arguments: Value,
    },
    ToolCallFinished {
        call_id: String,
        duration_ms: u128,
        cancelled: bool,
    },
    TurnFinished {
        reason: TurnEndReason,
        usage: Usage,
        rounds: usize,
    },
}

#[derive(Clone, Debug)]
pub struct TurnResult {
    pub response: String,
    pub usage: Usage,
    pub rounds: usize,
    pub end_reason: TurnEndReason,
}
