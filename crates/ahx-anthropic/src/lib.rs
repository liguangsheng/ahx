mod reply;
mod request;

use ahx_core::{
    AssistantMessage, CompletionRequest, DeltaSink, Message, Model, ModelError, StopReason,
    StreamDelta, ThinkingSettings, Usage, async_trait,
};
use ahx_search::{Domains, Found, Search};
use ahx_sse::{EventStreamError, Stray};
use futures::TryStreamExt;
use reply::Reply;
use reqwest::{Client, Url, header};
use serde_json::Value;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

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
    /// 关掉后整条回复生成完才一次给出，`idle_timeout` 就是最多等它多久。
    pub stream: bool,
}

/// 请求出错时所处的阶段，用来说明是哪一种超时。
#[derive(Clone, Copy)]
enum Phase {
    Headers,
    Stream,
    Body,
}

pub struct Anthropic {
    client: Client,
    endpoint: Url,
    config: AnthropicConfig,
    /// 对方说过不收工具结果里的图片，以后都放在结果后面。
    images_apart: AtomicBool,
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
            images_apart: AtomicBool::new(false),
        })
    }

    fn body(&self, request: CompletionRequest<'_>) -> Value {
        let images_apart = self.images_apart.load(Ordering::Relaxed);
        request::body(&self.config, request, images_apart)
    }

    /// 有的网关不收工具结果里的图片。它这么说时记下来，以后换个地方放，重发就好；别的错误不变。例如：
    ///
    /// ```text
    /// A tool_result may contain only text blocks: an image cannot travel inside one.
    /// ```
    fn move_images(&self, error: ModelError, messages: &[Message]) -> ModelError {
        let (ModelError::Api(message) | ModelError::RetryableApi { message, .. }) = &error else {
            return error;
        };
        let says = |part| message.contains(part);
        let refused = says("tool_result") && says("only text") && says("image");
        let carried = messages
            .iter()
            .any(|message| matches!(message, Message::ToolResultWithImages { .. }));
        if !refused || !carried || self.images_apart.swap(true, Ordering::Relaxed) {
            return error;
        }
        ModelError::RetryableApi {
            message: format!("{message} (trying again with the images after the tool results)"),
            status: None,
            retry_after_ms: None,
        }
    }

    /// 超时说明哪一种、多少秒，例如 "timed out waiting for stream data after 300s (idle timeout)"。
    fn transport(&self, error: &reqwest::Error, phase: Phase) -> String {
        if !error.is_timeout() {
            let stage = match phase {
                Phase::Headers => "request",
                Phase::Stream => "stream",
                Phase::Body => "reply",
            };
            return format!("Anthropic {stage} failed: {error}");
        }
        let idle = self.config.idle_timeout.as_secs_f64();
        match phase {
            Phase::Headers if error.is_connect() => format!(
                "timed out connecting after {}s (connect timeout)",
                CONNECT_TIMEOUT.as_secs()
            ),
            // 要等整条回复生成完才有数据，正常的长回复也会撞上，所以说明怎么改。
            _ if !self.config.stream => format!(
                "timed out waiting for the complete reply after {idle}s (idle timeout); it is not streamed, so raise timeoutSeconds if replies take longer"
            ),
            Phase::Headers => {
                format!("timed out waiting for response headers after {idle}s (idle timeout)")
            }
            Phase::Stream => {
                format!("timed out waiting for stream data after {idle}s (idle timeout)")
            }
            Phase::Body => {
                format!("timed out reading the response body after {idle}s (idle timeout)")
            }
        }
    }

    fn request_error(&self, status: u16, retry_after_ms: Option<u64>, body: String) -> ModelError {
        let parsed: Value = serde_json::from_str(&body).unwrap_or_default();
        let detail = parsed["error"]["message"]
            .as_str()
            .or_else(|| parsed["message"].as_str())
            .unwrap_or(&body);
        let message = match error_code(&parsed["error"], detail) {
            Some(code) => format!("HTTP {status} {code}: {detail}"),
            None => format!("HTTP {status}: {detail}"),
        };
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

/// 说明里没有写的错误码。有的网关说明只有中文，靠它才看得出是哪种错。
fn error_code<'a>(error: &'a Value, detail: &str) -> Option<&'a str> {
    let code = error["code"].as_str()?;
    (!code.is_empty() && !detail.contains(code)).then_some(code)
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
        let messages = request.messages;
        let result = self.send(self.body(request), on_delta).await;
        result
            .map(|found| found.reply)
            .map_err(|error| self.move_images(error, messages))
    }
}

#[async_trait]
impl Search for Anthropic {
    async fn search(
        &self,
        request: CompletionRequest<'_>,
        domains: &Domains,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<Found, ModelError> {
        let mut body = self.body(request);
        body["tools"] = request::web_search(domains);
        self.send(body, on_delta).await
    }
}

impl Anthropic {
    async fn send(&self, body: Value, on_delta: &mut DeltaSink<'_>) -> Result<Found, ModelError> {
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
                    message: self.transport(&error, Phase::Headers),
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
        let content_type = response.headers().get(header::CONTENT_TYPE);
        let content_type = content_type
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        // 有的网关不理会 `stream`，只用其中一种，所以看它实际发来的是什么。
        if content_type.starts_with("application/json")
            || (!self.config.stream && !content_type.starts_with("text/event-stream"))
        {
            let text = response
                .text()
                .await
                .map_err(|error| ModelError::RetryableResponse {
                    message: self.transport(&error, Phase::Body),
                    retry_after_ms: None,
                })?;
            reply.push_whole(&text, on_delta)?;
            return reply.finish();
        }

        let mut stray = Stray::default();
        let mut stream = ahx_sse::events(response.bytes_stream(), &mut stray);
        while let Some(event) = stream.try_next().await.map_err(|error| match error {
            EventStreamError::Transport(error) => ModelError::RetryableResponse {
                message: self.transport(&error, Phase::Stream),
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
