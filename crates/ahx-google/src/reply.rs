use ahx_core::{
    AssistantMessage, ContentBlock, ModelError, StopReason, StreamDelta, ToolCall, Usage,
};
use ahx_search::{Found, Hits};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};

use super::GoogleConfig;

static TOOL_CALL_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum CurrentBlock {
    Thinking(usize),
    Text(usize),
}

pub(super) struct Reply {
    message: AssistantMessage,
    current_block: Option<CurrentBlock>,
    received_chunks: usize,
    finish_reason: Option<String>,
    prompt_block_error: Option<String>,
    hits: Hits,
}

impl Reply {
    pub(super) fn new(config: &GoogleConfig) -> Self {
        Self {
            message: AssistantMessage {
                api: Some("google-generative-ai".into()),
                provider: Some(config.provider.clone()),
                model: Some(config.model.clone()),
                content: Vec::new(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
            },
            current_block: None,
            received_chunks: 0,
            finish_reason: None,
            prompt_block_error: None,
            hits: Hits::default(),
        }
    }

    /// 流式的一段；非流式的整条回复形状相同，就是只有一段。
    pub(super) fn push_chunk(
        &mut self,
        chunk: &Value,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<(), ModelError> {
        self.received_chunks += 1;
        if let Some(usage) = chunk.get("usageMetadata") {
            self.message.usage = parse_usage(usage);
            on_delta(StreamDelta::Usage(self.message.usage.clone()));
        }
        if let Some(feedback) = chunk.get("promptFeedback")
            && let Some(reason) = feedback.get("blockReason").and_then(Value::as_str)
        {
            self.prompt_block_error
                .get_or_insert_with(|| format_prompt_block_error(feedback, reason));
        }

        let candidate = chunk
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| candidates.first());
        if let Some(parts) = candidate
            .and_then(|candidate| candidate.get("content"))
            .and_then(|content| content.get("parts"))
            .and_then(Value::as_array)
        {
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    self.push_text_part(part, text, on_delta);
                }
                if let Some(function_call) = part.get("functionCall") {
                    self.push_function_call(part, function_call);
                }
            }
        }
        let sources = candidate.map(|candidate| &candidate["groundingMetadata"]["groundingChunks"]);
        for source in sources.and_then(Value::as_array).into_iter().flatten() {
            let page = &source["web"];
            let url = page["uri"].as_str().unwrap_or_default();
            self.hits.add(page["title"].as_str(), url);
        }
        if let Some(reason) = candidate
            .and_then(|candidate| candidate.get("finishReason"))
            .and_then(Value::as_str)
        {
            self.finish_reason = Some(reason.to_owned());
            self.message.stop_reason = map_stop_reason(reason)?;
            if self.message.stop_reason == StopReason::Stop
                && self.message.tool_calls().next().is_some()
            {
                self.message.stop_reason = StopReason::ToolUse;
            }
        }
        Ok(())
    }

    pub(super) fn has_finished(&self) -> bool {
        self.finish_reason.is_some()
    }

    pub(super) fn finish(self) -> Result<Found, ModelError> {
        if self.finish_reason.is_none() {
            if let Some(error) = self.prompt_block_error {
                return Err(ModelError::Api(error));
            }
            let chunk = if self.received_chunks == 1 {
                "chunk"
            } else {
                "chunks"
            };
            return Err(ModelError::Response(format!(
                "Google stream ended without a finish reason after receiving {} {chunk}",
                self.received_chunks
            )));
        }
        if self.message.stop_reason == StopReason::Error {
            return Err(ModelError::Api(format!(
                "Provider stopped with: {}",
                self.finish_reason.as_deref().unwrap_or("unknown")
            )));
        }
        Ok(Found {
            reply: self.message,
            hits: self.hits.into_vec(),
        })
    }

    fn push_text_part(&mut self, part: &Value, text: &str, on_delta: &mut ahx_core::DeltaSink<'_>) {
        let thought = part.get("thought").and_then(Value::as_bool) == Some(true);
        let index = match (thought, self.current_block) {
            (true, Some(CurrentBlock::Thinking(index)))
            | (false, Some(CurrentBlock::Text(index))) => index,
            (true, _) => {
                let index = self.message.content.len();
                self.message.content.push(ContentBlock::Thinking {
                    thinking: String::new(),
                    thinking_signature: None,
                    redacted: false,
                });
                self.current_block = Some(CurrentBlock::Thinking(index));
                index
            }
            (false, _) => {
                let index = self.message.content.len();
                self.message.content.push(ContentBlock::Text {
                    text: String::new(),
                    text_signature: None,
                });
                self.current_block = Some(CurrentBlock::Text(index));
                index
            }
        };
        let signature = part
            .get("thoughtSignature")
            .and_then(Value::as_str)
            .filter(|signature| !signature.is_empty());
        match &mut self.message.content[index] {
            ContentBlock::Thinking {
                thinking,
                thinking_signature,
                ..
            } if thought => {
                thinking.push_str(text);
                retain_signature(thinking_signature, signature);
            }
            ContentBlock::Text {
                text: block_text,
                text_signature,
            } if !thought => {
                block_text.push_str(text);
                retain_signature(text_signature, signature);
            }
            _ => unreachable!("current block type is tracked with its index"),
        }
        on_delta(if thought {
            StreamDelta::Thinking(text.to_owned())
        } else {
            StreamDelta::Text(text.to_owned())
        });
    }

    fn push_function_call(&mut self, part: &Value, function_call: &Value) {
        self.current_block = None;
        let name = function_call
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let provided_id = function_call.get("id").and_then(Value::as_str);
        let id = if provided_id.is_some_and(|id| {
            !id.is_empty() && !self.message.tool_calls().any(|call| call.id == id)
        }) {
            provided_id.unwrap().to_owned()
        } else {
            format!(
                "{}_{}_{}",
                name,
                ahx_core::now_unix_ms(),
                TOOL_CALL_COUNTER.fetch_add(1, Ordering::Relaxed) + 1
            )
        };
        let call = ToolCall {
            id,
            name,
            arguments: function_call
                .get("args")
                .cloned()
                .unwrap_or_else(|| Value::Object(Default::default())),
            thought_signature: part
                .get("thoughtSignature")
                .and_then(Value::as_str)
                .filter(|signature| !signature.is_empty())
                .map(str::to_owned),
        };
        self.message.content.push(ContentBlock::ToolCall(call));
    }
}

fn retain_signature(target: &mut Option<String>, incoming: Option<&str>) {
    if let Some(incoming) = incoming {
        *target = Some(incoming.to_owned());
    }
}

fn parse_usage(value: &Value) -> Usage {
    let prompt = value
        .get("promptTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let cached = value
        .get("cachedContentTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let output = value
        .get("candidatesTokenCount")
        .and_then(Value::as_u64)
        .unwrap_or_default()
        .saturating_add(
            value
                .get("thoughtsTokenCount")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        );
    Usage {
        input: prompt.saturating_sub(cached),
        output,
        cache_read: cached,
        cache_write: 0,
        total_tokens: value
            .get("totalTokenCount")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
    }
}

pub(super) fn map_stop_reason(reason: &str) -> Result<StopReason, ModelError> {
    match reason {
        "STOP" => Ok(StopReason::Stop),
        "MAX_TOKENS" | "CONTINUATION" => Ok(StopReason::Length),
        "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "SAFETY"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION"
        | "IMAGE_OTHER"
        | "RECITATION"
        | "FINISH_REASON_UNSPECIFIED"
        | "OTHER"
        | "LANGUAGE"
        | "MALFORMED_FUNCTION_CALL"
        | "UNEXPECTED_TOOL_CALL"
        | "TOO_MANY_TOOL_CALLS"
        | "NO_IMAGE"
        | "MISSING_THOUGHT_SIGNATURE"
        | "MALFORMED_RESPONSE"
        | "ESCALATION"
        | "PUP_LIMITED_DISABLED"
        | "MODEL_ARMOR" => Ok(StopReason::Error),
        _ => Err(ModelError::Response(format!(
            "Unhandled stop reason: {reason}"
        ))),
    }
}

fn format_prompt_block_error(feedback: &Value, reason: &str) -> String {
    let mut details = vec![format!("Google prompt blocked: {reason}")];
    if let Some(message) = feedback.get("blockReasonMessage").and_then(Value::as_str) {
        details.push(message.to_owned());
    }
    if let Some(ratings) = feedback.get("safetyRatings").and_then(Value::as_array) {
        let ratings = ratings
            .iter()
            .filter_map(|rating| {
                let category = rating.get("category").and_then(Value::as_str)?;
                let probability = rating.get("probability").and_then(Value::as_str);
                Some(probability.map_or_else(
                    || category.to_owned(),
                    |probability| format!("{category} ({probability})"),
                ))
            })
            .collect::<Vec<_>>();
        if !ratings.is_empty() {
            let plural = if ratings.len() == 1 { "" } else { "s" };
            details.push(format!("Safety rating{plural}: {}", ratings.join(", ")));
        }
    }
    details.join(". ")
}

#[cfg(test)]
mod tests;
