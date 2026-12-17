use super::{OpenBlock, Reply};
use ahx_core::{ContentBlock, ModelError, StopReason, StreamDelta, ToolCall};
use serde_json::Value;

impl Reply {
    pub(super) fn start_block(
        &mut self,
        event: &Value,
        on_delta: &mut dyn FnMut(StreamDelta),
    ) -> Result<(), ModelError> {
        let wire_index = event["index"]
            .as_u64()
            .ok_or_else(|| ModelError::Response("Anthropic content block has no index".into()))?;
        let block = &event["content_block"];
        let (content, partial_json) = match block["type"].as_str().unwrap_or_default() {
            "text" => {
                let text = block["text"].as_str().unwrap_or_default().to_owned();
                if !text.is_empty() {
                    on_delta(StreamDelta::Text(text.clone()));
                }
                (
                    ContentBlock::Text {
                        text,
                        text_signature: None,
                    },
                    String::new(),
                )
            }
            "thinking" => {
                let thinking = block["thinking"].as_str().unwrap_or_default().to_owned();
                if !thinking.is_empty() {
                    on_delta(StreamDelta::Thinking(thinking.clone()));
                }
                let signature = block
                    .get("signature")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                (
                    ContentBlock::Thinking {
                        thinking,
                        thinking_signature: signature,
                        redacted: false,
                    },
                    String::new(),
                )
            }
            "redacted_thinking" => (
                ContentBlock::Thinking {
                    thinking: "[Reasoning redacted]".into(),
                    thinking_signature: block
                        .get("data")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    redacted: true,
                },
                String::new(),
            ),
            "tool_use" => {
                let call = ToolCall {
                    id: block["id"].as_str().unwrap_or_default().into(),
                    name: block["name"].as_str().unwrap_or_default().into(),
                    arguments: block
                        .get("input")
                        .cloned()
                        .filter(|value| value.is_object())
                        .unwrap_or_else(|| serde_json::json!({})),
                    thought_signature: None,
                };
                (ContentBlock::ToolCall(call), String::new())
            }
            other => {
                return Err(ModelError::Response(format!(
                    "unsupported Anthropic content block: {other}"
                )));
            }
        };
        let content_index = self.content.len();
        self.content.push(content);
        self.open_blocks.insert(
            wire_index,
            OpenBlock {
                content_index,
                partial_json,
            },
        );
        Ok(())
    }

    pub(super) fn delta(
        &mut self,
        event: &Value,
        on_delta: &mut dyn FnMut(StreamDelta),
    ) -> Result<(), ModelError> {
        let wire_index = event["index"]
            .as_u64()
            .ok_or_else(|| ModelError::Response("Anthropic content delta has no index".into()))?;
        let open = self.open_blocks.get_mut(&wire_index).ok_or_else(|| {
            ModelError::Response(format!("Anthropic content block {wire_index} is not open"))
        })?;
        let block = self.content.get_mut(open.content_index).ok_or_else(|| {
            ModelError::Response("Anthropic content block index is invalid".into())
        })?;
        let delta = &event["delta"];
        match (block, delta["type"].as_str().unwrap_or_default()) {
            (ContentBlock::Text { text, .. }, "text_delta") => {
                let part = delta["text"].as_str().unwrap_or_default();
                text.push_str(part);
                on_delta(StreamDelta::Text(part.to_owned()));
            }
            (ContentBlock::Thinking { thinking, .. }, "thinking_delta") => {
                let part = delta["thinking"].as_str().unwrap_or_default();
                thinking.push_str(part);
                on_delta(StreamDelta::Thinking(part.to_owned()));
            }
            (
                ContentBlock::Thinking {
                    thinking_signature, ..
                },
                "signature_delta",
            ) => {
                thinking_signature
                    .get_or_insert_with(String::new)
                    .push_str(delta["signature"].as_str().unwrap_or_default());
            }
            (ContentBlock::ToolCall(_), "input_json_delta") => {
                open.partial_json
                    .push_str(delta["partial_json"].as_str().unwrap_or_default());
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn stop_block(&mut self, event: &Value) -> Result<(), ModelError> {
        let Some(wire_index) = event["index"].as_u64() else {
            return Ok(());
        };
        let Some(open) = self.open_blocks.remove(&wire_index) else {
            return Ok(());
        };
        if open.partial_json.is_empty() {
            return Ok(());
        }
        let ContentBlock::ToolCall(call) = &mut self.content[open.content_index] else {
            return Ok(());
        };
        let arguments: Value = serde_json::from_str(&open.partial_json).map_err(|error| {
            ModelError::Response(format!("invalid Anthropic tool input: {error}"))
        })?;
        if !arguments.is_object() {
            return Err(ModelError::Response(
                "Anthropic tool input must be an object".into(),
            ));
        }
        call.arguments = arguments;
        Ok(())
    }

    pub(super) fn message_delta(&mut self, event: &Value) {
        let delta = &event["delta"];
        self.stop_reason = match delta["stop_reason"].as_str() {
            Some("end_turn" | "stop_sequence" | "pause_turn") => Some(StopReason::Stop),
            Some("max_tokens") => Some(StopReason::Length),
            Some("tool_use") => Some(StopReason::ToolUse),
            Some("refusal" | "sensitive") => {
                self.error_message = Some(
                    delta["stop_details"]["explanation"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| "The model refused to complete the request".into()),
                );
                Some(StopReason::Error)
            }
            Some(reason) => {
                self.error_message = Some(format!("Unhandled stop reason: {reason}"));
                Some(StopReason::Error)
            }
            None => self.stop_reason,
        };
        let usage = &event["usage"];
        if let Some(input) = usage.get("input_tokens").and_then(Value::as_u64) {
            self.usage.input = input;
        }
        if let Some(output) = usage.get("output_tokens").and_then(Value::as_u64) {
            self.usage.output = output;
        }
        if let Some(value) = usage.get("cache_read_input_tokens").and_then(Value::as_u64) {
            self.usage.cache_read = value;
        }
        if let Some(value) = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
        {
            self.usage.cache_write = value;
        }
        self.usage.total_tokens = self
            .usage
            .input
            .saturating_add(self.usage.output)
            .saturating_add(self.usage.cache_read)
            .saturating_add(self.usage.cache_write);
    }
}
