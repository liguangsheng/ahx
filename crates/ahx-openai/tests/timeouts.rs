//! 超时语义：只限制空闲，不限制总时长。本地临时服务端，亚秒级超时，不访问外网。

use ahx_core::{CompletionRequest, Message, Model, ModelError, UserMessage};
use ahx_openai::{OpenAiCompatible, OpenAiConfig};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::Duration,
};

const IDLE: Duration = Duration::from_millis(300);

/// 接受一个连接、读完请求，再按脚本写响应。返回 base URL。
fn serve(script: impl FnOnce(&mut TcpStream) + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream);
        script(&mut stream);
    });
    format!("http://{address}/v1")
}

// 读到请求头结束，再按 Content-Length 读完请求体。
fn read_request(stream: &mut TcpStream) {
    let mut request = Vec::new();
    let mut byte = [0; 1];
    while !request.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        request.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&request).to_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |value| value.trim().parse().unwrap());
    stream.read_exact(&mut vec![0; length]).unwrap();
}

// 不带 Content-Length、读到连接关闭为止的 SSE 响应头。
const SSE_HEAD: &[u8] =
    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

fn delta(text: &str) -> Vec<u8> {
    let chunk = serde_json::json!({"choices":[{"index":0,"delta":{"content":text}}]});
    format!("data: {chunk}\n\n").into_bytes()
}

fn done() -> Vec<u8> {
    let stop = serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
    format!("data: {stop}\n\ndata: [DONE]\n\n").into_bytes()
}

// 对方超时断开后写入会失败，脚本里忽略写错误。
fn send(stream: &mut TcpStream, bytes: &[u8]) {
    let _ = stream.write_all(bytes).and_then(|()| stream.flush());
}

async fn complete(base_url: String) -> Result<ahx_core::AssistantMessage, ModelError> {
    let model = OpenAiCompatible::new(OpenAiConfig {
        base_url,
        api_key: None,
        headers: Default::default(),
        model: "test".into(),
        provider: Some("test".into()),
        display_name: None,
        thinking: ahx_core::ThinkingSettings::default(),
        context_window: 128_000,
        max_tokens: 16_384,
        idle_timeout: IDLE,
        supports_developer_role: None,
        stream: true,
    })
    .unwrap();
    let messages = [Message::User(UserMessage {
        content: "hi".into(),
    })];
    let request = CompletionRequest {
        system_prompt: "system",
        messages: &messages,
        tools: &[],
        temperature: None,
        thinking_level: ahx_core::ThinkingLevel::Medium,
        max_output_tokens: None,
        session_id: None,
    };
    model.complete(request, &mut |_| {}).await
}

#[tokio::test]
async fn stream_longer_than_the_timeout_completes_while_data_keeps_coming() {
    // 6 段、每段间隔 100ms：总时长 0.6s 超过 0.3s 的空闲超时，但从不空闲那么久。
    let url = serve(|stream| {
        send(stream, SSE_HEAD);
        for part in ["a", "b", "c", "d", "e", "f"] {
            thread::sleep(Duration::from_millis(100));
            send(stream, &delta(part));
        }
        send(stream, &done());
    });
    let response = complete(url).await.unwrap();
    assert_eq!(response.text(), "abcdef");
}

#[tokio::test]
async fn stream_that_stalls_past_the_timeout_reports_an_idle_timeout() {
    let url = serve(|stream| {
        send(stream, SSE_HEAD);
        send(stream, &delta("partial"));
        thread::sleep(IDLE * 3);
        send(stream, &done());
    });
    let error = complete(url).await.unwrap_err().to_string();
    assert!(
        error.contains("timed out waiting for stream data after 0.3s (idle timeout)"),
        "{error}"
    );
}

#[tokio::test]
async fn missing_response_headers_report_an_idle_timeout() {
    let url = serve(|stream| {
        thread::sleep(IDLE * 3);
        send(stream, SSE_HEAD);
    });
    let error = complete(url).await.unwrap_err().to_string();
    assert!(
        error.contains("timed out waiting for response headers after 0.3s (idle timeout)"),
        "{error}"
    );
}
