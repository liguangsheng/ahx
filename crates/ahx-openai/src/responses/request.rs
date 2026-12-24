use ahx_core::{AssistantMessage, CompletionRequest, Message, ThinkingLevel};
use ahx_search::Domains;
use serde_json::{Value, json};

use super::{super::OpenAiConfig, replay::Refused};

pub(super) fn normalize_tool_call_id(
    id: &str,
    provider: &str,
    source: &AssistantMessage,
) -> String {
    if !openai_tool_provider(provider) {
        return normalize_id_part(id);
    }
    let (call_id, Some(item_id)) = split_tool_call_id(id) else {
        return normalize_id_part(id);
    };
    let foreign = source.provider.as_deref() != Some(provider)
        || source.api.as_deref() != Some("openai-responses");
    let item_id = if foreign {
        format!("fc_{}", super::super::short_hash(item_id))
    } else {
        normalize_id_part(item_id)
    };
    let item_id = if item_id.starts_with("fc_") {
        item_id
    } else {
        normalize_id_part(&format!("fc_{item_id}"))
    };
    format!(
        "{}|{}",
        normalize_id_part(call_id),
        item_id.chars().take(64).collect::<String>()
    )
}

fn normalize_id_part(part: &str) -> String {
    part.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .take(64)
        .collect::<String>()
        .trim_end_matches('_')
        .to_owned()
}

/// 自带的联网搜索，写在 `tools` 里。
pub(super) fn web_search(domains: &Domains) -> Value {
    let mut tool = json!({"type":"web_search"});
    for (key, names) in [
        ("allowed_domains", &domains.allowed),
        ("blocked_domains", &domains.blocked),
    ] {
        if !names.is_empty() {
            tool["filters"][key] = json!(names);
        }
    }
    json!([tool])
}

pub(super) fn body(
    config: &OpenAiConfig,
    request: &CompletionRequest<'_>,
    refused: &Refused,
) -> Result<Value, String> {
    let mut input = Vec::new();
    let instruction_role = config.instruction_role(true);
    if !request.system_prompt.is_empty() {
        input.push(json!({"role":instruction_role, "content":request.system_prompt}));
    }

    let mut message_index = 0;
    let mut pending_tool_images = Vec::new();
    for (index, message) in request.messages.iter().enumerate() {
        if !matches!(
            message,
            Message::ToolResult(_) | Message::ToolResultWithImages { .. }
        ) && !pending_tool_images.is_empty()
        {
            push_responses_tool_images(&mut input, &mut pending_tool_images);
        }
        let leading_system = index == 0 && matches!(message, Message::System(_));
        match message {
            Message::System(system) => {
                if !system.content.is_empty() {
                    input.push(json!({"role":instruction_role, "content":system.content}));
                }
            }
            Message::User(user) => input.push(json!({
                "role":"user",
                "content":[{"type":"input_text", "text":user.content}]
            })),
            Message::UserWithImages { content, images } => {
                let mut blocks = Vec::new();
                if !content.is_empty() {
                    blocks.push(json!({"type":"input_text", "text":content}));
                }
                blocks.extend(images.iter().map(|image| json!({
                    "type":"input_image",
                    "detail":"auto",
                    "image_url":format!("data:{};base64,{}", image.mime_type, image.data)
                })));
                input.push(json!({"role":"user", "content":blocks}));
            }
            Message::Assistant(assistant) => {
                let different_model = assistant.api.as_deref() == Some("openai-responses")
                    && assistant.provider.as_deref() == Some(config.provider.as_deref().unwrap_or("openai"))
                    && assistant.model.as_deref().is_some_and(|model| model != config.model);
                let mut text_index = 0;
                for block in &assistant.content {
                    match block {
                        ahx_core::ContentBlock::Thinking { thinking_signature: Some(signature), .. } => {
                            let item: Value = serde_json::from_str(signature).map_err(|error| {
                                format!("invalid Responses reasoning signature: {error}")
                            })?;
                            if !item["id"].as_str().is_some_and(|id| refused.has(id)) {
                                input.push(item);
                            }
                        }
                        ahx_core::ContentBlock::Thinking { .. } => {}
                        ahx_core::ContentBlock::Text { text, text_signature } => {
                            let signature = parse_text_signature(text_signature.as_deref());
                            let fallback = if text_index == 0 {
                                format!("msg_pi_{message_index}")
                            } else {
                                format!("msg_pi_{message_index}_{text_index}")
                            };
                            text_index += 1;
                            let id = signature
                                .as_ref()
                                .map(|(id, _)| id.as_str())
                                .filter(|id| !refused.has(id))
                                .unwrap_or(&fallback);
                            let id = normalize_message_id(id);
                            let mut item = json!({
                                "type":"message", "role":"assistant",
                                "content":[{"type":"output_text", "text":text, "annotations":[]}],
                                "status":"completed", "id":id
                            });
                            if let Some((_, Some(phase))) = signature {
                                item["phase"] = json!(phase);
                            }
                            input.push(item);
                        }
                        ahx_core::ContentBlock::ToolCall(call) => {
                            let (call_id, item_id) = split_tool_call_id(&call.id);
                            let provider = config.provider.as_deref().unwrap_or("openai");
                            let item_id = if different_model || !openai_tool_provider(provider) {
                                None
                            } else {
                                item_id.filter(|id| id.starts_with("fc_") && !refused.has(id))
                            };
                            let mut item = json!({
                                "type":"function_call", "call_id":call_id,
                                "name":call.name, "status":"completed",
                                "arguments":serde_json::to_string(&call.arguments).map_err(|error| error.to_string())?
                            });
                            if let Some(id) = item_id {
                                item["id"] = json!(id);
                            }
                            input.push(item);
                        }
                    }
                }
            }
            Message::ToolResult(result) => {
                let content = if result.content.trim().is_empty() {
                    "(no tool output)"
                } else {
                    result.content.as_str()
                };
                input.push(json!({
                    "type":"function_call_output",
                    "call_id":result.tool_call_id.split('|').next().unwrap_or(&result.tool_call_id),
                    "output":content
                }));
            }
            Message::ToolResultWithImages { result, images } => {
                let content = if result.content.trim().is_empty() {
                    "(see attached image)"
                } else {
                    result.content.as_str()
                };
                input.push(json!({
                    "type":"function_call_output",
                    "call_id":result.tool_call_id.split('|').next().unwrap_or(&result.tool_call_id),
                    "output":content
                }));
                pending_tool_images.extend(images.iter().map(|image| json!({
                    "type":"input_image",
                    "detail":"auto",
                    "image_url":format!("data:{};base64,{}", image.mime_type, image.data)
                })));
            }
            Message::BashExecution(bash) => input.push(json!({
                "role":"user", "content":[{"type":"input_text", "text":ahx_core::bash_execution_text(bash)}]
            })),
            Message::Custom(custom) => input.push(json!({
                "role":"user", "content":[{"type":"input_text", "text":custom.content}]
            })),
            Message::CompactionSummary { summary, .. } => input.push(json!({
                "role":"user", "content":[{"type":"input_text", "text":ahx_core::compaction_summary_text(summary)}]
            })),
        }
        if !leading_system {
            message_index += 1;
        }
    }
    if !pending_tool_images.is_empty() {
        push_responses_tool_images(&mut input, &mut pending_tool_images);
    }

    let mut body = json!({
        "model":config.model,
        "input":input,
        "stream":config.stream,
        "store":false,
        "max_output_tokens":request.max_output_tokens.unwrap_or(config.max_tokens).max(16)
    });
    if let Some(session_id) = request.session_id.as_deref() {
        let cache_key: String = session_id.chars().take(64).collect();
        body["prompt_cache_key"] = json!(cache_key);
    }
    if let Some(temperature) = request.temperature {
        body["temperature"] = json!(temperature);
    }
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(
            request
                .tools
                .iter()
                .map(|tool| {
                    // 不写 `strict` 时服务端按严格模式处理，模型会把可选的参数也都填上。
                    json!({
                        "type":"function", "name":tool.name, "strict":false,
                        "description":tool.description, "parameters":tool.parameters
                    })
                })
                .collect(),
        );
    }

    if config.thinking.reasoning {
        let effort = reasoning_effort(config, request.thinking_level);
        if let Some(effort) = effort {
            body["reasoning"] = json!({"effort":effort, "summary":"auto"});
            body["include"] = json!(["reasoning.encrypted_content"]);
        }
    }
    Ok(body)
}

fn reasoning_effort(config: &OpenAiConfig, level: ThinkingLevel) -> Option<String> {
    if !config.thinking.supports_reasoning_effort {
        return None;
    }
    match config.thinking.level_map.get(&level) {
        Some(Some(value)) => Some(value.clone()),
        Some(None) if level == ThinkingLevel::Off => None,
        _ if level == ThinkingLevel::Off => Some("none".into()),
        _ => Some(level.to_string()),
    }
}

pub(super) fn parse_text_signature(signature: Option<&str>) -> Option<(String, Option<String>)> {
    let signature = signature?;
    if signature.starts_with('{')
        && let Ok(value) = serde_json::from_str::<Value>(signature)
        && value["v"] == 1
        && let Some(id) = value["id"].as_str()
    {
        let phase = value["phase"]
            .as_str()
            .filter(|phase| matches!(*phase, "commentary" | "final_answer"))
            .map(str::to_owned);
        return Some((id.to_owned(), phase));
    }
    Some((signature.to_owned(), None))
}

fn push_responses_tool_images(input: &mut Vec<Value>, images: &mut Vec<Value>) {
    if images.is_empty() {
        return;
    }
    let mut content =
        vec![json!({"type":"input_text", "text":"Attached image(s) from tool result:"})];
    content.append(images);
    input.push(json!({"role":"user", "content":content}));
}

fn normalize_message_id(id: &str) -> String {
    if id.chars().count() <= 64 {
        return id.to_owned();
    }
    format!("msg_{}", super::super::short_hash(id))
}

fn openai_tool_provider(provider: &str) -> bool {
    matches!(provider, "openai" | "openai-codex" | "opencode")
}

pub(super) fn split_tool_call_id(id: &str) -> (&str, Option<&str>) {
    let mut parts = id.split('|');
    (parts.next().unwrap_or(id), parts.next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahx_core::{AssistantMessage, Usage};

    #[test]
    fn responses_cache_key_is_clamped_to_64_characters() {
        let config = OpenAiConfig {
            base_url: "http://127.0.0.1:1/v1".into(),
            api_key: None,
            headers: Default::default(),
            model: "gpt-fixture".into(),
            provider: Some("openai".into()),
            display_name: None,
            thinking: Default::default(),
            context_window: 4096,
            max_tokens: 1024,
            idle_timeout: std::time::Duration::from_secs(1),
            supports_developer_role: None,
            stream: true,
        };
        let request = CompletionRequest {
            system_prompt: "",
            messages: &[],
            tools: &[],
            temperature: None,
            thinking_level: ThinkingLevel::Off,
            max_output_tokens: None,
            session_id: Some("x".repeat(80)),
        };
        let body = body(&config, &request, &Refused::default()).unwrap();
        assert_eq!(
            body["prompt_cache_key"].as_str().unwrap().chars().count(),
            64
        );
    }

    #[test]
    fn responses_call_ids_use_fc_items_and_hash_foreign_items() {
        let source = AssistantMessage {
            api: Some("anthropic-messages".into()),
            provider: Some("anthropic".into()),
            model: Some("claude".into()),
            content: Vec::new(),
            usage: Usage::default(),
            stop_reason: ahx_core::StopReason::ToolUse,
            error_message: None,
        };
        assert_eq!(
            normalize_tool_call_id("call+/=|item+/=", "openai", &source),
            format!("call|fc_{}", super::super::super::short_hash("item+/="))
        );
    }
}
