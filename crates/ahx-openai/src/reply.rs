use ahx_core::{ChatMessage, CompletionResponse, ModelError, ToolCall, Usage};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<Usage>,
    error: Option<Value>,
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

#[derive(Default)]
pub(super) struct Reply {
    content: String,
    calls: BTreeMap<usize, PendingCall>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

impl Reply {
    pub(super) fn push(
        &mut self,
        data: &str,
        on_text: &mut dyn FnMut(&str),
    ) -> Result<(), ModelError> {
        let chunk: Chunk =
            serde_json::from_str(data).map_err(|e| ModelError::Response(e.to_string()))?;
        if let Some(error) = chunk.error {
            return Err(ModelError::Api(
                error["message"].as_str().unwrap_or("unknown error").into(),
            ));
        }
        if let Some(usage) = chunk.usage {
            self.usage = Some(usage);
        }
        let Some(choice) = chunk.choices.into_iter().find(|c| c.index == 0) else {
            return Ok(());
        };
        if choice.finish_reason.is_some() {
            self.finish_reason = choice.finish_reason;
        }
        let Some(delta) = choice.delta else {
            return Ok(());
        };
        if let Some(text) = delta.content.or(delta.refusal).filter(|s| !s.is_empty()) {
            on_text(&text);
            self.content.push_str(&text);
        }
        for (i, part) in delta.tool_calls.unwrap_or_default().into_iter().enumerate() {
            let call = self.calls.entry(part.index.unwrap_or(i)).or_default();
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

    pub(super) fn finish(self) -> Result<CompletionResponse, ModelError> {
        let mut calls = Vec::new();
        for call in self.calls.into_values() {
            let arguments: Value = serde_json::from_str(&call.arguments).map_err(|e| {
                ModelError::Response(format!("invalid arguments for '{}': {e}", call.name))
            })?;
            if !arguments.is_object() {
                return Err(ModelError::Response(
                    "expected a JSON object for tool arguments".into(),
                ));
            }
            calls.push(ToolCall {
                id: call.id,
                name: call.name,
                arguments,
            });
        }
        if calls.is_empty()
            && (self.content.is_empty() || self.finish_reason.as_deref() == Some("tool_calls"))
        {
            return Err(ModelError::Response(
                "missing assistant content or tool calls".into(),
            ));
        }
        Ok(CompletionResponse {
            message: ChatMessage::assistant_with_tools(self.content, calls),
            usage: self.usage,
            finish_reason: self.finish_reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_streamed_text_and_tool_arguments() {
        let mut reply = Reply::default();
        let mut text = String::new();
        let mut sink = |part: &str| text.push_str(part);
        reply
            .push(
                r#"{"choices":[{"index":0,"delta":{"content":"read "}}]}"#,
                &mut sink,
            )
            .unwrap();
        reply
            .push(
                r#"{"choices":[{"index":0,"delta":{"content":"file"}}]}"#,
                &mut sink,
            )
            .unwrap();
        let first = serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"read_file","arguments":"{\"path\":\"a"}}]}}]});
        reply.push(&first.to_string(), &mut sink).unwrap();
        let second = serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":".txt\"}"}}]},"finish_reason":"tool_calls"}]});
        reply.push(&second.to_string(), &mut sink).unwrap();
        let response = reply.finish().unwrap();

        assert_eq!(text, "read file");
        assert_eq!(response.message.tool_calls[0].name, "read_file");
        assert_eq!(response.message.tool_calls[0].arguments["path"], "a.txt");
    }

    #[test]
    fn accepts_non_stream_chat_completion_shape() {
        let mut reply = Reply::default();
        let mut sink = |_: &str| {};
        reply.push(r#"{"choices":[{"index":0,"message":{"content":"done"},"finish_reason":"stop"}],"usage":{"total_tokens":3}}"#, &mut sink).unwrap();
        let response = reply.finish().unwrap();
        assert_eq!(response.message.content, "done");
        assert_eq!(response.usage.unwrap().total_tokens, 3);
    }
}
