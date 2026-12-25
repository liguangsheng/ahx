//! 模拟的 Chat Completions 服务端，以及一个装好设置、项目规则和技能的临时目录。

use ahx_host::{
    CancellationToken, PreparedHost, StartupOptions, TrustDecider, TrustDecision, TrustPrompt,
    TurnEndReason, async_trait, prepare,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tempfile::TempDir;

/// 服务端对一个请求的回答。
pub enum Answer {
    Say(String),
    /// 工具名和参数。
    Call(Vec<(&'static str, Value)>),
    /// 同 `Call`，另外说上下文已经占了这么多。
    CallAt(u64, Vec<(&'static str, Value)>),
    /// 请求有错，不值得重试。
    Refuse,
}

type Script = dyn Fn(&Value) -> Answer + Send + Sync;

/// `answer` 看请求体决定怎么答，收到的请求按先后留下。监听线程随测试进程结束。
struct Server {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Server {
    fn start(answer: Arc<Script>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (answer, received) = (Arc::clone(&answer), Arc::clone(&received));
                thread::spawn(move || serve(stream, &*answer, &received));
            }
        });
        Self { url, requests }
    }
}

fn serve(mut stream: TcpStream, answer: &Script, received: &Mutex<Vec<Value>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    received.lock().unwrap().push(body.clone());

    let (calls, text, tokens) = match answer(&body) {
        Answer::Say(text) => (Vec::new(), text, 12),
        Answer::Call(calls) => (calls, String::new(), 12),
        Answer::CallAt(tokens, calls) => (calls, String::new(), tokens),
        Answer::Refuse => {
            respond(
                &mut stream,
                "400 Bad Request",
                r#"{"error":{"message":"no such model"}}"#,
            );
            return;
        }
    };
    let calls: Vec<Value> = calls
        .into_iter()
        .enumerate()
        .map(|(index, (name, input))| {
            json!({
                "index":index, "id":format!("call-{index}"), "type":"function",
                "function":{"name":name, "arguments":input.to_string()}
            })
        })
        .collect();
    let reason = if calls.is_empty() {
        "stop"
    } else {
        "tool_calls"
    };
    let event = json!({
        "choices":[{"index":0, "delta":{"content":text, "tool_calls":calls}, "finish_reason":reason}],
        "usage":{"prompt_tokens":tokens - 2, "completion_tokens":2, "total_tokens":tokens}
    });
    respond(
        &mut stream,
        "200 OK",
        &format!("data: {event}\n\ndata: [DONE]\n\n"),
    );
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    // 被中断的一方已经挂断，写不进去不要紧。
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

struct NoTrust;

#[async_trait]
impl TrustDecider for NoTrust {
    async fn decide(&mut self, _: TrustPrompt) -> anyhow::Result<TrustDecision> {
        panic!("没有要信任的项目文件")
    }
}

pub struct Rig {
    root: TempDir,
    server: Server,
}

impl Rig {
    pub fn new(answer: impl Fn(&Value) -> Answer + Send + Sync + 'static) -> Self {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start(Arc::new(answer));
        let models = json!({
            "plain":{"model":"plain-1"},
            "deep":{"model":"deep-1", "reasoning":true, "contextWindow":40_000},
        });
        let settings = json!({
            "defaultProvider":"p", "defaultModel":"deep", "defaultThinkingLevel":"low",
            "defaultTools":["+grep", "+todo", "+ask_user_question", "+agent"],
            "compaction":{"reserveTokens":10_000, "keepRecentTokens":1},
            // 起名多出来的请求会打乱对次序的检查，要的自己打开。
            "autoName":{"enabled":false},
            "providers":{"p":{
                "api":"openai-completions", "baseUrl":server.url, "apiKey":"x", "models":models
            }}
        });
        let rig = Self { root, server };
        for (path, text) in [
            ("settings.json", settings.to_string()),
            ("work/AGENTS.md", "PROJECT-RULE: use tabs.\n".into()),
            (
                "skills/shiny/SKILL.md",
                "---\nname: shiny\ndescription: Makes it shine.\n---\n\nBody\n".into(),
            ),
        ] {
            let path = rig.root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        rig
    }

    pub fn work(&self) -> PathBuf {
        self.root.path().join("work").canonicalize().unwrap()
    }

    /// 全局配置目录。
    pub fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// 交互模式，配置和会话都在临时目录里。
    pub fn options(&self) -> StartupOptions {
        StartupOptions {
            home: Some(self.home()),
            config_path: Some(self.root.path().join("settings.json")),
            workspace: Some(self.work()),
            session_dir: Some(self.root.path().join("sessions")),
            append_system_prompt: vec!["ADDENDUM: be brief.".into()],
            skills: vec![self.root.path().join("skills")],
            no_skills: true,
            interactive: true,
            ..StartupOptions::default()
        }
    }

    pub async fn open(&self, options: StartupOptions) -> PreparedHost {
        prepare(options, &mut NoTrust).await.unwrap().unwrap()
    }

    pub fn requests(&self) -> Vec<Value> {
        self.server.requests.lock().unwrap().clone()
    }

    /// 子代理发出的请求。
    pub fn delegated(&self) -> Vec<Value> {
        let mut requests = self.requests();
        requests.retain(from_subagent);
        requests
    }
}

pub fn from_subagent(body: &Value) -> bool {
    system(body).contains("<role>")
}

pub fn system(body: &Value) -> &str {
    let first = &body["messages"][0];
    first["content"].as_str().unwrap_or_default()
}

/// 系统提示词之后的各条，角色和文字。
pub fn said(body: &Value) -> Vec<(String, String)> {
    let messages = body["messages"].as_array().unwrap().iter().skip(1);
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    messages
        .map(|message| (text(&message["role"]), text(&message["content"])))
        .collect()
}

/// 主会话说一句，等这一轮结束。
pub async fn turn(host: &mut PreparedHost, text: &str) {
    let turn = host.agent.run_turn(text, CancellationToken::new(), |_| {});
    let result = turn.await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
}

pub async fn all_done(host: &PreparedHost) {
    while host.subagents.running() > 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}
