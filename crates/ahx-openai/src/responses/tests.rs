mod search;

use super::*;
use ahx_core::{
    AssistantMessage, ContentBlock, ImageContent, Message, ModelError, StopReason, ThinkingLevel,
    ThinkingSettings, ToolCall, ToolDefinition, ToolResultMessage, Usage, UserMessage,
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
        write!(
            stream,
            "HTTP/1.1 {status} OK\r\ncontent-length: {}\r\nconnection: close\r\n",
            body.len()
        )
        .unwrap();
        for (name, value) in headers {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
        write!(stream, "\r\n").unwrap();
        stream.write_all(&body).unwrap();
    });
    (format!("http://{address}/v1"), receiver)
}

fn sse_body() -> Vec<u8> {
    let events = include_str!("../../tests/fixtures/openai_responses_scripted_sse.jsonl");
    format!(
        "{}data: [DONE]\n\n",
        events
            .lines()
            .map(|line| format!("data: {line}\n\n"))
            .collect::<String>()
    )
    .into_bytes()
}

fn config(base_url: String) -> OpenAiConfig {
    OpenAiConfig {
        base_url,
        api_key: Some("fixture-key".into()),
        headers: Default::default(),
        model: "gpt-fixture".into(),
        provider: Some("openai".into()),
        display_name: Some("GPT Fixture".into()),
        thinking: ThinkingSettings {
            reasoning: true,
            ..ThinkingSettings::default()
        },
        context_window: 8192,
        max_tokens: 4096,
        idle_timeout: Duration::from_secs(5),
        supports_developer_role: None,
        stream: true,
    }
}

fn history() -> Vec<Message> {
    vec![
        Message::User(UserMessage { content: "old question".into() }),
        Message::Assistant(AssistantMessage {
            api: Some("openai-responses".into()),
            provider: Some("openai".into()),
            model: Some("gpt-fixture".into()),
            content: vec![
                ContentBlock::Thinking {
                    thinking: "prior thought".into(),
                    thinking_signature: Some(r#"{"id":"rs_old","type":"reasoning","summary":[{"type":"summary_text","text":"prior thought"}],"content":[],"encrypted_content":"enc_old"}"#.into()),
                    redacted: false,
                },
                ContentBlock::Text {
                    text: "old answer".into(),
                    text_signature: Some(r#"{"v":1,"id":"msg_old","phase":"commentary"}"#.into()),
                },
                ContentBlock::ToolCall(ToolCall {
                    id: "call_prev|fc_prev".into(),
                    name: "read".into(),
                    arguments: json!({"path":"README.md"}),
                    thought_signature: None,
                }),
            ],
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
        }),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_prev|fc_prev".into(),
            tool_name: "read".into(),
            content: "readme".into(),
            details: None,
            is_error: false,
            asked: Vec::new(),
        }),
        Message::User(UserMessage { content: "now search".into() }),
    ]
}

fn request<'a>(messages: &'a [Message], tools: &'a [ToolDefinition]) -> CompletionRequest<'a> {
    CompletionRequest {
        system_prompt: "System instruction.",
        messages,
        tools,
        temperature: None,
        thinking_level: ThinkingLevel::High,
        max_output_tokens: Some(10),
        session_id: Some("fixture-session".into()),
    }
}

// 请求与结果取自 Pi Node 本地实跑；SSE 由本地脚本服务，未使用远端 API。
#[test]
fn responses_developer_messages_match_pi_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/pi_developer_messages.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        if case["api"] != "openai-responses" {
            continue;
        }
        let mut config = config("http://gateway.invalid/v1".into());
        config.thinking.reasoning = case["reasoning"].as_bool().unwrap();
        config.supports_developer_role = case["supportsDeveloperRole"].as_bool();
        let messages = [Message::User(UserMessage {
            content: "hi".into(),
        })];
        let mut request = request(&messages, &[]);
        request.system_prompt = case["systemPrompt"]
            .as_str()
            .unwrap_or("System instruction.");
        request.thinking_level = case["thinking"].as_str().unwrap_or("high").parse().unwrap();
        let body = request::body(&config, &request, &Refused::default()).unwrap();
        assert_eq!(body["input"], case["expected"], "{}", case["name"]);
    }
}

#[test]
fn image_user_content_uses_responses_input_image() {
    let messages = [Message::UserWithImages {
        content: "inspect".into(),
        images: vec![ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        }],
    }];
    let body = request::body(
        &config("http://127.0.0.1".into()),
        &request(&messages, &[]),
        &Refused::default(),
    )
    .unwrap();
    assert_eq!(
        body["input"][1]["content"][0],
        json!({"type":"input_text", "text":"inspect"})
    );
    assert_eq!(
        body["input"][1]["content"][1],
        json!({"type":"input_image", "detail":"auto", "image_url":"data:image/png;base64,aGVsbG8="})
    );
}

#[test]
fn image_tool_result_is_forwarded_as_a_follow_up_input_image() {
    let messages = [Message::ToolResultWithImages {
        result: ToolResultMessage {
            tool_call_id: "call_image|fc_image".into(),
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
        &config("http://127.0.0.1/v1".into()),
        &request(&messages, &[]),
        &Refused::default(),
    )
    .unwrap();
    assert_eq!(body["input"][1]["type"], "function_call_output");
    assert_eq!(body["input"][1]["call_id"], "call_image");
    assert_eq!(body["input"][2]["role"], "user");
    assert_eq!(
        body["input"][2]["content"][1],
        json!({"type":"input_image", "detail":"auto", "image_url":"data:image/png;base64,aGVsbG8="})
    );
}

#[tokio::test]
async fn pi_node_request_history_and_scripted_stream_fixture_match() {
    let (url, captured) = serve(200, &[("content-type", "text/event-stream")], sse_body());
    let adapter = OpenAiResponses::new(config(url)).unwrap();
    let messages = history();
    let tools = [ToolDefinition {
        name: "read".into(),
        description: "Read a file".into(),
        parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
    }];
    let mut deltas = Vec::new();
    let response = adapter
        .complete_with_deltas(request(&messages, &tools), &mut |delta| deltas.push(delta))
        .await
        .unwrap();
    let captured = captured.recv().unwrap();
    let fixture: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/pi_responses_golden.json"
    ))
    .unwrap();
    assert_eq!(captured.line, "POST /v1/responses HTTP/1.1");
    assert_eq!(captured.headers["authorization"], "Bearer fixture-key");
    assert_eq!(captured.headers["accept"], "application/json");
    assert_eq!(captured.headers["x-client-request-id"], "fixture-session");
    // Pi 默认不写 `strict`，这里有意不同。
    let mut expected = fixture["request"].clone();
    expected["tools"][0]["strict"] = json!(false);
    assert_eq!(captured.body, expected);
    assert_eq!(response.api.as_deref(), Some("openai-responses"));
    assert_eq!(response.provider.as_deref(), Some("openai"));
    assert_eq!(response.model.as_deref(), Some("gpt-fixture"));
    assert_eq!(response.stop_reason, StopReason::ToolUse);
    assert_eq!(response.usage.input, 65);
    assert_eq!(response.usage.cache_read, 30);
    assert_eq!(response.usage.cache_write, 5);
    assert_eq!(response.usage.output, 10);
    assert_eq!(response.usage.total_tokens, 110);
    match &response.content[0] {
        ContentBlock::Thinking {
            thinking,
            thinking_signature: Some(signature),
            redacted: false,
        } => {
            assert_eq!(thinking, "checking");
            assert_eq!(
                signature,
                fixture["response"]["content"][0]["thinkingSignature"]
                    .as_str()
                    .unwrap()
            );
        }
        other => panic!("unexpected Responses reasoning block: {other:?}"),
    }
    match &response.content[1] {
        ContentBlock::Text {
            text,
            text_signature: Some(signature),
        } => {
            assert_eq!(text, "done");
            assert_eq!(
                signature,
                fixture["response"]["content"][1]["textSignature"]
                    .as_str()
                    .unwrap()
            );
        }
        other => panic!("unexpected Responses text block: {other:?}"),
    }
    assert!(matches!(&response.content[2], ContentBlock::ToolCall(call)
        if call.id == "call_current|fc_current" && call.arguments == json!({"pattern":"hello"})));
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
    let adapter = OpenAiResponses::new(config(url)).unwrap();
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
    let adapter = OpenAiResponses::new(config(url)).unwrap();
    let error = adapter
        .complete(request(&[], &[]), &mut |_| {})
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Api(_)));
}

struct Answered {
    reply: Result<AssistantMessage, ModelError>,
    deltas: Vec<ahx_core::StreamDelta>,
    /// 流里最后报的用量。
    used: Option<Usage>,
    request: Value,
}

/// 发一次请求，对方以 `content_type` 回 `body`。
async fn answered(stream: bool, content_type: &str, body: Vec<u8>) -> Answered {
    let (url, captured) = serve(200, &[("content-type", content_type)], body);
    let mut config = config(url);
    config.stream = stream;
    let adapter = OpenAiResponses::new(config).unwrap();
    let messages = history();
    let tools = [ToolDefinition {
        name: "read".into(),
        description: "Read a file".into(),
        parameters: json!({"type":"object"}),
    }];
    let (mut deltas, mut used) = (Vec::new(), None);
    let reply = adapter
        .complete_with_deltas(request(&messages, &tools), &mut |delta| match delta {
            ahx_core::StreamDelta::Usage(usage) => used = Some(usage),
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

/// 流式最后一个事件带的那个对象，就是非流式时的整条回复。
fn whole_body() -> Vec<u8> {
    let events = include_str!("../../tests/fixtures/openai_responses_scripted_sse.jsonl");
    let last = events.lines().last().unwrap();
    let whole = last.strip_prefix(r#"{"type":"response.completed","response":"#);
    whole.unwrap().strip_suffix('}').unwrap().into()
}

#[tokio::test]
async fn a_whole_reply_reads_the_same_as_a_streamed_one() {
    let streamed = answered(true, "text/event-stream", sse_body()).await;
    let expected = streamed.reply.unwrap();

    // 后两种是不理会 `stream` 的网关。
    for (stream, content_type, body) in [
        (false, "application/json; charset=utf-8", whole_body()),
        (false, "text/plain", whole_body()),
        (true, "application/json", whole_body()),
        (false, "text/event-stream", sse_body()),
    ] {
        let answered = answered(stream, content_type, body.clone()).await;
        assert_eq!(answered.reply.unwrap(), expected, "{stream} {content_type}");
        assert_eq!(answered.used.as_ref(), Some(&expected.usage));
        if content_type != "text/event-stream" {
            assert_eq!(
                answered.deltas,
                [
                    ahx_core::StreamDelta::Thinking("checking".into()),
                    ahx_core::StreamDelta::Text("done".into()),
                ]
            );
        }

        assert_eq!(answered.request["stream"], stream);
        let mut request = answered.request;
        request["stream"] = json!(true);
        assert_eq!(request, streamed.request, "只有 stream 不同");
    }
}

/// 失败的回复有的也写着用量，同样计费。
#[tokio::test]
async fn a_failed_reply_says_what_it_used() {
    let response = json!({
        "status": "failed", "output": [],
        "error": {"code": "server_error", "message": "try again"},
        "usage": {"input_tokens": 90, "output_tokens": 4, "total_tokens": 94}
    });
    let event = json!({"type": "response.failed", "response": response});
    for (content_type, body) in [
        ("text/event-stream", format!("data: {event}\n\n")),
        ("application/json", response.to_string()),
    ] {
        let failed = answered(true, content_type, body.into_bytes()).await;
        assert!(failed.reply.is_err());
        assert_eq!(failed.used.unwrap().total_tokens, 94, "{content_type}");
    }
}

#[tokio::test]
async fn a_whole_reply_can_stop_early() {
    let body = json!({
        "status": "incomplete",
        "incomplete_details": {"reason": "max_output_tokens"},
        "output": [
            {"id": "msg", "type": "message", "status": "completed", "content": [{"type": "output_text", "text": "half"}]},
            {"id": "fc", "type": "function_call", "status": "incomplete", "call_id": "call", "name": "read", "arguments": "{\"pa"}
        ]
    });
    let body = body.to_string().into_bytes();
    let reply = answered(false, "application/json", body).await.reply;
    let reply = reply.unwrap();
    assert_eq!(reply.stop_reason, StopReason::Length);
    assert_eq!(reply.text(), "half");
}

#[tokio::test]
async fn unusable_whole_replies_say_what_came_back() {
    let retryable = |error: &ModelError| error.retry_info().is_some();
    for (stream, content_type, body, retries, reason) in [
        (
            false,
            "application/json",
            r#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#,
            true,
            "rate_limit_exceeded: slow down",
        ),
        (
            false,
            "application/json",
            r#"{"status":"failed","error":{"code":"invalid_prompt","message":"no"},"output":[]}"#,
            false,
            "invalid_prompt: no",
        ),
        (
            false,
            "application/json",
            r#"{"status":"completed","output":[{"#,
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
        let reply = answered(stream, content_type, body.into()).await.reply;
        let error = reply.unwrap_err();
        assert!(error.to_string().contains(reason), "{body}: {error}");
        assert_eq!(retryable(&error), retries, "{body}: {error}");
    }
}

/// 依次用 `answers` 回答，每次一个连接；返回收到的请求体。
fn serve_each(answers: Vec<(u16, Vec<u8>)>) -> (String, Receiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for (status, answer) in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                match line.to_ascii_lowercase().split_once(':') {
                    Some(("content-length", value)) => length = value.trim().parse().unwrap(),
                    None if line == "\r\n" => break,
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            sender.send(serde_json::from_slice(&body).unwrap()).ok();
            let kind = if status == 200 {
                "text/event-stream"
            } else {
                "application/json"
            };
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                answer.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&answer).unwrap();
        }
    });
    (url, receiver)
}

fn refusal(message: &str) -> (u16, Vec<u8>) {
    let error = json!({"error":{"message":message, "type":"invalid_request_error", "code":null}});
    (400, error.to_string().into_bytes())
}

/// 网关换了上游，历史里旧的推理和编号对方不认：去掉再发，之后也不再带。错误都是真实遇到过的原文。
#[tokio::test]
async fn items_the_server_refuses_are_left_out_from_then_on() {
    let texts = [
        "OpenAI Responses bad request: The encrypted content for item rs_09fee1c3 could not be verified. Reason: Encrypted content could not be decrypted or parsed. [trace_id=80ae7f99]",
        "OpenAI Responses bad request: The requested item was created under a different *** OpenAI resource. Use the same resource that created the item to access it. [trace_id=003daf93]",
        "OpenAI Responses bad request: Invalid 'input[73].id': 'item_0cab39c1'. Expected an ID that begins with 'msg'. [hub-] [trace_id=102e0096]",
        "Item with id 'rs_old' not found. Items are not persisted when `store` is set to false.",
        "Item 'msg_old' of type 'message' was provided without its required 'reasoning' item: 'rs_old'.",
    ];
    // 网关已经占住连接时，同样的错误直接写在流里。
    let in_stream = |text| (200, [b": waiting\n\n", refusal(text).1.as_slice()].concat());
    let cases = texts.map(|text| [(text, refusal(text)), (text, in_stream(text))]);
    for (text, refused) in cases.into_iter().flatten() {
        let (url, captured) = serve_each(vec![refused, (200, sse_body()), (200, sse_body())]);
        let mut config = config(url);
        config.provider = Some("openai".into());
        let adapter = OpenAiResponses::new(config).unwrap();
        let mut messages = history();
        let send = async |messages: &[Message]| {
            adapter.complete(request(messages, &[]), &mut |_| {}).await
        };

        let error = send(&messages).await.unwrap_err();
        assert!(error.retry_info().is_some(), "{error}");
        assert!(error.to_string().contains(text), "{error}");
        let refused = captured.recv().unwrap();
        assert!(refused.to_string().contains("enc_old"));

        let reply = send(&messages).await.unwrap();
        let accepted = captured.recv().unwrap();
        for stale in ["enc_old", "rs_old", "msg_old", "fc_prev"] {
            assert!(refused.to_string().contains(stale), "{stale} {refused}");
            assert!(!accepted.to_string().contains(stale), "{stale} {accepted}");
        }
        // 说过的话、调用和结果都还在，只是少了推理那一项。
        let kept = |body: &Value| {
            let mut items = body["input"].as_array().unwrap().clone();
            items.retain(|item| item["type"] != "reasoning");
            for item in &mut items {
                item.as_object_mut().unwrap().remove("id");
            }
            items
        };
        assert_eq!(kept(&accepted), kept(&refused));

        // 之后得到的新推理照常带回去。
        messages.push(Message::Assistant(reply));
        send(&messages).await.unwrap();
        let later = captured.recv().unwrap().to_string();
        assert!(!later.contains("enc_old") && later.contains("\"type\":\"reasoning\""));
    }
}

/// 没有什么可去掉的，或者去掉之后还是不行，就是普通的错误：不说重发能好。
#[tokio::test]
async fn a_refusal_that_cannot_be_helped_stays_an_error() {
    let text = "The encrypted content for item rs_old could not be verified.";
    let (url, _captured) = serve_each(vec![refusal(text), refusal(text), refusal("bad tools")]);
    let adapter = OpenAiResponses::new(config(url)).unwrap();
    let messages = history();
    let mut errors = Vec::new();
    for _ in 0..3 {
        let result = adapter.complete(request(&messages, &[]), &mut |_| {}).await;
        errors.push(result.unwrap_err());
    }
    assert!(errors[0].retry_info().is_some());
    assert!(matches!(&errors[1], ModelError::Api(message) if message.ends_with(text)));
    assert!(matches!(&errors[2], ModelError::Api(message) if message == "HTTP 400: bad tools"));
}

/// 说明只有中文时，靠错误码认出是哪种错。
#[tokio::test]
async fn the_error_code_is_kept() {
    for (code, message, expected) in [
        (
            "session_turn_limit_exceeded",
            "当前会话模型已回复 100 轮，达到上限。",
            "HTTP 400 session_turn_limit_exceeded: 当前会话模型已回复 100 轮，达到上限。",
        ),
        (
            "context_length_exceeded",
            "这个会话已经超过上限。",
            "HTTP 400 context_length_exceeded: 这个会话已经超过上限。",
        ),
        // 说明里已经写着的不重复。
        ("bad_tool", "bad_tool: read", "HTTP 400: bad_tool: read"),
    ] {
        let body = json!({"error":{"code":code, "message":message}}).to_string();
        let error = http_error(400, &body, None);
        assert!(
            matches!(&error, ModelError::Api(text) if text == expected),
            "{error}"
        );
    }
}

/// 网关先占住连接、之后才出错时，正文直接写在流里，和整条回复里的一样读。
#[tokio::test]
async fn an_error_written_into_the_stream_reads_the_same_as_a_whole_one() {
    let failure = br#"{"error":{"message":"prompt is too long","code":"too_long"}}"#;
    let whole = answered(false, "application/json", failure.to_vec()).await;
    let whole = whole.reply.unwrap_err();
    assert!(whole.to_string().ends_with("too_long: prompt is too long"));

    let events = String::from_utf8(sse_body()).unwrap();
    let begun: String = events.split_inclusive("\n\n").take(2).collect();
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
