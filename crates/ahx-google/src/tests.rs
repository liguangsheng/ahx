mod search;

use super::*;
use ahx_core::{
    AssistantMessage, CompletionRequest, ContentBlock, Message, ModelError, StopReason,
    ThinkingLevel, ThinkingSettings, ToolCall, ToolDefinition, ToolResultMessage, Usage,
    UserMessage,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

struct CapturedRequest {
    line: String,
    headers: HashMap<String, String>,
    body: Value,
}

fn serve(
    status: u16,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> (String, Receiver<CapturedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    let headers: Vec<_> = headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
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
        let length = request_headers["content-length"].parse::<usize>().unwrap();
        let mut request_body = vec![0; length];
        reader.read_exact(&mut request_body).unwrap();
        sender
            .send(CapturedRequest {
                line: line.trim().into(),
                headers: request_headers,
                body: serde_json::from_slice(&request_body).unwrap(),
            })
            .ok();
        let reason = if status == 200 { "OK" } else { "Error" };
        write!(
            stream,
            "HTTP/1.1 {status} {reason}\r\ncontent-length: {}\r\nconnection: close\r\n",
            body.len()
        )
        .unwrap();
        for (name, value) in headers {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
        write!(stream, "\r\n").unwrap();
        stream.write_all(&body).unwrap();
    });
    (format!("http://{address}/v1beta"), receiver)
}

fn scripted_sse() -> Vec<u8> {
    include_str!("../tests/fixtures/google_scripted_sse.jsonl")
        .lines()
        .map(|line| format!("data: {line}\n\n"))
        .collect::<String>()
        .into_bytes()
}

fn config(base_url: String) -> GoogleConfig {
    GoogleConfig {
        base_url,
        api_key: Some("fixture-key".into()),
        headers: Default::default(),
        provider: "google".into(),
        model: "gemini-3-flash-preview".into(),
        display_name: Some("Gemini 3 Flash Preview".into()),
        context_window: 128_000,
        max_tokens: 8192,
        idle_timeout: Duration::from_secs(5),
        thinking: ThinkingSettings {
            reasoning: true,
            level_map: std::collections::BTreeMap::from([
                (ThinkingLevel::Off, None),
                (ThinkingLevel::Minimal, Some("minimal".into())),
                (ThinkingLevel::Low, Some("low".into())),
                (ThinkingLevel::Medium, Some("medium".into())),
                (ThinkingLevel::High, Some("high".into())),
                (ThinkingLevel::XHigh, None),
                (ThinkingLevel::Max, None),
            ]),
            ..ThinkingSettings::default()
        },
        stream: true,
    }
}

fn history() -> Vec<Message> {
    vec![
        Message::User(UserMessage {
            content: "old query".into(),
        }),
        Message::Assistant(AssistantMessage {
            api: Some("google-generative-ai".into()),
            provider: Some("google".into()),
            model: Some("gemini-3-flash-preview".into()),
            content: vec![
                ContentBlock::Text {
                    text: "old answer".into(),
                    text_signature: Some("aGVsbG8=".into()),
                },
                ContentBlock::Thinking {
                    thinking: "prior thought".into(),
                    thinking_signature: Some("dGhvdWdodA==".into()),
                    redacted: false,
                },
                ContentBlock::ToolCall(ToolCall {
                    id: "call_prev".into(),
                    name: "read".into(),
                    arguments: json!({"path":"README.md"}),
                    thought_signature: Some("ZnVuY3Rpb24=".into()),
                }),
            ],
            usage: Default::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
        }),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_prev".into(),
            tool_name: "read".into(),
            content: "file read".into(),
            details: None,
            is_error: false,
            asked: Vec::new(),
        }),
        Message::User(UserMessage {
            content: "look at current".into(),
        }),
    ]
}

fn request<'a>(messages: &'a [Message], tools: &'a [ToolDefinition]) -> CompletionRequest<'a> {
    CompletionRequest {
        system_prompt: "System instruction.",
        messages,
        tools,
        temperature: Some(0.2),
        thinking_level: ThinkingLevel::High,
        max_output_tokens: Some(8192),
        session_id: Some("fixture-session".into()),
    }
}

// Pi Node supplied the captured request and result; the SSE is replayed by a local fixture server.
#[tokio::test]
async fn pi_node_request_history_and_scripted_stream_fixture_match() {
    let (url, captured) = serve(
        200,
        &[("content-type", "text/event-stream")],
        scripted_sse(),
    );
    let adapter = Google::new(config(url)).unwrap();
    let messages = history();
    let tools = [ToolDefinition {
        name: "read".into(),
        description: "Read a file".into(),
        parameters: json!({
            "type":"object",
            "properties":{"path":{"type":"string"}},
            "required":["path"],
            "additionalProperties":false
        }),
    }];
    let mut deltas = Vec::new();
    let response = adapter
        .complete_with_deltas(request(&messages, &tools), &mut |delta| deltas.push(delta))
        .await
        .unwrap();
    let captured = captured.recv().unwrap();
    let fixture: Value =
        serde_json::from_str(include_str!("../tests/fixtures/pi_google_golden.json")).unwrap();
    assert_eq!(
        captured.line,
        "POST /v1beta/models/gemini-3-flash-preview:streamGenerateContent?alt=sse HTTP/1.1"
    );
    assert_eq!(captured.headers["x-goog-api-key"], "fixture-key");
    assert_eq!(captured.headers["content-type"], "application/json");
    assert_eq!(captured.body, fixture["request"]);
    assert_eq!(response.api.as_deref(), Some("google-generative-ai"));
    assert_eq!(response.provider.as_deref(), Some("google"));
    assert_eq!(response.model.as_deref(), Some("gemini-3-flash-preview"));
    assert_eq!(response.stop_reason, StopReason::ToolUse);
    assert_eq!(response.usage.input, 70);
    assert_eq!(response.usage.output, 20);
    assert_eq!(response.usage.cache_read, 30);
    assert_eq!(response.usage.total_tokens, 120);
    match &response.content[0] {
        ContentBlock::Thinking {
            thinking,
            thinking_signature: Some(signature),
            redacted: false,
        } => {
            assert_eq!(thinking, "thinking prior");
            assert_eq!(signature, "dGhvdWdodA==");
        }
        other => panic!("unexpected Google thinking block: {other:?}"),
    }
    match &response.content[1] {
        ContentBlock::Text {
            text,
            text_signature: Some(signature),
        } => {
            assert_eq!(text, "answer");
            assert_eq!(signature, "dGV4dA==");
        }
        other => panic!("unexpected Google text block: {other:?}"),
    }
    assert!(matches!(&response.content[2], ContentBlock::ToolCall(call)
        if call.id == "call_current" && call.arguments == json!({"pattern":"hello"})
            && call.thought_signature.as_deref() == Some("ZnVuY3Rpb24=")));
    let last = deltas.pop();
    assert_eq!(last, Some(ahx_core::StreamDelta::Usage(response.usage)));
    assert_eq!(deltas.len(), 3);
}

#[tokio::test]
async fn retry_after_and_context_errors_are_classified() {
    let (url, _) = serve(
        429,
        &[("retry-after", "2")],
        br#"{"error":{"message":"rate limit"}}"#.to_vec(),
    );
    let adapter = Google::new(config(url)).unwrap();
    let error = adapter
        .complete(request(&[], &[]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        ModelError::RetryableApi {
            status: Some(429),
            retry_after_ms: Some(2_000),
            ..
        }
    ));

    let (url, _) = serve(
        400,
        &[],
        br#"{"error":{"message":"input exceeds the context window"}}"#.to_vec(),
    );
    let adapter = Google::new(config(url)).unwrap();
    let error = adapter
        .complete(request(&[], &[]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Api(_)));
}

#[test]
fn maps_finish_reasons_and_rejects_invalid_thought_signatures() {
    assert_eq!(
        reply::map_stop_reason("MAX_TOKENS").unwrap(),
        StopReason::Length
    );
    assert_eq!(reply::map_stop_reason("SAFETY").unwrap(), StopReason::Error);
    assert!(request::is_valid_thought_signature("dGhvdWdodA=="));
    assert!(!request::is_valid_thought_signature("not base64!"));
}

struct Answered {
    reply: Result<AssistantMessage, ModelError>,
    deltas: Vec<ahx_core::StreamDelta>,
    /// 流里最后报的用量。
    used: Option<Usage>,
    request: CapturedRequest,
}

/// 发一次请求，对方以 `content_type` 回 `body`。
async fn answered(stream: bool, content_type: &str, body: Vec<u8>) -> Answered {
    let (url, captured) = serve(200, &[("content-type", content_type)], body);
    let mut config = config(url);
    config.stream = stream;
    let adapter = Google::new(config).unwrap();
    let messages = history();
    let (mut deltas, mut used) = (Vec::new(), None);
    let reply = adapter
        .complete_with_deltas(request(&messages, &[]), &mut |delta| match delta {
            ahx_core::StreamDelta::Usage(usage) => used = Some(usage),
            delta => deltas.push(delta),
        })
        .await;
    Answered {
        reply,
        deltas,
        used,
        request: captured.recv().unwrap(),
    }
}

/// `scripted_sse` 拼完之后的回复。
fn whole_body() -> Vec<u8> {
    let whole = json!({
        "candidates":[{"index":0, "finishReason":"STOP", "content":{"role":"model", "parts":[
            {"text":"thinking prior", "thought":true, "thoughtSignature":"dGhvdWdodA=="},
            {"text":"answer", "thoughtSignature":"dGV4dA=="},
            {"functionCall":{"name":"read", "args":{"pattern":"hello"}, "id":"call_current"}, "thoughtSignature":"ZnVuY3Rpb24="}
        ]}}],
        "error":null,
        "usageMetadata":{"promptTokenCount":100, "candidatesTokenCount":15, "thoughtsTokenCount":5, "totalTokenCount":120, "cachedContentTokenCount":30}
    });
    whole.to_string().into_bytes()
}

#[tokio::test]
async fn a_whole_reply_reads_the_same_as_a_streamed_one() {
    let streamed = answered(true, "text/event-stream", scripted_sse()).await;
    let expected = streamed.reply.unwrap();

    // 后两种是不理会请求写法的网关。
    for (stream, content_type, body) in [
        (false, "application/json; charset=UTF-8", whole_body()),
        (false, "text/plain", whole_body()),
        (true, "application/json", whole_body()),
        (false, "text/event-stream", scripted_sse()),
    ] {
        let answered = answered(stream, content_type, body).await;
        assert_eq!(answered.reply.unwrap(), expected, "{stream} {content_type}");
        assert_eq!(answered.used.as_ref(), Some(&expected.usage));
        if content_type != "text/event-stream" {
            assert_eq!(
                answered.deltas,
                [
                    ahx_core::StreamDelta::Thinking("thinking prior".into()),
                    ahx_core::StreamDelta::Text("answer".into()),
                ]
            );
        }

        // 是否流式由地址决定，请求体一样。
        let method = if stream {
            "streamGenerateContent?alt=sse"
        } else {
            "generateContent"
        };
        assert_eq!(
            answered.request.line,
            format!("POST /v1beta/models/gemini-3-flash-preview:{method} HTTP/1.1")
        );
        assert_eq!(answered.request.body, streamed.request.body);
    }
}

/// 被拦下的回复同样计费；不认识的结束原因也不耽误报用量。
#[tokio::test]
async fn a_reply_that_was_stopped_says_what_it_used() {
    for reason in ["SAFETY", "SOMETHING_NEW"] {
        let chunk = json!({
            "candidates":[{"index":0, "finishReason":reason}],
            "usageMetadata":{"promptTokenCount":90, "totalTokenCount":90}
        });
        let body = format!("data: {chunk}\n\n").into_bytes();
        let stopped = answered(true, "text/event-stream", body).await;
        assert!(stopped.reply.is_err(), "{reason}");
        assert_eq!(stopped.used.unwrap().total_tokens, 90, "{reason}");
    }
}

#[tokio::test]
async fn unusable_whole_replies_say_what_came_back() {
    for (stream, content_type, body, retries, reason) in [
        (
            false,
            "application/json",
            r#"{"error":{"code":503,"message":"The model is overloaded","status":"UNAVAILABLE"}}"#,
            true,
            "HTTP 503: The model is overloaded",
        ),
        (
            false,
            "application/json",
            r#"{"error":{"code":400,"message":"bad tools"}}"#,
            false,
            "HTTP 400: bad tools",
        ),
        (
            false,
            "application/json",
            r#"{"error":{"code":"content_blocked","message":"请换个说法"}}"#,
            false,
            "HTTP 200 content_blocked: 请换个说法",
        ),
        (
            false,
            "application/json",
            r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#,
            false,
            "Google prompt blocked: SAFETY",
        ),
        (
            false,
            "application/json",
            r#"{"candidates":[{"#,
            true,
            "cut off",
        ),
        (
            false,
            "text/html",
            "<!DOCTYPE html><title>Gateway</title>",
            false,
            r#"got "<!DOCTYPE html><title>Gateway"#,
        ),
        (
            true,
            "text/html",
            "<!DOCTYPE html>",
            false,
            "expected a text/event-stream response",
        ),
    ] {
        let answered = answered(stream, content_type, body.into()).await;
        let error = answered.reply.unwrap_err();
        assert!(error.to_string().contains(reason), "{body}: {error}");
        assert_eq!(error.retry_info().is_some(), retries, "{body}: {error}");
    }
}

/// 写在流里的错误，按没按格式都和整条回复里的一样读。
#[tokio::test]
async fn an_error_written_into_the_stream_reads_the_same_as_a_whole_one() {
    let failure = br#"{"error":{"code":503,"message":"The model is overloaded"}}"#;
    let whole = answered(false, "application/json", failure.to_vec()).await;
    let whole = whole.reply.unwrap_err();
    assert!(
        whole
            .to_string()
            .ends_with("HTTP 503: The model is overloaded")
    );

    let events = String::from_utf8(scripted_sse()).unwrap();
    let begun: String = events.split_inclusive("\n\n").take(1).collect();
    for before in [": waiting\n\n", &begun, "data: "] {
        let body = [before.as_bytes(), failure, b"\n\n"].concat();
        let error = answered(true, "text/event-stream", body).await.reply;
        assert_eq!(format!("{:?}", error.unwrap_err()), format!("{whole:?}"));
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
