use super::*;
use crate::{
    config::{Overrides, Settings},
    models::Tuning,
};
use ahx_core::{AdapterIdentity, SessionId};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::Mutex,
    thread,
};

/// 收到的请求：路径和请求体。
type Requests = Arc<Mutex<Vec<(String, Value)>>>;

/// 一个网关：先按先后回这些状态码，之后都照协议答 `It is out.`。
fn gateway(refusals: Vec<u16>) -> (String, Requests) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Requests::default();
    let received = Arc::clone(&requests);
    thread::spawn(move || {
        let mut refusals = refusals.into_iter();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let lines = reader.by_ref().lines().map_while(Result::ok);
            let head: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
            let path = head[0].split(' ').nth(1).unwrap().to_owned();
            let length = head.iter().find_map(|line| {
                let (name, value) = line.split_once(": ")?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.parse().unwrap())
            });
            let mut body = vec![0; length.unwrap()];
            reader.read_exact(&mut body).unwrap();

            let status = refusals.next().unwrap_or(200);
            let reply = match status {
                200 => answer(&path),
                _ => json!({"error": {"message": "not now"}}),
            };
            let body = serde_json::from_slice(&body).unwrap();
            received.lock().unwrap().push((path, body));
            let reply = reply.to_string();
            let length = reply.len();
            write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{reply}").unwrap();
        }
    });
    (address, requests)
}

fn answer(path: &str) -> Value {
    let text = "It is out.";
    match path {
        "/v1/responses" => {
            let part = json!({"type": "output_text", "text": text, "annotations": []});
            json!({"status": "completed", "output": [
                {"id": "msg_1", "type": "message", "status": "completed", "content": [part]}
            ]})
        }
        _ => json!({"choices": [
            {"index": 0, "message": {"content": text}, "finish_reason": "stop"}
        ]}),
    }
}

/// `chat` 和 `sol` 是同一个 ID 的两种配法；`old` 的协议不支持。
fn librarian(address: &str, web_model: Option<&str>) -> Librarian {
    let model = |id: &str, api: &str| json!({"model": id, "api": api, "stream": false});
    let settings = json!({
        "defaultModel": "chat", "webModel": web_model,
        "providers": {"p": {"apiKey": "x", "baseUrl": address, "models": {
            "chat": model("same", "openai-completions"),
            "sol": model("same", "openai-responses"),
            "haiku": model("haiku-id", "openai-completions"),
            "old": model("old-id", "openai-codex-responses"),
        }}},
    });
    let settings: Settings = serde_json::from_value(settings).unwrap();
    let config = settings.resolve(Overrides::default()).unwrap();
    let catalog = Catalog::new(settings, Tuning::default());
    Librarian::new(Arc::new(catalog), Arc::new(config))
}

/// 用 `api` 这种配法的模型在用工具。
async fn ask(librarian: &Librarian, api: &str) -> Result<String, String> {
    let mut context = ToolContext::new(SessionId::now_v7(), "/".into());
    context.model = AdapterIdentity {
        provider: Some("p".into()),
        api: Some(api.into()),
        model: Some("same".into()),
    };
    let question = Question {
        system: "You read a web page.",
        message: "Is it out?".into(),
    };
    librarian.ask(question, &context).await
}

/// 谁在用工具就问谁，设置里指定了的问指定的那个。
#[tokio::test]
async fn the_model_in_use_reads_unless_another_is_chosen() {
    let (address, requests) = gateway(Vec::new());
    let (chat, sol) = ("openai-completions", "openai-responses");
    for (web_model, using, path, id) in [
        (None, chat, "/v1/chat/completions", "same"),
        (None, sol, "/v1/responses", "same"),
        (Some("haiku"), sol, "/v1/chat/completions", "haiku-id"),
        (Some("p/haiku"), chat, "/v1/chat/completions", "haiku-id"),
    ] {
        let librarian = librarian(&address, web_model);
        assert_eq!(librarian.problem(), None);
        assert_eq!(ask(&librarian, using).await.unwrap(), "It is out.");
        let (asked, body) = requests.lock().unwrap().pop().unwrap();
        assert_eq!((asked.as_str(), &body["model"]), (path, &json!(id)));
    }
}

/// 写错的启动时就说；找不到的照样能读，用会话的模型。
#[tokio::test]
async fn a_chosen_model_that_cannot_work_is_pointed_out() {
    let (address, requests) = gateway(Vec::new());
    let missing = librarian(&address, Some("nope"));
    let problem = missing.problem().unwrap();
    assert!(
        problem.starts_with("webModel：没有叫 nope 的模型"),
        "{problem}"
    );
    ask(&missing, "openai-responses").await.unwrap();
    assert_eq!(requests.lock().unwrap()[0].0, "/v1/responses");

    let unusable = librarian(&address, Some("old"));
    let problem = unusable.problem().unwrap();
    assert!(problem.starts_with("webModel：old 用不了："), "{problem}");
}

/// 服务端一时出错的隔两秒再问一次；请求本身有错的马上说。
#[tokio::test]
async fn a_passing_failure_is_asked_again() {
    let (address, requests) = gateway(vec![503, 400]);
    let librarian = librarian(&address, None);
    let error = ask(&librarian, "openai-completions").await.unwrap_err();
    assert!(
        error.contains("400") && error.contains("not now"),
        "{error}"
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1], "原样再问");
}
