use crate::{ContentBlock, Message};

pub fn serialize_conversation(messages: &[Message]) -> String {
    let mut parts = Vec::new();
    for message in messages {
        match message {
            Message::BashExecution(bash) if !bash.exclude_from_context => {
                parts.push(format!("[User]: {}", crate::bash_execution_text(bash)));
            }
            Message::CompactionSummary { summary, .. } => {
                parts.push(format!(
                    "[User]: {}",
                    crate::compaction_summary_text(summary)
                ));
            }
            // 隐藏的提醒不进摘要：需要延续的内容由插件在压缩后补发。
            Message::Custom(custom) if custom.display && !custom.content.is_empty() => {
                parts.push(format!("[User]: {}", custom.content))
            }
            Message::User(user) if !user.content.is_empty() => {
                parts.push(format!("[User]: {}", user.content))
            }
            Message::UserWithImages { content, images } => {
                let mut description = content.clone();
                for image in images {
                    if !description.is_empty() {
                        description.push('\n');
                    }
                    description.push_str(&format!("[image attachment: {}]", image.mime_type));
                }
                if !description.is_empty() {
                    parts.push(format!("[User]: {description}"));
                }
            }
            Message::Assistant(assistant) => {
                if assistant
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::Text { .. }))
                {
                    let text = assistant
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Text { text, .. } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    parts.push(format!("[Assistant]: {text}"));
                }
                let calls = assistant
                    .tool_calls()
                    .map(|call| {
                        let args = call
                            .arguments
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(key, value)| format!("{key}={value}"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("{}({args})", call.name)
                    })
                    .collect::<Vec<_>>();
                if !calls.is_empty() {
                    parts.push(format!("[Assistant tool calls]: {}", calls.join("; ")));
                }
            }
            Message::ToolResult(result) if !result.content.is_empty() => {
                parts.push(format!(
                    "[Tool result]: {}",
                    truncate_tool_result(&result.content)
                ));
            }
            Message::ToolResultWithImages { result, images } => {
                let text = if result.content.is_empty() {
                    "(see attached image)".to_owned()
                } else {
                    result.content.clone()
                };
                parts.push(format!("[Tool result]: {}", truncate_tool_result(&text)));
                for image in images {
                    parts.push(format!(
                        "[Tool result image attachment: {}]",
                        image.mime_type
                    ));
                }
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

fn truncate_tool_result(text: &str) -> String {
    let mut used = 0usize;
    let mut truncated = false;
    let mut head = String::new();
    for character in text.chars() {
        let width = character.len_utf16();
        if used + width > 2000 {
            truncated = true;
            break;
        }
        head.push(character);
        used += width;
    }
    if truncated {
        format!(
            "{head}\n\n[... {} more characters truncated]",
            text.encode_utf16().count() - 2000
        )
    } else {
        head
    }
}

pub fn summary_prompt(
    messages: &[Message],
    previous_summary: Option<&str>,
    instructions: Option<&str>,
    turn_prefix: bool,
) -> String {
    let conversation = serialize_conversation(messages);
    let mut prompt = if turn_prefix {
        format!(
            "# Conversation\n{conversation}\n\n# Instructions\n{}",
            super::prompts::TURN_PREFIX_SUMMARIZATION_PROMPT
        )
    } else {
        let mut prompt = format!("<conversation>\n{conversation}\n</conversation>\n\n");
        if let Some(summary) = previous_summary.filter(|summary| !summary.is_empty()) {
            prompt.push_str(&format!(
                "<previous-summary>\n{summary}\n</previous-summary>\n\n"
            ));
            prompt.push_str(super::prompts::UPDATE_SUMMARIZATION_PROMPT);
        } else {
            prompt.push_str(super::prompts::SUMMARIZATION_PROMPT);
        }
        prompt
    };
    if let Some(instructions) = instructions.filter(|instructions| !instructions.is_empty()) {
        prompt.push_str(&format!("\n\nAdditional focus: {instructions}"));
    }
    prompt
}

pub fn format_file_operations(read_files: &[String], modified_files: &[String]) -> String {
    let mut sections = Vec::new();
    if !read_files.is_empty() {
        sections.push(format!(
            "<read-files>\n{}\n</read-files>",
            read_files.join("\n")
        ));
    }
    if !modified_files.is_empty() {
        sections.push(format!(
            "<modified-files>\n{}\n</modified-files>",
            modified_files.join("\n")
        ));
    }
    if sections.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", sections.join("\n\n"))
    }
}
