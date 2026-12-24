mod overflow;
mod prepare;
mod prompts;
mod request;
mod summary;

use serde_json::Value;
use thiserror::Error;

pub use overflow::is_context_overflow;
pub(crate) use overflow::is_overflow_error;
pub use prepare::prepare_compaction;
pub use prompts::SUMMARIZATION_SYSTEM_PROMPT;
pub(crate) use request::{SummaryOptions, summarize as summarize_request};
pub use summary::{format_file_operations, serialize_conversation, summary_prompt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompactionSettings {
    pub enabled: bool,
    pub reserve_tokens: u64,
    pub keep_recent_tokens: u64,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            reserve_tokens: 16_384,
            keep_recent_tokens: 20_000,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompactionReason {
    Manual,
    Threshold,
    Overflow,
}

impl CompactionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Threshold => "threshold",
            Self::Overflow => "overflow",
        }
    }
}

impl std::str::FromStr for CompactionReason {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        [Self::Manual, Self::Threshold, Self::Overflow]
            .into_iter()
            .find(|reason| reason.as_str() == value)
            .ok_or_else(|| format!("unknown compaction reason '{value}'"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompactionEntry {
    pub summary: String,
    pub first_kept_entry_id: String,
    pub tokens_before: u64,
    /// 为写摘要收到的每条回复，没用上的也在：它们同样计费。
    pub asked: Vec<crate::ReplyUsage>,
    pub details: Option<Value>,
    pub from_hook: Option<bool>,
    pub system_message: Option<crate::SystemMessage>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompactionResult {
    pub summary: String,
    pub first_kept_entry_id: String,
    pub tokens_before: u64,
    pub estimated_tokens_after: u64,
    pub details: Value,
}

/// 压缩没有完成的三种情况；只有 `Failed` 记入会话。
#[derive(Debug, Error)]
pub(crate) enum CompactionError {
    /// 没有可压缩的内容，没有发出摘要请求。
    #[error("{0}")]
    NothingToCompact(&'static str),
    #[error("Compaction cancelled")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct CompactionPreparation {
    pub first_kept_entry_id: String,
    pub messages_to_summarize: Vec<crate::Message>,
    pub turn_prefix_messages: Vec<crate::Message>,
    pub is_split_turn: bool,
    pub tokens_before: u64,
    pub previous_summary: Option<String>,
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
}

pub fn should_compact(tokens: u64, window: u64, settings: CompactionSettings) -> bool {
    settings.enabled
        && window > 0
        && i128::from(tokens) > i128::from(window) - i128::from(settings.reserve_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_threshold_matches_pi_strict_boundary() {
        let settings = CompactionSettings {
            enabled: true,
            reserve_tokens: 10,
            keep_recent_tokens: 5,
        };
        assert!(!should_compact(90, 100, settings));
        assert!(should_compact(91, 100, settings));
        assert!(!should_compact(
            1_000,
            100,
            CompactionSettings {
                enabled: false,
                ..settings
            }
        ));
    }
}
