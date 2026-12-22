use ahx_core::{CompletionRequest, Message, ThinkingLevel};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

use super::GoogleConfig;

pub(super) fn normalize_tool_call_id(id: &str, model: &str) -> String {
    if !requires_tool_call_id(model) {
        return id.to_owned();
    }
    id.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

pub(super) fn body(
    config: &GoogleConfig,
    request: &CompletionRequest<'_>,
) -> Result<Value, String> {
    let call_ids = request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::Assistant(assistant) => Some(assistant.tool_calls()),
            _ => None,
        })
        .flatten()
        .map(|call| {
            (
                call.id.clone(),
                normalize_tool_call_id(&call.id, &config.model),
            )
        })
        .collect::<HashMap<_, _>>();
    let contents = convert_messages(config, request.messages, &call_ids);
    let mut request_config = Map::new();
    if !request.system_prompt.is_empty() {
        request_config.insert(
            "systemInstruction".into(),
            json!({"role":"user", "parts":[{"text":request.system_prompt}]}),
        );
    }
    if !request.tools.is_empty() {
        request_config.insert(
            "tools".into(),
            json!([{"functionDeclarations":request.tools.iter().map(|tool| {
                json!({
                    "name":tool.name,
                    "description":tool.description,
                    "parametersJsonSchema":rewrite_const_as_enum(&tool.parameters, false)
                })
            }).collect::<Vec<_>>()}]),
        );
    }

    let mut generation = Map::new();
    if let Some(temperature) = request.temperature {
        let temperature = serde_json::from_str(&temperature.to_string())
            .expect("finite configured temperatures serialize as JSON numbers");
        generation.insert("temperature".into(), temperature);
    }
    let max_output_tokens = request.max_output_tokens.unwrap_or(config.max_tokens);
    generation.insert("maxOutputTokens".into(), json!(max_output_tokens));
    if let Some(thinking) = thinking_config(config, request.thinking_level)? {
        generation.insert("thinkingConfig".into(), thinking);
    }
    if !generation.is_empty() {
        request_config.insert("generationConfig".into(), Value::Object(generation));
    }

    let mut body = Map::new();
    body.insert("contents".into(), json!(contents));
    body.extend(request_config);
    Ok(Value::Object(body))
}

fn push_google_tool_result(
    contents: &mut Vec<Value>,
    result: &ahx_core::ToolResultMessage,
    images: &[ahx_core::ImageContent],
    needs_call_id: bool,
    call_ids: &HashMap<String, String>,
    model: &str,
    pending_images: &mut Vec<Value>,
) {
    let response = if result.is_error {
        json!({"error":result.content})
    } else {
        json!({"output":result.content})
    };
    let mut function_response = json!({
        "name":result.tool_name,
        "response":response
    });
    if needs_call_id {
        function_response["id"] = json!(
            call_ids
                .get(&result.tool_call_id)
                .cloned()
                .unwrap_or_else(|| normalize_tool_call_id(&result.tool_call_id, model))
        );
    }
    let part = json!({"functionResponse":function_response});
    let merged = if let Some(last) = contents.last_mut() {
        if last["role"] == "user"
            && let Some(parts) = last["parts"].as_array_mut()
            && parts
                .iter()
                .any(|part| part.get("functionResponse").is_some())
        {
            parts.push(part.clone());
            true
        } else {
            false
        }
    } else {
        false
    };
    if !merged {
        contents.push(json!({"role":"user", "parts":[part]}));
    }
    pending_images.extend(
        images
            .iter()
            .map(|image| json!({"inlineData":{"mimeType":image.mime_type, "data":image.data}})),
    );
}

fn push_google_tool_images(contents: &mut Vec<Value>, images: &mut Vec<Value>) {
    if images.is_empty() {
        return;
    }
    let mut parts = vec![json!({"text":"Attached image(s) from tool result:"})];
    parts.append(images);
    contents.push(json!({"role":"user", "parts":parts}));
}

fn convert_messages(
    config: &GoogleConfig,
    messages: &[Message],
    call_ids: &HashMap<String, String>,
) -> Vec<Value> {
    let mut contents = Vec::new();
    let needs_call_id = requires_tool_call_id(&config.model);
    let mut pending_tool_images = Vec::new();
    for message in messages {
        if !matches!(
            message,
            Message::ToolResult(_) | Message::ToolResultWithImages { .. }
        ) && !pending_tool_images.is_empty()
        {
            push_google_tool_images(&mut contents, &mut pending_tool_images);
        }
        match message {
            Message::User(user) => contents.push(json!({
                "role":"user", "parts":[{"text":user.content}]
            })),
            Message::UserWithImages { content, images } => {
                let mut parts = Vec::new();
                if !content.is_empty() {
                    parts.push(json!({"text":content}));
                }
                parts.extend(images.iter().map(|image| {
                    json!({
                        "inlineData":{"mimeType":image.mime_type, "data":image.data}
                    })
                }));
                contents.push(json!({"role":"user", "parts":parts}));
            }
            Message::Assistant(assistant) => {
                let same_model = assistant.provider.as_deref() == Some(&config.provider)
                    && assistant.model.as_deref() == Some(&config.model);
                let mut parts = Vec::new();
                for block in &assistant.content {
                    match block {
                        ahx_core::ContentBlock::Text {
                            text,
                            text_signature,
                        } => {
                            let signature = same_model
                                .then_some(text_signature.as_deref())
                                .flatten()
                                .filter(|signature| is_valid_thought_signature(signature));
                            if text.trim().is_empty() && signature.is_none() {
                                continue;
                            }
                            let mut part = json!({"text":text});
                            if let Some(signature) = signature {
                                part["thoughtSignature"] = json!(signature);
                            }
                            parts.push(part);
                        }
                        ahx_core::ContentBlock::Thinking {
                            thinking,
                            thinking_signature,
                            ..
                        } => {
                            let signature = same_model
                                .then_some(thinking_signature.as_deref())
                                .flatten()
                                .filter(|signature| is_valid_thought_signature(signature));
                            if same_model {
                                if thinking.trim().is_empty() && signature.is_none() {
                                    continue;
                                }
                                let mut part = json!({"thought":true, "text":thinking});
                                if let Some(signature) = signature {
                                    part["thoughtSignature"] = json!(signature);
                                }
                                parts.push(part);
                            } else if !thinking.trim().is_empty() {
                                parts.push(json!({"text":thinking}));
                            }
                        }
                        ahx_core::ContentBlock::ToolCall(call) => {
                            let mut function_call = json!({
                                "name":call.name,
                                "args":if call.arguments.is_null() { json!({}) } else { call.arguments.clone() }
                            });
                            if needs_call_id {
                                function_call["id"] =
                                    json!(call_ids.get(&call.id).unwrap_or(&call.id));
                            }
                            let mut part = json!({"functionCall":function_call});
                            if same_model
                                && let Some(signature) = call
                                    .thought_signature
                                    .as_deref()
                                    .filter(|signature| is_valid_thought_signature(signature))
                            {
                                part["thoughtSignature"] = json!(signature);
                            }
                            parts.push(part);
                        }
                    }
                }
                if !parts.is_empty() {
                    contents.push(json!({"role":"model", "parts":parts}));
                }
            }
            Message::ToolResult(result) => {
                push_google_tool_result(
                    &mut contents,
                    result,
                    &[],
                    needs_call_id,
                    call_ids,
                    &config.model,
                    &mut pending_tool_images,
                );
            }
            Message::ToolResultWithImages { result, images } => {
                push_google_tool_result(
                    &mut contents,
                    result,
                    images,
                    needs_call_id,
                    call_ids,
                    &config.model,
                    &mut pending_tool_images,
                );
            }
            Message::System(_) => {}
            Message::BashExecution(bash) => contents.push(json!({
                "role":"user", "parts":[{"text":ahx_core::bash_execution_text(bash)}]
            })),
            Message::Custom(custom) => contents.push(json!({
                "role":"user", "parts":[{"text":custom.content}]
            })),
            Message::CompactionSummary { summary, .. } => contents.push(json!({
                "role":"user", "parts":[{"text":ahx_core::compaction_summary_text(summary)}]
            })),
        }
    }
    if !pending_tool_images.is_empty() {
        push_google_tool_images(&mut contents, &mut pending_tool_images);
    }
    contents
}

#[cfg(test)]
mod tests;

fn thinking_config(config: &GoogleConfig, level: ThinkingLevel) -> Result<Option<Value>, String> {
    if !config.thinking.reasoning {
        return Ok(None);
    }
    if level == ThinkingLevel::Off {
        let fallback = config.thinking.clamp(ThinkingLevel::Off);
        if fallback == ThinkingLevel::Off || !uses_google_thinking_level(&config.model) {
            return Ok(Some(json!({"thinkingBudget":0})));
        }
        return Ok(Some(json!({
            "thinkingLevel":google_level(config, fallback)?
        })));
    }

    let mut thinking = json!({"includeThoughts":true});
    if uses_google_thinking_level(&config.model) {
        thinking["thinkingLevel"] = json!(google_level(config, level)?);
    } else {
        thinking["thinkingBudget"] = json!(google_budget(config, level));
    }
    Ok(Some(thinking))
}

fn google_level(config: &GoogleConfig, level: ThinkingLevel) -> Result<String, String> {
    let resolved = config
        .thinking
        .level_map
        .get(&level)
        .and_then(Option::as_deref)
        .unwrap_or(level.as_str())
        .to_ascii_lowercase();
    match resolved.as_str() {
        "minimal" | "low" | "medium" | "high" | "xhigh" => Ok(resolved.to_ascii_uppercase()),
        _ => Err(format!(
            "Unsupported Google thinking level mapping for {}/{}: {} -> {resolved}",
            config.provider, config.model, level
        )),
    }
}

fn google_budget(config: &GoogleConfig, level: ThinkingLevel) -> i64 {
    let level = if level == ThinkingLevel::XHigh {
        ThinkingLevel::High
    } else {
        level
    };
    let defaults = if config.model.contains("2.5-pro") {
        Some([128, 2_048, 8_192, 32_768])
    } else if config.model.contains("2.5-flash-lite") {
        Some([512, 2_048, 8_192, 24_576])
    } else if config.model.contains("2.5-flash") {
        Some([128, 2_048, 8_192, 24_576])
    } else {
        None
    };
    let custom = config
        .thinking
        .provider_value(level)
        .and_then(|value| value.parse::<i64>().ok());
    custom
        .or_else(|| {
            let budgets = defaults?;
            Some(match level {
                ThinkingLevel::Minimal => budgets[0],
                ThinkingLevel::Low => budgets[1],
                ThinkingLevel::Medium => budgets[2],
                ThinkingLevel::High => budgets[3],
                _ => return None,
            })
        })
        .unwrap_or(-1)
}

pub(super) fn uses_google_thinking_level(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    if model == "gemini-flash-latest" || model == "gemini-flash-lite-latest" {
        return true;
    }
    if model.starts_with("gemma-4") || model.starts_with("gemma4") {
        return true;
    }
    let Some(major) = gemini_major_version(&model) else {
        return false;
    };
    major >= 4 || (major == 3 && (model.contains("-pro") || model.contains("-flash")))
}

fn requires_tool_call_id(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.starts_with("claude-")
        || model.starts_with("gpt-oss-")
        || gemini_major_version(&model).is_some_and(|major| major >= 3)
}

fn gemini_major_version(model: &str) -> Option<u32> {
    let start = model.find("gemini")? + "gemini".len();
    let mut suffix = &model[start..];
    if let Some(rest) = suffix.strip_prefix("-live") {
        suffix = rest;
    }
    let suffix = suffix.strip_prefix('-')?;
    let digits = suffix
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    (!digits.is_empty()).then(|| digits.parse().ok()).flatten()
}

pub(super) fn is_valid_thought_signature(signature: &str) -> bool {
    let bytes = signature.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return false;
    }
    let padding = bytes
        .iter()
        .position(|byte| *byte == b'=')
        .unwrap_or(bytes.len());
    if bytes.len() - padding > 2 {
        return false;
    }
    bytes[..padding]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'_' | b'-'))
        && bytes[padding..].iter().all(|byte| *byte == b'=')
}

fn rewrite_const_as_enum(schema: &Value, is_name_map: bool) -> Value {
    if let Value::Array(items) = schema {
        return Value::Array(
            items
                .iter()
                .map(|item| rewrite_const_as_enum(item, false))
                .collect(),
        );
    }
    const NAME_MAPS: &[&str] = &[
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
        "dependencies",
    ];
    const SUBSCHEMAS: &[&str] = &[
        "additionalProperties",
        "unevaluatedProperties",
        "propertyNames",
        "items",
        "prefixItems",
        "additionalItems",
        "unevaluatedItems",
        "contains",
        "allOf",
        "anyOf",
        "oneOf",
        "not",
        "if",
        "then",
        "else",
        "contentSchema",
    ];
    let Value::Object(object) = schema else {
        return schema.clone();
    };
    let mut rewritten = Map::new();
    for (key, value) in object {
        let child_is_name_map = !is_name_map && NAME_MAPS.contains(&key.as_str());
        let child_is_schema =
            is_name_map || child_is_name_map || SUBSCHEMAS.contains(&key.as_str());
        rewritten.insert(
            key.clone(),
            if child_is_schema {
                rewrite_const_as_enum(value, child_is_name_map)
            } else {
                value.clone()
            },
        );
    }
    if !is_name_map
        && let Some(constant) = rewritten.remove("const")
        && rewritten.get("enum").is_none()
        && matches!(constant, Value::String(_) | Value::Number(_))
    {
        rewritten.insert("enum".into(), json!([constant]));
    }
    Value::Object(rewritten)
}
