use crate::{
    AgentEvent, AssistantMessage, ContentBlock, ImageContent, Message, SessionId, StopReason,
    ToolResultMessage, TurnEndReason, Usage, session::combined,
};
use ahx_core::ToolCall;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

#[derive(Default)]
pub struct JsonEventEncoder {
    assistant_open: bool,
    assistant_content_index: usize,
    last_delta_was_thinking: Option<bool>,
    tool_calls: HashMap<String, ToolCall>,
}

/// 会话 header：文件首行与 JSON 模式首条记录共用同一个值。
pub fn session_header(id: SessionId, cwd: &str) -> Value {
    json!({
        "type": "session",
        "version": 3,
        "id": id.to_string(),
        "timestamp": ahx_core::now_iso8601(),
        "cwd": cwd,
    })
}

pub fn agent_start() -> Value {
    json!({"type": "agent_start"})
}

pub fn agent_end(reason: &TurnEndReason) -> Value {
    let (reason, error) = match reason {
        TurnEndReason::Completed => ("completed", None),
        TurnEndReason::ToolRoundLimit => ("toolRoundLimit", None),
        TurnEndReason::Length => ("length", None),
        TurnEndReason::Error { message } => ("error", Some(message.as_str())),
        TurnEndReason::Interrupted => ("aborted", None),
    };
    let mut event = json!({"type": "agent_end", "reason": reason});
    if let Some(error) = error {
        event["errorMessage"] = json!(error);
    }
    event
}

pub fn message_value(message: &Message) -> Value {
    match message {
        Message::User(user) => json!({"role": "user", "content": user.content}),
        Message::UserWithImages { content, images } => json!({
            "role":"user", "content":image_content_value(content, images)
        }),
        Message::CompactionSummary {
            summary,
            tokens_before,
        } => json!({
            "role": "compactionSummary", "summary": summary, "tokensBefore": tokens_before,
        }),
        Message::Assistant(assistant) => assistant_value(assistant),
        Message::ToolResult(result) => tool_result_value(result),
        Message::ToolResultWithImages { result, images } => {
            tool_result_value_with_images(result, images)
        }
        Message::System(system) => json!({"role": "system", "content": system.content}),
        Message::Custom(custom) => {
            let mut value = json!({
                "role": "custom", "customType": custom.custom_type,
                "content": custom.content, "display": custom.display,
            });
            if let Some(details) = &custom.details {
                value["details"] = details.clone();
            }
            value
        }
        Message::BashExecution(bash) => json!({
            "role": "bashExecution",
            "command": bash.command,
            "output": bash.output,
            "exitCode": bash.exit_code,
            "cancelled": bash.cancelled,
            "truncated": bash.truncated,
            "fullOutputPath": bash.full_output_path,
            "fullOutputError": bash.full_output_error,
            "excludeFromContext": bash.exclude_from_context,
        }),
    }
}

impl JsonEventEncoder {
    fn content_index(&mut self, thinking: bool) -> usize {
        if self
            .last_delta_was_thinking
            .is_some_and(|previous| previous != thinking)
        {
            self.assistant_content_index += 1;
        }
        self.last_delta_was_thinking = Some(thinking);
        self.assistant_content_index
    }

    pub fn event(&mut self, event: &AgentEvent) -> Vec<Value> {
        match event {
            AgentEvent::QueueUpdated {
                steering,
                follow_up,
            } => vec![json!({
                "type": "queue_update",
                "steering": steering,
                "followUp": follow_up,
            })],
            AgentEvent::RunStarted => vec![agent_start()],
            AgentEvent::RunFinished { reason } => vec![agent_end(reason)],
            AgentEvent::EntryAppended { entry } => vec![json!({
                "type":"entry_appended", "entry": crate::session::entry_value(entry)
            })],
            AgentEvent::AssistantStarted => {
                self.assistant_open = true;
                self.assistant_content_index = 0;
                self.last_delta_was_thinking = None;
                vec![json!({
                    "type": "message_start",
                    "message": {
                        "role": "assistant",
                        "content": [],
                        "usage": usage_value(&Usage::default()),
                        "stopReason": "pending"
                    }
                })]
            }
            AgentEvent::ModelThinking { .. } => Vec::new(),
            AgentEvent::TextDelta(delta) => {
                let content_index = self.content_index(false);
                vec![json!({
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "text_delta",
                        "contentIndex": content_index,
                        "delta": delta
                    }
                })]
            }
            AgentEvent::ThinkingDelta(delta) => {
                let content_index = self.content_index(true);
                vec![json!({
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "thinking_delta",
                        "contentIndex": content_index,
                        "delta": delta
                    }
                })]
            }
            AgentEvent::MessageAdded { message } => {
                let value = message_value(message);
                let mut events = Vec::new();
                if !matches!(message, Message::Assistant(_)) || !self.assistant_open {
                    events.push(json!({"type": "message_start", "message": value}));
                }
                events.push(json!({"type": "message_end", "message": value}));
                self.assistant_open = false;
                if let Message::Assistant(assistant) = message {
                    for call in assistant.tool_calls() {
                        self.tool_calls.insert(call.id.clone(), call.clone());
                    }
                }
                events
            }
            AgentEvent::ToolCallStarted {
                call_id,
                name,
                arguments,
            } => {
                self.tool_calls.insert(
                    call_id.clone(),
                    ToolCall {
                        thought_signature: None,
                        id: call_id.clone(),
                        name: name.clone(),
                        arguments: arguments.clone(),
                    },
                );
                vec![json!({
                    "type": "tool_execution_start",
                    "toolCallId": call_id,
                    "toolName": name,
                    "args": arguments
                })]
            }
            AgentEvent::ToolCallUpdated {
                call_id,
                partial_result,
            } => {
                let Some(call) = self.tool_calls.get(call_id) else {
                    return Vec::new();
                };
                vec![json!({
                    "type": "tool_execution_update",
                    "toolCallId": call_id,
                    "toolName": call.name,
                    "args": call.arguments,
                    "partialResult": {
                        "content": [{"type": "text", "text": partial_result.content}],
                        "details": partial_result.details.clone().unwrap_or_else(|| json!({}))
                    }
                })]
            }
            AgentEvent::ToolCallFinished {
                call_id,
                message,
                duration_ms,
                ..
            } => {
                let (result, images): (_, &[ImageContent]) = match message {
                    Message::ToolResult(result) => (result, &[]),
                    Message::ToolResultWithImages { result, images } => (result, images),
                    _ => return Vec::new(),
                };
                let Some(call) = self.tool_calls.remove(call_id) else {
                    return Vec::new();
                };
                let mut record = json!({
                    "type": "tool_execution_end",
                    "toolCallId": call_id,
                    "toolName": call.name,
                    "result": tool_result_body(result, images),
                    "isError": result.is_error,
                    "durationMs": (*duration_ms).min(u64::MAX as u128) as u64
                });
                if !result.asked.is_empty() {
                    record["usage"] = usage_value(&combined(&result.asked));
                }
                vec![record]
            }
            AgentEvent::RetryStarted {
                attempt,
                max_attempts,
                delay_ms,
                error_message,
            } => vec![json!({
                "type": "auto_retry_start",
                "attempt": attempt,
                "maxAttempts": max_attempts,
                "delayMs": delay_ms,
                "errorMessage": error_message
            })],
            AgentEvent::RetryFinished {
                success,
                attempt,
                final_error,
            } => {
                let mut event = json!({
                    "type": "auto_retry_end",
                    "success": success,
                    "attempt": attempt
                });
                if let Some(error) = final_error {
                    event["finalError"] = json!(error);
                }
                vec![event]
            }
            AgentEvent::CompactionStarted { reason } => vec![json!({
                "type": "compaction_start",
                "reason": reason.as_str()
            })],
            AgentEvent::CompactionFinished {
                reason,
                result,
                aborted,
                will_retry,
                error_message,
                asked,
                ..
            } => {
                let mut event = json!({
                    "type": "compaction_end",
                    "reason": reason.as_str(),
                    "aborted": aborted,
                    "willRetry": will_retry,
                });
                if let Some(result) = result {
                    event["result"] = json!({
                        "summary": result.summary,
                        "firstKeptEntryId": result.first_kept_entry_id,
                        "tokensBefore": result.tokens_before,
                        "estimatedTokensAfter": result.estimated_tokens_after,
                        "usage": usage_value(&combined(asked)),
                        "details": result.details,
                    });
                }
                if let Some(error) = error_message {
                    event["errorMessage"] = json!(error);
                }
                vec![event]
            }
            AgentEvent::SummarizationRetryScheduled {
                attempt,
                max_attempts,
                delay_ms,
                error_message,
            } => vec![json!({
                "type":"summarization_retry_scheduled", "attempt":attempt, "maxAttempts":max_attempts,
                "delayMs":delay_ms, "errorMessage":error_message
            })],
            AgentEvent::SummarizationRetryStarted { reason } => vec![json!({
                "type":"summarization_retry_attempt_start", "source":"compaction", "reason":reason.as_str()
            })],
            AgentEvent::SummarizationRetryFinished => {
                vec![json!({"type":"summarization_retry_finished"})]
            }
            AgentEvent::ContextUsageChanged { .. }
            | AgentEvent::Checking(_)
            | AgentEvent::TurnFinished { .. } => Vec::new(),
        }
    }
}

fn assistant_value(message: &AssistantMessage) -> Value {
    let content: Vec<Value> = message
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text {
                text,
                text_signature,
            } => {
                let mut value = json!({"type": "text", "text": text});
                if let Some(signature) = text_signature {
                    value["textSignature"] = json!(signature);
                }
                value
            }
            ContentBlock::Thinking {
                thinking,
                thinking_signature,
                redacted,
            } => {
                let mut value = json!({"type": "thinking", "thinking": thinking});
                if let Some(signature) = thinking_signature {
                    value["thinkingSignature"] = json!(signature);
                }
                if *redacted {
                    value["redacted"] = json!(true);
                }
                value
            }
            ContentBlock::ToolCall(call) => {
                let mut value = json!({
                    "type":"toolCall", "id":call.id, "name":call.name, "arguments":call.arguments
                });
                if let Some(signature) = &call.thought_signature {
                    value["thoughtSignature"] = json!(signature);
                }
                value
            }
        })
        .collect();
    let mut object = Map::new();
    object.insert("role".into(), json!("assistant"));
    object.insert("content".into(), json!(content));
    object.insert("usage".into(), usage_value(&message.usage));
    object.insert("stopReason".into(), json!(stop_reason(message.stop_reason)));
    if let Some(api) = &message.api {
        object.insert("api".into(), json!(api));
    }
    if let Some(provider) = &message.provider {
        object.insert("provider".into(), json!(provider));
    }
    if let Some(model) = &message.model {
        object.insert("model".into(), json!(model));
    }
    if let Some(error) = &message.error_message {
        object.insert("errorMessage".into(), json!(error));
    }
    Value::Object(object)
}

fn image_content_value(text: &str, images: &[ImageContent]) -> Vec<Value> {
    let mut content = Vec::new();
    if !text.is_empty() {
        content.push(json!({"type":"text", "text":text}));
    }
    content.extend(images.iter().map(|image| {
        json!({
            "type":"image", "data":image.data, "mimeType":image.mime_type
        })
    }));
    content
}

fn tool_result_value(result: &ToolResultMessage) -> Value {
    tool_result_value_with_images(result, &[])
}

fn tool_result_value_with_images(result: &ToolResultMessage, images: &[ImageContent]) -> Value {
    json!({
        "role": "toolResult",
        "toolCallId": result.tool_call_id,
        "toolName": result.tool_name,
        "content": image_content_value(&result.content, images),
        "details": result.details,
        "isError": result.is_error
    })
}

fn tool_result_body(result: &ToolResultMessage, images: &[ImageContent]) -> Value {
    json!({
        "content": image_content_value(&result.content, images),
        "details": result.details
    })
}

fn usage_value(usage: &Usage) -> Value {
    json!({
        "input": usage.input,
        "output": usage.output,
        "cacheRead": usage.cache_read,
        "cacheWrite": usage.cache_write,
        "totalTokens": usage.total_tokens
    })
}

fn stop_reason(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Stop => "stop",
        StopReason::ToolUse => "toolUse",
        StopReason::Length => "length",
        StopReason::Error => "error",
        StopReason::Aborted => "aborted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahx_core::{ImageContent, ReplyUsage, ToolCall, ToolOutput};
    use serde_json::json;

    #[test]
    fn serializes_messages_with_pi_roles_and_camel_case_keys() {
        let message = Message::Assistant(AssistantMessage {
            api: Some("openai-completions".into()),
            provider: Some("fixture".into()),
            model: Some("fixture-model".into()),
            content: vec![
                ContentBlock::Text {
                    text: "read".into(),
                    text_signature: None,
                },
                ContentBlock::ToolCall(ToolCall {
                    thought_signature: None,
                    id: "call-1".into(),
                    name: "read".into(),
                    arguments: json!({"path":"README.md"}),
                }),
            ],
            usage: Usage {
                cache_read: 0,
                cache_write: 0,
                input: 2,
                output: 3,
                total_tokens: 5,
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
        });
        assert_eq!(
            message_value(&message),
            json!({
                "role":"assistant",
                "content":[
                    {"type":"text","text":"read"},
                    {"type":"toolCall","id":"call-1","name":"read","arguments":{"path":"README.md"}}
                ],
                "api":"openai-completions",
                "provider":"fixture",
                "model":"fixture-model",
                "usage":{"input":2,"output":3,"cacheRead":0,"cacheWrite":0,"totalTokens":5},
                "stopReason":"toolUse"
            })
        );
        let header = session_header(SessionId::nil(), "/work");
        assert_eq!(header["type"], "session");
        assert_eq!(header["version"], 3);
        assert_eq!(header["id"], SessionId::nil().to_string());
        assert_eq!(header["cwd"], "/work");
        assert!(header["timestamp"].as_str().unwrap().ends_with('Z'));
    }

    #[test]
    fn image_messages_keep_attachment_data_in_json_events() {
        let image = ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        };
        let user = Message::UserWithImages {
            content: "inspect".into(),
            images: vec![image.clone()],
        };
        assert_eq!(
            message_value(&user),
            json!({
                "role":"user",
                "content":[
                    {"type":"text", "text":"inspect"},
                    {"type":"image", "data":"aGVsbG8=", "mimeType":"image/png"}
                ]
            })
        );
        let result = Message::ToolResultWithImages {
            result: ToolResultMessage {
                tool_call_id: "call-image".into(),
                tool_name: "read".into(),
                content: "Read image file [image/png]".into(),
                details: None,
                is_error: false,
                asked: Vec::new(),
            },
            images: vec![image],
        };
        let event =
            JsonEventEncoder::default().event(&AgentEvent::MessageAdded { message: result });
        assert_eq!(event[0]["message"]["content"][1]["type"], "image");
        assert_eq!(event[0]["message"]["content"][1]["data"], "aGVsbG8=");
    }

    #[test]
    fn plugin_messages_are_emitted_with_the_custom_role() {
        let events = JsonEventEncoder::default().event(&AgentEvent::MessageAdded {
            message: Message::Custom(ahx_core::CustomMessage {
                custom_type: "todo".into(),
                content: "plan".into(),
                display: false,
                details: None,
            }),
        });
        let message =
            json!({"role":"custom", "customType":"todo", "content":"plan", "display":false});
        assert_eq!(
            events,
            [
                json!({"type":"message_start", "message":message}),
                json!({"type":"message_end", "message":message}),
            ]
        );
    }

    #[test]
    fn assistant_events_keep_model_identity_cached_usage_and_thinking_metadata() {
        let message = AssistantMessage {
            api: Some("anthropic-messages".into()),
            provider: Some("anthropic".into()),
            model: Some("claude-fixture".into()),
            content: vec![ContentBlock::Thinking {
                thinking: "redacted".into(),
                thinking_signature: Some("opaque".into()),
                redacted: true,
            }],
            usage: Usage {
                input: 4,
                output: 2,
                cache_read: 3,
                cache_write: 1,
                total_tokens: 10,
            },
            stop_reason: StopReason::Stop,
            error_message: None,
        };
        assert_eq!(
            assistant_value(&message),
            json!({
                "role":"assistant",
                "api":"anthropic-messages",
                "provider":"anthropic",
                "model":"claude-fixture",
                "content":[{"type":"thinking","thinking":"redacted","thinkingSignature":"opaque","redacted":true}],
                "usage":{"input":4,"output":2,"cacheRead":3,"cacheWrite":1,"totalTokens":10},
                "stopReason":"stop"
            })
        );
    }

    #[test]
    fn thinking_deltas_and_blocks_keep_their_content_indices_and_shape() {
        let mut encoder = JsonEventEncoder::default();
        let mut records = encoder.event(&AgentEvent::AssistantStarted);
        records.extend(encoder.event(&AgentEvent::ThinkingDelta("reason".into())));
        records.extend(encoder.event(&AgentEvent::TextDelta("answer".into())));
        let assistant = Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![
                ContentBlock::Thinking {
                    thinking_signature: None,
                    redacted: false,

                    thinking: "reason".into(),
                },
                ContentBlock::Text {
                    text: "answer".into(),
                    text_signature: None,
                },
            ],
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        });
        records.extend(encoder.event(&AgentEvent::MessageAdded { message: assistant }));
        assert_eq!(
            records[1]["assistantMessageEvent"]["type"],
            "thinking_delta"
        );
        assert_eq!(records[1]["assistantMessageEvent"]["contentIndex"], 0);
        assert_eq!(records[2]["assistantMessageEvent"]["type"], "text_delta");
        assert_eq!(records[2]["assistantMessageEvent"]["contentIndex"], 1);
        assert_eq!(
            records.last().unwrap()["message"]["content"][0],
            json!({"type":"thinking","thinking":"reason"})
        );
    }

    #[test]
    fn queue_update_contains_complete_lists_for_both_modes() {
        let records = JsonEventEncoder::default().event(&AgentEvent::QueueUpdated {
            steering: vec!["guide".into()],
            follow_up: vec!["later".into()],
        });
        assert_eq!(
            records,
            vec![json!({"type":"queue_update","steering":["guide"],"followUp":["later"]})]
        );
    }

    #[test]
    fn compaction_events_match_pi_json_shape() {
        let mut encoder = JsonEventEncoder::default();
        assert_eq!(
            encoder.event(&AgentEvent::CompactionStarted {
                reason: ahx_core::CompactionReason::Overflow,
            })[0],
            json!({"type":"compaction_start","reason":"overflow"})
        );
        let event = AgentEvent::CompactionFinished {
            reason: ahx_core::CompactionReason::Overflow,
            result: Some(ahx_core::CompactionResult {
                summary: "checkpoint".into(),
                first_kept_entry_id: "abcd1234".into(),
                tokens_before: 150_000,
                estimated_tokens_after: 20_000,
                details: json!({"readFiles":[],"modifiedFiles":[]}),
            }),
            aborted: false,
            will_retry: true,
            error_message: None,
            // 分两次写的摘要，给出的是合计。
            asked: [(70, 4), (30, 6)]
                .map(|(input, output)| ReplyUsage {
                    usage: Usage {
                        input,
                        output,
                        total_tokens: input + output,
                        ..Usage::default()
                    },
                    ..ReplyUsage::default()
                })
                .into(),
            entries: Vec::new(),
        };
        assert_eq!(
            encoder.event(&event)[0],
            json!({
                "type":"compaction_end", "reason":"overflow", "aborted":false, "willRetry":true,
                "result": {
                    "summary":"checkpoint", "firstKeptEntryId":"abcd1234", "tokensBefore":150000,
                    "estimatedTokensAfter":20000,
                    "usage":{"input":100,"output":10,"cacheRead":0,"cacheWrite":0,"totalTokens":110},
                    "details":{"readFiles":[],"modifiedFiles":[]}
                }
            })
        );
    }

    #[test]
    fn emits_stream_lifecycle_and_tool_result_events_in_order() {
        let mut encoder = JsonEventEncoder::default();
        let call = ToolCall {
            thought_signature: None,
            id: "call-1".into(),
            name: "read".into(),
            arguments: json!({"path":"README.md"}),
        };
        let assistant = Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![
                ContentBlock::Text {
                    text: "file".into(),
                    text_signature: None,
                },
                ContentBlock::ToolCall(call.clone()),
            ],
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
        });
        let asked = |input| ahx_core::ReplyUsage {
            usage: Usage {
                input,
                ..Usage::default()
            },
            ..Default::default()
        };
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            content: "contents".into(),
            details: Some(json!({"path":"README.md"})),
            is_error: false,
            asked: [30, 12].map(asked).into(),
        });
        let mut records = encoder.event(&AgentEvent::AssistantStarted);
        records.extend(encoder.event(&AgentEvent::TextDelta("file".into())));
        records.extend(encoder.event(&AgentEvent::MessageAdded {
            message: assistant.clone(),
        }));
        records.extend(encoder.event(&AgentEvent::ToolCallStarted {
            call_id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        }));
        records.extend(encoder.event(&AgentEvent::ToolCallUpdated {
            call_id: call.id.clone(),
            partial_result: ToolOutput {
                content: "partial output".into(),
                images: Vec::new(),
                details: Some(json!({"line": 1})),
            },
        }));
        records.extend(encoder.event(&AgentEvent::ToolCallUpdated {
            call_id: call.id.clone(),
            partial_result: ToolOutput {
                content: "more output".into(),
                images: Vec::new(),
                details: None,
            },
        }));
        records.extend(encoder.event(&AgentEvent::ToolCallFinished {
            call_id: call.id.clone(),
            message: result.clone(),
            duration_ms: 12,
            cancelled: false,
        }));
        records.extend(encoder.event(&AgentEvent::MessageAdded { message: result }));

        let types: Vec<_> = records
            .iter()
            .map(|record| record["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            types,
            [
                "message_start",
                "message_update",
                "message_end",
                "tool_execution_start",
                "tool_execution_update",
                "tool_execution_update",
                "tool_execution_end",
                "message_start",
                "message_end",
            ]
        );
        assert_eq!(records[1]["assistantMessageEvent"]["contentIndex"], 0);
        assert_eq!(records[2]["message"], message_value(&assistant));
        assert_eq!(
            records[4],
            json!({
                "type": "tool_execution_update",
                "toolCallId": "call-1",
                "toolName": "read",
                "args": {"path":"README.md"},
                "partialResult": {
                    "content": [{"type":"text", "text":"partial output"}],
                    "details": {"line": 1}
                }
            })
        );
        assert_eq!(
            records[5]["partialResult"],
            json!({
                "content": [{"type":"text", "text":"more output"}],
                "details": {}
            })
        );
        assert_eq!(records[6]["durationMs"], 12);
        assert_eq!(records[6]["result"]["content"][0]["text"], "contents");
        // 工具自己另发过两次请求。
        assert_eq!(records[6]["usage"]["input"], 42);
    }
}
