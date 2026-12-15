use crate::{Message, StopReason, ToolCall, ToolResultMessage};
use std::collections::HashSet;

/// 将追加日志投影为模型上下文，并修复没有结果的工具调用。
pub fn project_context(messages: &[Message]) -> Vec<Message> {
    let mut projected = Vec::with_capacity(messages.len());
    let mut pending_calls = Vec::new();
    let mut result_ids = HashSet::new();

    for message in messages {
        match message {
            Message::Assistant(assistant) => {
                close_pending(&mut projected, &mut pending_calls, &mut result_ids);
                if matches!(
                    assistant.stop_reason,
                    StopReason::Error | StopReason::Aborted
                ) {
                    continue;
                }
                pending_calls = assistant.tool_calls().cloned().collect();
                projected.push(message.clone());
            }
            Message::User(_) => {
                close_pending(&mut projected, &mut pending_calls, &mut result_ids);
                projected.push(message.clone());
            }
            Message::ToolResult(result) => {
                if pending_calls
                    .iter()
                    .any(|call: &ToolCall| call.id == result.tool_call_id)
                {
                    result_ids.insert(result.tool_call_id.clone());
                }
                projected.push(message.clone());
            }
        }
    }
    close_pending(&mut projected, &mut pending_calls, &mut result_ids);
    projected
}

fn close_pending(
    projected: &mut Vec<Message>,
    pending_calls: &mut Vec<ToolCall>,
    result_ids: &mut HashSet<String>,
) {
    for call in pending_calls.iter() {
        if !result_ids.contains(&call.id) {
            projected.push(Message::ToolResult(ToolResultMessage {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content: "No result provided".into(),
                details: None,
                is_error: true,
            }));
        }
    }
    pending_calls.clear();
    result_ids.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AssistantMessage, ContentBlock};
    use serde_json::json;

    fn user(text: &str) -> Message {
        Message::User(crate::UserMessage {
            content: text.into(),
        })
    }

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: json!({}),
        }
    }

    fn assistant(calls: Vec<ToolCall>, stop_reason: StopReason) -> Message {
        let mut content = vec![ContentBlock::Text {
            text: "assistant".into(),
        }];
        content.extend(calls.into_iter().map(ContentBlock::ToolCall));
        Message::Assistant(AssistantMessage {
            content,
            usage: Default::default(),
            stop_reason,
            error_message: None,
        })
    }

    fn missing(message: &Message, id: &str, name: &str) -> bool {
        matches!(message, Message::ToolResult(result)
            if result.tool_call_id == id
                && result.tool_name == name
                && result.content == "No result provided"
                && result.is_error)
    }

    #[test]
    fn skips_error_and_aborted_assistant_messages() {
        let messages = vec![
            user("before"),
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "partial".into(),
                }],
                usage: Default::default(),
                stop_reason: StopReason::Error,
                error_message: Some("offline".into()),
            }),
            Message::Assistant(AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "cancelled partial".into(),
                }],
                usage: Default::default(),
                stop_reason: StopReason::Aborted,
                error_message: None,
            }),
            user("after"),
        ];
        let projected = project_context(&messages);
        assert_eq!(projected, [user("before"), user("after")]);
        assert_eq!(messages.len(), 4);
    }

    #[test]
    fn closes_missing_results_at_end_without_duplicating_existing_results() {
        let existing = Message::ToolResult(ToolResultMessage {
            tool_call_id: "one".into(),
            tool_name: "read".into(),
            content: "file text".into(),
            details: None,
            is_error: false,
        });
        let messages = vec![
            assistant(
                vec![call("one", "read"), call("two", "grep")],
                StopReason::ToolUse,
            ),
            existing.clone(),
        ];
        let projected = project_context(&messages);
        assert_eq!(projected.len(), 3);
        assert_eq!(projected[1], existing);
        assert!(missing(&projected[2], "two", "grep"));
        assert_eq!(messages.len(), 2, "projection must not mutate the log");
    }

    #[test]
    fn closes_missing_results_before_a_user_message() {
        let projected = project_context(&[
            assistant(vec![call("one", "read")], StopReason::ToolUse),
            user("continue"),
        ]);
        assert!(missing(&projected[1], "one", "read"));
        assert_eq!(projected[2], user("continue"));
    }

    #[test]
    fn closes_missing_results_before_the_next_assistant_message() {
        let projected = project_context(&[
            assistant(vec![call("one", "read")], StopReason::ToolUse),
            assistant(vec![], StopReason::Stop),
        ]);
        assert!(missing(&projected[1], "one", "read"));
        assert!(matches!(projected[2], Message::Assistant(_)));
    }
}
