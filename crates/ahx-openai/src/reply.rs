use ahx_core::{
    AssistantMessage, ContentBlock, ModelError, StopReason, StreamDelta, ToolCall, Usage,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<WireUsage>,
    error: Option<Value>,
}

fn classify_api_error(error: &Value) -> ModelError {
    let detail = error["message"].as_str().unwrap_or("unknown error");
    let message = match crate::error_code(error, detail).trim() {
        "" => detail.to_owned(),
        code => format!("{code}: {detail}"),
    };
    let text = format!("{message} {error}").to_ascii_lowercase();
    let quota = [
        "insufficient_quota",
        "quota exceeded",
        "out of budget",
        "billing",
        "usage limit",
    ]
    .iter()
    .any(|pattern| text.contains(pattern));
    if quota {
        ModelError::Api(message)
    } else if [
        "overloaded",
        "rate limit",
        "rate_limit",
        "too many requests",
        "temporarily unavailable",
        "server error",
        "internal error",
        "upstream",
        "gateway_queue_full",
    ]
    .iter()
    .any(|pattern| text.contains(pattern))
    {
        ModelError::RetryableApi {
            message,
            status: None,
            retry_after_ms: None,
        }
    } else {
        ModelError::Api(message)
    }
}

#[derive(Default, Deserialize)]
struct WirePromptTokenDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Default, Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    prompt_tokens_details: Option<WirePromptTokenDetails>,
    prompt_cache_hit_tokens: Option<u64>,
    cached_tokens: Option<u64>,
}

impl From<WireUsage> for Usage {
    fn from(value: WireUsage) -> Self {
        let cache_read = value
            .prompt_tokens_details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .or(value.prompt_cache_hit_tokens)
            .or(value.cached_tokens)
            .unwrap_or_default();
        let cache_write = value
            .prompt_tokens_details
            .and_then(|details| details.cache_write_tokens)
            .unwrap_or_default();
        let input = value
            .prompt_tokens
            .saturating_sub(cache_read)
            .saturating_sub(cache_write);
        Self {
            input,
            output: value.completion_tokens,
            cache_read,
            cache_write,
            total_tokens: input
                .saturating_add(value.completion_tokens)
                .saturating_add(cache_read)
                .saturating_add(cache_write),
        }
    }
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: usize,
    #[serde(alias = "message")]
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
    refusal: Option<String>,
    reasoning_content: Option<Value>,
    reasoning: Option<Value>,
    reasoning_text: Option<Value>,
    tool_calls: Option<Vec<CallDelta>>,
}

#[derive(Deserialize)]
struct CallDelta {
    index: Option<usize>,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    arguments: String,
}

enum PendingBlock {
    Text(String),
    Thinking(String),
    Tool(usize),
}

#[derive(Default)]
pub(super) struct Reply {
    api: Option<String>,
    model: Option<String>,
    content: String,
    thinking: String,
    order: Vec<PendingBlock>,
    calls: BTreeMap<usize, PendingCall>,
    finish_reason: Option<String>,
    usage: Usage,
}

impl Reply {
    pub(super) fn set_identity(&mut self, api: &str, model: &str) {
        self.api = Some(api.to_owned());
        self.model = Some(model.to_owned());
    }

    pub(super) fn push(
        &mut self,
        data: &str,
        on_delta: &mut dyn FnMut(StreamDelta),
    ) -> Result<(), ModelError> {
        let chunk: Chunk =
            serde_json::from_str(data).map_err(|error| ModelError::Response(error.to_string()))?;
        if let Some(error) = chunk.error {
            return Err(classify_api_error(&error));
        }
        if let Some(usage) = chunk.usage {
            self.usage = usage.into();
            on_delta(StreamDelta::Usage(self.usage.clone()));
        }
        let Some(choice) = chunk.choices.into_iter().find(|choice| choice.index == 0) else {
            return Ok(());
        };
        if choice.finish_reason.is_some() {
            self.finish_reason = choice.finish_reason;
        }
        let Some(delta) = choice.delta else {
            return Ok(());
        };
        let reasoning = delta
            .reasoning_content
            .into_iter()
            .chain(delta.reasoning)
            .chain(delta.reasoning_text)
            .find_map(|value| {
                value
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
            });
        if let Some(text) = reasoning {
            if let Some(PendingBlock::Thinking(existing)) = self.order.last_mut() {
                existing.push_str(&text);
            } else {
                self.order.push(PendingBlock::Thinking(text.clone()));
            }
            on_delta(StreamDelta::Thinking(text.clone()));
            self.thinking.push_str(&text);
        }
        if let Some(text) = delta
            .content
            .or(delta.refusal)
            .filter(|text| !text.is_empty())
        {
            if let Some(PendingBlock::Text(existing)) = self.order.last_mut() {
                existing.push_str(&text);
            } else {
                self.order.push(PendingBlock::Text(text.clone()));
            }
            on_delta(StreamDelta::Text(text.clone()));
            self.content.push_str(&text);
        }
        for (index, part) in delta.tool_calls.unwrap_or_default().into_iter().enumerate() {
            let index = part.index.unwrap_or(index);
            if !self
                .order
                .iter()
                .any(|block| matches!(block, PendingBlock::Tool(existing) if *existing == index))
            {
                self.order.push(PendingBlock::Tool(index));
            }
            let call = self.calls.entry(index).or_default();
            if let Some(id) = part.id {
                call.id.push_str(&id);
            }
            if let Some(function) = part.function {
                call.name
                    .push_str(function.name.as_deref().unwrap_or_default());
                call.arguments
                    .push_str(function.arguments.as_deref().unwrap_or_default());
            }
        }
        Ok(())
    }

    pub(super) fn has_finished(&self) -> bool {
        self.finish_reason.is_some()
    }

    pub(super) fn finish(self) -> Result<AssistantMessage, ModelError> {
        let mut calls = BTreeMap::new();
        for (index, call) in self.calls {
            let arguments: Value = serde_json::from_str(&call.arguments).map_err(|error| {
                ModelError::Response(format!("invalid arguments for '{}': {error}", call.name))
            })?;
            if !arguments.is_object() {
                return Err(ModelError::Response(
                    "expected a JSON object for tool arguments".into(),
                ));
            }
            calls.insert(
                index,
                ToolCall {
                    thought_signature: None,
                    id: call.id,
                    name: call.name,
                    arguments,
                },
            );
        }
        if calls.is_empty() && self.content.is_empty() && self.thinking.is_empty() {
            return Err(ModelError::Response(
                "missing assistant content or tool calls".into(),
            ));
        }
        let stop_reason = match self.finish_reason.as_deref() {
            Some("content_filter") => {
                return Err(ModelError::Response(
                    "incomplete reply: content_filter".into(),
                ));
            }
            Some("length") => StopReason::Length,
            _ if !calls.is_empty() => StopReason::ToolUse,
            _ => StopReason::Stop,
        };
        let mut content = Vec::new();
        for block in self.order {
            match block {
                PendingBlock::Text(text) => content.push(ContentBlock::Text {
                    text,
                    text_signature: None,
                }),
                PendingBlock::Thinking(thinking) => {
                    content.push(ContentBlock::Thinking {
                        thinking,
                        thinking_signature: None,
                        redacted: false,
                    });
                }
                PendingBlock::Tool(_) => {}
            }
        }
        for call in calls.into_values() {
            content.push(ContentBlock::ToolCall(call));
        }
        if content.is_empty() && !self.content.is_empty() {
            content.push(ContentBlock::Text {
                text: self.content,
                text_signature: None,
            });
        }
        Ok(AssistantMessage {
            api: self.api,
            provider: None,
            model: self.model,
            content,
            usage: self.usage,
            stop_reason,
            error_message: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahx_core::StreamDelta;
    use serde_json::json;

    #[test]
    fn a_whole_reply_reads_the_same_as_a_streamed_one() {
        let usage = json!({
            "prompt_tokens":100, "completion_tokens":10,
            "prompt_tokens_details":{"cached_tokens":30}
        });
        let chunk = |delta: Value| json!({"choices":[{"index":0, "delta":delta}]});
        let streamed = [
            chunk(json!({"role":"assistant", "reasoning_content":"think"})),
            chunk(json!({"reasoning_content":"ing"})),
            chunk(json!({"content":"hel"})),
            chunk(json!({"content":"lo"})),
            chunk(
                json!({"tool_calls":[{"index":0, "id":"a", "function":{"name":"read", "arguments":"{\"pa"}}]}),
            ),
            chunk(json!({"tool_calls":[{"index":0, "function":{"arguments":"th\":\"x\"}"}}]})),
            chunk(
                json!({"tool_calls":[{"index":1, "id":"b", "function":{"name":"bash", "arguments":"{}"}}]}),
            ),
            json!({"choices":[{"index":0, "delta":{}, "finish_reason":"tool_calls"}]}),
            json!({"choices":[], "usage":usage}),
        ];
        // 整条回复里的工具调用没有 index。
        let whole = json!({
            "choices":[{"index":0, "finish_reason":"tool_calls", "message":{
                "role":"assistant", "content":"hello", "reasoning_content":"thinking",
                "tool_calls":[
                    {"id":"a", "type":"function", "function":{"name":"read", "arguments":"{\"path\":\"x\"}"}},
                    {"id":"b", "type":"function", "function":{"name":"bash", "arguments":"{}"}}
                ]
            }}],
            "usage":usage
        });

        let read = |chunks: &[Value]| {
            let mut reply = Reply::default();
            let mut deltas = Vec::new();
            for chunk in chunks {
                reply
                    .push(&chunk.to_string(), &mut |delta| deltas.push(delta))
                    .unwrap();
            }
            (reply.finish().unwrap(), deltas)
        };
        let used = StreamDelta::Usage(Usage {
            input: 70,
            output: 10,
            cache_read: 30,
            cache_write: 0,
            total_tokens: 110,
        });
        let (whole, deltas) = read(&[whole]);
        let (expected, streamed) = read(&streamed);
        assert_eq!(whole, expected);
        assert_eq!(streamed.last(), Some(&used));
        assert_eq!(
            deltas,
            [
                used,
                StreamDelta::Thinking("thinking".into()),
                StreamDelta::Text("hello".into()),
            ]
        );
    }

    #[test]
    fn cached_prompt_usage_matches_pi_node_fixture() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/pi_completions_cached_usage.json"
        ))
        .unwrap();
        let chunk = json!({
            "choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}],
            "usage":fixture["wire"]
        });
        let mut reply = Reply::default();
        reply.push(&chunk.to_string(), &mut |_| {}).unwrap();
        let message = reply.finish().unwrap();
        let expected = &fixture["expected"];
        assert_eq!(message.usage.input, expected["input"].as_u64().unwrap());
        assert_eq!(message.usage.output, expected["output"].as_u64().unwrap());
        assert_eq!(
            message.usage.cache_read,
            expected["cache_read"].as_u64().unwrap()
        );
        assert_eq!(
            message.usage.cache_write,
            expected["cache_write"].as_u64().unwrap()
        );
        assert_eq!(
            message.usage.total_tokens,
            expected["total_tokens"].as_u64().unwrap()
        );
    }

    #[test]
    fn cached_prompt_usage_accepts_provider_aliases() {
        for key in ["prompt_cache_hit_tokens", "cached_tokens"] {
            let usage = serde_json::json!({
                "prompt_tokens": 50,
                "completion_tokens": 10,
                key: 12
            });
            let mut reply = Reply::default();
            let chunk = serde_json::json!({
                "choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}],
                "usage":usage
            });
            reply.push(&chunk.to_string(), &mut |_| {}).unwrap();
            let message = reply.finish().unwrap();
            assert_eq!(message.usage.input, 38, "{key}");
            assert_eq!(message.usage.cache_read, 12, "{key}");
            assert_eq!(message.usage.cache_write, 0, "{key}");
            assert_eq!(message.usage.total_tokens, 60, "{key}");
        }
    }

    #[test]
    fn classifies_transient_and_quota_api_errors() {
        let transient = classify_api_error(&json!({"message":"rate limit exceeded"}));
        assert!(matches!(transient, ModelError::RetryableApi { .. }));
        let queued = classify_api_error(
            &json!({"code":"gateway_queue_full","message":"Too many pending requests"}),
        );
        assert!(matches!(queued, ModelError::RetryableApi { .. }));
        let quota = classify_api_error(&json!({"code":"insufficient_quota","message":"quota"}));
        assert!(matches!(quota, ModelError::Api(_)));
        let invalid = classify_api_error(&json!({"message":"invalid parameter"}));
        assert!(matches!(invalid, ModelError::Api(message) if message == "invalid parameter"));
        // 说明只有中文时，靠错误码才看得出是哪种错。
        let blocked = classify_api_error(&json!({"code":"content_blocked","message":"请换个说法"}));
        assert!(
            matches!(blocked, ModelError::Api(message) if message == "content_blocked: 请换个说法")
        );
    }
    #[test]
    fn streams_reasoning_aliases_before_text_and_keeps_ordered_blocks() {
        let mut reply = Reply::default();
        let mut deltas = Vec::new();
        let mut sink = |delta| deltas.push(delta);
        reply
            .push(
                r#"{"choices":[{"index":0,"delta":{"reasoning_content":"consider "}}]}"#,
                &mut sink,
            )
            .unwrap();
        reply
            .push(
                r#"{"choices":[{"index":0,"delta":{"content":"answer"}}]}"#,
                &mut sink,
            )
            .unwrap();
        reply
            .push(
                r#"{"choices":[{"index":0,"delta":{"reasoning":"again"},"finish_reason":"stop"}]}"#,
                &mut sink,
            )
            .unwrap();
        let message = reply.finish().unwrap();
        assert_eq!(
            message.content,
            [
                ContentBlock::Thinking {
                    thinking_signature: None,
                    redacted: false,

                    thinking: "consider ".into()
                },
                ContentBlock::Text {
                    text: "answer".into(),
                    text_signature: None,
                },
                ContentBlock::Thinking {
                    thinking_signature: None,
                    redacted: false,

                    thinking: "again".into()
                },
            ]
        );
        assert_eq!(message.text(), "answer");
        assert_eq!(
            deltas,
            [
                StreamDelta::Thinking("consider ".into()),
                StreamDelta::Text("answer".into()),
                StreamDelta::Thinking("again".into()),
            ]
        );
    }

    #[test]
    fn merges_text_and_preserves_tool_call_order() {
        let mut reply = Reply::default();
        let mut text = String::new();
        let mut sink = |delta| {
            if let StreamDelta::Text(part) = delta {
                text.push_str(&part);
            }
        };
        reply
            .push(
                r#"{"choices":[{"index":0,"delta":{"content":"before "}}]}"#,
                &mut sink,
            )
            .unwrap();
        reply
            .push(
                r#"{"choices":[{"index":0,"delta":{"content":"after"}}]}"#,
                &mut sink,
            )
            .unwrap();
        let first = serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":1,"id":"call-","function":{"name":"sec","arguments":"{\"n\""}},
            {"index":0,"id":"call-1","function":{"name":"first","arguments":"{\"path\":\"a"}}
        ]}}]});
        reply.push(&first.to_string(), &mut sink).unwrap();
        let second = serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":1,"id":"2","function":{"name":"ond","arguments":":2}"}},
            {"index":0,"function":{"arguments":".txt\"}"}}
        ]},"finish_reason":"tool_calls"}]});
        reply.push(&second.to_string(), &mut sink).unwrap();
        let message = reply.finish().unwrap();

        assert_eq!(text, "before after");
        assert_eq!(
            message.content[0],
            ContentBlock::Text {
                text: "before after".into(),
                text_signature: None,
            }
        );
        let calls: Vec<_> = message.tool_calls().collect();
        assert_eq!(
            calls
                .iter()
                .map(|call| call.id.as_str())
                .collect::<Vec<_>>(),
            ["call-1", "call-2"]
        );
        assert_eq!(
            calls
                .iter()
                .map(|call| call.name.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert_eq!(calls[0].arguments["path"], "a.txt");
        assert_eq!(calls[1].arguments["n"], 2);
        assert_eq!(message.stop_reason, StopReason::ToolUse);
    }

    #[test]
    fn non_stream_tool_only_reply_has_null_wire_content_shape_and_default_usage() {
        let mut reply = Reply::default();
        let mut sink = |_: StreamDelta| {};
        reply
            .push(r#"{"choices":[{"index":0,"message":{"content":null,"tool_calls":[{"id":"call-1","function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]},"finish_reason":"tool_calls"}]}"#, &mut sink)
            .unwrap();
        let message = reply.finish().unwrap();
        assert_eq!(message.content.len(), 1);
        assert_eq!(message.tool_calls().next().unwrap().arguments["path"], "a");
        assert_eq!(message.usage, Usage::default());
    }

    #[test]
    fn maps_wire_usage_to_neutral_usage() {
        let mut reply = Reply::default();
        let mut sink = |_: StreamDelta| {};
        reply
            .push(r#"{"choices":[{"index":0,"message":{"content":"done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}"#, &mut sink)
            .unwrap();
        let message = reply.finish().unwrap();
        assert_eq!(message.text(), "done");
        assert_eq!(
            message.usage,
            Usage {
                cache_read: 0,
                cache_write: 0,

                input: 4,
                output: 2,
                total_tokens: 6
            }
        );
        assert_eq!(message.stop_reason, StopReason::Stop);
    }
}
