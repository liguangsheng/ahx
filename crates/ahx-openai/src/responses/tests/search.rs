//! 自带的联网搜索。

use super::*;
use ahx_core::StreamDelta;
use ahx_search::{Domains, Found, Hit, Search};

struct Searched {
    found: Found,
    used: Option<Usage>,
    tools: Value,
}

async fn searched(stream: bool, body: String, domains: &Domains) -> Searched {
    let content_type = match stream {
        true => "text/event-stream",
        false => "application/json",
    };
    let headers = [("content-type", content_type)];
    let (url, captured) = serve(200, &headers, body.into_bytes());
    let mut config = config(url);
    config.stream = stream;
    let adapter = OpenAiResponses::new(config).unwrap();
    let messages = [Message::User(UserMessage {
        content: "look it up".into(),
    })];
    let mut used = None;
    let found = adapter
        .search(request(&messages, &[]), domains, &mut |delta| {
            if let StreamDelta::Usage(usage) = delta {
                used = Some(usage);
            }
        })
        .await;
    let mut sent = captured.recv().unwrap().body;
    let tools = sent.as_object_mut().unwrap().remove("tools");
    // 除了多出来的工具，和平常的请求一样。
    assert_eq!(sent, adapter.body(&request(&messages, &[])).unwrap());
    Searched {
        found: found.unwrap(),
        used,
        tools: tools.unwrap(),
    }
}

/// 搜了一次、打开了一页，再回答；同一页引用了两次。
fn output() -> Vec<Value> {
    let cited = |title: &str, url: &str| json!({"type":"url_citation", "start_index":0, "end_index":4, "title":title, "url":url});
    let annotations = [
        cited("Rust 1.95", "https://a.example/1"),
        cited("Other", "https://b.example/2"),
        cited("Rust 1.95", "https://a.example/1"),
    ];
    vec![
        json!({"type":"web_search_call", "id":"ws_1", "status":"completed",
            "action":{"type":"search", "queries":["rust 1.95"]}}),
        json!({"type":"web_search_call", "id":"ws_2", "status":"completed",
            "action":{"type":"open_page", "url":"https://a.example/1"}}),
        json!({"type":"message", "id":"msg_1", "role":"assistant", "status":"completed",
            "content":[{"type":"output_text", "text":"Rust 1.95 is out.", "annotations":annotations}]}),
    ]
}

fn whole() -> Value {
    let usage = json!({"input_tokens":900, "output_tokens":40, "total_tokens":940});
    json!({"status":"completed", "output":output(), "usage":usage})
}

fn streamed() -> String {
    let mut events = Vec::new();
    for (index, item) in output().iter().enumerate() {
        let mut started = item.clone();
        if item["type"] == "message" {
            started["content"] = json!([]);
        }
        let event = |kind: &str, item: &Value| json!({"type":format!("response.output_item.{kind}"), "output_index":index, "item":item});
        events.push(event("added", &started));
        events.push(json!({"type":"response.web_search_call.searching", "output_index":index}));
        events.push(event("done", item));
    }
    events.push(json!({"type":"response.completed", "response":whole()}));
    let events = events.into_iter();
    events.map(|event| format!("data: {event}\n\n")).collect()
}

#[tokio::test]
async fn a_search_gives_the_words_and_the_pages() {
    for (stream, body) in [(true, streamed()), (false, whole().to_string())] {
        let searched = searched(stream, body, &Domains::default()).await;
        assert_eq!(searched.tools, json!([{"type":"web_search"}]));
        let Found { reply, hits } = searched.found;
        assert_eq!(reply.text(), "Rust 1.95 is out.");
        assert_eq!(reply.content.len(), 1, "服务端自己的来回不算内容");
        assert_eq!(reply.usage.total_tokens, 940);
        assert_eq!(searched.used, Some(reply.usage));
        let hit = |title: &str, url: &str| Hit {
            title: title.into(),
            url: url.into(),
        };
        assert_eq!(
            hits,
            [
                hit("Rust 1.95", "https://a.example/1"),
                hit("Other", "https://b.example/2")
            ]
        );
    }
}

#[tokio::test]
async fn a_search_can_be_kept_to_some_sites() {
    let names = vec!["docs.rs".to_owned(), "rust-lang.org".to_owned()];
    let only = Domains {
        allowed: names.clone(),
        ..Domains::default()
    };
    let without = Domains {
        blocked: names.clone(),
        ..Domains::default()
    };
    for (domains, filters) in [
        (only, json!({"allowed_domains":names})),
        (without, json!({"blocked_domains":names})),
    ] {
        let tools = searched(false, whole().to_string(), &domains).await.tools;
        assert_eq!(tools, json!([{"type":"web_search", "filters":filters}]));
    }
}

/// 平常的回复里也有 `annotations`，转发的网关写得不对时，回复照样要读得出来。
#[tokio::test]
async fn odd_citations_do_not_spoil_the_reply() {
    for annotations in [
        Value::Null,
        json!("none"),
        json!([null, 3, {"url":5}, {"title":"x"}]),
    ] {
        let message = json!({"type":"message", "id":"msg_1", "role":"assistant", "status":"completed",
            "content":[{"type":"output_text", "text":"Hello.", "annotations":annotations}]});
        let whole = json!({"status":"completed", "output":[message]});
        let found = searched(false, whole.to_string(), &Domains::default()).await;
        assert_eq!(found.found.reply.text(), "Hello.");
        assert!(found.found.hits.is_empty());
    }
}
