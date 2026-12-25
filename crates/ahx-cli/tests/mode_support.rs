use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Copy)]
pub enum Scenario {
    Success,
    Length,
    ApiError,
    Flaky503,
    Always503,
    RetryAfter503,
    Unauthorized,
    BadRequest,
    Quota429,
    Rate429,
    StreamError,
    ToolRoundLimit,
    ToolOnly,
    Thinking,
    Hold,
    LongCommand,
    TodoPlan,
    Delegate,
    Goal,
    Online,
}

pub struct MockServer {
    pub url: String,
    requests: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MockServer {
    pub fn start(scenario: Scenario) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let requests = Arc::clone(&thread_requests);
                        let stop = Arc::clone(&thread_stop);
                        thread::spawn(move || serve(stream, scenario, requests, stop));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://{address}/v1"),
            requests,
            stop,
            thread: Some(thread),
        }
    }

    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(
    mut stream: TcpStream,
    scenario: Scenario,
    requests: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    let request_index = {
        let mut requests = requests.lock().unwrap();
        let index = requests.len();
        requests.push(request.clone());
        index
    };
    if matches!(scenario, Scenario::Hold) {
        while !stop.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        return;
    }
    if matches!(
        scenario,
        Scenario::ApiError | Scenario::Unauthorized | Scenario::BadRequest
    ) || matches!(scenario, Scenario::Flaky503 | Scenario::RetryAfter503) && request_index < 2
        || matches!(scenario, Scenario::Rate429) && request_index < 1
        || matches!(scenario, Scenario::Quota429)
    {
        let status = match scenario {
            Scenario::Unauthorized => "401 Unauthorized",
            Scenario::BadRequest => "400 Bad Request",
            Scenario::Quota429 => "429 Too Many Requests",
            Scenario::Rate429 => "429 Too Many Requests",
            _ => "503 Service Unavailable",
        };
        let body = if matches!(scenario, Scenario::Unauthorized | Scenario::BadRequest) {
            br#"{"error":{"message":"invalid parameter"}}"#.to_vec()
        } else if matches!(scenario, Scenario::Quota429) {
            br#"{"error":{"code":"insufficient_quota","message":"insufficient_quota"}}"#.to_vec()
        } else {
            br#"{"error":{"message":"temporarily unavailable"}}"#.to_vec()
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
            if matches!(scenario, Scenario::RetryAfter503) {
                "Retry-After: 1\r\n"
            } else {
                ""
            },
            body.len()
        );
        let _ = stream.write_all(&body);
        return;
    }
    let events = match scenario {
        Scenario::Length => vec![json!({
            "choices":[{"index":0,"delta":{"content":"partial"},"finish_reason":"length"}],
            "usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}
        })],
        Scenario::Thinking => vec![json!({
            "choices":[{"index":0,"delta":{"reasoning_content":"private thought","content":"answer"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}
        })],
        Scenario::StreamError => vec![json!({
            "choices":[{"index":0,"delta":{"content":"partial"}}]
        })],
        Scenario::ToolRoundLimit | Scenario::ToolOnly => {
            let text = if matches!(scenario, Scenario::ToolRoundLimit) {
                "waiting"
            } else {
                ""
            };
            vec![tool_call_event(request_index, text)]
        }
        Scenario::TodoPlan if request_index == 0 => vec![json!({
            "choices":[{"index":0,"finish_reason":"tool_calls","delta":{"tool_calls":[{
                "index":0, "id":"call-todo", "type":"function",
                "function":{
                    "name":"todo",
                    "arguments":json!({"action":"set", "phases":[
                        {"name":"Build", "tasks":[{"name":"Write state", "description":"The plan rules."}]}
                    ]}).to_string()
                }
            }]}}]
        })],
        Scenario::TodoPlan => vec![json!({
            "choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]
        })],
        // 平常答第几次请求；评估时照条件里写的词答，复核说没有问题。
        Scenario::Goal => {
            let messages = request["messages"].as_array().unwrap();
            let last = messages.last().unwrap()["content"].as_str().unwrap();
            let told = |text: &str| {
                messages
                    .iter()
                    .any(|m| m["content"].to_string().contains(text))
            };
            let system = messages[0]["content"].as_str().unwrap();
            let answer = match last.split_once("Condition:\n") {
                _ if system.contains("<role>") => "Fine.\nVERDICT: met".into(),
                None => format!("turn {}", request_index + 1),
                Some((_, "garbage")) => "Looks fine to me.".into(),
                Some((_, "limit")) => {
                    json!({"ok":true, "unfinished":true, "reason":"1 turn is up"}).to_string()
                }
                Some(_) => {
                    let ok = told("What is missing: half of it");
                    let reason = if ok { "all of it" } else { "half of it" };
                    json!({"ok":ok, "reason":reason}).to_string()
                }
            };
            vec![json!({
                "choices":[{"index":0, "delta":{"content":answer}, "finish_reason":"stop"}],
                "usage":{"prompt_tokens":3, "completion_tokens":1, "total_tokens":4}
            })]
        }
        // 带着角色的请求来自子代理。
        Scenario::Delegate => {
            let system = request["messages"][0]["content"].as_str().unwrap();
            let (delta, reason) = if system.contains("<role>") {
                (json!({"content":"One entry point."}), "stop")
            } else if request_index > 0 {
                (json!({"content":"ok"}), "stop")
            } else {
                let input = json!({"description":"Map it", "prompt":"Map the crate."});
                let call = json!({
                    "index":0, "id":"call-agent", "type":"function",
                    "function":{"name":"agent", "arguments":input.to_string()}
                });
                (json!({"tool_calls":[call]}), "tool_calls")
            };
            vec![json!({"choices":[{"index":0, "delta":delta, "finish_reason":reason}]})]
        }
        // 给了 agent 就派子代理去读，给了 web_search 就搜，否则自己读。读长页的那次请求没有带工具。
        Scenario::Online => {
            let tools = request["tools"].as_array();
            let offers = |name: &str| {
                let mut tools = tools.into_iter().flatten();
                tools.any(|tool| tool["function"]["name"] == name)
            };
            let (delta, reason) = if tools.is_none() {
                (json!({"content":"It adds sites."}), "stop")
            } else if request["messages"].as_array().unwrap().last().unwrap()["role"] == "tool" {
                (json!({"content":"ok"}), "stop")
            } else {
                let (name, input) = if offers("agent") {
                    let task =
                        json!({"description":"Read it", "prompt":"Read it.", "model":"other"});
                    ("agent", task)
                } else if offers("web_search") {
                    ("web_search", json!({"query":"rust 1.95"}))
                } else {
                    let page = "http://docs.example:8080/guide";
                    ("web_fetch", json!({"url":page, "prompt":"what is new"}))
                };
                let call = json!({
                    "index":0, "id":"call-online", "type":"function",
                    "function":{"name":name, "arguments":input.to_string()}
                });
                (json!({"tool_calls":[call]}), "tool_calls")
            };
            vec![json!({
                "choices":[{"index":0, "delta":delta, "finish_reason":reason}],
                "usage":{"prompt_tokens":3, "completion_tokens":1, "total_tokens":4}
            })]
        }
        Scenario::LongCommand => vec![json!({
            "choices":[{"index":0,"finish_reason":"tool_calls","delta":{"tool_calls":[{
                "index":0, "id":"call-long", "type":"function",
                "function":{
                    "name":"bash",
                    "arguments":json!({"command":"echo $$ > command.pid; exec sleep 60"}).to_string()
                }
            }]}}]
        })],
        Scenario::Flaky503 | Scenario::RetryAfter503 | Scenario::Rate429 => vec![json!({
            "choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}
        })],
        Scenario::Always503 => unreachable!("always 503 returns above"),
        Scenario::Success
        | Scenario::ApiError
        | Scenario::Unauthorized
        | Scenario::BadRequest
        | Scenario::Quota429
        | Scenario::Hold => {
            if request["messages"].as_array().unwrap().last().unwrap()["role"] == "tool" {
                vec![json!({
                    "choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}
                })]
            } else {
                vec![tool_call_event(request_index, "")]
            }
        }
    };
    let mut body = String::new();
    for event in events {
        body.push_str("data: ");
        body.push_str(&event.to_string());
        body.push_str("\n\n");
    }
    if !matches!(scenario, Scenario::StreamError) {
        body.push_str("data: [DONE]\n\n");
    }
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(body.as_bytes());
}

fn tool_call_event(index: usize, text: &str) -> Value {
    let mut delta = json!({"tool_calls":[{
        "index":0,
        "id":format!("call-{index}"),
        "type":"function",
        "function":{"name":"read","arguments":"{\"path\":\"README.md\"}"}
    }]});
    if !text.is_empty() {
        delta["content"] = json!(text);
    }
    json!({
        "choices":[{"index":0,"delta":delta,"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}
    })
}

fn read_request(stream: &mut TcpStream) -> Option<Value> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let count = stream.read(&mut chunk).ok()?;
        if count == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
    };
    let header = String::from_utf8_lossy(&bytes[..header_end]);
    let length = header.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
            .flatten()
    })?;
    while bytes.len() < header_end + length {
        let count = stream.read(&mut chunk).ok()?;
        if count == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    serde_json::from_slice(&bytes[header_end..header_end + length]).ok()
}

pub fn command(
    server: &MockServer,
    home: &std::path::Path,
    workspace: &std::path::Path,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ahx"));
    command
        .args([
            "--base-url",
            &server.url,
            "--model",
            "test-model",
            "--api-key",
            "test-key",
            "--workspace",
        ])
        .arg(workspace)
        .current_dir(workspace)
        .env_clear()
        .env("HOME", home)
        .env("AHX_HOME", home);
    command
}

pub fn invoke(
    server: &MockServer,
    home: &std::path::Path,
    workspace: &std::path::Path,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> Output {
    let mut command = command(server, home, workspace);
    command
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if let Some(input) = stdin {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    child.wait_with_output().unwrap()
}
