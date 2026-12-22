mod reply;
mod request;

use ahx_core::{
    AssistantMessage, CompletionRequest, DeltaSink, Model, ModelError, StopReason, StreamDelta,
    ThinkingSettings, Usage, async_trait,
};
use eventsource_stream::{EventStreamError, Eventsource};
use futures::TryStreamExt;
use reply::Reply;
use reqwest::{Client, Url, header};
use serde_json::Value;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const ANTHROPIC_API_VERSION: &str = "2023-06-01";
const BETA_HEADER: &str = "anthropic-beta";
/// 请求里写 `thinking.block_binding` 需要它。
const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

pub struct AnthropicConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub headers: header::HeaderMap,
    pub provider: String,
    pub model: String,
    pub display_name: Option<String>,
    pub context_window: u64,
    pub max_tokens: u64,
    pub idle_timeout: Duration,
    pub thinking: ThinkingSettings,
}

pub struct Anthropic {
    client: Client,
    endpoint: Url,
    config: AnthropicConfig,
}

impl Anthropic {
    pub fn new(config: AnthropicConfig) -> Result<Self, ModelError> {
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
        let path = endpoint.path().trim_end_matches('/');
        if !path.ends_with("/v1/messages") {
            endpoint.set_path(&if path.ends_with("/v1") {
                format!("{path}/messages")
            } else if path.is_empty() {
                "/v1/messages".to_owned()
            } else {
                format!("{path}/v1/messages")
            });
        }
        endpoint.query_pairs_mut().append_pair("beta", "true");
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(config.idle_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| ModelError::Request(error.to_string()))?;
        Ok(Self {
            client,
            endpoint,
            config,
        })
    }

    fn body(&self, request: CompletionRequest<'_>) -> Value {
        request::body(&self.config, request)
    }

    fn request_error(&self, status: u16, retry_after_ms: Option<u64>, body: String) -> ModelError {
        let parsed: Value = serde_json::from_str(&body).unwrap_or_default();
        let detail = parsed["error"]["message"]
            .as_str()
            .or_else(|| parsed["message"].as_str())
            .unwrap_or(&body);
        let message = format!("HTTP {status}: {detail}");
        let overflow = ahx_core::is_context_overflow(
            &AssistantMessage {
                api: Some("anthropic-messages".into()),
                provider: Some(self.config.provider.clone()),
                model: Some(self.config.model.clone()),
                content: Vec::new(),
                usage: Usage::default(),
                stop_reason: StopReason::Error,
                error_message: Some(message.clone()),
            },
            self.config.context_window,
        );
        if overflow {
            return ModelError::Api(message);
        }
        if status == 408 || status == 409 || status == 429 || status >= 500 {
            ModelError::RetryableApi {
                message,
                status: Some(status),
                retry_after_ms,
            }
        } else {
            ModelError::Api(message)
        }
    }
}

#[async_trait]
impl Model for Anthropic {
    fn name(&self) -> &str {
        self.config
            .display_name
            .as_deref()
            .unwrap_or(&self.config.model)
    }

    fn api(&self) -> Option<&str> {
        Some("anthropic-messages")
    }

    fn provider(&self) -> Option<&str> {
        Some(&self.config.provider)
    }

    fn model_id(&self) -> Option<&str> {
        Some(&self.config.model)
    }

    fn normalize_tool_call_id(&self, id: &str, _: &AssistantMessage) -> String {
        id.chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                    character
                } else {
                    '_'
                }
            })
            .take(64)
            .collect()
    }

    fn context_window(&self) -> u64 {
        self.config.context_window
    }

    fn max_output_tokens(&self) -> u64 {
        self.config.max_tokens
    }

    fn thinking_settings(&self) -> ThinkingSettings {
        self.config.thinking.clone()
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut ahx_core::TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let mut on_delta = |delta| {
            if let StreamDelta::Text(text) = delta {
                on_text(&text);
            }
        };
        self.complete_with_deltas(request, &mut on_delta).await
    }

    async fn complete_with_deltas(
        &self,
        request: CompletionRequest<'_>,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let api_key = self.config.api_key.as_deref().filter(|key| !key.is_empty());
        if api_key.is_none()
            && !self.config.headers.contains_key("x-api-key")
            && !self.config.headers.contains_key(header::AUTHORIZATION)
        {
            return Err(ModelError::Api(format!(
                "No API key for provider: {}",
                self.config.provider
            )));
        }
        let body = self.body(request);
        let mut headers = self.config.headers.clone();
        if body["thinking"].get("block_binding").is_some() {
            add_beta(&mut headers, THINKING_BINDING_BETA);
        }
        let mut post = self
            .client
            .post(self.endpoint.clone())
            .header("anthropic-version", ANTHROPIC_API_VERSION)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json")
            .header("anthropic-dangerous-direct-browser-access", "true")
            .json(&body);
        if let Some(api_key) = api_key {
            post = post.header("x-api-key", api_key);
        }
        let response =
            post.headers(headers)
                .send()
                .await
                .map_err(|error| ModelError::RetryableRequest {
                    message: format!("Anthropic request failed: {error}"),
                    retry_after_ms: None,
                })?;
        let status = response.status();
        if !status.is_success() {
            let retry_after_ms = retry_after_ms(response.headers().get(header::RETRY_AFTER));
            let body = response
                .text()
                .await
                .map_err(|error| ModelError::Request(error.to_string()))?;
            return Err(self.request_error(status.as_u16(), retry_after_ms, body));
        }
        let mut reply = Reply::new(self.config.provider.clone(), self.config.model.clone());
        let mut stream = response.bytes_stream().eventsource();
        while let Some(event) = stream.try_next().await.map_err(|error| match error {
            EventStreamError::Transport(error) => ModelError::RetryableResponse {
                message: format!("Anthropic stream failed: {error}"),
                retry_after_ms: None,
            },
            other => ModelError::Response(other.to_string()),
        })? {
            if event.event == "error" {
                return Err(reply.parse_error(&event.data));
            }
            if !matches!(
                event.event.as_str(),
                "message_start"
                    | "message_delta"
                    | "message_stop"
                    | "content_block_start"
                    | "content_block_delta"
                    | "content_block_stop"
                    | "ping"
            ) {
                continue;
            }
            if event.data.trim() == "[DONE]" {
                break;
            }
            reply.push(&event.data, on_delta)?;
        }
        reply.finish()
    }
}

/// 几个 beta 写在同一个头里，用逗号隔开；设置里已经配了的保留。
fn add_beta(headers: &mut header::HeaderMap, beta: &str) {
    let configured = headers.get_all(BETA_HEADER).iter();
    let mut betas: Vec<String> = configured
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && name != beta)
        .collect();
    betas.push(beta.to_owned());
    if let Ok(value) = header::HeaderValue::from_str(&betas.join(",")) {
        headers.insert(BETA_HEADER, value);
    }
}

fn retry_after_ms(value: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    let value = value.and_then(|value| value.to_str().ok())?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds.saturating_mul(1_000));
    }
    httpdate::parse_http_date(value)
        .ok()?
        .duration_since(std::time::SystemTime::now())
        .ok()
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
}

#[cfg(test)]
mod tests;
