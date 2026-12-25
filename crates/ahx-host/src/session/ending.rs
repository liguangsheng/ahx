//! 一轮结束时在会话末尾记下怎么结束的、什么时候；主会话和子代理的写法相同。

use ahx_core::{Agent, Entry, TurnEndReason, TurnResult, now_unix_ms};
use std::time::Duration;

/// 一轮的结局，记在会话里的写法。
pub const DONE: &str = "Done";
pub const CANCELLED: &str = "Cancelled";
pub const FAILED: &str = "Failed";
/// 用户单独停掉的子代理；退出和换会话时停下的记作 [`CANCELLED`]。
pub const STOPPED: &str = "Stopped";
/// 子代理的最后一条回复被截断，或者到了工具轮数上限。主会话没做完也记作 [`DONE`]，
/// 用户自己看得见；派活的一方只看得到报告，要分清楚。
pub(crate) const TRUNCATED: &str = "Truncated";
pub(crate) const ROUND_LIMIT: &str = "Round limit";

pub fn record_ending(agent: &mut Agent, result: &TurnResult, took: Duration) -> Entry {
    let outcome = match &result.end_reason {
        TurnEndReason::Completed | TurnEndReason::ToolRoundLimit | TurnEndReason::Length => DONE,
        TurnEndReason::Interrupted => CANCELLED,
        TurnEndReason::Error { .. } => FAILED,
    };
    record(agent, outcome, result, took)
}

pub(crate) fn record(
    agent: &mut Agent,
    outcome: &str,
    result: &TurnResult,
    took: Duration,
) -> Entry {
    agent.record_turn_status(
        outcome.into(),
        local_timestamp(),
        took.as_millis() as u64,
        result.usage.total_tokens,
        result.rounds,
    )
}

/// 现在的本地时间，写法见 [`local_timestamp_at`]。
pub fn local_timestamp() -> String {
    local_timestamp_at(now_unix_ms())
}

/// 例如 `2026-12-23 11:52:49 +08:00`。
pub fn local_timestamp_at(unix_ms: u64) -> String {
    local_time(
        unix_ms,
        "[year]-[month]-[day] [hour]:[minute]:[second] [offset_hour sign:mandatory]:[offset_minute]",
    )
}

/// 一个时刻的本地时间。
pub(crate) fn local_time(unix_ms: u64, format: &str) -> String {
    let format = time::format_description::parse_borrowed::<3>(format);
    let format = format.expect("valid timestamp format");
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let at = time::OffsetDateTime::UNIX_EPOCH + Duration::from_millis(unix_ms);
    at.to_offset(offset)
        .format(&format)
        .unwrap_or_else(|_| "unknown time".to_owned())
}
