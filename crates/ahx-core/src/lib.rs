mod agent;
pub mod compaction;
mod context;
mod model;
mod plugin;
mod queue;
mod retry;
mod types;

pub use agent::{Agent, EntryLog, Stop, Unanswered};
pub use async_trait::async_trait;
pub use compaction::{
    CompactionEntry, CompactionPreparation, CompactionReason, CompactionResult, CompactionSettings,
    format_file_operations, is_context_overflow, prepare_compaction, serialize_conversation,
    should_compact, summary_prompt,
};
pub use context::{
    Branch, bash_execution_text, compaction_summary_text, context_start, context_usage,
    estimate_context_tokens, estimate_entries_tokens, project_context, project_entries,
    transform_messages,
};
pub use model::{AdapterIdentity, DeltaSink, Model, ModelError, RetryInfo, TextSink, ask_aside};
pub use plugin::{
    Boundary, History, Plugin, PluginManifest, Plugins, RegistryError, Stopping, Tool, ToolError,
    ToolOutput, ToolPrompt, ToolRegistry,
};
pub use queue::{AgentQueue, ChosenModel, Naming, QueueSnapshot, Receipt};
pub use tokio_util::sync::CancellationToken;
pub use types::{
    AgentConfig, AgentEvent, AssistantMessage, BashExecutionMessage, CompletionRequest,
    ContentBlock, ContextUsage, CustomMessage, DEFAULT_CONTEXT_WINDOW, Entry, EntryPayload,
    ImageContent, Message, ReplyUsage, RetryConfig, RetryStrategy, SessionId, StopReason,
    StreamDelta, SystemMessage, ThinkingFormat, ThinkingLevel, ThinkingSettings, ToolCall,
    ToolContext, ToolDefinition, ToolResultMessage, TurnEndReason, TurnResult, Usage, UserMessage,
    new_entry_id, now_iso8601, now_unix_ms,
};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
