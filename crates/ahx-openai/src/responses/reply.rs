mod wire;

use ahx_core::{
    AssistantMessage, ContentBlock, ModelError, StopReason, StreamDelta, ToolCall, Usage,
};
use ahx_search::{Found, Hits};
use serde_json::{Value, json};
use std::collections::HashMap;
use wire::{Event, Item, Response, backfill_encrypted_content, encode_text_signature, parse_item};

use super::super::{OpenAiConfig, broken_reply};

struct Slot {
    content_index: usize,
    kind: SlotKind,
    name: Option<String>,
    arguments: String,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum SlotKind {
    Thinking,
    Text,
    ToolCall,
}

pub(super) struct Reply {
    message: AssistantMessage,
    slots: HashMap<usize, Slot>,
    reasoning_by_id: HashMap<String, usize>,
    hits: Hits,
    /// 搜索时看过的网页，只有网址。
    consulted: Vec<String>,
    finished: bool,
}

impl Reply {
    pub(super) fn new(config: &OpenAiConfig) -> Self {
        Self {
            message: AssistantMessage {
                api: Some("openai-responses".into()),
                provider: config.provider.clone(),
                model: Some(config.model.clone()),
                content: Vec::new(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
            },
            slots: HashMap::new(),
            reasoning_by_id: HashMap::new(),
            hits: Hits::default(),
            consulted: Vec::new(),
            finished: false,
        }
    }

    pub(super) fn push(
        &mut self,
        data: &str,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<(), ModelError> {
        let event: Event =
            serde_json::from_str(data).map_err(|error| ModelError::Response(error.to_string()))?;
        match event.kind.as_str() {
            "response.output_item.added" => {
                let index = required_index(event.output_index)?;
                let item = parse_event_item(&event)?;
                self.create_slot(index, &item);
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(content_index) =
                    self.slot_content_index(event.output_index, SlotKind::Thinking)
                {
                    let delta = event.delta.unwrap_or_default();
                    if let ContentBlock::Thinking { thinking, .. } =
                        &mut self.message.content[content_index]
                    {
                        thinking.push_str(&delta);
                    }
                    on_delta(StreamDelta::Thinking(delta));
                }
            }
            "response.reasoning_summary_part.done" => {
                if let Some(content_index) =
                    self.slot_content_index(event.output_index, SlotKind::Thinking)
                {
                    if let ContentBlock::Thinking { thinking, .. } =
                        &mut self.message.content[content_index]
                    {
                        thinking.push_str("\n\n");
                    }
                    on_delta(StreamDelta::Thinking("\n\n".into()));
                }
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(content_index) =
                    self.slot_content_index(event.output_index, SlotKind::Text)
                {
                    let delta = event.delta.unwrap_or_default();
                    if let ContentBlock::Text { text, .. } =
                        &mut self.message.content[content_index]
                    {
                        text.push_str(&delta);
                    }
                    on_delta(StreamDelta::Text(delta));
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(slot) = self.slot_mut(event.output_index, SlotKind::ToolCall) {
                    slot.arguments
                        .push_str(event.delta.as_deref().unwrap_or_default());
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(slot) = self.slot_mut(event.output_index, SlotKind::ToolCall)
                    && let Some(arguments) = event.arguments
                {
                    slot.arguments = arguments;
                }
            }
            "response.output_item.done" => {
                let index = required_index(event.output_index)?;
                let raw = event.item.as_deref().ok_or_else(|| {
                    ModelError::Response("output_item.done event did not include item".into())
                })?;
                let item = parse_item(raw).map_err(ModelError::Response)?;
                self.finish_item(index, item, raw.get())?;
            }
            "response.completed" | "response.incomplete" => {
                let raw = event.response.as_deref().ok_or_else(|| {
                    ModelError::Response("terminal event did not include response".into())
                })?;
                let response: Response = serde_json::from_str(raw.get())
                    .map_err(|error| ModelError::Response(error.to_string()))?;
                self.finish_response(response, on_delta)?;
            }
            "response.failed" => {
                let response = event
                    .response
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Response>(raw.get()).ok());
                let error = response.and_then(|response| {
                    self.report_usage(response.usage, on_delta);
                    response.error
                });
                return Err(failed(error.or(event.error)));
            }
            // 文档写在最外层，实际多半放在 `error` 里；有的网关只有 `error`，连 `type` 都没有。
            kind if kind == "error" || event.error.is_some() => {
                let outer = || json!({"code": event.code, "message": event.message});
                let error = event.error.unwrap_or_else(outer);
                return Err(reported("Error Code ", &error));
            }
            "" => {
                return Err(ModelError::Response(
                    "response event did not include type".into(),
                ));
            }
            _ => {}
        }
        Ok(())
    }

    /// 非流式的整条回复，内容同 `response.completed` 带的那个对象。
    pub(super) fn push_whole(
        &mut self,
        data: &str,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<(), ModelError> {
        let mut response: Response =
            serde_json::from_str(data).map_err(|error| broken_reply(&error, data))?;
        // 有的网关出错时也回 200，正文里只有 `error`。
        if response.status.is_none() && response.error.is_some() {
            response.status = Some("failed".into());
        }

        for (index, raw) in response.output.iter().enumerate() {
            let item = parse_item(raw).map_err(ModelError::Response)?;
            // 输出到上限时断在参数中间的调用，留着不收尾，同流式时一样。
            if item.kind == "function_call" && item.status.as_deref() == Some("incomplete") {
                self.create_slot(index, &item);
            } else {
                self.finish_item(index, item, raw.get())?;
            }
        }
        for block in &self.message.content {
            match block {
                ContentBlock::Thinking { thinking, .. } if !thinking.is_empty() => {
                    on_delta(StreamDelta::Thinking(thinking.clone()));
                }
                ContentBlock::Text { text, .. } if !text.is_empty() => {
                    on_delta(StreamDelta::Text(text.clone()));
                }
                _ => {}
            }
        }
        self.finish_response(response, on_delta)
    }

    pub(super) fn has_finished(&self) -> bool {
        self.finished
    }

    pub(super) fn finish(self) -> Result<Found, ModelError> {
        if !self.finished {
            return Err(ModelError::RetryableResponse {
                message: "OpenAI Responses stream ended before a terminal response event".into(),
                retry_after_ms: None,
            });
        }
        if self.message.stop_reason == StopReason::ToolUse
            && let Some(slot) = self
                .slots
                .values()
                .find(|slot| slot.kind == SlotKind::ToolCall)
        {
            let name = slot.name.as_deref().unwrap_or("unknown");
            let id = self
                .message
                .content
                .get(slot.content_index)
                .and_then(|block| match block {
                    ContentBlock::ToolCall(call) => Some(call.id.as_str()),
                    _ => None,
                })
                .unwrap_or("unknown");
            return Err(ModelError::Response(format!(
                "OpenAI Responses stream completed with an unfinished tool call: {name} ({id})"
            )));
        }
        // 引用过的有标题，也更切题，排在前面。
        let mut hits = self.hits;
        for url in &self.consulted {
            hits.add(None, url);
        }
        Ok(Found {
            reply: self.message,
            hits: hits.into_vec(),
        })
    }

    fn slot_content_index(&self, index: Option<usize>, kind: SlotKind) -> Option<usize> {
        self.slots
            .get(&index?)
            .filter(|slot| slot.kind == kind)
            .map(|slot| slot.content_index)
    }

    fn slot_mut(&mut self, index: Option<usize>, kind: SlotKind) -> Option<&mut Slot> {
        self.slots.get_mut(&index?).filter(|slot| slot.kind == kind)
    }

    fn create_slot(&mut self, output_index: usize, item: &Item) {
        if self.slots.contains_key(&output_index) {
            return;
        }
        let (kind, block) = match item.kind.as_str() {
            "reasoning" => (
                SlotKind::Thinking,
                ContentBlock::Thinking {
                    thinking: String::new(),
                    thinking_signature: None,
                    redacted: false,
                },
            ),
            "message" => (
                SlotKind::Text,
                ContentBlock::Text {
                    text: String::new(),
                    text_signature: None,
                },
            ),
            "function_call" => {
                let id = match (&item.call_id, &item.id) {
                    (Some(call_id), Some(item_id)) => format!("{call_id}|{item_id}"),
                    _ => return,
                };
                let block = ContentBlock::ToolCall(ToolCall {
                    id,
                    name: item.name.clone().unwrap_or_default(),
                    arguments: Value::Object(Default::default()),
                    thought_signature: None,
                });
                (SlotKind::ToolCall, block)
            }
            _ => return,
        };
        let content_index = self.message.content.len();
        self.message.content.push(block);
        self.slots.insert(
            output_index,
            Slot {
                content_index,
                kind,
                name: item.name.clone(),
                arguments: item.arguments.clone().unwrap_or_default(),
            },
        );
    }

    fn finish_item(&mut self, index: usize, item: Item, raw_item: &str) -> Result<(), ModelError> {
        if item.kind == "web_search_call" {
            let sources = item.action["sources"].as_array().into_iter().flatten();
            let urls = sources.filter_map(|source| source["url"].as_str());
            self.consulted.extend(urls.map(untracked));
            return Ok(());
        }
        self.create_slot(index, &item);
        let Some(slot) = self.slots.remove(&index) else {
            return Ok(());
        };
        match (item.kind.as_str(), slot.kind) {
            ("reasoning", SlotKind::Thinking) => {
                let summary = item
                    .summary
                    .iter()
                    .filter_map(|part| part.text.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let content = item
                    .content
                    .iter()
                    .filter_map(|part| part.text.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if let ContentBlock::Thinking {
                    thinking,
                    thinking_signature,
                    ..
                } = &mut self.message.content[slot.content_index]
                {
                    if !summary.is_empty() {
                        *thinking = summary;
                    } else if !content.is_empty() {
                        *thinking = content;
                    }
                    *thinking_signature = Some(raw_item.to_owned());
                }
                if let Some(id) = item.id {
                    self.reasoning_by_id.insert(id, slot.content_index);
                }
            }
            ("message", SlotKind::Text) => {
                let cited = item.content.iter().map(|part| &part.annotations);
                for page in cited.filter_map(Value::as_array).flatten() {
                    let url = page["url"].as_str().unwrap_or_default();
                    self.hits.add(page["title"].as_str(), &untracked(url));
                }
                let text = item
                    .content
                    .iter()
                    .map(|part| {
                        if part.kind.as_deref() == Some("output_text") {
                            part.text.as_deref().unwrap_or_default()
                        } else {
                            part.refusal.as_deref().unwrap_or_default()
                        }
                    })
                    .collect::<String>();
                if let ContentBlock::Text {
                    text: current,
                    text_signature,
                } = &mut self.message.content[slot.content_index]
                {
                    *current = text;
                    if let Some(id) = item.id {
                        *text_signature = Some(encode_text_signature(&id, item.phase.as_deref()));
                    }
                }
            }
            ("function_call", SlotKind::ToolCall) => {
                let arguments = item
                    .arguments
                    .filter(|arguments| !arguments.is_empty())
                    .unwrap_or(slot.arguments);
                let arguments = if arguments.trim().is_empty() {
                    Value::Object(Default::default())
                } else {
                    serde_json::from_str(&arguments).map_err(|error| {
                        ModelError::Response(format!("invalid function call arguments: {error}"))
                    })?
                };
                if let ContentBlock::ToolCall(call) = &mut self.message.content[slot.content_index]
                {
                    call.name = item.name.unwrap_or_default();
                    call.arguments = arguments;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn report_usage(&mut self, usage: Option<wire::Usage>, on_delta: &mut ahx_core::DeltaSink<'_>) {
        let Some(usage) = usage else {
            return;
        };
        let details = usage.input_tokens_details;
        let cache_read = details
            .as_ref()
            .and_then(|details| details.cached_tokens)
            .unwrap_or_default();
        let cache_write = details
            .as_ref()
            .and_then(|details| details.cache_write_tokens)
            .unwrap_or_default();
        let input = usage.input_tokens.unwrap_or_default();
        self.message.usage = Usage {
            input: input.saturating_sub(cache_read).saturating_sub(cache_write),
            output: usage.output_tokens.unwrap_or_default(),
            cache_read,
            cache_write,
            total_tokens: usage.total_tokens.unwrap_or_default(),
        };
        on_delta(StreamDelta::Usage(self.message.usage.clone()));
    }

    fn finish_response(
        &mut self,
        response: Response,
        on_delta: &mut ahx_core::DeltaSink<'_>,
    ) -> Result<(), ModelError> {
        self.backfill_reasoning_signatures(&response.output);
        self.report_usage(response.usage, on_delta);
        let reason = response
            .incomplete_details
            .and_then(|details| details.reason);
        match response.status.as_deref() {
            Some("completed") => {
                self.message.stop_reason = if self.message.tool_calls().next().is_some() {
                    StopReason::ToolUse
                } else {
                    StopReason::Stop
                };
            }
            Some("incomplete") if reason.as_deref() == Some("max_output_tokens") => {
                self.message.stop_reason = StopReason::Length;
            }
            Some("incomplete") => {
                self.message.stop_reason = StopReason::Error;
                self.message.error_message = Some(reason.map_or_else(
                    || "Response incomplete without a provider reason".into(),
                    |reason| format!("Response incomplete: {reason}"),
                ));
            }
            Some("failed" | "cancelled") => {
                return Err(failed(response.error));
            }
            Some("queued" | "in_progress") | None => self.message.stop_reason = StopReason::Stop,
            Some(status) => {
                return Err(ModelError::Response(format!(
                    "Unhandled stop reason: {status}"
                )));
            }
        }
        self.finished = true;
        Ok(())
    }

    fn backfill_reasoning_signatures(&mut self, output: &[Box<serde_json::value::RawValue>]) {
        for raw in output {
            let Ok(item) = parse_item(raw) else {
                continue;
            };
            if item.kind != "reasoning" {
                continue;
            }
            let (Some(id), Some(encrypted)) = (item.id, item.encrypted_content) else {
                continue;
            };
            let Some(index) = self.reasoning_by_id.get(&id).copied() else {
                continue;
            };
            if let ContentBlock::Thinking {
                thinking_signature: Some(signature),
                ..
            } = &mut self.message.content[index]
            {
                let has_encrypted_content = serde_json::from_str::<Value>(signature)
                    .ok()
                    .is_some_and(|value| !value["encrypted_content"].is_null());
                if !has_encrypted_content {
                    *signature = backfill_encrypted_content(signature, &encrypted);
                }
            }
        }
    }
}

/// 引用的网址后面都带着 `utm_source=openai`，去掉。
pub(super) fn untracked(text: &str) -> String {
    text.replace("?utm_source=openai&", "?")
        .replace("?utm_source=openai", "")
        .replace("&utm_source=openai", "")
}

fn required_index(index: Option<usize>) -> Result<usize, ModelError> {
    index.ok_or_else(|| ModelError::Response("response event did not include output_index".into()))
}

fn parse_event_item(event: &Event) -> Result<Item, ModelError> {
    let raw = event.item.as_deref().ok_or_else(|| {
        ModelError::Response("output_item.added event did not include item".into())
    })?;
    parse_item(raw).map_err(ModelError::Response)
}

/// 服务端报的错，说明前面写上错误码，没有就写类型，例如 `server_error: Sorry about that!`。
fn reported(prefix: &str, error: &Value) -> ModelError {
    let text = |key: &str| match &error[key] {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    };
    let code = text("code").or_else(|| text("type"));
    let code = code.as_deref().unwrap_or("unknown");
    let message = text("message").or_else(|| error.as_str().map(str::to_owned));
    let message = message.as_deref().unwrap_or("no message");
    ModelError::in_stream(format!("{prefix}{code}: {message}"), &error.to_string())
}

fn failed(error: Option<Value>) -> ModelError {
    match error {
        Some(error) => reported("", &error),
        None => ModelError::Api("Unknown error (no error details in response)".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn config() -> OpenAiConfig {
        OpenAiConfig {
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: None,
            headers: Default::default(),
            model: "gpt-fixture".into(),
            provider: Some("openai".into()),
            display_name: None,
            thinking: Default::default(),
            context_window: 4096,
            max_tokens: 1024,
            idle_timeout: Duration::from_secs(1),
            supports_developer_role: None,
            stream: true,
        }
    }

    #[test]
    fn incomplete_max_output_maps_to_length() {
        let mut reply = Reply::new(&config());
        reply
            .push(
                r#"{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}}"#,
                &mut |_| {},
            )
            .unwrap();
        let response = reply.finish().unwrap().reply;
        assert_eq!(response.stop_reason, StopReason::Length);
    }

    #[test]
    fn other_incomplete_reasons_remain_errors() {
        let mut reply = Reply::new(&config());
        reply
            .push(
                r#"{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"content_filter"},"output":[]}}"#,
                &mut |_| {},
            )
            .unwrap();
        let response = reply.finish().unwrap().reply;
        assert_eq!(response.stop_reason, StopReason::Error);
        assert_eq!(
            response.error_message.as_deref(),
            Some("Response incomplete: content_filter")
        );
    }

    #[test]
    fn missing_terminal_event_is_retryable() {
        assert!(matches!(
            Reply::new(&config()).finish(),
            Err(ModelError::RetryableResponse { .. })
        ));
    }

    #[test]
    fn stream_timeouts_are_retryable() {
        for event in [
            serde_json::json!({
                "type": "error",
                "code": "stream_timeout",
                "message": "Upstream response unavailable"
            }),
            serde_json::json!({
                "type": "error",
                "message": "Upstream response stream timed out"
            }),
            serde_json::json!({
                "type": "response.failed",
                "response": {
                    "status": "failed",
                    "error": {
                        "code": "stream_timeout",
                        "message": "Upstream response stream timed out"
                    }
                }
            }),
            serde_json::json!({
                "type": "response.completed",
                "response": {
                    "status": "failed",
                    "error": {
                        "code": "stream_timeout",
                        "message": "Upstream response stream timed out"
                    }
                }
            }),
        ] {
            let error = Reply::new(&config())
                .push(&event.to_string(), &mut |_| {})
                .unwrap_err();
            assert!(
                matches!(error, ModelError::RetryableApi { .. }),
                "{event}: {error}"
            );
        }
    }

    /// 同一个错误，文档写在最外层，实际多半放在 `error` 里，有的网关连 `type` 都没有。
    #[test]
    fn errors_read_the_same_however_they_are_written() {
        let read = |event: Value| {
            Reply::new(&config())
                .push(&event.to_string(), &mut |_| {})
                .unwrap_err()
        };
        let error = json!({"type": "server_error", "code": null, "message": "boom"});
        for event in [
            json!({"type": "error", "code": "server_error", "message": "boom"}),
            json!({"type": "error", "error": error}),
            json!({"error": error}),
        ] {
            assert_eq!(
                read(event.clone()).to_string(),
                "model API error: Error Code server_error: boom",
                "{event}"
            );
        }
        for event in [
            json!({"type": "response.failed", "response": {"status": "failed", "error": error}}),
            json!({"type": "response.failed", "error": error}),
        ] {
            assert_eq!(
                read(event.clone()).to_string(),
                "model API error: server_error: boom",
                "{event}"
            );
        }

        for (error, expected, retries) in [
            (
                json!({"code": 502, "message": "boom"}),
                "Error Code 502: boom",
                true,
            ),
            (
                json!({"type": "server_error", "code": "do_request_failed", "message": "boom"}),
                "Error Code do_request_failed: boom",
                true,
            ),
            (
                json!({"type": "invalid_request_error", "message": "bad tools"}),
                "Error Code invalid_request_error: bad tools",
                false,
            ),
            (
                json!("model not found"),
                "Error Code unknown: model not found",
                false,
            ),
        ] {
            let error = read(json!({"type": "error", "error": error}));
            assert!(error.to_string().ends_with(expected), "{error}");
            assert_eq!(error.retry_info().is_some(), retries, "{error}");
        }
    }

    /// 别的协议的回复没有 `type`，多半是 `api` 写错了，不能当作没看见。
    #[test]
    fn events_without_a_type_are_not_ignored() {
        let error = Reply::new(&config())
            .push(r#"{"choices":[]}"#, &mut |_| {})
            .unwrap_err();
        assert!(matches!(error, ModelError::Response(_)), "{error}");
    }
}
