mod reply;
mod responses;

pub use responses::OpenAiResponses;

use ahx_core::{
    AssistantMessage, CompletionRequest, Message, Model, ModelError, TextSink, ToolResultMessage,
    UserMessage, async_trait,
};
use ahx_sse::{EventStreamError, Stray};
use futures::TryStreamExt;
use reply::Reply;
use reqwest::header::HeaderValue;
use reqwest::{Client, Url, header, redirect};
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use std::time::Duration;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

// 地址不通时尽快失败，不必等满空闲超时。固定值，不做成配置项。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

fn retry_after_ms(value: Option<&HeaderValue>) -> Option<u64> {
    let value = value.and_then(|value| value.to_str().ok())?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds.saturating_mul(1_000));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    date.duration_since(std::time::SystemTime::now())
        .ok()
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
}

fn retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504 | 520 | 524 | 525)
}

fn quota_error(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "insufficient_quota",
        "quota exceeded",
        "out of budget",
        "billing",
        "usage limit",
        "monthly usage limit",
        "subscription_sharing_usage_limit_exceeded",
    ]
    .iter()
    .any(|pattern| text.contains(pattern))
}

/// 错误码，写在说明前面；没有，或者说明里已经有了时为空。有的网关说明只有中文，靠它才看得出是哪种错。
fn error_code(error: &Value, detail: &str) -> String {
    let code = error["code"].as_str().unwrap_or_default();
    match code.is_empty() || detail.contains(code) {
        true => String::new(),
        false => format!(" {code}"),
    }
}

fn provider_error(status: Option<u16>, message: String, retry_after_ms: Option<u64>) -> ModelError {
    let context_overflow = ahx_core::is_context_overflow(
        &AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: Vec::new(),
            usage: Default::default(),
            stop_reason: ahx_core::StopReason::Error,
            error_message: Some(message.clone()),
        },
        0,
    );
    if context_overflow {
        return ModelError::Api(message);
    }
    if quota_error(&message) {
        return ModelError::Api(message);
    }
    if status.is_some_and(retryable_status) || status.is_none() {
        ModelError::RetryableApi {
            message,
            status,
            retry_after_ms,
        }
    } else {
        ModelError::Api(message)
    }
}

pub struct OpenAiConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub headers: header::HeaderMap,
    pub model: String,
    pub provider: Option<String>,
    pub display_name: Option<String>,
    pub thinking: ahx_core::ThinkingSettings,
    pub context_window: u64,
    pub max_tokens: u64,
    /// 空闲超时：等响应头的最长时间，以及响应体相邻两次数据之间的最长间隔。
    /// 不限制总时长：只要数据还在来，长回复和推理模型就不会被切断。
    pub idle_timeout: Duration,
    pub supports_developer_role: Option<bool>,
    /// 关掉后整条回复生成完才一次给出，`idle_timeout` 就是最多等它多久。
    pub stream: bool,
}

impl OpenAiConfig {
    fn instruction_role(&self, default_support: bool) -> &'static str {
        if self.thinking.reasoning && self.supports_developer_role.unwrap_or(default_support) {
            "developer"
        } else {
            "system"
        }
    }
}

fn content_type(response: &reqwest::Response) -> &str {
    let value = response.headers().get(header::CONTENT_TYPE);
    value
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

/// 非流式要等整条回复生成完才有数据，正常的长回复也会撞上空闲超时，所以说明怎么改。
fn unfinished_reply(idle: f64) -> String {
    format!(
        "timed out waiting for the complete reply after {idle}s (idle timeout); it is not streamed, so raise timeoutSeconds if replies take longer"
    )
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

/// 请求出错时所处的阶段，用来说明是哪一种超时。
#[derive(Clone, Copy)]
enum Phase {
    Headers,
    Stream,
    Body,
}

pub struct OpenAiCompatible {
    client: Client,
    endpoint: Url,
    config: OpenAiConfig,
}

impl OpenAiCompatible {
    pub fn new(config: OpenAiConfig) -> Result<Self, ModelError> {
        let mut endpoint = Url::parse(&config.base_url)
            .map_err(|e| ModelError::Request(format!("invalid API base URL: {e}")))?;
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
            "{}/chat/completions",
            endpoint.path().trim_end_matches('/')
        ));
        // read_timeout 在等响应头和每次读响应体时计时，读到数据后重置。
        // 不用 timeout：它是从连接到读完响应体的总时限，会切断仍在输出的流。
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

    fn body(&self, request: CompletionRequest<'_>) -> Value {
        let summarization = request.max_output_tokens.is_some();
        let mut body = json!({
            "model": self.config.model,
            "stream": self.config.stream,
            "messages": wire_messages(
                request.system_prompt,
                request.messages,
                &self.config.thinking,
                request.thinking_level,
                self.config.instruction_role(
                    self.config.provider.as_deref() == Some("openai")
                        || self.endpoint.host_str() == Some("api.openai.com"),
                ),
            ),
        });
        if self.config.stream {
            body["stream_options"] = json!({"include_usage":true});
        }
        if let Some(reasoning) = reasoning_body(&self.config.thinking, request.thinking_level)
            && let Some(object) = reasoning.as_object()
        {
            for (key, value) in object {
                body[key] = value.clone();
            }
        }

        if summarization {
            if self.config.thinking.format != ahx_core::ThinkingFormat::Zai {
                body["store"] = json!(false);
            }
            if let Some(messages) = body["messages"].as_array_mut() {
                for message in messages
                    .iter_mut()
                    .filter(|message| message["role"] == "user")
                {
                    if let Some(text) = message["content"].as_str().map(str::to_owned) {
                        message["content"] = json!([{"type":"text", "text":text}]);
                    }
                }
            }
        }

        if let Some(max_tokens) = request.max_output_tokens {
            let zai = self.config.thinking.format == ahx_core::ThinkingFormat::Zai;
            let field = if zai {
                "max_tokens"
            } else {
                "max_completion_tokens"
            };
            body[field] = json!(max_tokens);
        }
        if let Some(t) = request.temperature {
            body["temperature"] = json!(t);
        }
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|definition| {
                    json!({"type":"function", "function":{
                        "name":definition.name,
                        "description":definition.description,
                        "parameters":definition.parameters,
                    }})
                })
                .collect();
        }
        body
    }

    /// 超时说明哪一种、多少秒，例如 "timed out waiting for stream data after 300s (idle timeout)"。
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
}

fn reasoning_body(
    settings: &ahx_core::ThinkingSettings,
    level: ahx_core::ThinkingLevel,
) -> Option<Value> {
    if !settings.reasoning {
        return None;
    }
    let enabled = level != ahx_core::ThinkingLevel::Off;
    let effort = settings
        .supports_reasoning_effort
        .then(|| settings.provider_value(level))
        .flatten();
    match settings.format {
        ahx_core::ThinkingFormat::OpenAi => effort.map(|value| json!({"reasoning_effort": value})),
        ahx_core::ThinkingFormat::Zai => {
            let mut body = json!({
                "thinking": if enabled {
                    json!({"type":"enabled", "clear_thinking":false})
                } else {
                    json!({"type":"disabled"})
                }
            });
            if enabled && let Some(value) = effort {
                body["reasoning_effort"] = json!(value);
            }
            Some(body)
        }
    }
}

fn normalize_tool_call_id(id: &str, openai_provider: bool) -> String {
    if let Some((call_id, item_id)) = id.split_once('|') {
        let call_id = sanitize_tool_id(call_id);
        let item_id = sanitize_tool_id(item_id);
        let combined = if item_id.is_empty() {
            call_id.clone()
        } else {
            format!("{call_id}_{item_id}")
        };
        if combined.len() <= 40 {
            return combined;
        }
        let hash = short_hash(id);
        let hash = &hash[..hash.len().min(8)];
        let prefix_len = 40usize.saturating_sub(hash.len() + 1).max(1);
        return format!(
            "{}_{}",
            call_id.chars().take(prefix_len).collect::<String>(),
            hash
        );
    }
    if openai_provider && id.len() > 40 {
        return id.chars().take(40).collect();
    }
    id.to_owned()
}

fn sanitize_tool_id(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn short_hash(value: &str) -> String {
    let (mut h1, mut h2) = (0xdead_beefu32, 0x41c6_ce57u32);
    for unit in value.encode_utf16() {
        h1 = (h1 ^ u32::from(unit)).wrapping_mul(2_654_435_761);
        h2 = (h2 ^ u32::from(unit)).wrapping_mul(1_597_334_677);
    }
    let mixed1 = (h1 ^ (h1 >> 16)).wrapping_mul(2_246_822_507)
        ^ (h2 ^ (h2 >> 13)).wrapping_mul(3_266_489_909);
    let mixed2 = (h2 ^ (h2 >> 16)).wrapping_mul(2_246_822_507)
        ^ (mixed1 ^ (mixed1 >> 13)).wrapping_mul(3_266_489_909);
    format!("{}{}", base36(mixed2), base36(mixed1))
}

fn base36(mut value: u32) -> String {
    if value == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while value > 0 {
        let digit = (value % 36) as u8;
        digits.push(if digit < 10 {
            b'0' + digit
        } else {
            b'a' + digit - 10
        });
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).expect("base36 digits are ASCII")
}

fn wire_messages(
    system_prompt: &str,
    messages: &[Message],
    thinking: &ahx_core::ThinkingSettings,
    thinking_level: ahx_core::ThinkingLevel,
    instruction_role: &str,
) -> Vec<Value> {
    let mut wire = Vec::new();
    if !system_prompt.is_empty() {
        wire.push(json!({"role":instruction_role, "content":system_prompt}));
    }
    let mut pending_image_blocks = Vec::new();
    for message in messages {
        if !matches!(
            message,
            Message::ToolResult(_) | Message::ToolResultWithImages { .. }
        ) && !pending_image_blocks.is_empty()
        {
            push_tool_result_images(&mut wire, &mut pending_image_blocks);
        }
        match message {
            Message::User(UserMessage { content }) => {
                wire.push(json!({"role":"user", "content":content}));
            }
            Message::UserWithImages { content, images } => {
                let mut blocks = Vec::new();
                if !content.is_empty() {
                    blocks.push(json!({"type":"text", "text":content}));
                }
                blocks.extend(images.iter().map(|image| json!({
                    "type":"image_url",
                    "image_url":{"url":format!("data:{};base64,{}", image.mime_type, image.data)}
                })));
                wire.push(json!({"role":"user", "content":blocks}));
            }
            Message::CompactionSummary { summary, .. } => wire.push(json!({
                "role":"user", "content":ahx_core::compaction_summary_text(summary)
            })),
            // 投影阶段已转成 user 文本；这里只是兜底。
            Message::BashExecution(bash) => {
                wire.push(json!({"role":"user", "content": ahx_core::bash_execution_text(bash)}));
            }
            Message::Custom(custom) => {
                wire.push(json!({"role":"user", "content":custom.content}));
            }
            // 系统提示词走请求的 system 字段，不会出现在 messages 里。
            Message::System(system) => {
                wire.push(json!({"role":instruction_role, "content": system.content}));
            }
            Message::Assistant(message) => {
                let text = message.text();
                let calls: Vec<_> = message.tool_calls().collect();
                let mut value = json!({"role":"assistant", "content":text});
                if thinking.requires_reasoning_content_on_assistant_messages
                    && thinking.reasoning
                    && thinking_level.is_enabled()
                {
                    value["reasoning_content"] = json!("");
                }
                if !calls.is_empty() {
                    if text.is_empty() {
                        value["content"] = Value::Null;
                    }
                    value["tool_calls"] = Value::Array(calls.into_iter().map(|call| json!({
                        "type":"function",
                        "id":call.id,
                        "function":{"name":call.name, "arguments":call.arguments.to_string()},
                    })).collect());
                }
                wire.push(value);
            }
            Message::ToolResult(ToolResultMessage {
                tool_call_id,
                content,
                ..
            }) => wire.push(json!({
                "role":"tool",
                "content":content,
                "tool_call_id":tool_call_id,
            })),
            Message::ToolResultWithImages { result, images } => {
                wire.push(json!({
                    "role":"tool",
                    "content":if result.content.trim().is_empty() { "(see attached image)" } else { &result.content },
                    "tool_call_id":result.tool_call_id,
                }));
                pending_image_blocks.extend(images.iter().map(|image| json!({
                    "type":"image_url",
                    "image_url":{"url":format!("data:{};base64,{}", image.mime_type, image.data)}
                })));
            }
        }
    }
    if !pending_image_blocks.is_empty() {
        push_tool_result_images(&mut wire, &mut pending_image_blocks);
    }
    wire
}

fn push_tool_result_images(wire: &mut Vec<Value>, images: &mut Vec<Value>) {
    if images.is_empty() {
        return;
    }
    let mut blocks = vec![json!({"type":"text", "text":"Attached image(s) from tool result:"})];
    blocks.append(images);
    wire.push(json!({"role":"user", "content":blocks}));
}

#[async_trait]
impl Model for OpenAiCompatible {
    fn name(&self) -> &str {
        self.config
            .display_name
            .as_deref()
            .unwrap_or(&self.config.model)
    }

    fn api(&self) -> Option<&str> {
        Some("openai-completions")
    }

    fn model_id(&self) -> Option<&str> {
        Some(&self.config.model)
    }

    fn provider(&self) -> Option<&str> {
        self.config.provider.as_deref()
    }

    fn normalize_tool_call_id(&self, id: &str, _: &AssistantMessage) -> String {
        normalize_tool_call_id(id, self.config.provider.as_deref() == Some("openai"))
    }

    fn thinking_settings(&self) -> ahx_core::ThinkingSettings {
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
        let mut post = self
            .client
            .post(self.endpoint.clone())
            .json(&self.body(request));
        if let Some(key) = &self.config.api_key {
            post = post.bearer_auth(key);
        }
        let response = post
            .headers(self.config.headers.clone())
            .send()
            .await
            .map_err(|error| self.transport(error, Phase::Headers))?;
        let status = response.status();
        if !status.is_success() {
            let retry_after = retry_after_ms(response.headers().get(header::RETRY_AFTER));
            let body = response
                .text()
                .await
                .map_err(|error| self.transport(error, Phase::Body))?;
            let error: Value = serde_json::from_str(&body).unwrap_or_default();
            let detail = error["error"]["message"].as_str().unwrap_or_default();
            let classification = format!("{detail} {body}");
            let message = match detail {
                "" => format!("HTTP {status}: {body}"),
                detail => {
                    let code = error_code(&error["error"], detail);
                    format!("HTTP {status}{code}: {detail}")
                }
            };
            return Err(provider_error(
                Some(status.as_u16()),
                if quota_error(&classification) {
                    format!("{message} {classification}")
                } else {
                    message
                },
                retry_after,
            ));
        }

        let is_sse = content_type(&response).starts_with("text/event-stream");
        let mut reply = Reply::default();
        reply.set_identity("openai-completions", &self.config.model);
        if is_sse {
            let (mut stray, mut done) = (Stray::default(), false);
            let mut stream = ahx_sse::events(response.bytes_stream(), &mut stray);
            // 解析时把 reqwest 的错误包在 Transport 里，取出来才能判断是不是超时。
            while !done
                && let Some(event) = stream.try_next().await.map_err(|error| match error {
                    EventStreamError::Transport(error) => self.transport(error, Phase::Stream),
                    other => ModelError::Response(other.to_string()),
                })?
            {
                done = event.data.trim() == "[DONE]";
                if !done {
                    reply.push(&event.data, on_delta)?;
                }
            }
            drop(stream);
            if !reply.has_finished() {
                if let Some(error) = stray.error() {
                    reply
                        .push(&error, on_delta)
                        .map_err(ModelError::without_status)?;
                }
                if !done {
                    return Err(ModelError::RetryableResponse {
                        message: "stream interrupted before completion".into(),
                        retry_after_ms: None,
                    });
                }
            }
        } else {
            let text = response
                .text()
                .await
                .map_err(|error| self.transport(error, Phase::Body))?;
            serde_json::from_str::<IgnoredAny>(&text)
                .map_err(|error| broken_reply(&error, &text))?;
            reply.push(&text, on_delta)?;
        }
        reply.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahx_core::{
        ContentBlock, ImageContent, StopReason, ThinkingFormat, ThinkingLevel, ThinkingSettings,
        ToolCall, UserMessage,
    };
    use std::collections::BTreeMap;

    #[test]
    fn completions_developer_messages_match_pi_fixture() {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/pi_developer_messages.json"))
                .unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            if case["api"] != "openai-completions" {
                continue;
            }
            let model = OpenAiCompatible::new(OpenAiConfig {
                base_url: case["baseUrl"]
                    .as_str()
                    .unwrap_or("http://gateway.invalid/v1")
                    .into(),
                api_key: None,
                headers: Default::default(),
                model: "gpt-fixture".into(),
                provider: Some(case["provider"].as_str().unwrap_or("gateway").into()),
                display_name: None,
                thinking: ThinkingSettings {
                    reasoning: case["reasoning"].as_bool().unwrap(),
                    ..ThinkingSettings::default()
                },
                context_window: 4096,
                max_tokens: 1024,
                idle_timeout: Duration::from_secs(1),
                supports_developer_role: case["supportsDeveloperRole"].as_bool(),
                stream: true,
            })
            .unwrap();
            let messages = [Message::User(UserMessage {
                content: "hi".into(),
            })];
            let body = model.body(CompletionRequest {
                system_prompt: case["systemPrompt"]
                    .as_str()
                    .unwrap_or("System instruction."),
                messages: &messages,
                tools: &[],
                temperature: None,
                thinking_level: ThinkingLevel::Off,
                max_output_tokens: None,
                session_id: None,
            });
            assert_eq!(body["messages"], case["expected"], "{}", case["name"]);
        }
    }

    #[test]
    fn response_tool_ids_normalize_like_pi_completions() {
        let model = OpenAiCompatible::new(OpenAiConfig {
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: None,
            headers: Default::default(),
            model: "gpt-fixture".into(),
            provider: Some("openai".into()),
            display_name: None,
            thinking: ahx_core::ThinkingSettings::default(),
            context_window: 4096,
            max_tokens: 1024,
            idle_timeout: Duration::from_secs(1),
            supports_developer_role: None,
            stream: true,
        })
        .unwrap();
        let source = AssistantMessage {
            api: Some("openai-responses".into()),
            provider: Some("openai".into()),
            model: Some("gpt-fixture".into()),
            content: Vec::new(),
            usage: Default::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
        };
        assert_eq!(
            model.normalize_tool_call_id("response-call|item+/=", &source),
            "response-call_item___"
        );
        let long = format!("response-call|{}", "part+/=".repeat(80));
        assert_eq!(
            model.normalize_tool_call_id(&long, &source),
            "response-call_yuexqf1a"
        );
        assert_eq!(
            model.normalize_tool_call_id(&"x".repeat(44), &source),
            "x".repeat(40)
        );
    }

    #[test]
    fn reasoning_request_fields_match_openai_and_zai_formats() {
        let openai = ThinkingSettings {
            reasoning: true,
            level_map: BTreeMap::from([
                (ThinkingLevel::Off, Some("none".into())),
                (ThinkingLevel::Minimal, Some("tiny".into())),
            ]),
            ..ThinkingSettings::default()
        };
        assert_eq!(
            reasoning_body(&openai, ThinkingLevel::Off),
            Some(json!({"reasoning_effort":"none"}))
        );
        assert_eq!(
            reasoning_body(&openai, ThinkingLevel::Minimal),
            Some(json!({"reasoning_effort":"tiny"}))
        );
        assert_eq!(
            reasoning_body(&openai, ThinkingLevel::High),
            Some(json!({"reasoning_effort":"high"}))
        );
        let no_off_mapping = ThinkingSettings {
            reasoning: true,
            ..ThinkingSettings::default()
        };
        assert_eq!(reasoning_body(&no_off_mapping, ThinkingLevel::Off), None);
        assert_eq!(
            reasoning_body(&ThinkingSettings::default(), ThinkingLevel::High),
            None
        );
        let unsupported_effort = ThinkingSettings {
            supports_reasoning_effort: false,
            ..openai.clone()
        };
        assert_eq!(
            reasoning_body(&unsupported_effort, ThinkingLevel::High),
            None
        );

        let zai = ThinkingSettings {
            format: ThinkingFormat::Zai,
            ..openai
        };
        assert_eq!(
            reasoning_body(&zai, ThinkingLevel::High),
            Some(
                json!({"thinking":{"type":"enabled","clear_thinking":false},"reasoning_effort":"high"})
            )
        );
        assert_eq!(
            reasoning_body(&zai, ThinkingLevel::Off),
            Some(json!({"thinking":{"type":"disabled"}}))
        );
    }

    #[test]
    fn thinking_is_not_replayed_but_compat_can_add_empty_reasoning_content() {
        use ahx_core::{ThinkingLevel, ThinkingSettings};
        let message = Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![
                ContentBlock::Thinking {
                    thinking_signature: None,
                    redacted: false,

                    thinking: "private reasoning".into(),
                },
                ContentBlock::Text {
                    text: "answer".into(),
                    text_signature: None,
                },
            ],
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        });
        let compatible = ThinkingSettings {
            reasoning: true,
            requires_reasoning_content_on_assistant_messages: true,
            ..ThinkingSettings::default()
        };
        let wire = wire_messages(
            "system",
            &[message],
            &compatible,
            ThinkingLevel::High,
            "system",
        );
        assert_eq!(wire[1]["content"], "answer");
        assert_eq!(wire[1]["reasoning_content"], "");
        assert!(!wire[1].to_string().contains("private reasoning"));
        let off = wire_messages(
            "system",
            &[Message::Assistant(AssistantMessage {
                api: None,
                provider: None,
                model: None,

                content: vec![ContentBlock::Text {
                    text: "answer".into(),
                    text_signature: None,
                }],
                usage: Default::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
            })],
            &compatible,
            ThinkingLevel::Off,
            "system",
        );
        assert!(off[1].get("reasoning_content").is_none());
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_date() {
        let seconds = retry_after_ms(Some(&HeaderValue::from_static("2")));
        assert_eq!(seconds, Some(2_000));
        let date = httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(3));
        let header = HeaderValue::from_str(&date).unwrap();
        assert!(retry_after_ms(Some(&header)).unwrap_or_default() >= 2_000);
    }

    #[test]
    fn status_and_quota_classification_are_not_stringly_at_agent_layer() {
        assert!(matches!(
            provider_error(Some(503), "temporary".into(), Some(12)),
            ModelError::RetryableApi {
                status: Some(503),
                retry_after_ms: Some(12),
                ..
            }
        ));
        assert!(matches!(
            provider_error(Some(429), "insufficient_quota".into(), None),
            ModelError::Api(_)
        ));
        assert!(matches!(
            provider_error(Some(401), "no".into(), None),
            ModelError::Api(_)
        ));
    }
    #[test]
    fn summarization_request_matches_pi_node_wire_fixture() {
        let model = OpenAiCompatible::new(OpenAiConfig {
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: Some("test-key".into()),
            supports_developer_role: None,
            headers: Default::default(),
            model: "fixture".into(),
            provider: Some("fixture".into()),
            display_name: None,
            thinking: ahx_core::ThinkingSettings::default(),
            context_window: 128_000,
            max_tokens: 16_384,
            idle_timeout: Duration::from_secs(10),
            stream: true,
        })
        .unwrap();
        let prompt = ahx_core::summary_prompt(
            &[Message::User(UserMessage {
                content: "request".into(),
            })],
            None,
            Some("retain exact paths"),
            false,
        );
        let messages = [Message::User(UserMessage { content: prompt })];
        let body = model.body(CompletionRequest {
            system_prompt: ahx_core::compaction::SUMMARIZATION_SYSTEM_PROMPT,
            messages: &messages,
            tools: &[],
            temperature: None,
            thinking_level: ahx_core::ThinkingLevel::Off,
            max_output_tokens: Some(16_384),
            session_id: None,
        });
        let expected: Value =
            serde_json::from_str(include_str!("../tests/fixtures/pi_compaction_request.json"))
                .unwrap();
        assert_eq!(body, expected);
    }

    #[test]
    fn recovery_error_classification_identifies_context_overflow() {
        let model = OpenAiCompatible::new(OpenAiConfig {
            base_url: "http://localhost:8000/v1".into(),
            api_key: None,
            model: "m".into(),
            provider: Some("fixture".into()),
            display_name: None,
            thinking: ahx_core::ThinkingSettings::default(),
            context_window: 128_000,
            max_tokens: 16_384,
            idle_timeout: Duration::from_secs(10),
            headers: Default::default(),
            supports_developer_role: None,
            stream: true,
        })
        .unwrap();
        let overflow = provider_error(
            Some(400),
            "HTTP 400: Your input exceeds the context window of this model".into(),
            None,
        );
        assert!(matches!(overflow, ModelError::Api(_)));
        assert!(!matches!(
            provider_error(Some(429), "rate limit".into(), None),
            ModelError::Api(_)
        ));
        let _ = model;
    }

    #[test]
    fn image_user_content_uses_openai_data_url_parts() {
        let message = Message::UserWithImages {
            content: "inspect".into(),
            images: vec![ImageContent {
                mime_type: "image/png".into(),
                data: "aGVsbG8=".into(),
            }],
        };
        let wire = wire_messages(
            "system",
            &[message],
            &ThinkingSettings::default(),
            ThinkingLevel::Off,
            "system",
        );
        assert_eq!(wire[1]["role"], "user");
        assert_eq!(
            wire[1]["content"][0],
            json!({"type":"text", "text":"inspect"})
        );
        assert_eq!(
            wire[1]["content"][1],
            json!({"type":"image_url", "image_url":{"url":"data:image/png;base64,aGVsbG8="}})
        );
    }

    #[test]
    fn image_tool_result_is_forwarded_as_a_follow_up_user_message() {
        let result = Message::ToolResultWithImages {
            result: ToolResultMessage {
                tool_call_id: "call-image".into(),
                tool_name: "read".into(),
                content: "Read image file [image/png]".into(),
                details: None,
                is_error: false,
                asked: Vec::new(),
            },
            images: vec![ImageContent {
                mime_type: "image/png".into(),
                data: "aGVsbG8=".into(),
            }],
        };
        let wire = wire_messages(
            "system",
            &[result],
            &ThinkingSettings::default(),
            ThinkingLevel::Off,
            "system",
        );
        assert_eq!(wire[1]["role"], "tool");
        assert_eq!(wire[1]["tool_call_id"], "call-image");
        assert_eq!(wire[2]["role"], "user");
        assert_eq!(
            wire[2]["content"][1],
            json!({"type":"image_url", "image_url":{"url":"data:image/png;base64,aGVsbG8="}})
        );
    }

    #[test]
    fn request_wire_shape_preserves_block_order_and_omits_tool_details_and_error_flag() {
        let model = OpenAiCompatible::new(OpenAiConfig {
            base_url: "http://localhost:8000/v1".into(),
            api_key: None,
            model: "m".into(),
            provider: Some("fixture".into()),
            display_name: None,
            thinking: ahx_core::ThinkingSettings::default(),
            context_window: 128_000,
            max_tokens: 16_384,
            idle_timeout: Duration::from_secs(10),
            headers: Default::default(),
            supports_developer_role: None,
            stream: false,
        })
        .unwrap();
        let messages = [
            Message::User(UserMessage {
                content: "hello".into(),
            }),
            Message::Assistant(AssistantMessage {
                api: None,
                provider: None,
                model: None,

                content: vec![
                    ContentBlock::Text {
                        text: "before".into(),
                        text_signature: None,
                    },
                    ContentBlock::ToolCall(ToolCall {
                        thought_signature: None,
                        id: "call-2".into(),
                        name: "second".into(),
                        arguments: json!({"n":2}),
                    }),
                    ContentBlock::Text {
                        text: " after".into(),
                        text_signature: None,
                    },
                    ContentBlock::ToolCall(ToolCall {
                        thought_signature: None,
                        id: "call-1".into(),
                        name: "first".into(),
                        arguments: json!({"path":"README.md"}),
                    }),
                ],
                usage: Default::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "call-2".into(),
                tool_name: "second".into(),
                content: "permission denied".into(),
                details: Some(json!({"private":"not sent"})),
                is_error: true,
                asked: Vec::new(),
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "call-1".into(),
                tool_name: "first".into(),
                content: "file data".into(),
                details: None,
                is_error: false,
                asked: Vec::new(),
            }),
            Message::Assistant(AssistantMessage {
                api: None,
                provider: None,
                model: None,

                content: vec![ContentBlock::Text {
                    text: "first round done".into(),
                    text_signature: None,
                }],
                usage: Default::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
            }),
            Message::User(UserMessage {
                content: "next turn".into(),
            }),
            Message::Assistant(AssistantMessage {
                api: None,
                provider: None,
                model: None,

                content: vec![ContentBlock::Text {
                    text: "second round".into(),
                    text_signature: None,
                }],
                usage: Default::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
            }),
        ];
        let body = model.body(CompletionRequest {
            system_prompt: "system",
            messages: &messages,
            tools: &[ahx_core::ToolDefinition {
                name: "read".into(),
                description: "Read".into(),
                parameters: json!({"type":"object"}),
            }],
            temperature: Some(0.25),
            thinking_level: ahx_core::ThinkingLevel::Medium,
            max_output_tokens: None,
            session_id: None,
        });
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"messages":[{"content":"system","role":"system"},{"content":"hello","role":"user"},{"content":"before after","role":"assistant","tool_calls":[{"function":{"arguments":"{\"n\":2}","name":"second"},"id":"call-2","type":"function"},{"function":{"arguments":"{\"path\":\"README.md\"}","name":"first"},"id":"call-1","type":"function"}]},{"content":"permission denied","role":"tool","tool_call_id":"call-2"},{"content":"file data","role":"tool","tool_call_id":"call-1"},{"content":"first round done","role":"assistant"},{"content":"next turn","role":"user"},{"content":"second round","role":"assistant"}],"model":"m","stream":false,"temperature":0.25,"tools":[{"function":{"description":"Read","name":"read","parameters":{"type":"object"}},"type":"function"}]}"#
        );
    }

    #[test]
    fn tool_only_assistant_uses_null_content() {
        let message = AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![ContentBlock::ToolCall(ToolCall {
                thought_signature: None,
                id: "call-1".into(),
                name: "read".into(),
                arguments: json!({"path":"a"}),
            })],
            usage: Default::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
        };
        let config = ahx_core::ThinkingSettings::default();
        let wire = wire_messages(
            "system",
            &[Message::Assistant(message)],
            &config,
            ahx_core::ThinkingLevel::Off,
            "system",
        );
        assert_eq!(wire[1]["content"], Value::Null);
    }

    #[test]
    fn display_name_does_not_change_wire_model_id() {
        let model = OpenAiCompatible::new(OpenAiConfig {
            base_url: "http://localhost:8000/v1".into(),
            api_key: None,
            headers: Default::default(),
            model: "vendor/model-id".into(),
            provider: Some("fixture".into()),
            display_name: Some("Friendly Model Name".into()),
            supports_developer_role: None,
            thinking: ahx_core::ThinkingSettings::default(),
            context_window: 128_000,
            max_tokens: 16_384,
            idle_timeout: Duration::from_secs(10),
            stream: true,
        })
        .unwrap();
        assert_eq!(Model::name(&model), "Friendly Model Name");
        let body = model.body(CompletionRequest {
            system_prompt: "system prompt",
            messages: &[],
            tools: &[],
            temperature: None,
            thinking_level: ahx_core::ThinkingLevel::Medium,
            max_output_tokens: None,
            session_id: None,
        });
        assert_eq!(body["model"], "vendor/model-id");
        assert_eq!(
            body["messages"],
            json!([{"role":"system", "content":"system prompt"}])
        );
    }
}
