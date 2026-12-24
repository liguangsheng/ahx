//! 模型调用失败后的重试判断；主循环和压缩摘要共用。

use crate::{
    AssistantMessage, CancellationToken, ModelError, RetryConfig, RetryStrategy, StopReason,
    compaction::is_overflow_error, model::is_transient_error,
};
use regex::Regex;
use std::{sync::LazyLock, time::Duration};

/// 模型拒绝回答时最多重发这么多次，不管设置里写多少：拒绝多半也计费。
/// 真实记录里，重发后肯回答的 232 段中有 229 段在 10 次以内；一直不肯的，有一段重发了三千多次。
const MAX_REFUSALS: usize = 10;

/// 拒绝回答的错误文本。各家的说明措辞不定，主要认错误码和停下的原因。
static REFUSAL: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        // Anthropic 的 stop_reason，适配器写在说明前面。
        r"\brefusal\b",
        // OpenAI 和各种网关，例如 content_filter、content-blocked、content_policy_violation。
        r"content[_-](?:filter|blocked|policy)",
        r"censorship_blocked",
        r"cyber_policy",
        // 网关把错误码丢了时，例如 your prompt was flagged as potentially violating our usage policy。
        r"\bwas flagged (?:as|for)\b",
        // Google 的 finishReason 和 blockReason。
        r"(?:stopped with|prompt blocked): (?:IMAGE_)?(?:SAFETY|BLOCKLIST|PROHIBITED_CONTENT|SPII|RECITATION|MODEL_ARMOR)",
    ];
    Regex::new(&format!("(?i){}", patterns.join("|"))).expect("refusal pattern")
});

/// 模型或者它前面的审核拒绝回答。
pub(crate) fn is_refusal(error: &str) -> bool {
    REFUSAL.is_match(error)
}

/// 一次失败的模型调用。重试判断只接受它，成功的回复因此不会被重发。
pub(crate) struct CallFailure {
    message: String,
    kind: FailureKind,
}

enum FailureKind {
    /// 网络、限流、服务端繁忙等，重发可能成功。
    Transient { retry_after_ms: Option<u64> },
    /// 上下文超出模型窗口。原样重发必然再失败，只能先压缩。
    Overflow,
    /// 鉴权、参数、额度等其余错误。
    Permanent,
}

impl CallFailure {
    /// 适配器返回了错误。
    pub(crate) fn from_error(error: &ModelError) -> Self {
        let transient = error.retry_info().map(|info| FailureKind::Transient {
            retry_after_ms: info.retry_after_ms,
        });
        Self::classify(error.to_string(), transient)
    }

    /// 适配器返回了回复，但回复标记为出错；成功的回复得到 `None`。
    pub(crate) fn from_reply(reply: &AssistantMessage) -> Option<Self> {
        if reply.stop_reason != StopReason::Error {
            return None;
        }
        let message = reply
            .error_message
            .clone()
            .unwrap_or_else(|| "assistant message stopped with an error".into());
        let transient = is_transient_error(&message).then_some(FailureKind::Transient {
            retry_after_ms: None,
        });
        Some(Self::classify(message, transient))
    }

    /// 错误文本看不出溢出，但用量表明输入已占满窗口，例如空回复。
    pub(crate) fn overflow(message: String) -> Self {
        Self {
            message,
            kind: FailureKind::Overflow,
        }
    }

    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn is_overflow(&self) -> bool {
        matches!(self.kind, FailureKind::Overflow)
    }

    fn classify(message: String, transient: Option<FailureKind>) -> Self {
        let kind = if is_overflow_error(&message) {
            FailureKind::Overflow
        } else {
            transient.unwrap_or(FailureKind::Permanent)
        };
        Self { message, kind }
    }
}

/// 同一个请求的重试进度。
pub(crate) struct RetrySchedule {
    config: RetryConfig,
    attempt: usize,
    /// 其中因为拒绝回答而重发的。
    refusals: usize,
}

/// 安排好的下一次重试。
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Retry {
    /// 第几次，最多几次；拒绝回答的另外数。
    pub(crate) attempt: usize,
    pub(crate) max_attempts: usize,
    pub(crate) delay_ms: u64,
}

impl RetrySchedule {
    pub(crate) fn new(config: &RetryConfig) -> Self {
        Self {
            config: config.clone(),
            attempt: 0,
            refusals: 0,
        }
    }

    /// 已安排的重试次数，不含首次请求。
    pub(crate) fn attempt(&self) -> usize {
        self.attempt
    }

    /// 安排下一次重试；`None` 表示不再重试。
    pub(crate) fn next(&mut self, failure: &CallFailure) -> Option<Retry> {
        let max_retries = self.config.max_retries;
        let refused = is_refusal(&failure.message);
        if self.attempt >= max_retries || refused && self.refusals >= MAX_REFUSALS {
            return None;
        }
        let retry_after_ms = match (self.config.strategy, &failure.kind) {
            (RetryStrategy::None, _) | (_, FailureKind::Overflow) => return None,
            (_, FailureKind::Transient { retry_after_ms }) => *retry_after_ms,
            (RetryStrategy::All, FailureKind::Permanent) => None,
            (RetryStrategy::Partial, FailureKind::Permanent) => return None,
        };
        self.attempt += 1;
        self.refusals += usize::from(refused);
        let (attempt, max_attempts) = if refused {
            (self.refusals, MAX_REFUSALS.min(max_retries))
        } else {
            (self.attempt, max_retries)
        };
        Some(Retry {
            attempt,
            max_attempts,
            delay_ms: self.config.delay_ms(self.attempt, retry_after_ms),
        })
    }
}

/// 等待重试间隔；等待期间被取消时返回 `false`。
pub(crate) async fn wait(delay_ms: u64, cancellation: &CancellationToken) -> bool {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => false,
        _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delays(strategy: RetryStrategy, failure: &CallFailure) -> Vec<u64> {
        let mut schedule = RetrySchedule::new(&RetryConfig {
            strategy,
            max_retries: 2,
            base_delay_ms: 10,
            max_delay_ms: 1_000,
            exponential_backoff: false,
        });
        std::iter::from_fn(|| Some(schedule.next(failure)?.delay_ms)).collect()
    }

    fn transient() -> CallFailure {
        CallFailure::from_error(&ModelError::RetryableApi {
            message: "HTTP 503: busy".into(),
            status: Some(503),
            retry_after_ms: Some(50),
        })
    }

    /// 没有状态码的当作可以重发；说明里看得出不该的除外。
    #[test]
    fn an_error_without_a_status_can_be_retried() {
        let partial = |message: &str| {
            let error = ModelError::Api(message.into()).without_status();
            delays(RetryStrategy::Partial, &CallFailure::from_error(&error))
        };
        assert_eq!(partial("all 3 attempt(s) failed"), [10, 10]);
        for permanent in [
            "insufficient_quota: pay first",
            "prompt is too long: 9 tokens > 8 maximum",
            "blocked: cyber_policy",
        ] {
            assert!(partial(permanent).is_empty(), "{permanent}");
        }
    }

    /// 流里的错误只能看文字：说明、错误码和类型，有一处看得出是一时的就重发。
    #[test]
    fn an_error_in_the_stream_is_judged_by_its_text() {
        let partial = |message: &str, details: &str| {
            let error = ModelError::in_stream(message.into(), details);
            delays(RetryStrategy::Partial, &CallFailure::from_error(&error))
        };
        for (message, details) in [
            ("Unable to complete this", r#"{"type":"api_error"}"#),
            ("Request took too long", r#"{"type":"timeout_error"}"#),
            ("Please slow down", r#"{"type":"rate_limit_error"}"#),
            ("server_error: Sorry about that!", ""),
            ("litellm.InternalServerError: boom", ""),
            ("bad response status code 502", ""),
            ("Provider returned error", r#"{"code":502}"#),
            ("Upstream response stream timed out", ""),
            ("do request failed", r#"{"type":"upstream_error"}"#),
            ("gateway_queue_full: Too many pending requests", ""),
        ] {
            assert_eq!(partial(message, details), [10, 10], "{message} {details}");
        }
        for (message, details) in [
            ("insufficient_quota: upstream timed out", ""),
            ("billing: upstream timeout", ""),
            ("usage limit reached after timeout", ""),
            (
                "Try again after a timeout",
                r#"{"code":"subscription_sharing_usage_limit_exceeded"}"#,
            ),
            ("input exceeds the context window after timeout", ""),
            ("blocked: cyber_policy", r#"{"type":"api_error"}"#),
            ("invalid_api_key", ""),
            ("bad tools", r#"{"type":"invalid_request_error"}"#),
            ("sensitive words detected", r#"{"type":"new_api_error"}"#),
            ("unknown parameter (request id: 20261224502a)", ""),
        ] {
            assert!(partial(message, details).is_empty(), "{message} {details}");
        }
    }

    #[test]
    fn strategy_decides_which_failures_are_retried() {
        let permanent = CallFailure::from_error(&ModelError::Api("HTTP 401: denied".into()));
        for (strategy, on_transient, on_permanent) in [
            (RetryStrategy::All, vec![50, 50], vec![10, 10]),
            (RetryStrategy::Partial, vec![50, 50], vec![]),
            (RetryStrategy::None, vec![], vec![]),
        ] {
            assert_eq!(delays(strategy, &transient()), on_transient, "{strategy:?}");
            assert_eq!(delays(strategy, &permanent), on_permanent, "{strategy:?}");
        }
    }

    #[test]
    fn context_overflow_is_never_retried() {
        let text = "HTTP 400: Your input exceeds the context window of this model";
        let mut reply = AssistantMessage {
            api: None,
            provider: None,
            model: None,
            content: Vec::new(),
            usage: Default::default(),
            stop_reason: StopReason::Error,
            error_message: Some(text.into()),
        };
        for failure in [
            CallFailure::from_error(&ModelError::Api(text.into())),
            CallFailure::from_reply(&reply).unwrap(),
            CallFailure::overflow("expected an assistant reply or tool call".into()),
        ] {
            assert!(failure.is_overflow());
            assert!(delays(RetryStrategy::All, &failure).is_empty());
        }

        reply.stop_reason = StopReason::Stop;
        assert!(CallFailure::from_reply(&reply).is_none());
    }

    /// 各家的原文，来自真实记录和适配器写下的文本。
    #[test]
    fn refusals_are_told_apart_from_other_failures() {
        for text in [
            "refusal: The model refused to complete the request",
            "refusal (cyber): This request triggered restrictions on violative cyber content.",
            "HTTP 400 content_blocked: 请不要尝试破甲/越狱",
            "HTTP 400: content-blocked (request id: 1)",
            "censorship_blocked: The content you provided or machine outputted is blocked.",
            "cyber_policy: 站点出错了，请稍后重试",
            "Invalid prompt: your prompt was flagged as potentially violating our usage policy.",
            "HTTP 502: all 3 attempt(s) failed: This content was flagged for possible cybersecurity risk.",
            "incomplete reply: content_filter",
            "Response incomplete: content_filter",
            "HTTP 400 content_policy_violation: Your request was rejected",
            "Provider stopped with: SAFETY",
            "Provider stopped with: IMAGE_PROHIBITED_CONTENT",
            "Google prompt blocked: PROHIBITED_CONTENT",
        ] {
            assert!(is_refusal(text), "{text}");
        }
        for text in [
            "Connection error.: AggregateError (ECONNREFUSED)",
            "HTTP 521: the connection was refused",
            "Provider stopped with: MALFORMED_RESPONSE",
            "Stream ended without finish_reason",
            "HTTP 401: Invalid API key",
            "Unhandled stop reason: model_context_window_exceeded",
        ] {
            assert!(!is_refusal(text), "{text}");
        }
    }

    /// 拒绝的另外数，和别的失败混在一起也不多给；别的失败照设置的次数。
    #[test]
    fn refusals_are_retried_ten_times_at_most() {
        let schedule = |max_retries: usize| {
            RetrySchedule::new(&RetryConfig {
                strategy: RetryStrategy::All,
                max_retries,
                base_delay_ms: 0,
                ..RetryConfig::default()
            })
        };
        let refusal = CallFailure::from_error(&ModelError::Api("refusal: no".into()));
        let counted = |retry: Option<Retry>| retry.map(|retry| (retry.attempt, retry.max_attempts));

        let mut retries = schedule(100);
        for attempt in 1..=10 {
            assert_eq!(
                counted(retries.next(&transient())),
                Some((attempt * 2 - 1, 100))
            );
            assert_eq!(counted(retries.next(&refusal)), Some((attempt, 10)));
        }
        assert_eq!(retries.next(&refusal), None);
        assert_eq!(counted(retries.next(&transient())), Some((21, 100)));

        let mut retries = schedule(3);
        assert_eq!(counted(retries.next(&refusal)), Some((1, 3)));
        assert_eq!(counted(retries.next(&transient())), Some((2, 3)));
        assert_eq!(counted(retries.next(&refusal)), Some((2, 3)));
        assert_eq!(retries.next(&refusal), None);
    }
}
