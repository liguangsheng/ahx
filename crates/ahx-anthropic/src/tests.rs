use super::*;
use ahx_core::{
    ContentBlock, ImageContent, Message, ModelError, StopReason, ThinkingLevel, ToolDefinition,
    UserMessage,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::mpsc::{self, Receiver},
    thread,
};

struct CapturedRequest {
    line: String,
    headers: HashMap<String, String>,
    body: Value,
}

fn serve(
    status: u16,
    extra_headers: &[(&str, &str)],
    response_body: Vec<u8>,
) -> (String, Receiver<CapturedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    let headers = extra_headers
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect::<Vec<_>>();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut request_headers = HashMap::new();
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            if header == "\r\n" || header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':') {
                request_headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
            }
        }
        let length = request_headers
            .get("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or_default();
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let body = serde_json::from_slice(&body).unwrap();
        sender
            .send(CapturedRequest {
                line: line.trim().into(),
                headers: request_headers,
                body,
            })
            .ok();

        let reason = if status == 200 { "OK" } else { "Error" };
        write!(
            stream,
            "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n",
            response_body.len()
        )
        .unwrap();
        for (name, value) in headers {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
        write!(stream, "\r\n").unwrap();
        stream.write_all(&response_body).unwrap();
        stream.flush().unwrap();
    });
    (format!("http://{address}"), receiver)
}

fn sse_body(truncate_before_stop: bool) -> Vec<u8> {
    include_str!("../tests/fixtures/pi_anthropic_sse.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .take_while(|event| !truncate_before_stop || event["event"] != "message_stop")
        .map(|event| {
            format!(
                "event: {}\ndata: {}\n\n",
                event["event"].as_str().unwrap(),
                event["data"]
            )
        })
        .collect::<String>()
        .into_bytes()
}

fn config(base_url: String) -> AnthropicConfig {
    AnthropicConfig {
        base_url,
        api_key: Some("fixture-key".into()),
        headers: Default::default(),
        provider: "anthropic".into(),
        model: "claude-fixture".into(),
        display_name: Some("Claude Fixture".into()),
        context_window: 4096,
        max_tokens: 4096,
        idle_timeout: Duration::from_secs(5),
        thinking: ThinkingSettings {
            reasoning: true,
            ..ThinkingSettings::default()
        },
    }
}

fn request<'a>(messages: &'a [Message], tools: &'a [ToolDefinition]) -> CompletionRequest<'a> {
    CompletionRequest {
        system_prompt: "You are concise.",
        messages,
        tools,
        temperature: None,
        thinking_level: ThinkingLevel::Medium,
        max_output_tokens: None,
        session_id: None,
    }
}

#[tokio::test]
async fn request_and_stream_match_pi_node_fixture() {
    let (url, captured) = serve(
        200,
        &[("content-type", "text/event-stream")],
        sse_body(false),
    );
    let adapter = Anthropic::new(config(url)).unwrap();
    let messages = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let tools = [ToolDefinition {
        name: "read".into(),
        description: "Read a file".into(),
        parameters: json!({
            "type":"object",
            "properties":{"path":{"type":"string"}},
            "required":["path"]
        }),
    }];
    let mut deltas = Vec::new();
    let message = adapter
        .complete_with_deltas(request(&messages, &tools), &mut |delta| deltas.push(delta))
        .await
        .unwrap();

    let captured = captured.recv().unwrap();
    let fixture: Value =
        serde_json::from_str(include_str!("../tests/fixtures/pi_anthropic_request.json")).unwrap();
    assert_eq!(captured.line, "POST /v1/messages?beta=true HTTP/1.1");
    assert_eq!(captured.headers["anthropic-version"], "2023-06-01");
    assert_eq!(captured.headers["accept"], "application/json");
    assert_eq!(
        captured.headers["anthropic-dangerous-direct-browser-access"],
        "true"
    );
    assert_eq!(captured.headers["x-api-key"], "fixture-key");
    assert_eq!(captured.body, fixture["request"]);

    let expected = &fixture["response"];
    assert_eq!(message.api.as_deref(), expected["api"].as_str());
    assert_eq!(message.provider.as_deref(), expected["provider"].as_str());
    assert_eq!(message.model.as_deref(), expected["model"].as_str());
    assert_eq!(message.stop_reason, StopReason::ToolUse);
    assert_eq!(message.usage.input, expected["usage"]["input"]);
    assert_eq!(message.usage.output, expected["usage"]["output"]);
    assert_eq!(message.usage.cache_read, expected["usage"]["cacheRead"]);
    assert_eq!(message.usage.cache_write, expected["usage"]["cacheWrite"]);
    assert_eq!(message.usage.total_tokens, expected["usage"]["totalTokens"]);
    assert!(matches!(&message.content[0], ContentBlock::Text { text, .. } if text == "hello"));
    assert!(matches!(&message.content[1], ContentBlock::Thinking {
        thinking, thinking_signature: Some(signature), redacted: false
    } if thinking == "consider carefully" && signature == "sig-fixture"));
    assert!(matches!(&message.content[2], ContentBlock::Thinking {
        thinking_signature: Some(signature), redacted: true, ..
    } if signature == "opaque-fixture"));
    assert!(matches!(&message.content[3], ContentBlock::ToolCall(call)
        if call.id == "toolu_123" && call.name == "read" && call.arguments == json!({"path":"README.md"})));
    assert_eq!(
        deltas,
        [
            StreamDelta::Text("hello".into()),
            StreamDelta::Thinking("consider ".into()),
            StreamDelta::Thinking("carefully".into())
        ]
    );
}

/// 除了 block_binding，写法同 Pi 1.11.0 打开 forceAdaptiveThinking 时发出的请求。
#[tokio::test]
async fn adaptive_models_send_the_level_as_effort() {
    let (url, captured) = serve(
        200,
        &[("content-type", "text/event-stream")],
        sse_body(false),
    );
    let mut config = config(url);
    config.thinking.adaptive = true;
    config
        .thinking
        .level_map
        .insert(ThinkingLevel::Max, Some("max".into()));
    let configured = header::HeaderValue::from_static("first, second");
    config.headers.insert("anthropic-beta", configured);
    let messages = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let request = CompletionRequest {
        thinking_level: ThinkingLevel::Max,
        temperature: Some(0.5),
        ..request(&messages, &[])
    };
    let adapter = Anthropic::new(config).unwrap();
    adapter.complete(request, &mut |_| {}).await.unwrap();

    let captured = captured.recv().unwrap();
    assert_eq!(
        captured.body["thinking"],
        json!({
            "type":"adaptive",
            "display":"summarized",
            "block_binding":{"prefix_mismatch_behavior":"drop_block"}
        })
    );
    assert_eq!(captured.body["output_config"], json!({"effort":"max"}));
    assert!(captured.body.get("temperature").is_none());
    assert_eq!(
        captured.headers["anthropic-beta"],
        "first,second,thinking-binding-controls-2026-08-01"
    );
}

#[test]
fn adaptive_models_start_at_low_and_can_turn_thinking_off() {
    let mut config = config("http://127.0.0.1".into());
    config.thinking.adaptive = true;
    let messages = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let body = |thinking_level| {
        let request = CompletionRequest {
            thinking_level,
            ..request(&messages, &[])
        };
        request::body(&config, request)
    };
    assert_eq!(
        body(ThinkingLevel::Minimal)["output_config"]["effort"],
        "low"
    );
    assert_eq!(body(ThinkingLevel::High)["output_config"]["effort"], "high");
    let off = body(ThinkingLevel::Off);
    assert_eq!(off["thinking"], json!({"type":"disabled"}));
    assert!(off.get("output_config").is_none());
}

#[test]
fn image_user_content_uses_anthropic_base64_blocks() {
    let messages = [Message::UserWithImages {
        content: "inspect".into(),
        images: vec![ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        }],
    }];
    let body = request::body(&config("http://127.0.0.1".into()), request(&messages, &[]));
    assert_eq!(
        body["messages"][0]["content"][0],
        json!({"type":"text", "text":"inspect"})
    );
    assert_eq!(
        body["messages"][0]["content"][1],
        json!({"type":"image", "source":{"type":"base64", "media_type":"image/png", "data":"aGVsbG8="}, "cache_control":{"type":"ephemeral"}})
    );
}

#[test]
fn image_tool_result_is_attached_to_anthropic_tool_result() {
    let messages = [Message::ToolResultWithImages {
        result: ahx_core::ToolResultMessage {
            tool_call_id: "toolu_image".into(),
            tool_name: "read".into(),
            content: "Read image file [image/png]".into(),
            details: None,
            is_error: false,
        },
        images: vec![ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        }],
    }];
    let body = request::body(&config("http://127.0.0.1".into()), request(&messages, &[]));
    let tool_result = &body["messages"][0]["content"][0];
    assert_eq!(tool_result["type"], "tool_result");
    assert_eq!(tool_result["tool_use_id"], "toolu_image");
    assert_eq!(
        tool_result["content"][0]["text"],
        "Read image file [image/png]"
    );
    assert_eq!(
        tool_result["content"][1],
        json!({"type":"image", "source":{"type":"base64", "media_type":"image/png", "data":"aGVsbG8="}})
    );
}

#[test]
fn history_messages_match_pi_node_tool_result_request_fixture() {
    let config = config("http://127.0.0.1/v1".into());
    let messages = [
        Message::User(UserMessage {
            content: "read README".into(),
        }),
        Message::Assistant(ahx_core::AssistantMessage {
            api: Some("anthropic-messages".into()),
            provider: Some("anthropic".into()),
            model: Some("claude-fixture".into()),
            content: vec![
                ContentBlock::Thinking {
                    thinking: "let me inspect".into(),
                    thinking_signature: Some("signature-1".into()),
                    redacted: false,
                },
                ContentBlock::Thinking {
                    thinking: "[Reasoning redacted]".into(),
                    thinking_signature: Some("opaque-payload".into()),
                    redacted: true,
                },
                ContentBlock::ToolCall(ahx_core::ToolCall {
                    id: "toolu_1".into(),
                    name: "read".into(),
                    arguments: json!({"path":"README.md"}),
                    thought_signature: None,
                }),
            ],
            usage: Default::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
        }),
        Message::ToolResult(ahx_core::ToolResultMessage {
            tool_call_id: "toolu_1".into(),
            tool_name: "read".into(),
            content: "line one".into(),
            details: None,
            is_error: false,
        }),
        Message::ToolResult(ahx_core::ToolResultMessage {
            tool_call_id: "toolu_2".into(),
            tool_name: "grep".into(),
            content: "missing".into(),
            details: None,
            is_error: true,
        }),
        Message::User(UserMessage {
            content: "summarize".into(),
        }),
    ];
    let tools = [
        ToolDefinition {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        },
        ToolDefinition {
            name: "grep".into(),
            description: "Search text".into(),
            parameters: json!({"type":"object","properties":{"pattern":{"type":"string"}},"required":["pattern"]}),
        },
    ];
    let fixture: Value = serde_json::from_str(include_str!(
        "../tests/fixtures/pi_anthropic_history_request.json"
    ))
    .unwrap();
    assert_eq!(
        request::body(&config, request(&messages, &tools)),
        fixture["request"]
    );
}

#[tokio::test]
async fn status_errors_preserve_retry_after_and_context_overflow_classification() {
    let (url, _) = serve(
        529,
        &[("content-type", "application/json"), ("retry-after", "2")],
        br#"{"error":{"type":"overloaded_error","message":"busy"}}"#.to_vec(),
    );
    let adapter = Anthropic::new(config(url)).unwrap();
    let messages = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let error = adapter
        .complete(request(&messages, &[]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ModelError::RetryableApi {
            status: Some(529),
            retry_after_ms: Some(2000),
            ..
        }
    ));

    let (url, _) = serve(
        200,
        &[("content-type", "text/event-stream")],
        br#"event: error
data: {"type":"error","error":{"type":"overloaded_error","message":"overloaded fixture"}}

"#
        .to_vec(),
    );
    let adapter = Anthropic::new(config(url)).unwrap();
    let error = adapter
        .complete(request(&messages, &[]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(error, ModelError::RetryableApi { message, .. } if message == "overloaded fixture")
    );

    let (url, _) = serve(
        400,
        &[("content-type", "application/json")],
        br#"{"error":{"type":"invalid_request_error","message":"prompt is too long"}}"#.to_vec(),
    );
    let adapter = Anthropic::new(config(url)).unwrap();
    let error = adapter
        .complete(request(&messages, &[]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Api(message) if message.contains("prompt is too long")));
}

#[tokio::test]
async fn truncated_stream_is_retryable() {
    let (url, _) = serve(
        200,
        &[("content-type", "text/event-stream")],
        sse_body(true),
    );
    let adapter = Anthropic::new(config(url)).unwrap();
    let messages = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let error = adapter
        .complete(request(&messages, &[]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::RetryableResponse { .. }));
}

#[test]
fn endpoint_paths_add_messages_and_beta_query() {
    let config = config("https://gateway.example/proxy/v1".into());
    let adapter = Anthropic::new(config).unwrap();
    assert_eq!(adapter.endpoint.path(), "/proxy/v1/messages");
    assert_eq!(adapter.endpoint.query(), Some("beta=true"));
}

#[test]
fn anthropic_tool_schema_keeps_supported_root_metadata_only() {
    let schema = request::legacy_input_schema(&json!({
        "type":"object",
        "properties":{"path":{"type":"string"}},
        "required":["path"],
        "additionalProperties":false,
        "$defs":{"entry":{"type":"string"}},
        "anyOf":[{"type":"string"}]
    }));
    assert_eq!(
        schema,
        json!({
            "type":"object",
            "properties":{"path":{"type":"string"}},
            "required":["path"],
            "additionalProperties":false,
            "$defs":{"entry":{"type":"string"}}
        })
    );
}

#[test]
fn request_defaults_and_tool_id_sanitization_match_pi() {
    let mut config = config("http://127.0.0.1".into());
    config.thinking.reasoning = false;
    config.max_tokens = 100;
    let messages = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let body = request::body(&config, request(&messages, &[]));
    assert!(body.get("thinking").is_none());
    config.max_tokens = 4096;
    config.thinking.reasoning = true;
    config
        .thinking
        .level_map
        .insert(ThinkingLevel::Medium, Some("2048".into()));
    let mapped = request::body(&config, request(&messages, &[]));
    assert_eq!(mapped["thinking"]["budget_tokens"], 2048);

    let adapter = Anthropic::new(config).unwrap();
    let source = ahx_core::AssistantMessage {
        api: Some("openai-completions".into()),
        provider: Some("openai".into()),
        model: Some("old".into()),
        content: Vec::new(),
        usage: Default::default(),
        stop_reason: StopReason::ToolUse,
        error_message: None,
    };
    assert_eq!(
        adapter.normalize_tool_call_id("tool|unsafe/value", &source),
        "tool_unsafe_value"
    );
}
