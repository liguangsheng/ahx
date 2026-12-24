//! 自带的联网搜索。

use super::*;
use ahx_search::{Domains, Found, Hit, Search};

struct Searched {
    found: Result<Found, ModelError>,
    used: Option<Usage>,
    request: Value,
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
    let adapter = Anthropic::new(config).unwrap();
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
    let mut request = captured.recv().unwrap().body;
    let tools = request.as_object_mut().unwrap().remove("tools");
    // 除了多出来的工具，和平常的请求一样。
    assert_eq!(request, adapter.body(super::request(&messages, &[])));
    Searched {
        found,
        used,
        request: tools.unwrap(),
    }
}

/// 搜索做成时服务端的内容块。
fn blocks(result: Value) -> Vec<Value> {
    vec![
        json!({"type":"text", "text":"Looking."}),
        json!({"type":"server_tool_use", "id":"srvtoolu_1", "name":"web_search", "input":{"query":"rust"}}),
        json!({"type":"web_search_tool_result", "tool_use_id":"srvtoolu_1", "content":result}),
        json!({"type":"text", "text":"Rust 1.95 is out."}),
    ]
}

fn pages() -> Value {
    let page = |title: &str, url: &str| {
        json!({"type":"web_search_result", "title":title, "url":url,
            "encrypted_content":"opaque", "page_age":"2 days ago"})
    };
    json!([
        page("Rust 1.95", "https://a.example/1"),
        page("Again", "https://a.example/1"),
        page("", "https://b.example/2"),
    ])
}

/// 流式时各块的写法：输入和正文分段来，搜到的网页一次给全。
fn streamed(blocks: &[Value]) -> String {
    let event = |value: Value| {
        format!(
            "event: {}\ndata: {value}\n\n",
            value["type"].as_str().unwrap()
        )
    };
    let usage = json!({"input_tokens":900, "output_tokens":1});
    let mut events = vec![json!({"type":"message_start", "message":{"usage":usage}})];
    for (index, block) in blocks.iter().enumerate() {
        let mut start = block.clone();
        let mut deltas = Vec::new();
        match block["type"].as_str().unwrap() {
            "text" => {
                start["text"] = json!("");
                let citation =
                    json!({"type":"web_search_result_location", "url":"https://a.example/1"});
                deltas.push(json!({"type":"citations_delta", "citation":citation}));
                deltas.push(json!({"type":"text_delta", "text":block["text"]}));
            }
            "server_tool_use" => {
                start["input"] = json!({});
                let input = block["input"].to_string();
                deltas.push(json!({"type":"input_json_delta", "partial_json":input}));
            }
            _ => {}
        }
        events.push(json!({"type":"content_block_start", "index":index, "content_block":start}));
        events.extend(
            deltas
                .into_iter()
                .map(|delta| json!({"type":"content_block_delta", "index":index, "delta":delta})),
        );
        events.push(json!({"type":"content_block_stop", "index":index}));
    }
    let usage = json!({"output_tokens":40, "server_tool_use":{"web_search_requests":1}});
    events.push(json!({"type":"message_delta", "delta":{"stop_reason":"end_turn"}, "usage":usage}));
    events.push(json!({"type":"message_stop"}));
    events.into_iter().map(event).collect()
}

fn whole(blocks: &[Value]) -> String {
    let usage = json!({"input_tokens":900, "output_tokens":40});
    json!({"type":"message", "content":blocks, "stop_reason":"end_turn", "usage":usage}).to_string()
}

#[tokio::test]
async fn a_search_gives_the_words_and_the_pages() {
    let blocks = blocks(pages());
    for (stream, body) in [(true, streamed(&blocks)), (false, whole(&blocks))] {
        let searched = searched(stream, body, &Domains::default()).await;
        assert_eq!(
            searched.request,
            json!([{"type":"web_search_20250305", "name":"web_search", "max_uses":8}])
        );
        let found = searched.found.unwrap();
        assert_eq!(found.reply.text(), "Looking.\n\nRust 1.95 is out.");
        assert_eq!(found.reply.content.len(), 2, "服务端自己的来回不算内容");
        assert_eq!(found.reply.usage.total_tokens, 940);
        assert_eq!(searched.used, Some(found.reply.usage));
        let hit = |title: &str, url: &str| Hit {
            title: title.into(),
            url: url.into(),
        };
        assert_eq!(
            found.hits,
            [
                hit("Rust 1.95", "https://a.example/1"),
                hit("https://b.example/2", "https://b.example/2")
            ]
        );
    }
}

#[tokio::test]
async fn a_search_can_be_kept_to_some_sites() {
    let list = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    let only = Domains {
        allowed: list(&["docs.rs", "rust-lang.org"]),
        ..Domains::default()
    };
    let without = Domains {
        blocked: list(&["example.com"]),
        ..Domains::default()
    };
    for (domains, key, names) in [
        (
            &only,
            "allowed_domains",
            json!(["docs.rs", "rust-lang.org"]),
        ),
        (&without, "blocked_domains", json!(["example.com"])),
    ] {
        let tool = searched(false, whole(&blocks(pages())), domains)
            .await
            .request;
        assert_eq!(tool[0][key], names);
        assert_eq!(tool[0].as_object().unwrap().len(), 4, "{tool}");
    }
}

/// 搜索没有做成时回复照样是正常结束，错误写在结果里。
#[tokio::test]
async fn a_search_that_failed_says_why() {
    let failed = |code| json!({"type":"web_search_tool_result_error", "error_code":code});
    for (code, retries) in [
        ("unavailable", true),
        ("too_many_requests", true),
        ("query_too_long", false),
    ] {
        let blocks = blocks(failed(code));
        for (stream, body) in [(true, streamed(&blocks)), (false, whole(&blocks))] {
            let found = searched(stream, body, &Domains::default()).await.found;
            let error = found.unwrap_err();
            assert!(
                error
                    .to_string()
                    .ends_with(&format!("web search failed: {code}"))
            );
            assert_eq!(error.retry_info().is_some(), retries, "{code}");
        }
    }

    // 前面已经搜到了，后面又搜太多次：用前面的。
    let mut blocks = blocks(pages());
    blocks.push(json!({"type":"web_search_tool_result", "content":failed("max_uses_exceeded")}));
    let found = searched(false, whole(&blocks), &Domains::default())
        .await
        .found;
    assert_eq!(found.unwrap().hits.len(), 2);
}
