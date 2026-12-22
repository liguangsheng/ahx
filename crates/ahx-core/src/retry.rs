//! 模型调用失败后的重试判断；主循环和压缩摘要共用。

use crate::{
    AssistantMessage, CancellationToken, ModelError, RetryConfig, RetryStrategy, StopReason,
    compaction::is_overflow_error, model::is_transient_error,
};
use std::time::Duration;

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
}

impl RetrySchedule {
    pub(crate) fn new(config: &RetryConfig) -> Self {
        Self {
            config: config.clone(),
            attempt: 0,
        }
    }

    /// 已安排的重试次数，不含首次请求。
    pub(crate) fn attempt(&self) -> usize {
        self.attempt
    }

    pub(crate) fn max_attempts(&self) -> usize {
        self.config.max_retries
    }

    /// 安排下一次重试并返回等待的毫秒数；`None` 表示不再重试。
    pub(crate) fn next_delay_ms(&mut self, failure: &CallFailure) -> Option<u64> {
        if self.attempt >= self.config.max_retries {
            return None;
        }
        let retry_after_ms = match (self.config.strategy, &failure.kind) {
            (RetryStrategy::None, _) | (_, FailureKind::Overflow) => return None,
            (_, FailureKind::Transient { retry_after_ms }) => *retry_after_ms,
            (RetryStrategy::All, FailureKind::Permanent) => None,
            (RetryStrategy::Partial, FailureKind::Permanent) => return None,
        };
        self.attempt += 1;
        Some(self.config.delay_ms(self.attempt, retry_after_ms))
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
        std::iter::from_fn(|| schedule.next_delay_ms(failure)).collect()
    }

    fn transient() -> CallFailure {
        CallFailure::from_error(&ModelError::RetryableApi {
            message: "HTTP 503: busy".into(),
            status: Some(503),
            retry_after_ms: Some(50),
        })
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
}
