use crate::AnthropicConfig;
use ahx_core::{CompletionRequest, ImageContent, Message, ThinkingLevel};
use ahx_search::Domains;
use serde_json::{Value, json};

/// 自带的联网搜索，写在 `tools` 里。更新的版本要靠执行代码来过滤结果，转发的网关多半没有。
pub(crate) fn web_search(domains: &Domains) -> Value {
    // 一次请求里最多搜几次，同 Claude Code。
    let mut tool = json!({"type":"web_search_20250305", "name":"web_search", "max_uses":8});
    for (key, names) in [
        ("allowed_domains", &domains.allowed),
        ("blocked_domains", &domains.blocked),
    ] {
        if !names.is_empty() {
            tool[key] = json!(names);
        }
    }
    json!([tool])
}

/// `images_apart`：对方不收工具结果里的图片，要放在全部结果的后面。
pub(crate) fn body(
    config: &AnthropicConfig,
    request: CompletionRequest<'_>,
    images_apart: bool,
) -> Value {
    let mut messages = Vec::new();
    let mut index = 0;

    while index < request.messages.len() {
        match &request.messages[index] {
            Message::User(user) if !user.content.trim().is_empty() => {
                messages.push(json!({"role":"user", "content":user.content}));
            }
            Message::UserWithImages { content, images } => {
                let mut blocks = Vec::new();
                if !content.trim().is_empty() {
                    blocks.push(json!({"type":"text", "text":content}));
                }
                blocks.extend(images.iter().map(image_block));
                messages.push(json!({"role":"user", "content":blocks}));
            }
            Message::Assistant(assistant) => {
                let content = assistant_content(assistant);
                if !content.is_empty() {
                    messages.push(json!({"role":"assistant", "content":content}));
                }
            }
            Message::ToolResult(_) | Message::ToolResultWithImages { .. } => {
                let mut content = Vec::new();
                let mut apart = Vec::new();
                while let Some(message) = request.messages.get(index) {
                    match message {
                        Message::ToolResult(result) => {
                            content.push(json!({
                                "type":"tool_result",
                                "tool_use_id":result.tool_call_id,
                                "content":result.content,
                                "is_error":result.is_error
                            }));
                            index += 1;
                        }
                        Message::ToolResultWithImages { result, images } => {
                            let mut blocks = vec![json!({"type":"text", "text":result.content})];
                            let place = if images_apart {
                                &mut apart
                            } else {
                                &mut blocks
                            };
                            place.extend(images.iter().map(image_block));
                            content.push(json!({
                                "type":"tool_result",
                                "tool_use_id":result.tool_call_id,
                                "content":blocks,
                                "is_error":result.is_error
                            }));
                            index += 1;
                        }
                        _ => break,
                    }
                }
                if !apart.is_empty() {
                    let note = "Attached image(s) from tool result:";
                    content.push(json!({"type":"text", "text":note}));
                    content.append(&mut apart);
                }
                messages.push(json!({"role":"user", "content":content}));
                continue;
            }
            // 以下三种在投影阶段已转成 user 文本，这里只是兜底。
            Message::BashExecution(bash) => messages.push(json!({
                "role":"user", "content":ahx_core::bash_execution_text(bash)
            })),
            Message::CompactionSummary { summary, .. } => messages.push(json!({
                "role":"user", "content":ahx_core::compaction_summary_text(summary)
            })),
            Message::Custom(custom) => {
                messages.push(json!({"role":"user", "content":custom.content}));
            }
            // 空文本不发送；系统提示词走请求的 system 字段。
            Message::User(_) | Message::System(_) => {}
        }
        index += 1;
    }

    let max_tokens = request
        .max_output_tokens
        .unwrap_or(config.max_tokens)
        .min(config.max_tokens);
    let mut body = json!({
        "model":config.model,
        "messages":messages,
        "max_tokens":max_tokens,
        "stream":config.stream,
    });
    // 写缓存要多付四分之一，只发一次的请求用不上。
    let caches = request.session_id.is_some();
    if !request.system_prompt.is_empty() {
        let mut system = json!({"type":"text", "text":request.system_prompt});
        if caches {
            system["cache_control"] = json!({"type":"ephemeral"});
        }
        body["system"] = json!([system]);
    }

    if caches
        && let Some(last) = body["messages"]
            .as_array_mut()
            .and_then(|messages| messages.last_mut())
        && last["role"] == "user"
    {
        if let Some(content) = last["content"].as_array_mut() {
            if let Some(block) = content.last_mut() {
                block["cache_control"] = json!({"type":"ephemeral"});
            }
        } else if let Some(text) = last["content"].as_str().map(str::to_owned) {
            last["content"] = json!([{
                "type":"text",
                "text":text,
                "cache_control":{"type":"ephemeral"}
            }]);
        }
    }

    if !request.tools.is_empty() {
        let mut tools = request
            .tools
            .iter()
            .map(|tool| {
                let mut tool = json!({
                    "name":tool.name,
                    "description":tool.description,
                    "input_schema":legacy_input_schema(&tool.parameters),
                });
                // 参数边生成边发，只对流式有意义。
                if config.stream {
                    tool["eager_input_streaming"] = json!(true);
                }
                tool
            })
            .collect::<Vec<_>>();
        if caches && let Some(last) = tools.last_mut() {
            last["cache_control"] = json!({"type":"ephemeral"});
        }
        body["tools"] = Value::Array(tools);
    }

    if config.thinking.reasoning {
        if request.thinking_level == ThinkingLevel::Off {
            body["thinking"] = json!({"type":"disabled"});
        } else if config.thinking.adaptive {
            // 思考块只在产生它的那段历史里有效。压缩、换工具之后对不上的，让服务端丢掉，否则整个请求报错。
            body["thinking"] = json!({
                "type":"adaptive",
                "display":"summarized",
                "block_binding":{"prefix_mismatch_behavior":"drop_block"}
            });
            body["output_config"] = json!({"effort":effort(config, request.thinking_level)});
        } else {
            let budget = thinking_budget(config, request.thinking_level)
                .min(max_tokens.saturating_sub(1024));
            if budget >= 1024 {
                body["thinking"] = json!({
                    "type":"enabled",
                    "budget_tokens":budget,
                    "display":"summarized"
                });
            }
        }
    }

    let thinking_enabled = matches!(
        body["thinking"]["type"].as_str(),
        Some("enabled" | "adaptive")
    );
    if !thinking_enabled && let Some(temperature) = request.temperature {
        body["temperature"] = json!(temperature);
    }

    body
}

/// Claude 的 effort 从 low 起，没有 minimal。
fn effort(config: &AnthropicConfig, level: ThinkingLevel) -> String {
    let value = config.thinking.provider_value(level);
    value
        .filter(|value| value != ThinkingLevel::Minimal.as_str())
        .unwrap_or_else(|| ThinkingLevel::Low.to_string())
}

fn thinking_budget(config: &AnthropicConfig, level: ThinkingLevel) -> u64 {
    if let Some(value) = config.thinking.provider_value(level)
        && let Ok(budget) = value.parse::<u64>()
    {
        return budget;
    }
    match level {
        ThinkingLevel::Minimal => 1024,
        ThinkingLevel::Low => 2048,
        ThinkingLevel::Medium => 8192,
        ThinkingLevel::High | ThinkingLevel::XHigh | ThinkingLevel::Max => 16_384,
        ThinkingLevel::Off => 0,
    }
}

pub(crate) fn legacy_input_schema(parameters: &Value) -> Value {
    let mut schema = json!({
        "type":"object",
        "properties":parameters.get("properties").filter(|value| value.is_object()).cloned().unwrap_or_else(|| json!({})),
        "required":parameters.get("required").filter(|value| value.is_array()).cloned().unwrap_or_else(|| json!([])),
    });
    for key in ["additionalProperties", "$schema", "$defs", "definitions"] {
        if let Some(value) = parameters.get(key) {
            schema[key] = value.clone();
        }
    }
    schema
}

fn image_block(image: &ImageContent) -> Value {
    json!({
        "type":"image",
        "source":{"type":"base64", "media_type":image.mime_type, "data":image.data}
    })
}

fn assistant_content(message: &ahx_core::AssistantMessage) -> Vec<Value> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ahx_core::ContentBlock::Text { text, .. } if !text.trim().is_empty() => {
                Some(json!({"type":"text", "text":text}))
            }
            ahx_core::ContentBlock::Thinking {
                thinking,
                thinking_signature,
                redacted,
            } => {
                if *redacted {
                    Some(json!({
                        "type":"redacted_thinking",
                        "data":thinking_signature.as_deref().unwrap_or_default()
                    }))
                } else if let Some(signature) = thinking_signature
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                {
                    Some(json!({
                        "type":"thinking",
                        "thinking":thinking,
                        "signature":signature
                    }))
                } else if !thinking.trim().is_empty() {
                    Some(json!({"type":"text", "text":thinking}))
                } else {
                    None
                }
            }
            ahx_core::ContentBlock::ToolCall(call) => Some(json!({
                "type":"tool_use",
                "id":call.id,
                "name":call.name,
                "input":call.arguments
            })),
            _ => None,
        })
        .collect()
}
