use crate::{AssistantMessage, StopReason};
use regex::Regex;
use std::sync::LazyLock;

static OVERFLOW: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"prompt (?:is )?too long",
        r"prompt exceeds max length",
        r"(?:^|[^a-z0-9_])request_too_large(?:$|[^a-z0-9_])",
        r"decoded body exceeds \d+ bytes",
        r"input is too long for requested model",
        r"exceeds the context window",
        r"exceeds (?:the )?(?:model'?s )?maximum context length(?: of [\d,]+ tokens?|\s*\([\d,]+\))",
        r"context window exceeded",
        r"input token count.*exceeds the maximum",
        r"maximum prompt length is \d+",
        r"reduce the length of the messages",
        r"maximum context length is \d+ tokens",
        r"exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?",
        r"input \(\d+ tokens\) is longer than the model'?s context length \(\d+ tokens\)",
        r"exceeds the limit of \d+",
        r"exceeds the available context size",
        r"greater than the context length",
        r"context window exceeds limit",
        r"exceeded model token limit",
        r"too large for model with \d+ maximum context length",
        r"prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?",
        r"model_context_window_exceeded",
        r"prompt too long; exceeded (?:max )?context length",
        r"range of input length should be",
        r"context[_ ]length[_ ]exceeded",
        r"too many tokens",
        r"token limit exceeded",
        r"^(?:[\w -]+ API error \(413\):|413(?:\s|:|$))",
        // 有的网关限制一个会话里模型回复多少轮，压缩之后才放行。Pi 没有这一条。
        r"session_turn_limit_exceeded",
    ].into_iter().map(|pattern| Regex::new(&format!("(?i){pattern}")).expect("Pi overflow pattern")).collect()
});

/// 只看错误文本；成功回复是否溢出要结合用量，见 `is_context_overflow`。
pub(crate) fn is_overflow_error(error: &str) -> bool {
    let error = error
        .strip_prefix("model API error: ")
        .or_else(|| error.strip_prefix("model request failed: "))
        .or_else(|| error.strip_prefix("model returned an invalid response: "))
        .unwrap_or(error);
    let error = error.strip_prefix("HTTP ").unwrap_or(error);
    let lower = error.to_ascii_lowercase();
    let excluded = lower.starts_with("throttling error:")
        || lower.starts_with("service unavailable:")
        || lower.contains("rate limit")
        || lower.contains("too many requests");
    !excluded && OVERFLOW.iter().any(|pattern| pattern.is_match(error))
}

pub fn is_context_overflow(message: &AssistantMessage, context_window: u64) -> bool {
    if message.stop_reason == StopReason::Error
        && message
            .error_message
            .as_deref()
            .is_some_and(is_overflow_error)
    {
        return true;
    }
    if context_window > 0 {
        let input_tokens = message.usage.input.saturating_add(message.usage.cache_read);
        if message.stop_reason == StopReason::Stop && input_tokens > context_window {
            return true;
        }
        if message.stop_reason == StopReason::Length
            && message.usage.output == 0
            && u128::from(input_tokens) * 100 >= u128::from(context_window) * 99
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Usage;

    fn message(
        stop_reason: StopReason,
        error_message: Option<&str>,
        input: u64,
        output: u64,
    ) -> AssistantMessage {
        AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: Vec::new(),
            usage: Usage {
                cache_read: 0,
                cache_write: 0,

                input,
                output,
                total_tokens: input + output,
            },
            stop_reason,
            error_message: error_message.map(str::to_owned),
        }
    }

    #[test]
    fn overflow_patterns_exclude_rate_limits() {
        assert!(is_context_overflow(
            &message(
                StopReason::Error,
                Some("model API error: Your input exceeds the context window of this model"),
                0,
                0
            ),
            100
        ));
        assert!(is_context_overflow(
            &message(
                StopReason::Error,
                Some("model API error: 413 {\"error\":\"request_too_large\"}"),
                0,
                0
            ),
            100
        ));
        assert!(!is_context_overflow(
            &message(
                StopReason::Error,
                Some("model API error: rate limit: too many tokens"),
                0,
                0
            ),
            100
        ));
    }

    #[test]
    fn matches_http_413_with_transport_prefix() {
        assert!(is_context_overflow(
            &message(
                StopReason::Error,
                Some("model API error: HTTP 413: Request too large"),
                0,
                0
            ),
            128_000,
        ));
    }

    /// 压缩才能解决的，不只是太长。
    #[test]
    fn a_session_turn_limit_counts_as_overflow() {
        let text = "model API error: HTTP 400 session_turn_limit_exceeded: 当前会话模型已回复 100 轮，达到上限。";
        let refused = message(StopReason::Error, Some(text), 0, 0);
        assert!(is_context_overflow(&refused, 100));
    }

    #[test]
    fn detects_silent_and_length_overflow() {
        assert!(is_context_overflow(
            &message(StopReason::Stop, None, 101, 2),
            100
        ));
        assert!(is_context_overflow(
            &message(StopReason::Length, None, 99, 0),
            100
        ));
        assert!(!is_context_overflow(
            &message(StopReason::Length, None, 98, 0),
            100
        ));
        let mut cached = message(StopReason::Stop, None, 95, 2);
        cached.usage.cache_read = 6;
        assert!(is_context_overflow(&cached, 100));
    }
}
