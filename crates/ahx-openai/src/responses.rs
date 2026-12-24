mod replay;
mod reply;
mod request;

use ahx_core::{
    AssistantMessage, CompletionRequest, ContentBlock, Message, Model, ModelError, TextSink,
    ThinkingSettings, async_trait,
};
use ahx_search::{Domains, Found, Search};
use ahx_sse::{EventStreamError, Stray};
use futures::TryStreamExt;
use replay::Refused;
use reply::Reply;
use reqwest::header::{self, HeaderName, HeaderValue};
use reqwest::{Client, Url, redirect};
use serde_json::{Value, json};

use super::{
    CONNECT_TIMEOUT, OpenAiConfig, content_type, error_code, provider_error, quota_error,
    retry_after_ms, unfinished_reply,
};

pub struct OpenAiResponses {
    client: Client,
    endpoint: Url,
    config: OpenAiConfig,
    /// 历史里对方不认的旧推理和编号，以后不再带。
    refused: Refused,
}

impl OpenAiResponses {
    pub fn new(config: OpenAiConfig) -> Result<Self, ModelError> {
        let mut endpoint = Url::parse(&config.base_url)
            .map_err(|error| ModelError::Request(format!("invalid API base URL: {error}")))?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
        {
            return Err(ModelError::Request(
                "expected an HTTP(S) base URL without credentials, query or fragment".into(),
            ));
        }
        endpoint.set_path(&format!(
            "{}/responses",
            endpoint.path().trim_end_matches('/')
        ));
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(config.idle_timeout)
            .redirect(redirect::Policy::none())
            .build()
            .map_err(|error| ModelError::Request(error.to_string()))?;
        Ok(Self {
            client,
            endpoint,
            config,
            refused: Refused::default(),
        })
    }

    fn transport(&self, error: reqwest::Error, phase: Phase) -> ModelError {
        if !error.is_timeout() {
            return ModelError::RetryableRequest {
                message: error.to_string(),
                retry_after_ms: None,
            };
        }
        let idle = self.config.idle_timeout.as_secs_f64();
        ModelError::RetryableRequest {
            message: match phase {
                Phase::Headers if error.is_connect() => format!(
                    "timed out connecting after {}s (connect timeout)",
                    CONNECT_TIMEOUT.as_secs()
                ),
                _ if !self.config.stream => unfinished_reply(idle),
                Phase::Headers => {
                    format!("timed out waiting for response headers after {idle}s (idle timeout)")
                }
                Phase::Stream => {
                    format!("timed out waiting for stream data after {idle}s (idle timeout)")
                }
                Phase::Body => {
                    format!("timed out reading the response body after {idle}s (idle timeout)")
                }
            },
            retry_after_ms: None,
        }
    }

    /// 对方不认历史里的旧推理和编号时记下来，以后不再带，重发就好；别的错误不变。
    fn leave_out_stale(&self, error: ModelError, messages: &[Message]) -> ModelError {
        let (ModelError::Api(message) | ModelError::RetryableApi { message, .. }) = &error else {
            return error;
        };
        if !replay::is_stale(message) || !self.refused.learn(messages) {
            return error;
        }
        ModelError::RetryableApi {
            message: format!(
                "{message} (trying again without the reasoning and item IDs of earlier replies)"
            ),
            status: None,
            retry_after_ms: None,
        }
    }

    fn body(&self, request: &CompletionRequest<'_>) -> Result<Value, ModelError> {
        request::body(&self.config, request, &self.refused).map_err(ModelError::Request)
    }

    async fn send(
        &self,
        body: &Value,
        session_id: Option<&str>,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<Found, ModelError> {
        let mut post = self
            .client
            .post(self.endpoint.clone())
            .header(header::ACCEPT, "application/json")
            .json(body);
        if let Some(key) = &self.config.api_key {
            post = post.bearer_auth(key);
        }
        if let Some(session_id) = session_id
            && let Ok(value) = HeaderValue::from_bytes(session_id.as_bytes())
        {
            post = post.header(HeaderName::from_static("x-client-request-id"), value);
        }
        let response = post
            .headers(self.config.headers.clone())
            .send()
            .await
            .map_err(|error| self.transport(error, Phase::Headers))?;
        let status = response.status();
        if !status.is_success() {
            let retry_after = retry_after_ms(response.headers().get(header::RETRY_AFTER));
            let text = response
                .text()
                .await
                .map_err(|error| self.transport(error, Phase::Body))?;
            return Err(http_error(status.as_u16(), &text, retry_after));
        }
        let mut reply = Reply::new(&self.config);
        let content_type = content_type(&response);
        if !content_type.starts_with("text/event-stream") {
            // 有的网关不理会 `stream`，要流式也直接给整条回复。
            if self.config.stream && !content_type.starts_with("application/json") {
                return Err(ModelError::Response(
                    "expected a text/event-stream response".into(),
                ));
            }
            let text = response
                .text()
                .await
                .map_err(|error| self.transport(error, Phase::Body))?;
            reply.push_whole(&text, on_delta)?;
            return reply.finish();
        }

        let mut stray = Stray::default();
        let mut stream = ahx_sse::events(response.bytes_stream(), &mut stray);
        while let Some(event) = stream.try_next().await.map_err(|error| match error {
            EventStreamError::Transport(error) => self.transport(error, Phase::Stream),
            other => ModelError::Response(other.to_string()),
        })? {
            if event.data.trim() == "[DONE]" {
                break;
            }
            reply.push(&event.data, on_delta)?;
        }
        drop(stream);
        if !reply.has_finished()
            && let Some(error) = stray.error()
        {
            reply
                .push_whole(&error, on_delta)
                .map_err(ModelError::without_status)?;
        }
        reply.finish()
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Headers,
    Stream,
    Body,
}

#[async_trait]
impl Model for OpenAiResponses {
    fn name(&self) -> &str {
        self.config
            .display_name
            .as_deref()
            .unwrap_or(&self.config.model)
    }

    fn api(&self) -> Option<&str> {
        Some("openai-responses")
    }

    fn provider(&self) -> Option<&str> {
        self.config.provider.as_deref()
    }

    fn model_id(&self) -> Option<&str> {
        Some(&self.config.model)
    }

    fn normalize_tool_call_id(&self, id: &str, source: &AssistantMessage) -> String {
        request::normalize_tool_call_id(
            id,
            self.config.provider.as_deref().unwrap_or("openai"),
            source,
        )
    }

    fn thinking_settings(&self) -> ThinkingSettings {
        self.config.thinking.clone()
    }

    fn context_window(&self) -> u64 {
        self.config.context_window
    }

    fn max_output_tokens(&self) -> u64 {
        self.config.max_tokens
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let mut on_delta = |delta| {
            if let ahx_core::StreamDelta::Text(text) = delta {
                on_text(&text);
            }
        };
        self.complete_with_deltas(request, &mut on_delta).await
    }

    async fn complete_with_deltas(
        &self,
        request: CompletionRequest<'_>,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let messages = request.messages;
        let body = self.body(&request)?;
        let session_id = request.session_id.as_deref();
        let result = self.send(&body, session_id, on_delta).await;
        result
            .map(|found| found.reply)
            .map_err(|error| self.leave_out_stale(error, messages))
    }
}

#[async_trait]
impl Search for OpenAiResponses {
    async fn search(
        &self,
        request: CompletionRequest<'_>,
        domains: &Domains,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<Found, ModelError> {
        let mut body = self.body(&request)?;
        body["tools"] = request::web_search(domains);
        // 不写的话只有引用过的一两页，看过的都不说。
        body["include"] = json!(["web_search_call.action.sources"]);
        let session_id = request.session_id.as_deref();
        let mut found = self.send(&body, session_id, on_delta).await?;
        for block in &mut found.reply.content {
            if let ContentBlock::Text { text, .. } = block {
                *text = reply::untracked(text);
            }
        }
        Ok(found)
    }
}

fn http_error(status: u16, body: &str, retry_after_ms: Option<u64>) -> ModelError {
    let value: Value = serde_json::from_str(body).unwrap_or_default();
    let detail = value["error"]["message"]
        .as_str()
        .or_else(|| value["message"].as_str());
    let classification = format!("{} {body}", detail.unwrap_or_default());
    let message = detail.map_or_else(
        || format!("HTTP {status}: {body}"),
        |detail| {
            let code = error_code(&value["error"], detail);
            format!("HTTP {status}{code}: {detail}")
        },
    );
    provider_error(
        Some(status),
        if quota_error(&classification) {
            format!("{message} {classification}")
        } else {
            message
        },
        retry_after_ms,
    )
}

#[cfg(test)]
mod tests;
