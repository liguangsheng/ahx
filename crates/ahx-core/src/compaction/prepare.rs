use super::{CompactionEntry, CompactionPreparation, CompactionSettings};
use crate::{Entry, EntryPayload, Message};
use std::borrow::{Borrow, Cow};

/// `branch` 是活动分支，从前往后。
pub fn prepare_compaction<E: Borrow<Entry>>(
    branch: &[E],
    settings: CompactionSettings,
) -> Option<CompactionPreparation> {
    if matches!(branch.last()?.borrow().payload, EntryPayload::Compaction(_)) {
        return None;
    }
    let projected = crate::context::projected_entries(branch);
    let previous = projected.iter().position(|(entry, messages)| {
        matches!(entry.payload, EntryPayload::Compaction(_)) && !messages.is_empty()
    });
    let has = |index: usize, wanted: fn(&Message) -> bool| {
        projected[index].1.iter().any(|message| wanted(message))
    };
    let start = previous.map_or(0, |index| index + 1);
    let cut_points: Vec<_> = (start..projected.len())
        .filter(|index| {
            !matches!(projected[*index].0.payload, EntryPayload::Compaction(_))
                && has(*index, is_cut_point)
        })
        .collect();
    let mut cut = *cut_points.first()?;
    let mut accumulated = 0u64;
    let mut exceeded = false;
    for index in (start..projected.len()).rev() {
        let tokens: u64 = projected[index]
            .1
            .iter()
            .map(|message| crate::context::estimate_message_tokens(message))
            .sum();
        if tokens == 0 {
            continue;
        }
        accumulated = accumulated.saturating_add(tokens);
        if accumulated >= settings.keep_recent_tokens {
            exceeded = true;
            cut = *cut_points
                .iter()
                .find(|candidate| **candidate >= index)
                .unwrap_or(cut_points.last()?);
            break;
        }
    }
    let suffix = &projected[cut + 1..];
    let omitted_assistant = suffix.iter().any(|(entry, messages)| {
        messages.is_empty() && matches!(entry.payload, EntryPayload::Message(Message::Assistant(_)))
    });
    let invisible_suffix = suffix.iter().all(|(entry, messages)| {
        !matches!(entry.payload, EntryPayload::Compaction(_))
            && (messages.is_empty() || !matches!(entry.payload, EntryPayload::Message(_)))
    });
    if exceeded && omitted_assistant && invisible_suffix {
        cut += 1;
    }
    while cut > start
        && !matches!(projected[cut - 1].0.payload, EntryPayload::Compaction(_))
        && projected[cut - 1].1.is_empty()
    {
        cut -= 1;
    }
    projected.get(cut)?;
    let turn_start = if has(cut, is_turn_start) {
        None
    } else {
        (start..=cut).rev().find(|index| has(*index, is_turn_start))
    };
    let history_end = turn_start.unwrap_or(cut);
    let collect = |from: usize, to: usize| {
        projected[from..to]
            .iter()
            .flat_map(|(entry, messages)| {
                messages
                    .iter()
                    .filter(|message| {
                        !matches!(entry.payload, EntryPayload::Compaction(_))
                            && !matches!(message.as_ref(), Message::System(_))
                    })
                    .cloned()
                    .map(Cow::into_owned)
            })
            .collect::<Vec<_>>()
    };
    let messages_to_summarize = collect(start, history_end);
    let turn_prefix_messages = turn_start.map_or_else(Vec::new, |index| collect(index, cut));
    if messages_to_summarize.is_empty() && turn_prefix_messages.is_empty() {
        return None;
    }
    let previous_compaction = previous.and_then(|index| match &projected[index].0.payload {
        EntryPayload::Compaction(compaction) => Some(compaction),
        _ => None,
    });
    let (read_files, modified_files) = file_operations(
        &messages_to_summarize,
        &turn_prefix_messages,
        previous_compaction,
    );
    Some(CompactionPreparation {
        first_kept_entry_id: projected[cut].0.id.clone(),
        messages_to_summarize,
        turn_prefix_messages,
        is_split_turn: turn_start.is_some(),
        tokens_before: crate::context::context_usage(branch, 0).used_tokens,
        previous_summary: previous_compaction.map(|compaction| compaction.summary.clone()),
        read_files,
        modified_files,
    })
}

fn is_cut_point(message: &Message) -> bool {
    matches!(
        message,
        Message::User(_)
            | Message::UserWithImages { .. }
            | Message::Assistant(_)
            | Message::BashExecution(_)
            | Message::CompactionSummary { .. }
            | Message::Custom(_)
    )
}

fn is_turn_start(message: &Message) -> bool {
    match message {
        Message::User(_)
        | Message::UserWithImages { .. }
        | Message::BashExecution(_)
        | Message::CompactionSummary { .. } => true,
        // 隐藏的消息是插件给模型的提醒，出现在一轮中间，不是新的一轮。
        Message::Custom(custom) => custom.display,
        Message::System(_)
        | Message::Assistant(_)
        | Message::ToolResult(_)
        | Message::ToolResultWithImages { .. } => false,
    }
}

fn file_operations(
    history: &[Message],
    prefix: &[Message],
    previous: Option<&CompactionEntry>,
) -> (Vec<String>, Vec<String>) {
    let mut read = std::collections::BTreeSet::new();
    let mut modified = std::collections::BTreeSet::new();
    if let Some(previous) = previous.filter(|entry| entry.from_hook != Some(true))
        && let Some(details) = &previous.details
    {
        for (key, set) in [("readFiles", &mut read), ("modifiedFiles", &mut modified)] {
            if let Some(files) = details[key].as_array() {
                set.extend(
                    files
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_owned),
                );
            }
        }
    }
    for message in history.iter().chain(prefix) {
        if let Message::Assistant(assistant) = message {
            for call in assistant.tool_calls() {
                let Some(path) = call
                    .arguments
                    .get("path")
                    .and_then(serde_json::Value::as_str)
                    .filter(|path| !path.is_empty())
                else {
                    continue;
                };
                match call.name.as_str() {
                    "read" => {
                        read.insert(path.to_owned());
                    }
                    "write" | "edit" => {
                        modified.insert(path.to_owned());
                    }
                    _ => {}
                }
            }
        }
    }
    read.retain(|path| !modified.contains(path));
    (read.into_iter().collect(), modified.into_iter().collect())
}
