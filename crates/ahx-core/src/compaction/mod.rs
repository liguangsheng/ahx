mod overflow;
mod prepare;
mod prompts;
mod request;
mod summary;

use serde_json::Value;

pub use overflow::is_context_overflow;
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

#[derive(Clone, Debug, PartialEq)]
pub struct CompactionEntry {
    pub summary: String,
    pub first_kept_entry_id: String,
    pub tokens_before: u64,
    pub usage: Option<crate::Usage>,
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
    pub usage: crate::Usage,
    pub details: Value,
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
