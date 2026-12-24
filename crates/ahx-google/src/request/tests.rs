use super::*;
use ahx_core::{ImageContent, ThinkingFormat, ThinkingSettings, ToolDefinition};
use serde_json::json;

fn config(model: &str) -> GoogleConfig {
    GoogleConfig {
        base_url: "http://localhost:1/v1beta".into(),
        api_key: Some("test".into()),
        headers: Default::default(),
        provider: "google".into(),
        model: model.into(),
        display_name: None,
        context_window: 128_000,
        max_tokens: 8192,
        idle_timeout: std::time::Duration::from_secs(1),
        thinking: ThinkingSettings {
            reasoning: true,
            format: ThinkingFormat::OpenAi,
            ..ThinkingSettings::default()
        },
        stream: true,
    }
}

#[test]
fn image_user_content_uses_google_inline_data() {
    let messages = [ahx_core::Message::UserWithImages {
        content: "inspect".into(),
        images: vec![ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        }],
    }];
    let request = CompletionRequest {
        system_prompt: "",
        messages: &messages,
        tools: &[],
        temperature: None,
        thinking_level: ThinkingLevel::Off,
        max_output_tokens: None,
        session_id: None,
    };
    let body = body(&config("gemini-3-flash-preview"), &request).unwrap();
    assert_eq!(body["contents"][0]["parts"][0], json!({"text":"inspect"}));
    assert_eq!(
        body["contents"][0]["parts"][1],
        json!({"inlineData":{"mimeType":"image/png", "data":"aGVsbG8="}})
    );
}
#[test]
fn image_tool_result_is_attached_after_google_function_response() {
    let messages = [ahx_core::Message::ToolResultWithImages {
        result: ahx_core::ToolResultMessage {
            tool_call_id: "call-image".into(),
            tool_name: "read".into(),
            content: "Read image file [image/png]".into(),
            details: None,
            is_error: false,
            asked: Vec::new(),
        },
        images: vec![ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        }],
    }];
    let request = CompletionRequest {
        system_prompt: "",
        messages: &messages,
        tools: &[],
        temperature: None,
        thinking_level: ThinkingLevel::Off,
        max_output_tokens: None,
        session_id: None,
    };
    let body = body(&config("gemini-3-flash-preview"), &request).unwrap();
    assert_eq!(
        body["contents"][0]["parts"][0]["functionResponse"]["name"],
        "read"
    );
    assert_eq!(
        body["contents"][0]["parts"][0]["functionResponse"]["response"]["output"],
        "Read image file [image/png]"
    );
    assert_eq!(body["contents"][1]["role"], "user");
    assert_eq!(
        body["contents"][1]["parts"][1],
        json!({
            "inlineData":{"mimeType":"image/png", "data":"aGVsbG8="}
        })
    );
}

#[test]
fn legacy_gemini_thinking_budgets_match_pi_defaults() {
    let config = config("gemini-2.5-flash");
    let request = CompletionRequest {
        system_prompt: "",
        messages: &[],
        tools: &[],
        temperature: None,
        thinking_level: ThinkingLevel::High,
        max_output_tokens: None,
        session_id: None,
    };
    let body = body(&config, &request).unwrap();
    assert_eq!(
        body["generationConfig"]["thinkingConfig"],
        json!({
            "includeThoughts":true,
            "thinkingBudget":24576
        })
    );
}

#[test]
fn google_v3_sanitizes_tool_call_ids_on_calls_and_results() {
    let messages = [
        Message::Assistant(ahx_core::AssistantMessage {
            api: Some("openai-responses".into()),
            provider: Some("openai".into()),
            model: Some("gpt-5".into()),
            content: vec![ahx_core::ContentBlock::ToolCall(ahx_core::ToolCall {
                id: "call-1|item+/=".into(),
                name: "read".into(),
                arguments: json!({"path":"README.md"}),
                thought_signature: None,
            })],
            usage: Default::default(),
            stop_reason: ahx_core::StopReason::ToolUse,
            error_message: None,
        }),
        Message::ToolResult(ahx_core::ToolResultMessage {
            tool_call_id: "call-1|item+/=".into(),
            tool_name: "read".into(),
            content: "readme".into(),
            details: None,
            is_error: false,
            asked: Vec::new(),
        }),
        Message::ToolResult(ahx_core::ToolResultMessage {
            tool_call_id: "failed+/=".into(),
            tool_name: "write".into(),
            content: "permission denied".into(),
            details: None,
            is_error: true,
            asked: Vec::new(),
        }),
    ];
    let request = CompletionRequest {
        system_prompt: "",
        messages: &messages,
        tools: &[],
        temperature: None,
        thinking_level: ThinkingLevel::Off,
        max_output_tokens: None,
        session_id: None,
    };
    let contents = body(&config("gemini-3-flash-preview"), &request).unwrap()["contents"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        contents[0]["parts"][0]["functionCall"]["id"],
        "call-1_item___"
    );
    assert_eq!(contents[1]["parts"].as_array().unwrap().len(), 2);
    assert_eq!(
        contents[1]["parts"][0]["functionResponse"]["id"],
        "call-1_item___"
    );
    assert_eq!(
        contents[1]["parts"][0]["functionResponse"]["response"]["output"],
        "readme"
    );
    assert_eq!(
        contents[1]["parts"][1]["functionResponse"]["id"],
        "failed___"
    );
    assert_eq!(
        contents[1]["parts"][1]["functionResponse"]["response"]["error"],
        "permission denied"
    );
}

#[test]
fn invalid_foreign_signatures_are_not_replayed() {
    let messages = [Message::Assistant(ahx_core::AssistantMessage {
        api: Some("google-generative-ai".into()),
        provider: Some("another-provider".into()),
        model: Some("gemini-3-flash-preview".into()),
        content: vec![ahx_core::ContentBlock::Text {
            text: "answer".into(),
            text_signature: Some("not base64!".into()),
        }],
        usage: Default::default(),
        stop_reason: ahx_core::StopReason::Stop,
        error_message: None,
    })];
    let request = CompletionRequest {
        system_prompt: "",
        messages: &messages,
        tools: &[ToolDefinition {
            name: "read".into(),
            description: "Read".into(),
            parameters: json!({"type":"object"}),
        }],
        temperature: None,
        thinking_level: ThinkingLevel::Off,
        max_output_tokens: None,
        session_id: None,
    };
    let body = body(&config("gemini-3-flash-preview"), &request).unwrap();
    assert!(
        body["contents"][0]["parts"][0]
            .get("thoughtSignature")
            .is_none()
    );
    assert!(body["tools"].is_array());
}

#[test]
fn tool_schema_rewrites_const_values_to_single_value_enums() {
    let schema = json!({
        "type":"object",
        "properties":{"kind":{"type":"string","const":"read"}},
        "required":["kind"]
    });
    assert_eq!(
        rewrite_const_as_enum(&schema, false)["properties"]["kind"]["enum"],
        json!(["read"])
    );
}
