mod reply;
mod request;

use ahx_core::{
    AssistantMessage, CompletionRequest, Model, ModelError, TextSink, ThinkingSettings, async_trait,
};
use ahx_search::{Domains, Found, Search};
use ahx_sse::{EventStreamError, Stray};
use futures::TryStreamExt;
use reply::Reply;
use reqwest::{Client, Url, header, redirect};
use serde_json::{Value, json};
use std::time::Duration;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

fn default_thinking_level_map(
    model: &str,
) -> std::collections::BTreeMap<ahx_core::ThinkingLevel, Option<String>> {
    use ahx_core::ThinkingLevel::{High, Low, Max, Medium, Minimal, Off, XHigh};
    let model = model.to_ascii_lowercase();
    if model.starts_with("gemma-4") || model.starts_with("gemma4") {
        return std::collections::BTreeMap::from([
            (Off, None),
            (Minimal, Some("MINIMAL".into())),
            (Low, None),
            (Medium, None),
            (High, Some("HIGH".into())),
            (XHigh, None),
            (Max, None),
        ]);
    }
    if !request::uses_google_thinking_level(&model) {
        return std::collections::BTreeMap::new();
    }
    let minimal_supported = !model.contains("-pro")
        && !model.contains("gemini-4")
        && !model.contains("gemini-3.7")
        && !model.contains("gemini-3.8")
        && model != "gemini-pro-latest";
    let mut levels = std::collections::BTreeMap::from([
        (Off, None),
        (Minimal, minimal_supported.then(|| "minimal".into())),
        (Low, Some("low".into())),
        (Medium, Some("medium".into())),
        (High, Some("high".into())),
        (XHigh, None),
        (Max, None),
    ]);
    if model.contains("hydrogen")
        || model.contains("neon")
        || model.contains("gemini-3.5-")
        || model.contains("gemini-3.6-")
        || model == "gemini-flash-latest"
        || model == "gemini-flash-lite-latest"
    {
        levels.insert(XHigh, Some("xhigh".into()));
    }
    levels
}

pub struct GoogleConfig {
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

pub struct Google {
    client: Client,
    endpoint: Url,
    config: GoogleConfig,
}

impl Google {
    pub fn new(mut config: GoogleConfig) -> Result<Self, ModelError> {
        if config.thinking.reasoning && config.thinking.level_map.is_empty() {
            config.thinking.level_map = default_thinking_level_map(&config.model);
        }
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
        if !path.ends_with("/v1beta") && !path.ends_with("/v1") {
            endpoint.set_path(&if path.is_empty() {
                "/v1beta".into()
            } else {
                format!("{path}/v1beta")
            });
        }
        let method = if config.stream {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        endpoint.set_path(&format!(
            "{}/models/{}:{method}",
            endpoint.path().trim_end_matches('/'),
            config.model
        ));
        if config.stream {
            endpoint.query_pairs_mut().append_pair("alt", "sse");
        }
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
            },
            retry_after_ms: None,
        }
    }

    /// 收下一段回复。有的网关出错时也回 200，原来的状态码写在正文里。
    fn push(
        &self,
        reply: &mut Reply,
        chunk: &Value,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<(), ModelError> {
        if let Some(error) = chunk.get("error").filter(|error| !error.is_null()) {
            let status = error["code"].as_u64().and_then(|code| code.try_into().ok());
            return Err(self.request_error(status.unwrap_or(200), None, &chunk.to_string()));
        }
        reply.push_chunk(chunk, on_delta)
    }

    fn request_error(&self, status: u16, retry_after_ms: Option<u64>, body: &str) -> ModelError {
        let value: Value = serde_json::from_str(body).unwrap_or_default();
        let detail = value["error"]["message"]
            .as_str()
            .or_else(|| value["message"].as_str())
            .unwrap_or(body);
        // Google 的错误码就是状态码；网关写的是名字，说明只有中文时靠它才看得出是哪种错。
        let message = match value["error"]["code"].as_str() {
            Some(code) if !code.is_empty() && !detail.contains(code) => {
                format!("HTTP {status} {code}: {detail}")
            }
            _ => format!("HTTP {status}: {detail}"),
        };
        if ahx_core::is_context_overflow(
            &AssistantMessage {
                api: Some("google-generative-ai".into()),
                provider: Some(self.config.provider.clone()),
                model: Some(self.config.model.clone()),
                content: Vec::new(),
                usage: Default::default(),
                stop_reason: ahx_core::StopReason::Error,
                error_message: Some(message.clone()),
            },
            self.config.context_window,
        ) {
            return ModelError::Api(message);
        }
        let retry_after_ms = retry_after_ms.or_else(|| {
            value
                .get("details")
                .and_then(Value::as_array)
                .and_then(|details| {
                    details.iter().find_map(|detail| {
                        detail
                            .get("retryDelay")
                            .and_then(Value::as_str)
                            .and_then(parse_retry_delay)
                    })
                })
        });
        if matches!(status, 408 | 409 | 429) || status >= 500 {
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

#[derive(Clone, Copy)]
enum Phase {
    Headers,
    Stream,
    Body,
}

#[async_trait]
impl Model for Google {
    fn name(&self) -> &str {
        self.config
            .display_name
            .as_deref()
            .unwrap_or(&self.config.model)
    }

    fn api(&self) -> Option<&str> {
        Some("google-generative-ai")
    }

    fn provider(&self) -> Option<&str> {
        Some(&self.config.provider)
    }

    fn model_id(&self) -> Option<&str> {
        Some(&self.config.model)
    }

    fn normalize_tool_call_id(&self, id: &str, _: &AssistantMessage) -> String {
        request::normalize_tool_call_id(id, &self.config.model)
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
        let body = self.body(&request)?;
        self.send(&body, on_delta).await.map(|found| found.reply)
    }
}

#[async_trait]
impl Search for Google {
    /// 接口不能按网站过滤，`domains` 只能由请求里的话来说。
    async fn search(
        &self,
        request: CompletionRequest<'_>,
        _: &Domains,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<Found, ModelError> {
        let mut body = self.body(&request)?;
        body["tools"] = json!([{"google_search": {}}]);
        self.send(&body, on_delta).await
    }
}

impl Google {
    fn body(&self, request: &CompletionRequest<'_>) -> Result<Value, ModelError> {
        request::body(&self.config, request).map_err(ModelError::Request)
    }

    async fn send(
        &self,
        body: &Value,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<Found, ModelError> {
        let api_key = self.config.api_key.as_deref();
        if api_key.is_none()
            && !self.config.headers.contains_key("x-goog-api-key")
            && !self.config.headers.contains_key(header::AUTHORIZATION)
        {
            return Err(ModelError::Api(format!(
                "No API key for provider: {}",
                self.config.provider
            )));
        }
        let mut post = self.client.post(self.endpoint.clone()).json(body);
        if let Some(api_key) = api_key {
            post = post.header("x-goog-api-key", api_key);
        }
        let response = post
            .headers(self.config.headers.clone())
            .send()
            .await
            .map_err(|error| self.transport(error, Phase::Headers))?;
        let status = response.status();
        if !status.is_success() {
            let retry_after = parse_retry_after(response.headers().get(header::RETRY_AFTER));
            let body = response
                .text()
                .await
                .map_err(|error| self.transport(error, Phase::Body))?;
            return Err(self.request_error(status.as_u16(), retry_after, &body));
        }
        let mut reply = Reply::new(&self.config);
        let content_type = response.headers().get(header::CONTENT_TYPE);
        let content_type = content_type
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if !content_type.starts_with("text/event-stream") {
            // 有的网关不理会 `alt=sse`，要流式也直接给整条回复。
            if self.config.stream && !content_type.starts_with("application/json") {
                return Err(ModelError::Response(
                    "expected a text/event-stream response".into(),
                ));
            }
            let text = response
                .text()
                .await
                .map_err(|error| self.transport(error, Phase::Body))?;
            let whole = serde_json::from_str(&text).map_err(|error| broken_reply(&error, &text))?;
            self.push(&mut reply, &whole, on_delta)?;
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
            let chunk = serde_json::from_str(&event.data)
                .map_err(|error| ModelError::Response(error.to_string()))?;
            self.push(&mut reply, &chunk, on_delta)?;
        }
        drop(stream);
        if !reply.has_finished()
            && let Some(error) = stray.error()
        {
            let error = serde_json::from_str(&error).unwrap_or_default();
            self.push(&mut reply, &error, on_delta)?;
        }
        reply.finish()
    }
}

/// 整条回复不是完整的 JSON。断在半路的重发就好；其余多半是地址不对，例如返回了一个网页，
/// 所以带上开头的一段。
fn broken_reply(error: &serde_json::Error, body: &str) -> ModelError {
    if error.is_eof() {
        return ModelError::RetryableResponse {
            message: format!("the reply was cut off: {error}"),
            retry_after_ms: None,
        };
    }
    let start: String = body.chars().take(200).collect();
    ModelError::Response(format!("expected a JSON reply: {error}; got {start:?}"))
}

fn parse_retry_after(value: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    let value = value?.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds.saturating_mul(1_000));
    }
    httpdate::parse_http_date(value)
        .ok()?
        .duration_since(std::time::SystemTime::now())
        .ok()
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
}

fn parse_retry_delay(value: &str) -> Option<u64> {
    let value = value.trim().strip_suffix('s')?;
    let seconds = value.parse::<f64>().ok()?;
    (seconds >= 0.0).then(|| (seconds * 1000.0).min(u64::MAX as f64) as u64)
}

#[cfg(test)]
mod tests;
