use crate::types::{AssistantMessage, CompletionRequest};
use async_trait::async_trait;
use thiserror::Error;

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
}

pub type TextSink<'a> = dyn FnMut(&str) + Send + 'a;

#[async_trait]
pub trait Model: Send + Sync {
    fn name(&self) -> &str;

    /// 增量只用于显示，最终消息用于提交历史。非流式实现可以忽略回调。
    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError>;
}
