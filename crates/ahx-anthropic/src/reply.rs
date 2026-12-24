mod blocks;

use ahx_core::{AssistantMessage, ContentBlock, ModelError, StopReason, StreamDelta, Usage};
use serde_json::Value;
use std::collections::HashMap;

pub(super) struct OpenBlock {
    pub(super) content_index: usize,
    pub(super) partial_json: String,
}

pub(super) struct Reply {
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) content: Vec<ContentBlock>,
    pub(super) open_blocks: HashMap<u64, OpenBlock>,
    pub(super) usage: Usage,
    pub(super) stop_reason: Option<StopReason>,
    pub(super) error_message: Option<String>,
    started: bool,
    ended: bool,
}

impl Reply {
    pub(super) fn new(provider: String, model: String) -> Self {
        Self {
            provider,
            model,
            content: Vec::new(),
            open_blocks: HashMap::new(),
            usage: Usage::default(),
            stop_reason: None,
            error_message: None,
            started: false,
            ended: false,
        }
    }

    pub(super) fn parse_error(&self, data: &str) -> ModelError {
        let parsed: Value = serde_json::from_str(data).unwrap_or_default();
        let error = &parsed["error"];
        let kind = error["type"].as_str().unwrap_or_default();
        let detail = error["message"].as_str().unwrap_or(data);
        let message = match crate::error_code(error, detail) {
            Some(code) => format!("{code}: {detail}"),
            None => detail.to_owned(),
        };
        if matches!(kind, "overloaded_error" | "rate_limit_error") {
            ModelError::RetryableApi {
                message,
                status: None,
                retry_after_ms: None,
            }
        } else {
            ModelError::Api(message)
        }
    }

    pub(super) fn push(
        &mut self,
        data: &str,
        on_delta: &mut dyn FnMut(StreamDelta),
    ) -> Result<(), ModelError> {
        let event: Value =
            serde_json::from_str(data).map_err(|error| ModelError::Response(error.to_string()))?;
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                self.started = true;
                let usage = &event["message"]["usage"];
                self.usage.input = number(usage, "input_tokens");
                self.usage.output = number(usage, "output_tokens");
                self.usage.cache_read = number(usage, "cache_read_input_tokens");
                self.usage.cache_write = number(usage, "cache_creation_input_tokens");
                self.report_usage(on_delta);
            }
            "content_block_start" => {
                let index = event["index"].as_u64().ok_or_else(|| {
                    ModelError::Response("Anthropic content block has no index".into())
                })?;
                self.start_block(index, &event["content_block"], on_delta)?;
            }
            "content_block_delta" => self.delta(&event, on_delta)?,
            "content_block_stop" => self.stop_block(&event)?,
            "message_delta" => self.message_delta(&event["delta"], &event["usage"], on_delta),
            "message_stop" => self.ended = true,
            _ => {}
        }
        Ok(())
    }

    /// 非流式的整条回复，内容同流式拼完之后的消息。
    pub(super) fn push_whole(
        &mut self,
        data: &str,
        on_delta: &mut dyn FnMut(StreamDelta),
    ) -> Result<(), ModelError> {
        let message: Value =
            serde_json::from_str(data).map_err(|error| broken_reply(&error, data))?;
        // 有的网关出错时也回 200。
        if message.get("error").is_some_and(|error| !error.is_null()) {
            return Err(self.parse_error(data));
        }

        self.started = true;
        let blocks = message["content"].as_array().into_iter().flatten();
        for (index, block) in (0..).zip(blocks) {
            self.start_block(index, block, on_delta)?;
        }
        self.open_blocks.clear();
        self.message_delta(&message, &message["usage"], on_delta);
        self.ended = true;
        Ok(())
    }

    /// 用量变了：重算合计，报出去。
    fn report_usage(&mut self, on_delta: &mut dyn FnMut(StreamDelta)) {
        self.usage.total_tokens = self
            .usage
            .input
            .saturating_add(self.usage.output)
            .saturating_add(self.usage.cache_read)
            .saturating_add(self.usage.cache_write);
        on_delta(StreamDelta::Usage(self.usage.clone()));
    }

    pub(super) fn has_finished(&self) -> bool {
        self.ended
    }

    pub(super) fn finish(self) -> Result<AssistantMessage, ModelError> {
        if !self.started {
            return Err(ModelError::Response(
                "Anthropic stream ended before message_start".into(),
            ));
        }
        if !self.ended {
            return Err(ModelError::RetryableResponse {
                message: "Anthropic stream ended before message_stop".into(),
                retry_after_ms: None,
            });
        }
        let stop_reason = self.stop_reason.ok_or_else(|| {
            ModelError::Response("Anthropic stream ended without a stop reason".into())
        })?;
        if stop_reason == StopReason::Error {
            return Err(ModelError::Api(
                self.error_message
                    .unwrap_or_else(|| "An unknown error occurred".into()),
            ));
        }
        Ok(AssistantMessage {
            api: Some("anthropic-messages".into()),
            provider: Some(self.provider),
            model: Some(self.model),
            content: self.content,
            usage: self.usage,
            stop_reason,
            error_message: None,
        })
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

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or_default()
}
