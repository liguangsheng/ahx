use ahx_core::{
    AdapterIdentity, AssistantMessage, ContentBlock, Message, StopReason, ToolCall,
    ToolResultMessage, Usage, UserMessage, transform_messages,
};
use serde_json::{Value, json};

fn assistant(
    api: &str,
    provider: &str,
    model: &str,
    content: Vec<ContentBlock>,
    stop_reason: StopReason,
) -> Message {
    Message::Assistant(AssistantMessage {
        api: Some(api.into()),
        provider: Some(provider.into()),
        model: Some(model.into()),
        content,
        usage: Usage::default(),
        stop_reason,
        error_message: None,
    })
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.into(),
        text_signature: None,
    }
}

fn thinking(text: &str, signature: Option<&str>, redacted: bool) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: text.into(),
        thinking_signature: signature.map(str::to_owned),
        redacted,
    }
}

fn call(id: &str, signature: Option<&str>) -> ContentBlock {
    ContentBlock::ToolCall(ToolCall {
        id: id.into(),
        name: "read".into(),
        arguments: json!({"path":"a"}),
        thought_signature: signature.map(str::to_owned),
    })
}

fn result(id: &str, name: &str, content: &str, is_error: bool) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: name.into(),
        content: content.into(),
        details: None,
        is_error,
        asked: Vec::new(),
    })
}

fn comparable(message: &Message) -> Value {
    match message {
        Message::System(system) => json!({"role":"system", "content":system.content}),
        Message::User(user) => json!({"role":"user", "content":user.content}),
        Message::Assistant(assistant) => {
            let mut value = json!({
                "role":"assistant",
                "stopReason": match assistant.stop_reason {
                    StopReason::Stop => "stop",
                    StopReason::ToolUse => "toolUse",
                    StopReason::Length => "length",
                    StopReason::Error => "error",
                    StopReason::Aborted => "aborted",
                },
                "content": assistant.content.iter().map(|block| match block {
                    ContentBlock::Text { text, .. } => json!({"type":"text", "text":text}),
                    ContentBlock::Thinking { thinking, thinking_signature, redacted } => {
                        let mut block = json!({"type":"thinking", "thinking":thinking});
                        if let Some(signature) = thinking_signature { block["thinkingSignature"] = json!(signature); }
                        if *redacted { block["redacted"] = json!(true); }
                        block
                    }
                    ContentBlock::ToolCall(call) => {
                        let mut block = json!({"type":"toolCall", "id":call.id, "name":call.name, "arguments":call.arguments});
                        if let Some(signature) = &call.thought_signature { block["thoughtSignature"] = json!(signature); }
                        block
                    }
                }).collect::<Vec<_>>()
            });
            for (key, field) in [
                ("api", &assistant.api),
                ("provider", &assistant.provider),
                ("model", &assistant.model),
            ] {
                if let Some(value_field) = field {
                    value[key] = json!(value_field);
                }
            }
            value
        }
        Message::ToolResult(result) => json!({
            "role":"toolResult", "toolCallId":result.tool_call_id, "toolName":result.tool_name,
            "content":[{"type":"text", "text":result.content}], "isError":result.is_error
        }),
        other => panic!("fixture does not cover {other:?}"),
    }
}

#[test]
fn cross_protocol_transforms_match_pi_node_fixture() {
    let source = vec![
        assistant(
            "openai-responses",
            "openai-codex",
            "foreign",
            vec![
                thinking("private", None, false),
                thinking("", Some("encrypted"), false),
                call("raw|id", Some("old")),
            ],
            StopReason::ToolUse,
        ),
        result("raw|id", "read", "result", false),
        Message::System(ahx_core::SystemMessage {
            content: "held".into(),
        }),
        assistant(
            "anthropic-messages",
            "anthropic",
            "target",
            vec![
                thinking("", Some("signed-empty"), false),
                thinking("", Some("cipher"), true),
                thinking("   ", None, false),
                thinking("keep me", None, false),
                text("answer"),
                ContentBlock::ToolCall(ToolCall {
                    id: "native".into(),
                    name: "edit".into(),
                    arguments: json!({"path":"b"}),
                    thought_signature: Some("same-sig".into()),
                }),
            ],
            StopReason::ToolUse,
        ),
        result("native", "edit", "ok", false),
        assistant(
            "anthropic-messages",
            "anthropic",
            "target",
            vec![text("failed partial")],
            StopReason::Error,
        ),
        assistant(
            "anthropic-messages",
            "anthropic",
            "target",
            vec![text("aborted partial")],
            StopReason::Aborted,
        ),
        Message::User(UserMessage {
            content: "next".into(),
        }),
        assistant(
            "anthropic-messages",
            "anthropic",
            "target",
            vec![ContentBlock::ToolCall(ToolCall {
                id: "pending".into(),
                name: "grep".into(),
                arguments: json!({"pattern":"x"}),
                thought_signature: None,
            })],
            StopReason::ToolUse,
        ),
        Message::System(ahx_core::SystemMessage {
            content: "after orphan".into(),
        }),
        assistant(
            "anthropic-messages",
            "anthropic",
            "target",
            vec![text("done")],
            StopReason::Stop,
        ),
    ];
    let target = AdapterIdentity {
        api: Some("anthropic-messages".into()),
        provider: Some("anthropic".into()),
        model: Some("target".into()),
    };
    let actual: Vec<_> = transform_messages(&source, Some(&target), |id, _| {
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
    })
    .iter()
    .map(comparable)
    .collect();
    let expected: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/pi_transform_messages.json")).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn matching_adapter_keeps_plain_nonempty_thinking_and_native_signatures() {
    let source = [assistant(
        "openai-completions",
        "openai",
        "gpt-fixture",
        vec![
            thinking("reason", None, false),
            call("native", Some("signature")),
        ],
        StopReason::ToolUse,
    )];
    let identity = AdapterIdentity {
        api: Some("openai-completions".into()),
        provider: Some("openai".into()),
        model: Some("gpt-fixture".into()),
    };
    let output = transform_messages(&source, Some(&identity), |id, _| format!("changed-{id}"));
    assert_eq!(output[0], source[0]);
    assert!(matches!(&output[1], Message::ToolResult(result)
        if result.tool_call_id == "native" && result.content == "No result provided" && result.is_error));
}
