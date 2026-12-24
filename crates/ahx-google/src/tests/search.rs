//! 自带的联网搜索。

use super::*;
use ahx_core::StreamDelta;
use ahx_search::{Domains, Found, Hit, Search};

/// 正文分两段来；依据的网页在后面的几段里，会重复。
fn chunks() -> Vec<Value> {
    let web = |title: &str, uri: &str| json!({"web":{"title":title, "uri":uri}});
    let first = [web("rust-lang.org", "https://redirect.example/1")];
    let all = [
        web("rust-lang.org", "https://redirect.example/1"),
        web("docs.rs", "https://redirect.example/2"),
        json!({"retrievedContext":{"uri":"gs://elsewhere"}}),
    ];
    let chunk = |text: &str, sources: Value| {
        json!({"candidates":[{"content":{"role":"model", "parts":[{"text":text}]},
            "groundingMetadata":{"webSearchQueries":["rust 1.95"], "groundingChunks":sources}}]})
    };
    let mut last = chunk(" is out.", json!(all));
    last["candidates"][0]["finishReason"] = json!("STOP");
    last["usageMetadata"] =
        json!({"promptTokenCount":900, "candidatesTokenCount":40, "totalTokenCount":940});
    vec![chunk("Rust 1.95", json!(first)), last]
}

#[tokio::test]
async fn a_search_gives_the_words_and_the_pages() {
    let events = chunks();
    let streamed: String = events
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect();
    let mut whole = events[1].clone();
    whole["candidates"][0]["content"]["parts"][0]["text"] = json!("Rust 1.95 is out.");

    for (stream, content_type, body) in [
        (true, "text/event-stream", streamed),
        (false, "application/json", whole.to_string()),
    ] {
        let headers = [("content-type", content_type)];
        let (url, captured) = serve(200, &headers, body.into_bytes());
        let mut config = config(url);
        config.stream = stream;
        let adapter = Google::new(config).unwrap();
        let messages = [Message::User(UserMessage {
            content: "look it up".into(),
        })];
        let mut used = None;
        let ask = request(&messages, &[]);
        let found = adapter
            .search(ask.clone(), &Domains::default(), &mut |delta| {
                if let StreamDelta::Usage(usage) = delta {
                    used = Some(usage);
                }
            })
            .await;

        // 除了多出来的工具，和平常的请求一样。
        let mut expected = adapter.body(&ask).unwrap();
        expected["tools"] = json!([{"google_search":{}}]);
        assert_eq!(captured.recv().unwrap().body, expected);

        let Found { reply, hits } = found.unwrap();
        assert_eq!(reply.text(), "Rust 1.95 is out.");
        assert_eq!(reply.usage.total_tokens, 940);
        assert_eq!(used, Some(reply.usage));
        let hit = |title: &str, url: &str| Hit {
            title: title.into(),
            url: url.into(),
        };
        assert_eq!(
            hits,
            [
                hit("rust-lang.org", "https://redirect.example/1"),
                hit("docs.rs", "https://redirect.example/2")
            ]
        );
    }
}
