//! 联网搜索接到宿主上之后：各协议用自带的搜索发出什么，问的是哪个模型，花费记在哪里。

use ahx_host::{
    CancellationToken, PreparedHost, StartupOptions, TrustDecider, TrustDecision, TrustPrompt,
    TurnEndReason, async_trait, prepare,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};
use tempfile::TempDir;

/// 一个网关，四种协议。会话先调用工具，看到结果后答 `done`；带着自带搜索的请求答搜到的一页。
struct Gateway {
    root: String,
    home: TempDir,
    /// 路径和请求体，按先后。
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

/// 平常的请求第一次该调用哪个工具。
type Script = fn(&Value) -> (&'static str, Value);

enum Answer {
    Call(&'static str, Value),
    Say(&'static str),
    Found,
}

impl Gateway {
    /// `refusals` 是开头几次搜索各回什么状态码。
    fn start(call: Script, refusals: &'static [u16]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&requests);
        let mut refusals = refusals.iter().copied();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                serve(stream, call, &mut refusals, &received);
            }
        });
        Self {
            root,
            home: tempfile::tempdir().unwrap(),
            requests,
        }
    }

    async fn open(&self, model: &str, extra: Value) -> PreparedHost {
        let model_of = |id: &str, api: &str| json!({"model":id, "api":api, "stream":false});
        let mut settings = json!({
            "defaultModel":model, "autoName":{"enabled":false},
            "defaultTools":["+web_search", "+web_fetch", "+agent"],
            "providers":{"gateway":{"apiKey":"x", "baseUrl":format!("{}/v1", self.root), "models":{
                "chat":model_of("chat-id", "openai-completions"),
                "sol":model_of("sol-id", "openai-responses"),
                "opus":model_of("opus-id", "anthropic-messages"),
                "neon":model_of("neon-id", "google-generative-ai"),
            }}}
        });
        let fields = extra.as_object().unwrap().clone();
        settings.as_object_mut().unwrap().extend(fields);
        let path = |name: &str| self.home.path().join(name);
        fs::write(path("settings.json"), settings.to_string()).unwrap();
        fs::create_dir_all(path("work")).unwrap();
        let options = StartupOptions {
            home: Some(path("home")),
            config_path: Some(path("settings.json")),
            workspace: Some(path("work")),
            session_dir: Some(path("sessions")),
            no_context_files: true,
            no_skills: true,
            interactive: true,
            ..StartupOptions::default()
        };
        prepare(options, &mut NoTrust).await.unwrap().unwrap()
    }

    fn take(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

struct NoTrust;

#[async_trait]
impl TrustDecider for NoTrust {
    async fn decide(&mut self, _: TrustPrompt) -> anyhow::Result<TrustDecision> {
        panic!("没有要信任的项目文件")
    }
}

fn serve(
    mut stream: TcpStream,
    call: Script,
    refusals: &mut impl Iterator<Item = u16>,
    received: &Mutex<Vec<(String, Value)>>,
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        head.push(line.to_ascii_lowercase());
    }
    let length = head
        .iter()
        .find_map(|line| line.strip_prefix("content-length:"));
    let mut body = vec![0; length.unwrap().trim().parse().unwrap()];
    reader.read_exact(&mut body).unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    let path = head[0].split(' ').nth(1).unwrap().to_owned();

    let answer = if own_search(&body).is_some() {
        Answer::Found
    } else if result(&body).is_some() {
        Answer::Say("done")
    } else {
        let (name, input) = call(&body);
        Answer::Call(name, input)
    };
    let refused = match answer {
        Answer::Found => refusals.next(),
        _ => None,
    };
    let (status, reply) = match refused {
        Some(status) => (status, json!({"error":{"message":"not now"}})),
        None => (200, write_reply(&path, answer)),
    };
    received.lock().unwrap().push((path, body));
    let reply = reply.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

/// 带着的自带搜索；平常的请求没有，会话自己的工具不算。
fn own_search(body: &Value) -> Option<&Value> {
    let kind = |tool: &Value| tool["type"].as_str().unwrap_or_default().to_owned();
    let mut tools = body["tools"].as_array()?.iter();
    tools.find(|tool| kind(tool).starts_with("web_search") || tool["google_search"].is_object())
}

/// 最后一条是工具结果时，它的文字。
fn result(body: &Value) -> Option<String> {
    let last = |key: &str| body[key].as_array()?.last().cloned();
    let last = ["messages", "input", "contents"]
        .into_iter()
        .find_map(last)?;
    let texts = [
        // Chat Completions、Responses、Anthropic、Gemini。
        last["tool_call_id"].is_string().then(|| &last["content"]),
        Some(&last["output"]),
        Some(&last["content"][0]["content"]),
        Some(&last["parts"][0]["functionResponse"]["response"]["output"]),
        Some(&last["parts"][0]["functionResponse"]["response"]["error"]),
    ];
    let mut texts = texts.into_iter().flatten().filter_map(Value::as_str);
    texts.next().map(str::to_owned)
}

const PAGE: (&str, &str) = ("Rust 1.95", "https://a.example/195");

/// 每次回复都是用了 12 个 token。
fn write_reply(path: &str, answer: Answer) -> Value {
    let (title, url) = PAGE;
    if path == "/v1/chat/completions" {
        let (message, reason) = match answer {
            Answer::Call(name, input) => {
                let call = json!({"id":"call_1", "type":"function", "function":{"name":name, "arguments":input.to_string()}});
                (json!({"content":null, "tool_calls":[call]}), "tool_calls")
            }
            Answer::Say(text) => (json!({"content":text}), "stop"),
            Answer::Found => panic!("Chat Completions 没有自带搜索"),
        };
        let usage = json!({"prompt_tokens":10, "completion_tokens":2, "total_tokens":12});
        json!({"choices":[{"index":0, "message":message, "finish_reason":reason}], "usage":usage})
    } else if path == "/v1/messages?beta=true" {
        let (content, reason) = match answer {
            Answer::Call(name, input) => {
                let call = json!({"type":"tool_use", "id":"toolu_1", "name":name, "input":input});
                (json!([call]), "tool_use")
            }
            Answer::Say(text) => (json!([{"type":"text", "text":text}]), "end_turn"),
            Answer::Found => {
                let page = json!({"type":"web_search_result", "title":title, "url":url, "encrypted_content":"x"});
                let blocks = json!([
                    {"type":"server_tool_use", "id":"srvtoolu_1", "name":"web_search", "input":{"query":"x"}},
                    {"type":"web_search_tool_result", "tool_use_id":"srvtoolu_1", "content":[page]},
                    {"type":"text", "text":"It is out."}
                ]);
                (blocks, "end_turn")
            }
        };
        let usage = json!({"input_tokens":10, "output_tokens":2});
        json!({"type":"message", "role":"assistant", "content":content, "stop_reason":reason, "usage":usage})
    } else if path == "/v1/responses" {
        let says = |text: &str, sources: Value| json!({"id":"msg_1", "type":"message", "status":"completed", "content":[{"type":"output_text", "text":text, "annotations":sources}]});
        let output = match answer {
            Answer::Call(name, input) => {
                json!([{"id":"fc_1", "type":"function_call", "status":"completed", "call_id":"call_1", "name":name, "arguments":input.to_string()}])
            }
            Answer::Say(text) => json!([says(text, json!([]))]),
            Answer::Found => json!([
                {"id":"ws_1", "type":"web_search_call", "status":"completed", "action":{"type":"search", "query":"x"}},
                says("It is out.", json!([{"type":"url_citation", "title":title, "url":url, "start_index":0, "end_index":2}]))
            ]),
        };
        let usage = json!({"input_tokens":10, "output_tokens":2, "total_tokens":12});
        json!({"status":"completed", "output":output, "usage":usage})
    } else {
        assert_eq!(path, "/v1/models/neon-id:generatecontent");
        let mut found = Value::Null;
        let part = match answer {
            Answer::Call(name, input) => json!({"functionCall":{"name":name, "args":input}}),
            Answer::Say(text) => json!({ "text":text }),
            Answer::Found => {
                found = json!({"groundingChunks":[{"web":{"title":title, "uri":url}}]});
                json!({"text":"It is out."})
            }
        };
        json!({
            "candidates":[{"index":0, "content":{"role":"model", "parts":[part]}, "finishReason":"STOP", "groundingMetadata":found}],
            "usageMetadata":{"promptTokenCount":10, "candidatesTokenCount":2, "totalTokenCount":12}
        })
    }
}

fn search(_: &Value) -> (&'static str, Value) {
    let input = json!({"query":"rust 1.95", "allowed_domains":["docs.rs"]});
    ("web_search", input)
}

const FOUND: &str = "Search results for \"rust 1.95\"\n\nIt is out.\n\nPages:\n- [Rust 1.95](https://a.example/195)";

/// 会话文件里，每条工具结果另发的请求：哪个模型，用了多少。
fn asked(host: &PreparedHost) -> Vec<(String, u64)> {
    let text = fs::read_to_string(host.session_log.path().unwrap()).unwrap();
    let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
    let results = lines.filter(|line: &Value| line["message"]["role"] == "toolResult");
    let asked = results.flat_map(|line| line["message"]["asked"].as_array().cloned());
    let one = |reply: Value| {
        let model = reply["model"].as_str().unwrap().to_owned();
        (model, reply["usage"]["totalTokens"].as_u64().unwrap())
    };
    asked.flatten().map(one).collect()
}

const SAID: &str = "anything new?";

/// 说一句，等这一轮结束；返回这一轮的合计用量。
async fn turn(host: &mut PreparedHost) -> u64 {
    let turn = host.agent.run_turn(SAID, CancellationToken::new(), |_| {});
    let turn = turn.await;
    assert_eq!(turn.end_reason, TurnEndReason::Completed);
    assert_eq!(turn.response, "done");
    turn.usage.total_tokens
}

/// 会话用哪个模型，就由它的接口去搜；花费记在这次调用上，也算进这一轮。
#[tokio::test]
async fn each_protocol_searches_with_its_own_tool() {
    let gateway = Gateway::start(search, &[]);
    for (model, tool) in [
        (
            "opus",
            json!({"type":"web_search_20250305", "name":"web_search", "max_uses":8, "allowed_domains":["docs.rs"]}),
        ),
        (
            "sol",
            json!({"type":"web_search", "filters":{"allowed_domains":["docs.rs"]}}),
        ),
        ("neon", json!({"google_search":{}})),
    ] {
        let mut host = gateway.open(model, json!({})).await;
        assert!(host.file_warnings.is_empty());
        assert_eq!(turn(&mut host).await, 36, "两次平常的请求，加上搜索的一次");
        assert_eq!(asked(&host), [(format!("{model}-id"), 12)]);

        let requests = gateway.take();
        let [(path, first), (searched, body), (_, last)] = requests.as_slice() else {
            panic!("{requests:#?}");
        };
        assert_eq!(searched, path, "同一个模型，同一个地址");
        assert!(own_search(first).is_none());
        assert_eq!(body["tools"], json!([tool]), "会话的工具不带过去");
        assert!(first.to_string().contains(SAID));
        assert!(!body.to_string().contains(SAID), "说过的话也不带");
        assert_eq!(result(last).unwrap(), FOUND);
    }
}

/// 没有自带搜索的协议要指定一个有的；花费记在那个模型名下。
#[tokio::test]
async fn web_model_does_the_looking() {
    let gateway = Gateway::start(search, &[]);
    let mut host = gateway.open("chat", json!({})).await;
    assert_eq!(turn(&mut host).await, 24);
    assert!(asked(&host).is_empty());
    let requests = gateway.take();
    assert_eq!(requests.len(), 2, "没有自带搜索，不用发请求去试");
    let refused = result(&requests[1].1).unwrap();
    assert!(
        refused.starts_with("Search failed: ")
            && refused.contains("openai-completions")
            && refused.contains("\"webModel\""),
        "{refused}"
    );

    for name in ["sol", "gateway/sol"] {
        let mut host = gateway.open("chat", json!({"webModel":name})).await;
        assert!(host.file_warnings.is_empty());
        assert_eq!(turn(&mut host).await, 36);
        assert_eq!(asked(&host), [("sol-id".to_owned(), 12)]);
        let paths: Vec<_> = gateway.take().into_iter().map(|(path, _)| path).collect();
        assert_eq!(
            paths,
            [
                "/v1/chat/completions",
                "/v1/responses",
                "/v1/chat/completions"
            ]
        );
    }
}

/// 设置写错时启动就说，不等用到才发现；没有打开联网的工具时不说。
#[tokio::test]
async fn a_web_model_that_cannot_work_is_pointed_out() {
    let gateway = Gateway::start(search, &[]);
    for (name, reason) in [("nope", "没有叫 nope 的模型"), ("chat", "没有自带搜索")] {
        let host = gateway.open("sol", json!({"webModel":name})).await;
        let [warning] = host.file_warnings.as_slice() else {
            panic!("{:?}", host.file_warnings);
        };
        assert!(
            warning.starts_with("webModel：") && warning.contains(reason),
            "{warning}"
        );

        let off = json!({"webModel":name, "defaultTools":["+agent"]});
        assert!(gateway.open("sol", off).await.file_warnings.is_empty());
    }

    // 没有那个模型时，仍然用会话的。
    let mut host = gateway.open("sol", json!({"webModel":"nope"})).await;
    turn(&mut host).await;
    assert_eq!(asked(&host), [("sol-id".to_owned(), 12)]);
}

/// 服务端一时出错的隔两秒再搜一次；请求本身有错的马上告诉模型。
#[tokio::test]
async fn a_passing_failure_is_searched_again() {
    let gateway = Gateway::start(search, &[503, 400]);
    let mut host = gateway.open("sol", json!({})).await;
    turn(&mut host).await;
    // 第一次 503，再搜时 400。
    let requests = gateway.take();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[1], requests[2], "原样再搜");
    let failed = result(&requests[3].1).unwrap();
    assert!(
        failed.starts_with("Search failed: ") && failed.contains("400"),
        "{failed}"
    );
    assert!(asked(&host).is_empty());
}

/// 子代理用自己的模型去搜，花费记在它的会话里。
#[tokio::test]
async fn a_subagent_searches_with_its_own_model() {
    let gateway = Gateway::start(
        |body| match body.to_string().contains("<role>") {
            true => search(body),
            false => {
                let input = json!({"description":"look", "prompt":"look it up", "subagent_type":"explore", "model":"opus", "run_in_background":false});
                ("agent", input)
            }
        },
        &[],
    );
    let mut host = gateway.open("chat", json!({})).await;
    turn(&mut host).await;
    assert!(asked(&host).is_empty());
    let paths: Vec<_> = gateway.take().into_iter().map(|(path, _)| path).collect();
    let (own, theirs) = ("/v1/chat/completions", "/v1/messages?beta=true");
    assert_eq!(paths, [own, theirs, theirs, theirs, own]);

    let folder = host.session_log.path().unwrap().with_extension("agents");
    let file = fs::read_dir(folder).unwrap().next().unwrap().unwrap();
    let text = fs::read_to_string(file.path()).unwrap();
    assert!(text.contains("\"asked\":[{"), "{text}");
}
