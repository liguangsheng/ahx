mod search;

use super::*;
use ahx_core::{
    ContentBlock, ImageContent, Message, ModelError, StopReason, ThinkingLevel, ToolDefinition,
    Usage, UserMessage,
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
        stream: true,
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
        session_id: Some("s".into()),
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
            // 开头就知道输入有多少。
            StreamDelta::Usage(Usage {
                input: 5,
                output: 0,
                cache_read: 2,
                cache_write: 1,
                total_tokens: 8,
            }),
            StreamDelta::Text("hello".into()),
            StreamDelta::Thinking("consider ".into()),
            StreamDelta::Thinking("carefully".into()),
            StreamDelta::Usage(message.usage),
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
        request::body(&config, request, false)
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
    let body = request::body(
        &config("http://127.0.0.1".into()),
        request(&messages, &[]),
        false,
    );
    assert_eq!(
        body["messages"][0]["content"][0],
        json!({"type":"text", "text":"inspect"})
    );
    assert_eq!(
        body["messages"][0]["content"][1],
        json!({"type":"image", "source":{"type":"base64", "media_type":"image/png", "data":"aGVsbG8="}, "cache_control":{"type":"ephemeral"}})
    );
}

/// 例如读一个长网页：不会再有同样开头的请求，写了缓存也白付。
#[test]
fn a_request_outside_the_conversation_writes_no_cache() {
    let messages = [Message::User(UserMessage {
        content: "read this".into(),
    })];
    let tools = [ToolDefinition {
        name: "read".into(),
        description: "Read a file".into(),
        parameters: json!({"type":"object"}),
    }];
    let marks = |session_id| {
        let request = CompletionRequest {
            session_id,
            ..request(&messages, &tools)
        };
        let body = request::body(&config("http://127.0.0.1".into()), request, false);
        body.to_string().matches("cache_control").count()
    };
    assert_eq!(marks(Some("s".into())), 3, "系统提示词、工具和最后一条");
    assert_eq!(marks(None), 0);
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
            asked: Vec::new(),
        },
        images: vec![ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        }],
    }];
    let body = request::body(
        &config("http://127.0.0.1".into()),
        request(&messages, &[]),
        false,
    );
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
            asked: Vec::new(),
        }),
        Message::ToolResult(ahx_core::ToolResultMessage {
            tool_call_id: "toolu_2".into(),
            tool_name: "grep".into(),
            content: "missing".into(),
            details: None,
            is_error: true,
            asked: Vec::new(),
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
        request::body(&config, request(&messages, &tools), false),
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
    let body = request::body(&config, request(&messages, &[]), false);
    assert!(body.get("thinking").is_none());
    config.max_tokens = 4096;
    config.thinking.reasoning = true;
    config
        .thinking
        .level_map
        .insert(ThinkingLevel::Medium, Some("2048".into()));
    let mapped = request::body(&config, request(&messages, &[]), false);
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

struct Answered {
    reply: Result<ahx_core::AssistantMessage, ModelError>,
    deltas: Vec<StreamDelta>,
    /// 流里最后报的用量。
    used: Option<Usage>,
    request: Value,
}

/// 发一次请求，对方以 `content_type` 回 `body`。
async fn answered(stream: bool, content_type: &str, body: Vec<u8>) -> Answered {
    let (url, captured) = serve(200, &[("content-type", content_type)], body);
    let mut config = config(url);
    config.stream = stream;
    let adapter = Anthropic::new(config).unwrap();
    let messages = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let tools = ["read", "write"].map(|name| ToolDefinition {
        name: name.into(),
        description: "A tool".into(),
        parameters: json!({"type":"object"}),
    });
    let (mut deltas, mut used) = (Vec::new(), None);
    let reply = adapter
        .complete_with_deltas(request(&messages, &tools), &mut |delta| match delta {
            StreamDelta::Usage(usage) => used = Some(usage),
            delta => deltas.push(delta),
        })
        .await;
    Answered {
        reply,
        deltas,
        used,
        request: captured.recv().unwrap().body,
    }
}

/// `sse_body` 拼完之后的消息。
fn whole_body() -> Vec<u8> {
    let message = json!({
        "id":"msg_fixture", "type":"message", "role":"assistant", "model":"claude-fixture",
        "content":[
            {"type":"text", "text":"hello"},
            {"type":"thinking", "thinking":"consider carefully", "signature":"sig-fixture"},
            {"type":"redacted_thinking", "data":"opaque-fixture"},
            {"type":"tool_use", "id":"toolu_123", "name":"read", "input":{"path":"README.md"}}
        ],
        "stop_reason":"tool_use", "stop_sequence":null,
        "usage":{"input_tokens":5, "output_tokens":7, "cache_read_input_tokens":2, "cache_creation_input_tokens":1}
    });
    message.to_string().into_bytes()
}

#[tokio::test]
async fn a_whole_reply_reads_the_same_as_a_streamed_one() {
    let streamed = answered(true, "text/event-stream", sse_body(false)).await;
    let expected = streamed.reply.unwrap();

    // 后两种是不理会 `stream` 的网关。
    for (stream, content_type, body) in [
        (false, "application/json; charset=utf-8", whole_body()),
        (false, "text/plain", whole_body()),
        (true, "application/json", whole_body()),
        (false, "text/event-stream", sse_body(false)),
    ] {
        let answered = answered(stream, content_type, body).await;
        assert_eq!(answered.reply.unwrap(), expected, "{stream} {content_type}");
        assert_eq!(answered.used.as_ref(), Some(&expected.usage));
        if content_type != "text/event-stream" {
            assert_eq!(
                answered.deltas,
                [
                    StreamDelta::Text("hello".into()),
                    StreamDelta::Thinking("consider carefully".into()),
                ]
            );
        }

        // 非流式时工具不声明边生成边发参数，其余都同流式。
        assert_eq!(answered.request["stream"], stream);
        let mut request = answered.request;
        request["stream"] = json!(true);
        for tool in request["tools"].as_array_mut().unwrap() {
            let eager = tool.get("eager_input_streaming").is_some();
            assert_eq!(eager, stream);
            tool["eager_input_streaming"] = json!(true);
        }
        assert_eq!(request, streamed.request);
    }
}

#[tokio::test]
async fn a_whole_reply_reports_length_and_refusals() {
    let body = |reason: &str, details: Value| {
        json!({
            "type":"message", "content":[{"type":"text", "text":"half"}],
            "stop_reason":reason, "stop_details":details,
            "usage":{"input_tokens":1, "output_tokens":2}
        })
        .to_string()
        .into_bytes()
    };
    let reply = answered(false, "application/json", body("max_tokens", Value::Null)).await;
    let reply = reply.reply.unwrap();
    assert_eq!(reply.stop_reason, StopReason::Length);
    assert_eq!(reply.usage.total_tokens, 3);

    // 拒绝回答的也计费。
    for (details, expected) in [
        (
            json!({"category":"cyber", "explanation":"not allowed"}),
            "refusal (cyber): not allowed",
        ),
        (
            json!({"category":null, "explanation":null}),
            "refusal: The model refused to complete the request",
        ),
    ] {
        let refused = answered(false, "application/json", body("refusal", details)).await;
        let error = refused.reply.unwrap_err();
        assert!(matches!(&error, ModelError::Api(message) if message == expected));
        assert_eq!(refused.used.unwrap().total_tokens, 3);
    }
}

/// 断在半路的回复同样计费，用了多少在流里报过。
#[tokio::test]
async fn a_reply_cut_off_has_said_what_it_used() {
    let whole = String::from_utf8(sse_body(false)).unwrap();
    let begun: String = whole.split_inclusive("\n\n").take(3).collect();
    let cut = answered(true, "text/event-stream", begun.into_bytes()).await;
    assert!(cut.reply.is_err());
    assert_eq!(cut.deltas, [StreamDelta::Text("hello".into())]);
    let used = cut.used.unwrap();
    assert_eq!((used.input, used.cache_read, used.total_tokens), (5, 2, 8));
}

#[tokio::test]
async fn unusable_whole_replies_say_what_came_back() {
    for (body, retries, reason) in [
        (
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            true,
            "Overloaded",
        ),
        (
            r#"{"type":"error","error":{"type":"api_error","message":"Unable to complete"}}"#,
            true,
            "Unable to complete",
        ),
        (
            r#"{"error":{"type":"invalid_request_error","message":"bad tools"}}"#,
            false,
            "bad tools",
        ),
        (
            r#"{"error":{"code":"content_blocked","message":"请换个说法"}}"#,
            false,
            "content_blocked: 请换个说法",
        ),
        (r#"{"type":"message","content":["#, true, "cut off"),
        ("", true, "cut off"),
        (
            "<!DOCTYPE html><title>Gateway</title>",
            false,
            r#"got "<!DOCTYPE html><title>Gateway"#,
        ),
    ] {
        let answered = answered(false, "application/json", body.into()).await;
        let error = answered.reply.unwrap_err();
        assert!(error.to_string().contains(reason), "{body}: {error}");
        assert_eq!(error.retry_info().is_some(), retries, "{body}: {error}");
    }
}

/// 连得上但一直不回应。
#[tokio::test]
async fn timeouts_say_how_long_and_what_to_change() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for (stream, expected) in [
        (
            true,
            "timed out waiting for response headers after 0.2s (idle timeout)",
        ),
        (
            false,
            "timed out waiting for the complete reply after 0.2s (idle timeout); it is not streamed, so raise timeoutSeconds",
        ),
    ] {
        let mut config = config(url.clone());
        config.stream = stream;
        config.idle_timeout = Duration::from_millis(200);
        let adapter = Anthropic::new(config).unwrap();
        let messages = [Message::User(UserMessage {
            content: "hi".into(),
        })];
        let reply = adapter.complete(request(&messages, &[]), &mut |_| {}).await;
        let error = reply.unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert!(error.retry_info().is_some());
    }
}

/// 有的网关不收工具结果里的图片：改放到结果后面重发，之后都这样放。错误是真实遇到过的原文。
#[tokio::test]
async fn images_move_out_of_tool_results_when_refused() {
    let image = |id: &str| Message::ToolResultWithImages {
        result: ahx_core::ToolResultMessage {
            tool_call_id: id.into(),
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
    };
    let messages = [image("call_1"), image("call_2")];
    let text = "A tool_result may contain only text blocks: an image cannot travel inside one. Send the picture in a user message instead.";
    let refusal = json!({"type":"error", "error":{"type":"invalid_request_error", "message":text}});
    let adapter = |url| Anthropic::new(config(url)).unwrap();

    let (url, captured) = serve(400, &[], refusal.to_string().into_bytes());
    let mut refused = adapter(url);
    let send = async |adapter: &Anthropic| {
        adapter
            .complete(request(&messages, &[]), &mut |_| {})
            .await
            .unwrap_err()
    };
    let error = send(&refused).await;
    assert!(error.retry_info().is_some(), "{error}");
    assert!(error.to_string().contains(text), "{error}");
    let first = captured.recv().unwrap().body;
    assert_eq!(first["messages"][0]["content"].as_array().unwrap().len(), 2);

    // 换了地方还是不行，就是普通的错误。
    let (url, captured) = serve(400, &[], refusal.to_string().into_bytes());
    refused.endpoint = adapter(url).endpoint;
    assert!(matches!(send(&refused).await, ModelError::Api(message) if message.ends_with(text)));
    let content = &captured.recv().unwrap().body["messages"][0]["content"];
    let blocks = content.as_array().unwrap().iter();
    let kinds: Vec<_> = blocks
        .map(|block| block["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        ["tool_result", "tool_result", "text", "image", "image"]
    );
    for result in &content.as_array().unwrap()[..2] {
        let text = json!([{"type":"text", "text":"Read image file [image/png]"}]);
        assert_eq!(result["content"], text);
    }
    assert_eq!(content[3]["source"]["data"], "aGVsbG8=");

    // 没有图片可挪的，也是普通的错误。
    let (url, _captured) = serve(400, &[], refusal.to_string().into_bytes());
    let plain = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let result = adapter(url)
        .complete(request(&plain, &[]), &mut |_| {})
        .await;
    assert!(matches!(result, Err(ModelError::Api(_))));
}

/// 说明只有中文时，靠错误码认出是哪种错。
#[test]
fn the_error_code_is_kept() {
    let adapter = Anthropic::new(config("http://127.0.0.1".into())).unwrap();
    let body = json!({"error":{
        "code":"session_turn_limit_exceeded", "message":"当前会话模型已回复 100 轮，达到上限。"
    }});
    let error = adapter.request_error(400, None, body.to_string());
    let expected = "HTTP 400 session_turn_limit_exceeded: 当前会话模型已回复 100 轮，达到上限。";
    assert!(
        matches!(&error, ModelError::Api(text) if text == expected),
        "{error}"
    );
}

/// 网关先占住连接、之后才出错时，正文直接写在流里，和整条回复里的一样读。
#[tokio::test]
async fn an_error_written_into_the_stream_reads_the_same_as_a_whole_one() {
    let failure =
        br#"{"type":"error","error":{"type":"new_api_error","message":"prompt is too long"}}"#;
    let whole = answered(false, "application/json", failure.to_vec()).await;
    let whole = whole.reply.unwrap_err();
    assert!(whole.to_string().ends_with("prompt is too long"));

    let events = String::from_utf8(sse_body(false)).unwrap();
    let begun: String = events.split_inclusive("\n\n").take(3).collect();
    for before in [": waiting\n\n", &begun] {
        let body = [before.as_bytes(), failure].concat();
        let error = answered(true, "text/event-stream", body).await.reply;
        let error = error.unwrap_err();
        assert_eq!(error.to_string(), whole.to_string());
        assert!(error.retry_info().is_some());
    }

    // 已经说完的，后面跟着什么都不管。
    let body = [events.as_bytes(), failure].concat();
    assert!(
        answered(true, "text/event-stream", body)
            .await
            .reply
            .is_ok()
    );
}
