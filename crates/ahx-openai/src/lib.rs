mod reply;

use ahx_core::{
    AssistantMessage, CompletionRequest, Message, Model, ModelError, TextSink, ToolResultMessage,
    UserMessage, async_trait,
};
use eventsource_stream::{EventStreamError, Eventsource};
use futures::TryStreamExt;
use reply::Reply;
use reqwest::{Client, Url, header, redirect};
use serde_json::{Value, json};
use std::time::Duration;

// 地址不通时尽快失败，不必等满空闲超时。固定值，不做成配置项。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

pub struct OpenAiConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub model: String,
    pub display_name: Option<String>,
    /// 空闲超时：等响应头的最长时间，以及响应体相邻两次数据之间的最长间隔。
    /// 不限制总时长：只要数据还在来，长回复和推理模型就不会被切断。
    pub idle_timeout: Duration,
    pub stream: bool,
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
        let mut body = json!({
            "model": self.config.model,
            "stream": self.config.stream,
            "messages": wire_messages(request.system_prompt, request.messages),
        });
        if self.config.stream {
            body["stream_options"] = json!({"include_usage":true});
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
            return ModelError::Request(error.to_string());
        }
        let idle = self.config.idle_timeout.as_secs_f64();
        ModelError::Request(match phase {
            Phase::Headers if error.is_connect() => format!(
                "timed out connecting after {}s (connect timeout)",
                CONNECT_TIMEOUT.as_secs()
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
        })
    }
}

fn wire_messages(system_prompt: &str, messages: &[Message]) -> Vec<Value> {
    let mut wire = vec![json!({"role":"system", "content":system_prompt})];
    wire.extend(messages.iter().map(|message| match message {
        Message::User(UserMessage { content }) => json!({"role":"user", "content":content}),
        Message::Assistant(message) => {
            let text = message.text();
            let calls: Vec<_> = message.tool_calls().collect();
            let mut wire = json!({"role":"assistant", "content":text});
            if !calls.is_empty() {
                if text.is_empty() {
                    wire["content"] = Value::Null;
                }
                wire["tool_calls"] = Value::Array(calls.into_iter().map(|call| json!({
                    "type":"function",
                    "id":call.id,
                    "function":{"name":call.name, "arguments":call.arguments.to_string()},
                })).collect());
            }
            wire
        }
        Message::ToolResult(ToolResultMessage {
            tool_call_id,
            content,
            ..
        }) => json!({
            "role":"tool",
            "content":content,
            "tool_call_id":tool_call_id,
        }),
    }));
    wire
}

#[async_trait]
impl Model for OpenAiCompatible {
    fn name(&self) -> &str {
        self.config
            .display_name
            .as_deref()
            .unwrap_or(&self.config.model)
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let mut post = self
            .client
            .post(self.endpoint.clone())
            .json(&self.body(request));
        if let Some(key) = &self.config.api_key {
            post = post.bearer_auth(key);
        }
        let response = post
            .send()
            .await
            .map_err(|error| self.transport(error, Phase::Headers))?;
        let status = response.status();
        if !status.is_success() {
            let error = response.json::<Value>().await.unwrap_or_default();
            let detail = error["error"]["message"].as_str().unwrap_or_default();
            return Err(ModelError::Api(format!(
                "HTTP {status}: {}",
                detail.chars().take(512).collect::<String>()
            )));
        }

        let is_sse = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let mut reply = Reply::default();
        if is_sse {
            let mut stream = response.bytes_stream().eventsource();
            // eventsource 把 reqwest 的错误包在 Transport 里，取出来才能判断是不是超时。
            while let Some(event) = stream.try_next().await.map_err(|error| match error {
                EventStreamError::Transport(error) => self.transport(error, Phase::Stream),
                other => ModelError::Request(other.to_string()),
            })? {
                if event.data.trim() == "[DONE]" {
                    return reply.finish();
                }
                reply.push(&event.data, on_text)?;
            }
            if !reply.has_finished() {
                return Err(ModelError::Response(
                    "stream interrupted before completion".into(),
                ));
            }
        } else {
            let text = response
                .text()
                .await
                .map_err(|error| self.transport(error, Phase::Body))?;
            reply.push(&text, on_text)?;
        }
        reply.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahx_core::{ContentBlock, StopReason, ToolCall};

    #[test]
    fn request_wire_shape_preserves_block_order_and_omits_tool_details_and_error_flag() {
        let model = OpenAiCompatible::new(OpenAiConfig {
            base_url: "http://localhost:8000/v1".into(),
            api_key: None,
            model: "m".into(),
            display_name: None,
            idle_timeout: Duration::from_secs(10),
            stream: false,
        })
        .unwrap();
        let messages = [
            Message::User(UserMessage {
                content: "hello".into(),
            }),
            Message::Assistant(AssistantMessage {
                content: vec![
                    ContentBlock::Text {
                        text: "before".into(),
                    },
                    ContentBlock::ToolCall(ToolCall {
                        id: "call-2".into(),
                        name: "second".into(),
                        arguments: json!({"n":2}),
                    }),
                    ContentBlock::Text {
                        text: " after".into(),
                    },
                    ContentBlock::ToolCall(ToolCall {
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
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "call-1".into(),
                tool_name: "first".into(),
                content: "file data".into(),
                details: None,
                is_error: false,
            }),
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "first round done".into(),
                }],
                usage: Default::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
            }),
            Message::User(UserMessage {
                content: "next turn".into(),
            }),
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "second round".into(),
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
        });
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"messages":[{"content":"system","role":"system"},{"content":"hello","role":"user"},{"content":"before after","role":"assistant","tool_calls":[{"function":{"arguments":"{\"n\":2}","name":"second"},"id":"call-2","type":"function"},{"function":{"arguments":"{\"path\":\"README.md\"}","name":"first"},"id":"call-1","type":"function"}]},{"content":"permission denied","role":"tool","tool_call_id":"call-2"},{"content":"file data","role":"tool","tool_call_id":"call-1"},{"content":"first round done","role":"assistant"},{"content":"next turn","role":"user"},{"content":"second round","role":"assistant"}],"model":"m","stream":false,"temperature":0.25,"tools":[{"function":{"description":"Read","name":"read","parameters":{"type":"object"}},"type":"function"}]}"#
        );
    }

    #[test]
    fn tool_only_assistant_uses_null_content() {
        let message = AssistantMessage {
            content: vec![ContentBlock::ToolCall(ToolCall {
                id: "call-1".into(),
                name: "read".into(),
                arguments: json!({"path":"a"}),
            })],
            usage: Default::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
        };
        let wire = wire_messages("system", &[Message::Assistant(message)]);
        assert_eq!(wire[1]["content"], Value::Null);
    }

    #[test]
    fn display_name_does_not_change_wire_model_id() {
        let model = OpenAiCompatible::new(OpenAiConfig {
            base_url: "http://localhost:8000/v1".into(),
            api_key: None,
            model: "vendor/model-id".into(),
            display_name: Some("Friendly Model Name".into()),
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
        });
        assert_eq!(body["model"], "vendor/model-id");
        assert_eq!(
            body["messages"],
            json!([{"role":"system", "content":"system prompt"}])
        );
    }
}
