//! 一个网关、一个 provider、一个地址：协议和是否流式都写在模型上。

use ahx_host::{
    CancellationToken, StartupOptions, TrustDecider, TrustDecision, TrustPrompt, TurnEndReason,
    async_trait, prepare,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc::{self, Receiver, Sender},
    thread,
};
use tempfile::tempdir;

/// 请求行和请求体。
type Request = (String, Value);

/// 按路径认协议，按请求决定用不用流式。每种协议先回一次 `read` 调用，收到结果后再回一句话。
fn gateway() -> (String, Receiver<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            serve(stream.unwrap(), &sender);
        }
    });
    (root, receiver)
}

fn serve(mut stream: TcpStream, sender: &Sender<Request>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header.trim().is_empty() {
            break;
        }
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();

    let streamed = line.contains(":streamGenerateContent") || body["stream"] == true;
    let (whole, events) = answer(&line, answered(&body));
    let (content_type, text) = if streamed {
        ("text/event-stream", events)
    } else {
        ("application/json", whole.to_string())
    };
    sender.send((line.trim().to_owned(), body)).unwrap();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    )
    .unwrap();
}

/// 最后一条是不是工具结果。
fn answered(body: &Value) -> bool {
    let messages = ["messages", "input", "contents"].map(|key| body[key].as_array());
    let last = messages.into_iter().flatten().next().unwrap().last();
    let last = last.unwrap().to_string();
    [
        "tool_call_id",
        "tool_result",
        "function_call_output",
        "functionResponse",
    ]
    .iter()
    .any(|kind| last.contains(kind))
}

fn event(value: &Value) -> String {
    let kind = value["type"].as_str().unwrap_or("message");
    format!("event: {kind}\ndata: {value}\n\n")
}

/// 整条回复，以及同样内容的事件流。
fn answer(line: &str, finished: bool) -> (Value, String) {
    let path = json!({"path":"note.txt"});
    if line.contains("/v1/chat/completions") {
        let (mut message, reason) = if finished {
            (json!({"content":"via completions"}), "stop")
        } else {
            let call = json!({"id":"call_1", "type":"function", "function":{"name":"read", "arguments":path.to_string()}});
            (json!({"content":null, "tool_calls":[call]}), "tool_calls")
        };
        let usage = json!({"prompt_tokens":4, "completion_tokens":2, "total_tokens":6});
        let whole = json!({"choices":[{"index":0, "message":message, "finish_reason":reason}], "usage":usage});
        if !finished {
            message["tool_calls"][0]["index"] = json!(0);
        }
        let chunk = json!({"choices":[{"index":0, "delta":message, "finish_reason":reason}], "usage":usage});
        (whole, format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    } else if line.contains("/v1/messages") {
        let (block, delta, reason) = if finished {
            let text = "via messages";
            (
                json!({"type":"text", "text":text}),
                json!({"type":"text_delta", "text":text}),
                "end_turn",
            )
        } else {
            let block = json!({"type":"tool_use", "id":"toolu_1", "name":"read", "input":path});
            (
                block,
                json!({"type":"input_json_delta", "partial_json":path.to_string()}),
                "tool_use",
            )
        };
        let usage = json!({"input_tokens":4, "output_tokens":2});
        let whole = json!({"type":"message", "role":"assistant", "content":[block], "stop_reason":reason, "usage":usage});
        let mut open = block;
        open[if finished { "text" } else { "input" }] =
            if finished { json!("") } else { json!({}) };
        let events = [
            json!({"type":"message_start", "message":{"content":[], "usage":usage}}),
            json!({"type":"content_block_start", "index":0, "content_block":open}),
            json!({"type":"content_block_delta", "index":0, "delta":delta}),
            json!({"type":"content_block_stop", "index":0}),
            json!({"type":"message_delta", "delta":{"stop_reason":reason}, "usage":usage}),
            json!({"type":"message_stop"}),
        ];
        (whole, events.iter().map(event).collect())
    } else if line.contains("/v1/responses") {
        let item = if finished {
            json!({"id":"msg_1", "type":"message", "status":"completed", "content":[{"type":"output_text", "text":"via responses"}]})
        } else {
            json!({"id":"fc_1", "type":"function_call", "status":"completed", "call_id":"call_1", "name":"read", "arguments":path.to_string()})
        };
        let whole = json!({"status":"completed", "output":[item], "usage":{"input_tokens":4, "output_tokens":2, "total_tokens":6}});
        let events = [
            json!({"type":"response.output_item.added", "output_index":0, "item":item}),
            json!({"type":"response.output_item.done", "output_index":0, "item":item}),
            json!({"type":"response.completed", "response":whole}),
        ];
        (whole, events.iter().map(event).collect())
    } else {
        assert!(line.contains("/v1/models/"), "{line}");
        let part = if finished {
            json!({"text":"via gemini"})
        } else {
            json!({"functionCall":{"name":"read", "args":path}})
        };
        let whole = json!({
            "candidates":[{"index":0, "content":{"role":"model", "parts":[part]}, "finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":4, "candidatesTokenCount":2, "totalTokenCount":6}
        });
        let events = format!("data: {whole}\n\n");
        (whole, events)
    }
}

struct NoProjectTrust;

#[async_trait]
impl TrustDecider for NoProjectTrust {
    async fn decide(&mut self, _: TrustPrompt) -> anyhow::Result<TrustDecision> {
        panic!("没有要信任的项目文件")
    }
}

/// 别名、协议、是否流式、请求的地址、回复。每两个别名是同一个模型 ID。
const MODELS: [(&str, &str, bool, &str, &str); 8] = [
    (
        "sol-chat",
        "openai-completions",
        true,
        "/v1/chat/completions",
        "via completions",
    ),
    (
        "sol-chat-whole",
        "openai-completions",
        false,
        "/v1/chat/completions",
        "via completions",
    ),
    (
        "sol",
        "openai-responses",
        true,
        "/v1/responses",
        "via responses",
    ),
    (
        "sol-whole",
        "openai-responses",
        false,
        "/v1/responses",
        "via responses",
    ),
    (
        "opus",
        "anthropic-messages",
        true,
        "/v1/messages?beta=true",
        "via messages",
    ),
    (
        "opus-whole",
        "anthropic-messages",
        false,
        "/v1/messages?beta=true",
        "via messages",
    ),
    (
        "neon",
        "google-generative-ai",
        true,
        "/v1/models/neon-id:streamGenerateContent?alt=sse",
        "via gemini",
    ),
    (
        "neon-whole",
        "google-generative-ai",
        false,
        "/v1/models/neon-id:generateContent",
        "via gemini",
    ),
];

#[tokio::test]
async fn one_provider_serves_every_protocol_streamed_or_whole() {
    let (root, requests) = gateway();
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    fs::write(workspace.path().join("note.txt"), "the note").unwrap();
    let models: serde_json::Map<_, _> = MODELS
        .iter()
        .map(|(alias, api, stream, ..)| {
            let id = format!("{}-id", alias.split('-').next().unwrap());
            let mut model = json!({"model":id, "api":api});
            if !stream {
                model["stream"] = json!(false);
            }
            ((*alias).to_owned(), model)
        })
        .collect();
    let config = home.path().join("settings.json");
    let settings = json!({"defaultModel":"sol-chat", "providers":{"gateway":{
        "apiKey":"fixture-key",
        "baseUrl":format!("{root}/v1"),
        "models":models
    }}});
    fs::write(&config, settings.to_string()).unwrap();
    let mut options = StartupOptions {
        config_path: Some(config),
        workspace: Some(workspace.path().to_path_buf()),
        session_dir: Some(home.path().join("sessions")),
        no_context_files: true,
        no_skills: true,
        ..StartupOptions::default()
    };

    for (alias, _, stream, path, expected) in MODELS {
        let host = prepare(options.clone(), &mut NoProjectTrust).await;
        let mut host = host.unwrap().unwrap();
        let index = host.catalog.exact(alias).unwrap();
        let switch = host.catalog.connect(index).unwrap();
        host.agent
            .set_model(switch.model, switch.temperature, switch.max_tool_rounds);
        host.catalog.entries()[index].record(&mut host.agent);

        let turn = host
            .agent
            .run_turn("read it", CancellationToken::new(), |_| {})
            .await;
        assert_eq!(turn.end_reason, TurnEndReason::Completed, "{alias}");
        assert_eq!(turn.response, expected, "{alias}");
        assert_eq!(turn.usage.total_tokens, 12, "{alias}");

        for asks_again in [false, true] {
            let (line, body) = requests.recv().unwrap();
            assert_eq!(line, format!("POST {path} HTTP/1.1"), "{alias}");
            if !path.contains("/models/") {
                assert_eq!(body["stream"], stream, "{alias}");
            }
            assert_eq!(answered(&body), asks_again, "{alias}");
        }

        // 重新打开会话，认回的是同一个别名，不是同 ID 的另一个。
        options.session = Some(host.session_log.path().unwrap().display().to_string());
        drop(host);
        let reopened = prepare(options.clone(), &mut NoProjectTrust).await;
        let reopened = reopened.unwrap().unwrap();
        let current = &reopened.catalog.entries()[reopened.current_model.unwrap()];
        assert_eq!(current.alias, alias);
        assert!(reopened.model_warnings.is_empty());
    }
}
