use crate::types::{CompletionRequest, CompletionResponse};
use async_trait::async_trait;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ModelError {
    #[error("model request failed: {0}")]
    Request(String),
    #[error("model returned an invalid response: {0}")]
    Response(String),
    #[error("model API error: {0}")]
    Api(String),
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
    ) -> Result<CompletionResponse, ModelError>;
}
