use crate::types::{BashExecutionMessage, Entry, EntryPayload};
use crate::{
    AssistantMessage, ContentBlock, Message, StopReason, ToolCall, ToolResultMessage, UserMessage,
};
use std::collections::HashSet;

/// 按 Pi 的 chars/4 规则估算追加日志的上下文 token 数。
pub fn estimate_context_tokens(messages: &[Message]) -> u64 {
    let last_usage = messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| {
            let Message::Assistant(assistant) = message else {
                return None;
            };
            let tokens = assistant_usage_tokens(assistant)?;
            Some((index, tokens))
        });
    match last_usage {
        Some((index, usage_tokens)) => usage_tokens.saturating_add(
            messages[index + 1..]
                .iter()
                .map(estimate_message_tokens)
                .fold(0, u64::saturating_add),
        ),
        None => messages
            .iter()
            .map(estimate_message_tokens)
            .fold(0, u64::saturating_add),
    }
}

fn assistant_usage_tokens(message: &AssistantMessage) -> Option<u64> {
    let tokens = if message.usage.total_tokens > 0 {
        message.usage.total_tokens
    } else {
        message.usage.input.saturating_add(message.usage.output)
    };
    if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted)
        || message.error_message.is_some()
        || tokens == 0
    {
        return None;
    }
    Some(tokens)
}

fn estimate_message_tokens(message: &Message) -> u64 {
    let chars = match message {
        Message::User(user) => utf16_len(&user.content),
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::Text { text } | ContentBlock::Thinking { thinking: text } => {
                    utf16_len(text)
                }
                ContentBlock::ToolCall(call) => utf16_len(&call.name).saturating_add(utf16_len(
                    &serde_json::to_string(&call.arguments).unwrap_or_default(),
                )),
            })
            .fold(0, usize::saturating_add),
        Message::ToolResult(result) => utf16_len(&result.content),
        Message::BashExecution(bash) => {
            if bash.exclude_from_context {
                0
            } else {
                utf16_len(&bash_execution_text(bash))
            }
        }
        // 系统提示词占用只有在没有有效回复时才由它决定；有 usage 时会被覆盖。
        Message::System(system) => utf16_len(&system.content),
    };
    chars.div_ceil(4) as u64
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// 条目投影：只取消息条目，再按消息规则补齐工具结果。
pub fn project_entries(entries: &[Entry]) -> Vec<Message> {
    let messages: Vec<Message> = entries
        .iter()
        .filter_map(|entry| match &entry.payload {
            EntryPayload::Message(message) => Some(message.clone()),
            EntryPayload::ModelChange { .. }
            | EntryPayload::ThinkingLevelChange { .. }
            | EntryPayload::SessionInfo { .. } => None,
        })
        .collect();
    project_context(&messages)
}

/// 条目里的上下文占用：非消息条目不占 token。
pub fn estimate_entries_tokens(entries: &[Entry]) -> u64 {
    let messages: Vec<Message> = entries
        .iter()
        .filter_map(|entry| match &entry.payload {
            EntryPayload::Message(message) => Some(message.clone()),
            EntryPayload::ModelChange { .. }
            | EntryPayload::ThinkingLevelChange { .. }
            | EntryPayload::SessionInfo { .. } => None,
        })
        .collect();
    estimate_context_tokens(&messages)
}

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
            Message::System(_) => {
                // 系统提示词随请求的 system 字段发送，不放进消息列表。
                continue;
            }
            Message::BashExecution(bash) => {
                // `!!` 只留在日志里，不进入模型上下文。
                if bash.exclude_from_context {
                    continue;
                }
                close_pending(&mut projected, &mut pending_calls, &mut result_ids);
                projected.push(Message::User(UserMessage {
                    content: bash_execution_text(bash),
                }));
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

/// 同 Pi 的 bashExecutionToText：命令、输出、取消/退出码与截断说明。
pub fn bash_execution_text(message: &BashExecutionMessage) -> String {
    let mut text = format!("Ran `{}`\n", message.command);
    if message.output.is_empty() {
        text.push_str("(no output)");
    } else {
        text.push_str("```\n");
        text.push_str(&message.output);
        text.push_str("\n```");
    }
    if message.cancelled {
        text.push_str("\n\n(command cancelled)");
    } else if let Some(code) = message.exit_code
        && code != 0
    {
        text.push_str(&format!("\n\nCommand exited with code {code}"));
    }
    if message.truncated {
        let note = match (&message.full_output_path, &message.full_output_error) {
            (Some(path), _) => format!("Output truncated. Full output: {path}"),
            (None, Some(error)) => {
                format!("Output truncated. Could not save the full output: {error}")
            }
            (None, None) => "Output truncated".into(),
        };
        text.push_str(&format!("\n\n[{note}]"));
    }
    text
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
    use crate::{AssistantMessage, ContentBlock, Usage};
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

    fn assistant_with_usage(
        content: Vec<ContentBlock>,
        usage: Usage,
        stop_reason: StopReason,
    ) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            usage,
            stop_reason,
            error_message: (stop_reason == StopReason::Error).then(|| "failed".into()),
        })
    }

    fn ascii_assistant(text: &str, usage: Usage, reason: StopReason) -> Message {
        assistant_with_usage(
            vec![ContentBlock::Text { text: text.into() }],
            usage,
            reason,
        )
    }

    #[test]
    fn empty_context_usage_is_zero() {
        assert_eq!(estimate_context_tokens(&[]), 0);
    }

    #[test]
    fn context_usage_prefers_total_tokens_to_components() {
        let messages = [ascii_assistant(
            "reply",
            Usage {
                input: 10,
                output: 5,
                total_tokens: 30,
            },
            StopReason::Stop,
        )];
        assert_eq!(estimate_context_tokens(&messages), 30);
    }

    #[test]
    fn total_tokens_zero_uses_input_and_output() {
        let messages = [ascii_assistant(
            "abcdefgh",
            Usage {
                input: 4,
                output: 2,
                total_tokens: 0,
            },
            StopReason::Stop,
        )];
        assert_eq!(estimate_context_tokens(&messages), 6);
    }

    #[test]
    fn latest_valid_usage_skips_zero_usage_and_adds_trailing_messages() {
        let messages = [
            user("first"),
            ascii_assistant(
                "earlier",
                Usage {
                    input: 100,
                    output: 10,
                    total_tokens: 0,
                },
                StopReason::Stop,
            ),
            user("four"),
            ascii_assistant("later", Usage::default(), StopReason::Stop),
        ];
        assert_eq!(estimate_context_tokens(&messages), 113);
    }

    #[test]
    fn all_zero_usage_falls_back_to_estimated_reply_tokens() {
        let messages = [ascii_assistant(
            "abcdefgh",
            Usage::default(),
            StopReason::Stop,
        )];
        assert_eq!(estimate_context_tokens(&messages), 2);
    }

    #[test]
    fn estimates_tool_result_text() {
        let messages = [Message::ToolResult(ToolResultMessage {
            tool_call_id: "call".into(),
            tool_name: "read".into(),
            content: "12345".into(),
            details: None,
            is_error: false,
        })];
        assert_eq!(estimate_context_tokens(&messages), 2);
    }

    #[test]
    fn errors_and_aborts_are_estimated_as_trailing_log_content() {
        let messages = [
            ascii_assistant(
                "valid",
                Usage {
                    input: 40,
                    output: 2,
                    total_tokens: 42,
                },
                StopReason::Stop,
            ),
            ascii_assistant(
                "error text",
                Usage {
                    input: 200,
                    output: 100,
                    total_tokens: 300,
                },
                StopReason::Error,
            ),
            ascii_assistant(
                "abort",
                Usage {
                    input: 50,
                    output: 25,
                    total_tokens: 75,
                },
                StopReason::Aborted,
            ),
        ];
        assert_eq!(estimate_context_tokens(&messages), 42 + 3 + 2);
        let no_usage = [
            user("all"),
            ascii_assistant(
                "error",
                Usage {
                    total_tokens: 80,
                    ..Usage::default()
                },
                StopReason::Error,
            ),
            ascii_assistant("stop", Usage::default(), StopReason::Aborted),
        ];
        assert_eq!(estimate_context_tokens(&no_usage), 1 + 2 + 1);
    }

    #[test]
    fn estimates_assistant_text_thinking_and_tool_calls() {
        let messages = [Message::Assistant(AssistantMessage {
            content: vec![
                ContentBlock::Text { text: "ab".into() },
                ContentBlock::Thinking {
                    thinking: "cd".into(),
                },
                ContentBlock::ToolCall(ToolCall {
                    id: "ignored-id".into(),
                    name: "go".into(),
                    arguments: json!({"x":1}),
                }),
            ],
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        })];
        // text(2) + thinking(2) + name(2) + JSON arguments(7) = 13 chars.
        assert_eq!(estimate_context_tokens(&messages), 4);
    }

    #[test]
    fn estimates_utf16_code_units_like_javascript_string_length() {
        let messages = [user("😀")];
        assert_eq!(estimate_context_tokens(&messages), 1);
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

#[cfg(test)]
mod bash_execution_tests {
    use super::*;
    use crate::types::BashExecutionMessage;

    fn bash(exclude: bool) -> Message {
        Message::BashExecution(BashExecutionMessage {
            command: "git status".into(),
            output: "clean\n".into(),
            exit_code: Some(0),
            cancelled: false,
            truncated: false,
            full_output_path: None,
            full_output_error: None,
            exclude_from_context: exclude,
        })
    }

    #[test]
    fn bash_execution_becomes_user_text() {
        let projected = project_context(&[bash(false)]);
        assert_eq!(projected.len(), 1);
        let Message::User(user) = &projected[0] else {
            panic!("expected user message");
        };
        assert_eq!(user.content, "Ran `git status`\n```\nclean\n\n```");
    }

    #[test]
    fn excluded_bash_execution_stays_out_of_context_and_estimate() {
        assert!(project_context(&[bash(true)]).is_empty());
        assert_eq!(estimate_context_tokens(&[bash(true)]), 0);
        assert!(estimate_context_tokens(&[bash(false)]) > 0);
    }

    #[test]
    fn failure_and_truncation_get_pi_suffixes() {
        let mut message = match bash(false) {
            Message::BashExecution(message) => message,
            _ => unreachable!(),
        };
        message.output = "boom".into();
        message.exit_code = Some(3);
        message.cancelled = true;
        message.truncated = true;
        message.full_output_path = Some("/tmp/full.log".into());
        let text = bash_execution_text(&message);
        assert!(text.contains("\n\n(command cancelled)"), "{text}");
        assert!(!text.contains("Command exited with code"), "{text}");
        assert!(
            text.contains("[Output truncated. Full output: /tmp/full.log]"),
            "{text}"
        );
    }
}
