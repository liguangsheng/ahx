use crate::types::{BashExecutionMessage, Entry, EntryPayload};
use crate::{
    AdapterIdentity, AssistantMessage, ContentBlock, Message, StopReason, ThinkingLevel, ToolCall,
    ToolResultMessage, UserMessage,
};
use std::{
    borrow::{Borrow, Cow},
    collections::{HashMap, HashSet},
};

/// 按 Pi 的 chars/4 规则估算追加日志的上下文 token 数。
pub fn estimate_context_tokens<M: Borrow<Message>>(messages: &[M]) -> u64 {
    let last_usage = messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, message)| Some((index, usage_tokens(message.borrow())?)));
    match last_usage {
        Some((index, tokens)) => tokens.saturating_add(estimate_sum(&messages[index + 1..])),
        None => estimate_sum(messages),
    }
}

fn estimate_sum<M: Borrow<Message>>(messages: &[M]) -> u64 {
    messages
        .iter()
        .map(|message| estimate_message_tokens(message.borrow()))
        .fold(0, u64::saturating_add)
}

/// 这条消息带的用量；不是成功的回复时没有。
fn usage_tokens(message: &Message) -> Option<u64> {
    match message {
        Message::Assistant(assistant) => assistant_usage_tokens(assistant),
        _ => None,
    }
}

pub(crate) fn assistant_usage_tokens(message: &AssistantMessage) -> Option<u64> {
    let tokens = if message.usage.total_tokens > 0 {
        message.usage.total_tokens
    } else {
        message
            .usage
            .input
            .saturating_add(message.usage.output)
            .saturating_add(message.usage.cache_read)
            .saturating_add(message.usage.cache_write)
    };
    if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted)
        || message.error_message.is_some()
        || tokens == 0
    {
        return None;
    }
    Some(tokens)
}

pub fn estimate_message_tokens(message: &Message) -> u64 {
    let chars = match message {
        Message::User(user) => utf16_len(&user.content),
        Message::UserWithImages { content, images } => {
            utf16_len(content).saturating_add(images.len().saturating_mul(4_800))
        }
        Message::Assistant(assistant) => assistant
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::Text { text, .. } | ContentBlock::Thinking { thinking: text, .. } => {
                    utf16_len(text)
                }
                ContentBlock::ToolCall(call) => utf16_len(&call.name).saturating_add(utf16_len(
                    &serde_json::to_string(&call.arguments).unwrap_or_default(),
                )),
            })
            .fold(0, usize::saturating_add),
        Message::ToolResult(result) => utf16_len(&result.content),
        Message::ToolResultWithImages { result, images } => {
            utf16_len(&result.content).saturating_add(images.len().saturating_mul(4_800))
        }
        Message::BashExecution(bash) => {
            if bash.exclude_from_context {
                0
            } else {
                utf16_len(&bash.command).saturating_add(utf16_len(&bash.output))
            }
        }
        // 系统提示词占用只有在没有有效回复时才由它决定；有 usage 时会被覆盖。
        Message::System(system) => utf16_len(&system.content),
        Message::CompactionSummary { summary, .. } => utf16_len(summary),
        Message::Custom(custom) => utf16_len(&custom.content),
    };
    chars.div_ceil(4) as u64
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// 从叶节点沿 parentId 回溯，返回 root-first 的真实分支。
fn branch<'a>(entries: &'a [Entry], leaf_id: Option<&str>) -> Vec<&'a Entry> {
    let by_id: HashMap<_, _> = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let mut branch = Vec::new();
    let mut visited = HashSet::new();
    let mut current = leaf_id.and_then(|id| by_id.get(id).copied());
    while let Some(entry) = current {
        if !visited.insert(entry.id.as_str()) {
            break;
        }
        branch.push(entry);
        current = entry
            .parent_id
            .as_deref()
            .and_then(|parent| by_id.get(parent).copied());
    }
    branch.reverse();
    branch
}

/// 最新追加条目作为叶节点，供持久化会话恢复时选择活动分支。
fn active_branch(entries: &[Entry]) -> Vec<&Entry> {
    branch(entries, entries.last().map(|entry| entry.id.as_str()))
}

/// 一条分支上 [`Agent`](crate::Agent) 要用的部分；其余的留在宿主保管的记录里。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Branch {
    /// 上下文用得到的条目，从前往后：最近一次压缩保留下来的、那次压缩，以及之后的。
    pub context: Vec<Entry>,
    /// 更早的、插件重建状态要用的条目：工具的结果，和插件的消息。
    pub earlier: Vec<Entry>,
    /// 这条分支最后选的思考档位。
    pub thinking_level: Option<ThinkingLevel>,
}

impl Branch {
    /// 从完整的记录里取出到 `leaf` 为止的一条。
    pub fn of(entries: &[Entry], leaf: Option<&str>) -> Self {
        let branch = branch(entries, leaf);
        let (earlier, context) = branch.split_at(entries_start(&branch));
        let owned = |entries: &[&Entry]| entries.iter().map(|entry| (*entry).clone()).collect();
        let marks: Vec<&Entry> = earlier
            .iter()
            .copied()
            .filter(|entry| {
                matches!(
                    entry.payload,
                    EntryPayload::Message(
                        Message::ToolResult(_)
                            | Message::ToolResultWithImages { .. }
                            | Message::Custom(_)
                    )
                )
            })
            .collect();
        Self {
            context: owned(context),
            earlier: owned(&marks),
            thinking_level: branch.iter().rev().find_map(|entry| match entry.payload {
                EntryPayload::ThinkingLevelChange { level } => Some(level),
                _ => None,
            }),
        }
    }
}

/// 最后一条所在的分支。
impl From<Vec<Entry>> for Branch {
    fn from(entries: Vec<Entry>) -> Self {
        Self::of(&entries, entries.last().map(|entry| entry.id.as_str()))
    }
}

/// 上下文从分支的第几条开始：最近一次压缩保留的第一条；找不到它就从那次压缩开始，没压缩过就从头。
/// `kept` 给出一条压缩记录里保留的第一条的编号，别的条目没有。
pub fn context_start<T>(
    branch: &[T],
    id: impl Fn(&T) -> &str,
    kept: impl Fn(&T) -> Option<&str>,
) -> usize {
    let mut items = branch.iter().enumerate().rev();
    let Some((checkpoint, kept)) = items.find_map(|(index, item)| Some((index, kept(item)?)))
    else {
        return 0;
    };
    let mut before = branch[..checkpoint].iter();
    before
        .position(|item| id(item) == kept)
        .unwrap_or(checkpoint)
}

pub(crate) fn entries_start<E: Borrow<Entry>>(branch: &[E]) -> usize {
    context_start(
        branch,
        |entry| &entry.borrow().id,
        |entry| match &entry.borrow().payload {
            EntryPayload::Compaction(compaction) => Some(&compaction.first_kept_entry_id),
            _ => None,
        },
    )
}

fn borrowed<E: Borrow<Entry>>(
    entries: &[E],
) -> impl DoubleEndedIterator<Item = &Entry> + ExactSizeIterator {
    entries.iter().map(Borrow::borrow)
}

/// 最新检查点、保留的尾部以及检查点之后的条目。
fn context_entries<E: Borrow<Entry>>(branch: &[E]) -> Vec<&Entry> {
    let mut entries = borrowed(branch).enumerate().rev();
    let checkpoint = entries.find_map(|(index, entry)| match &entry.payload {
        EntryPayload::Compaction(compaction) => Some((index, entry, compaction)),
        _ => None,
    });
    let Some((index, checkpoint, compaction)) = checkpoint else {
        return borrowed(branch).collect();
    };
    let kept = borrowed(&branch[..index])
        .skip_while(|entry| entry.id != compaction.first_kept_entry_id)
        .filter(|entry| !matches!(entry.payload, EntryPayload::Message(Message::System(_))));
    std::iter::once(checkpoint)
        .chain(kept)
        .chain(borrowed(&branch[index + 1..]))
        .collect()
}

/// 上下文里的每个条目，以及它给模型看的消息。
pub(crate) fn projected_entries<E: Borrow<Entry>>(
    branch: &[E],
) -> Vec<(&Entry, Vec<Cow<'_, Message>>)> {
    let selected = context_entries(branch);
    let omitted: HashSet<&str> = selected
        .iter()
        .filter_map(|entry| match &entry.payload {
            EntryPayload::ContextOmission { target_id } => Some(target_id.as_str()),
            _ => None,
        })
        .collect();
    selected
        .into_iter()
        .enumerate()
        .map(|(index, entry)| {
            let messages = match &entry.payload {
                _ if omitted.contains(entry.id.as_str()) => Vec::new(),
                EntryPayload::Message(message) => vec![Cow::Borrowed(message)],
                EntryPayload::Compaction(compaction) if index == 0 => {
                    let system = compaction.system_message.clone().map(Message::System);
                    let summary = Message::CompactionSummary {
                        summary: compaction.summary.clone(),
                        tokens_before: compaction.tokens_before,
                    };
                    system
                        .into_iter()
                        .chain([summary])
                        .map(Cow::Owned)
                        .collect()
                }
                _ => Vec::new(),
            };
            (entry, messages)
        })
        .collect()
}

/// 一条分支发给模型的消息。
pub(crate) fn project_branch<E: Borrow<Entry>>(
    branch: &[E],
    target: Option<&AdapterIdentity>,
    normalize_tool_call_id: impl FnMut(&str, &AssistantMessage) -> String,
) -> Vec<Message> {
    let projected = projected_entries(branch);
    let messages: Vec<&Message> = projected
        .iter()
        .flat_map(|(_, messages)| messages)
        .map(AsRef::as_ref)
        .collect();
    transform_messages(&messages, target, normalize_tool_call_id)
        .into_iter()
        .filter(|message| !matches!(message, Message::System(_)))
        .collect()
}

pub fn project_entries(entries: &[Entry]) -> Vec<Message> {
    project_branch(&active_branch(entries), None, |id, _| id.to_owned())
}

pub fn estimate_entries_tokens(entries: &[Entry]) -> u64 {
    context_usage(&active_branch(entries), 0).used_tokens
}

/// 一条分支占了上下文多少：有回复报过用量就以它为准，之后的按字数估计。
pub fn context_usage<E: Borrow<Entry>>(branch: &[E], context_window: u64) -> crate::ContextUsage {
    let projected = projected_entries(branch);
    // 第 `index` 条之后有没有带用量的回复。上下文的末尾就是它之后的那些条目。
    let answered_since = |index: usize| {
        let after = branch.len() - index - 1;
        let recent = projected[projected.len() - after..].iter();
        recent
            .flat_map(|(_, messages)| messages)
            .any(|message| usage_tokens(message).is_some())
    };
    let last = |wanted: fn(&EntryPayload) -> bool| {
        borrowed(branch).rposition(|entry| wanted(&entry.payload))
    };
    let compacted = last(|payload| matches!(payload, EntryPayload::Compaction(_)));
    let edited = last(|payload| {
        matches!(
            payload,
            EntryPayload::Compaction(_) | EntryPayload::ContextOmission { .. }
        )
    });

    let messages: Vec<&Message> = projected
        .iter()
        .flat_map(|(_, messages)| messages)
        .map(AsRef::as_ref)
        .collect();
    crate::ContextUsage {
        // 上下文改过之后，之前的回复带的用量就不作数了。
        used_tokens: if edited.is_some_and(|index| !answered_since(index)) {
            estimate_sum(&messages)
        } else {
            estimate_context_tokens(&messages)
        },
        context_window,
        unknown: compacted.is_some_and(|index| !answered_since(index)),
    }
}

pub fn compaction_summary_text(summary: &str) -> String {
    format!(
        "The conversation history before this point was compacted into the following summary:\n\n<summary>\n{summary}\n</summary>"
    )
}

/// 按 adapter 身份转换历史，并恢复工具调用结果序列。
pub fn transform_messages<M: Borrow<Message>>(
    messages: &[M],
    target: Option<&AdapterIdentity>,
    mut normalize_tool_call_id: impl FnMut(&str, &AssistantMessage) -> String,
) -> Vec<Message> {
    let mut id_map: HashMap<String, String> = HashMap::new();
    let transformed = messages
        .iter()
        .map(Borrow::<Message>::borrow)
        .map(|message| match message {
            Message::System(_) | Message::User(_) | Message::UserWithImages { .. } => {
                message.clone()
            }
            Message::ToolResult(result) => {
                let mut result = result.clone();
                if let Some(id) = id_map.get(&result.tool_call_id) {
                    result.tool_call_id = id.clone();
                }
                Message::ToolResult(result)
            }
            Message::ToolResultWithImages { result, images } => {
                let mut result = result.clone();
                if let Some(id) = id_map.get(&result.tool_call_id) {
                    result.tool_call_id = id.clone();
                }
                Message::ToolResultWithImages {
                    result,
                    images: images.clone(),
                }
            }
            Message::Assistant(assistant) => {
                let same_model = target.is_none_or(|target| {
                    assistant.api == target.api
                        && assistant.provider == target.provider
                        && assistant.model == target.model
                });
                let content = assistant
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Thinking {
                            thinking,
                            thinking_signature,
                            redacted,
                        } => {
                            if !same_model
                                || (!redacted
                                    && thinking_signature.is_none()
                                    && thinking.trim().is_empty())
                            {
                                None
                            } else {
                                Some(block.clone())
                            }
                        }
                        ContentBlock::ToolCall(call) if !same_model => {
                            let mut call = call.clone();
                            call.thought_signature = None;
                            if target.is_some() {
                                let normalized = normalize_tool_call_id(&call.id, assistant);
                                if normalized != call.id {
                                    id_map.insert(call.id.clone(), normalized.clone());
                                    call.id = normalized;
                                }
                            }
                            Some(ContentBlock::ToolCall(call))
                        }
                        _ => Some(block.clone()),
                    })
                    .collect();
                let mut assistant = assistant.clone();
                assistant.content = content;
                Message::Assistant(assistant)
            }
            Message::BashExecution(_) | Message::CompactionSummary { .. } | Message::Custom(_) => {
                message.clone()
            }
        })
        .collect::<Vec<_>>();

    let mut output = Vec::with_capacity(transformed.len());
    let mut pending_calls: Vec<ToolCall> = Vec::new();
    let mut result_ids = HashSet::new();
    let mut held_system = Vec::new();

    for message in transformed {
        match message {
            Message::Assistant(assistant) => {
                close_pending_results(
                    &mut output,
                    &mut pending_calls,
                    &mut result_ids,
                    &mut held_system,
                );
                if matches!(
                    assistant.stop_reason,
                    StopReason::Error | StopReason::Aborted
                ) {
                    continue;
                }
                pending_calls = assistant.tool_calls().cloned().collect();
                output.push(Message::Assistant(assistant));
            }
            Message::ToolResult(result) => {
                if pending_calls
                    .iter()
                    .any(|call| call.id == result.tool_call_id)
                {
                    result_ids.insert(result.tool_call_id.clone());
                }
                output.push(Message::ToolResult(result));
            }
            Message::ToolResultWithImages { result, images } => {
                if pending_calls
                    .iter()
                    .any(|call| call.id == result.tool_call_id)
                {
                    result_ids.insert(result.tool_call_id.clone());
                }
                output.push(Message::ToolResultWithImages { result, images });
            }
            Message::User(user) => {
                close_pending_results(
                    &mut output,
                    &mut pending_calls,
                    &mut result_ids,
                    &mut held_system,
                );
                output.push(Message::User(user));
            }
            Message::UserWithImages { content, images } => {
                close_pending_results(
                    &mut output,
                    &mut pending_calls,
                    &mut result_ids,
                    &mut held_system,
                );
                output.push(Message::UserWithImages { content, images });
            }
            Message::System(system) => {
                if pending_calls.is_empty() {
                    output.push(Message::System(system));
                } else {
                    held_system.push(Message::System(system));
                }
            }
            Message::BashExecution(bash) => {
                if bash.exclude_from_context {
                    continue;
                }
                close_pending_results(
                    &mut output,
                    &mut pending_calls,
                    &mut result_ids,
                    &mut held_system,
                );
                output.push(Message::User(UserMessage {
                    content: bash_execution_text(&bash),
                }));
            }
            Message::CompactionSummary { summary, .. } => {
                close_pending_results(
                    &mut output,
                    &mut pending_calls,
                    &mut result_ids,
                    &mut held_system,
                );
                output.push(Message::User(UserMessage {
                    content: compaction_summary_text(&summary),
                }));
            }
            Message::Custom(custom) => {
                close_pending_results(
                    &mut output,
                    &mut pending_calls,
                    &mut result_ids,
                    &mut held_system,
                );
                output.push(Message::User(UserMessage {
                    content: custom.content,
                }));
            }
        }
    }
    close_pending_results(
        &mut output,
        &mut pending_calls,
        &mut result_ids,
        &mut held_system,
    );
    output
}

/// 默认投影供历史与基准测试使用；适配器请求应传目标模型身份。
pub fn project_context(messages: &[Message]) -> Vec<Message> {
    transform_messages(messages, None, |id, _| id.to_owned())
        .into_iter()
        .filter(|message| !matches!(message, Message::System(_)))
        .collect()
}

fn close_pending_results(
    output: &mut Vec<Message>,
    pending_calls: &mut Vec<ToolCall>,
    result_ids: &mut HashSet<String>,
    held_system: &mut Vec<Message>,
) {
    for call in pending_calls.drain(..) {
        if !result_ids.contains(&call.id) {
            output.push(Message::ToolResult(ToolResultMessage {
                tool_call_id: call.id,
                tool_name: call.name,
                content: "No result provided".into(),
                details: None,
                is_error: true,
                asked: Vec::new(),
            }));
        }
    }
    result_ids.clear();
    output.append(held_system);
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
            thought_signature: None,
            id: id.into(),
            name: name.into(),
            arguments: json!({}),
        }
    }

    fn assistant(calls: Vec<ToolCall>, stop_reason: StopReason) -> Message {
        let mut content = vec![ContentBlock::Text {
            text: "assistant".into(),
            text_signature: None,
        }];
        content.extend(calls.into_iter().map(ContentBlock::ToolCall));
        Message::Assistant(AssistantMessage {
            api: None,
            provider: None,
            model: None,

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
            api: None,
            provider: None,
            model: None,

            content,
            usage,
            stop_reason,
            error_message: (stop_reason == StopReason::Error).then(|| "failed".into()),
        })
    }

    fn ascii_assistant(text: &str, usage: Usage, reason: StopReason) -> Message {
        assistant_with_usage(
            vec![ContentBlock::Text {
                text: text.into(),
                text_signature: None,
            }],
            usage,
            reason,
        )
    }

    #[test]
    fn empty_context_usage_is_zero() {
        assert_eq!(estimate_context_tokens::<Message>(&[]), 0);
    }

    #[test]
    fn context_usage_prefers_total_tokens_to_components() {
        let messages = [ascii_assistant(
            "reply",
            Usage {
                cache_read: 0,
                cache_write: 0,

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
                cache_read: 0,
                cache_write: 0,

                input: 4,
                output: 2,
                total_tokens: 0,
            },
            StopReason::Stop,
        )];
        assert_eq!(estimate_context_tokens(&messages), 6);
    }

    #[test]
    fn zero_total_usage_includes_cache_tokens_in_fallback() {
        let messages = [ascii_assistant(
            "reply",
            Usage {
                input: 10,
                output: 4,
                cache_read: 20,
                cache_write: 6,
                total_tokens: 0,
            },
            StopReason::Stop,
        )];
        assert_eq!(estimate_context_tokens(&messages), 40);
    }

    #[test]
    fn latest_valid_usage_skips_zero_usage_and_adds_trailing_messages() {
        let messages = [
            user("first"),
            ascii_assistant(
                "earlier",
                Usage {
                    cache_read: 0,
                    cache_write: 0,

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
    fn image_blocks_estimate_fixed_image_token_budget() {
        let image = crate::ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        };
        assert_eq!(
            estimate_message_tokens(&Message::UserWithImages {
                content: "look".into(),
                images: vec![image.clone(), image],
            }),
            2_401
        );
    }
    #[test]
    fn estimates_tool_result_text() {
        let messages = [Message::ToolResult(ToolResultMessage {
            tool_call_id: "call".into(),
            tool_name: "read".into(),
            content: "12345".into(),
            details: None,
            is_error: false,
            asked: Vec::new(),
        })];
        assert_eq!(estimate_context_tokens(&messages), 2);
    }

    #[test]
    fn errors_and_aborts_are_estimated_as_trailing_log_content() {
        let messages = [
            ascii_assistant(
                "valid",
                Usage {
                    cache_read: 0,
                    cache_write: 0,

                    input: 40,
                    output: 2,
                    total_tokens: 42,
                },
                StopReason::Stop,
            ),
            ascii_assistant(
                "error text",
                Usage {
                    cache_read: 0,
                    cache_write: 0,

                    input: 200,
                    output: 100,
                    total_tokens: 300,
                },
                StopReason::Error,
            ),
            ascii_assistant(
                "abort",
                Usage {
                    cache_read: 0,
                    cache_write: 0,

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
                    cache_read: 0,
                    cache_write: 0,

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
            api: None,
            provider: None,
            model: None,

            content: vec![
                ContentBlock::Text {
                    text: "ab".into(),
                    text_signature: None,
                },
                ContentBlock::Thinking {
                    thinking_signature: None,
                    redacted: false,

                    thinking: "cd".into(),
                },
                ContentBlock::ToolCall(ToolCall {
                    thought_signature: None,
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
                api: None,
                provider: None,
                model: None,

                content: vec![ContentBlock::Text {
                    text: "partial".into(),
                    text_signature: None,
                }],
                usage: Default::default(),
                stop_reason: StopReason::Error,
                error_message: Some("offline".into()),
            }),
            Message::Assistant(AssistantMessage {
                api: None,
                provider: None,
                model: None,

                content: vec![ContentBlock::Text {
                    text: "cancelled partial".into(),
                    text_signature: None,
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
            asked: Vec::new(),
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
