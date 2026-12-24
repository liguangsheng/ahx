use crate::retry::is_refusal;
use crate::types::{
    AssistantMessage, CompletionRequest, DEFAULT_CONTEXT_WINDOW, ReplyUsage, StreamDelta,
    ThinkingSettings, Usage,
};
use async_trait::async_trait;
use regex::Regex;
use std::sync::LazyLock;
use thiserror::Error;

/// 重发可能成功的错误文本。取自 Pi 的 `retry.js`，另加网关的几种。
static TRANSIENT: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        r"overloaded",
        r"server_busy",
        r"rate.?limit",
        r"too many requests",
        // 状态码要单独成词，夹在请求编号里的不算。
        r"(?:^|[^a-z0-9])(?:429|500|502|503|504|520|524|525|529)(?:$|[^a-z0-9])",
        r"(?:service|temporarily).?unavailable",
        r"server.?error",
        r"internal.?error",
        r"network.?error",
        // Anthropic 的服务端故障，网关也照着用。
        r#""type"\s*:\s*"api_error""#,
        // 网关的上游失败了，或者它排队已满；重发时会换到别的账号。
        r"upstream",
        r"gateway_queue_full",
        r"connection",
        r"socket",
        r"terminated",
        r"timed? ?out",
        r"stream ended",
        r"fetch failed",
    ];
    Regex::new(&format!("(?i){}", patterns.join("|"))).expect("transient pattern")
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryInfo {
    pub retry_after_ms: Option<u64>,
}

#[derive(Debug, Error)]
pub enum ModelError {
    #[error("model request failed: {0}")]
    Request(String),
    #[error("model request failed: {message}")]
    RetryableRequest {
        message: String,
        retry_after_ms: Option<u64>,
    },
    #[error("model returned an invalid response: {0}")]
    Response(String),
    #[error("model response failed: {message}")]
    RetryableResponse {
        message: String,
        retry_after_ms: Option<u64>,
    },
    #[error("model API error: {0}")]
    Api(String),
    #[error("model API error: {message}")]
    RetryableApi {
        message: String,
        status: Option<u16>,
        retry_after_ms: Option<u64>,
    },
}

impl ModelError {
    pub fn retry_info(&self) -> Option<RetryInfo> {
        match self {
            Self::RetryableRequest { retry_after_ms, .. }
            | Self::RetryableResponse { retry_after_ms, .. }
            | Self::RetryableApi { retry_after_ms, .. } => Some(RetryInfo {
                retry_after_ms: *retry_after_ms,
            }),
            Self::Request(_) | Self::Response(_) | Self::Api(_) => None,
        }
    }

    /// 服务端按格式写在流里的错误。没有状态码，看文字里有没有写明是一时的；
    /// `details` 是说明以外的部分，例如 `{"type":"api_error"}`。
    pub fn in_stream(message: String, details: &str) -> Self {
        if is_refusal(&message) || !is_transient_error(&format!("{message} {details}")) {
            return Self::Api(message);
        }
        Self::RetryableApi {
            message,
            status: None,
            retry_after_ms: None,
        }
    }

    /// 只有说明、没有状态码的错误，例如网关写在流里的，看不出该不该重发：当作可以，
    /// 和流断了一样。说明里看得出不该的除外：额度用完了，或者模型拒绝回答。
    pub fn without_status(self) -> Self {
        match self {
            Self::Api(message) if !is_quota_error(&message) && !is_refusal(&message) => {
                Self::RetryableApi {
                    message,
                    status: None,
                    retry_after_ms: None,
                }
            }
            error => error,
        }
    }
}

fn is_quota_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "insufficient_quota",
        "quota exceeded",
        "billing",
        "out of budget",
        "usage limit",
        "usage_limit",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

pub(crate) fn is_transient_error(error: &str) -> bool {
    !is_quota_error(error) && TRANSIENT.is_match(error)
}

pub type TextSink<'a> = dyn FnMut(&str) + Send + 'a;
pub type DeltaSink<'a> = dyn FnMut(StreamDelta) + Send + 'a;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AdapterIdentity {
    pub api: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// 适配器没写明回复来自哪个模型时补上。
pub(crate) fn stamp(reply: &mut AssistantMessage, model: &dyn Model) {
    if reply.api.is_none() {
        reply.api = model.api().map(str::to_owned);
    }
    if reply.provider.is_none() {
        reply.provider = model.provider().map(str::to_owned);
    }
    if reply.model.is_none() {
        reply.model = model.model_id().map(str::to_owned);
    }
}

/// 发一次不进对话的请求，例如写摘要。用掉的都告诉 `count`：做完了、出错了，还是没等到结果就放下。
pub async fn ask_aside(
    model: &dyn Model,
    request: CompletionRequest<'_>,
    count: impl FnMut(ReplyUsage) + Send,
) -> Result<AssistantMessage, ModelError> {
    let mut bill = Bill {
        used: ReplyUsage {
            provider: model.provider().map(str::to_owned),
            model: model.model_id().map(str::to_owned),
            usage: Usage::default(),
        },
        count,
    };
    let mut on_delta = |delta: StreamDelta| {
        if let StreamDelta::Usage(usage) = delta {
            bill.used.usage = usage;
        }
    };
    let mut reply = model.complete_with_deltas(request, &mut on_delta).await?;
    stamp(&mut reply, model);
    bill.used = ReplyUsage::from(&reply);
    Ok(reply)
}

/// 一次请求的账，丢掉时交给 `count`。没有用量的不交，例如没连上，或者网关给了空回复。
struct Bill<F: FnMut(ReplyUsage)> {
    used: ReplyUsage,
    count: F,
}

impl<F: FnMut(ReplyUsage)> Drop for Bill<F> {
    fn drop(&mut self) {
        if self.used.usage != Usage::default() {
            (self.count)(std::mem::take(&mut self.used));
        }
    }
}

#[async_trait]
pub trait Model: Send + Sync {
    fn name(&self) -> &str;

    fn api(&self) -> Option<&str> {
        None
    }

    fn provider(&self) -> Option<&str> {
        None
    }

    fn model_id(&self) -> Option<&str> {
        None
    }

    fn supports_images(&self) -> bool {
        false
    }

    fn adapter_identity(&self) -> AdapterIdentity {
        AdapterIdentity {
            api: self.api().map(str::to_owned),
            provider: self.provider().map(str::to_owned),
            model: self.model_id().map(str::to_owned),
        }
    }

    fn normalize_tool_call_id(&self, id: &str, _: &AssistantMessage) -> String {
        id.to_owned()
    }

    fn context_window(&self) -> u64 {
        DEFAULT_CONTEXT_WINDOW
    }

    fn max_output_tokens(&self) -> u64 {
        16_384
    }

    fn thinking_settings(&self) -> ThinkingSettings {
        ThinkingSettings::default()
    }

    /// 增量只用于显示，最终消息用于提交历史。非流式实现可以忽略回调。
    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError>;

    async fn complete_with_deltas(
        &self,
        request: CompletionRequest<'_>,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let mut on_text = |text: &str| on_delta(StreamDelta::Text(text.to_owned()));
        self.complete(request, &mut on_text).await
    }
}
