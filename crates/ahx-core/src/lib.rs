mod agent;
mod model;
mod plugin;
mod types;

pub use agent::{Agent, AgentError};
pub use async_trait::async_trait;
pub use model::{Model, ModelError, TextSink};
pub use plugin::{
    Plugin, PluginManifest, RegistryError, Tool, ToolError, ToolOutput, ToolRegistry,
};
pub use types::{
    AgentConfig, AgentEvent, ChatMessage, CompletionRequest, CompletionResponse, Role, SessionId,
    ToolCall, ToolContext, ToolDefinition, TurnResult, Usage,
};
