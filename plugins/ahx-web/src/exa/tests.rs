use super::*;
use crate::test_support::answer;
use std::net::TcpListener;

async fn search(address: &str, sites: &Sites) -> Result<Vec<Hit>, String> {
    let driver = Driver::new().unwrap();
    Exa::at(address).search(&driver, "rust 1.95", sites).await
}

fn hit(title: &str, url: &str, date: Option<&str>, excerpt: &str) -> Hit {
    Hit {
        title: title.into(),
        url: url.into(),
        date: date.map(str::to_owned),
        excerpt: excerpt.into(),
    }
}

#[tokio::test]
async fn one_request_brings_back_the_pages_and_their_passages() {
    let results = json!({"results": [
        {"title": "Rust\n 1.95", "url": "https://a.example/195", "publishedDate": "2026-11-19T00:00:00.000Z",
            "highlights": ["It is out.\n\n...\n\n- faster\n"], "id": "x", "author": null},
        {"title": null, "url": "https://b.example/", "highlights": [" one ", "two"]},
        {"title": "No address", "highlights": ["lost"]},
        {"title": "Bare", "url": "https://c.example/", "publishedDate": "2026"},
    ], "costDollars": {"total": 0.007}});
    let (address, posted) = answer(vec![("200 OK", results)]);
    let hits = search(&address, &Sites::default()).await.unwrap();
    assert_eq!(
        hits,
        [
            hit(
                "Rust 1.95",
                "https://a.example/195",
                Some("2026-11-19"),
                "It is out.\n\n...\n\n- faster"
            ),
            hit(
                "https://b.example/",
                "https://b.example/",
                None,
                "one\n\n...\n\ntwo"
            ),
            hit("Bare", "https://c.example/", None, ""),
        ]
    );

    let posted = posted.lock().unwrap();
    assert!(posted[0].head.starts_with("post /search http/1.1\n"));
    assert!(posted[0].head.contains("\nx-api-key: secret"));
    assert_eq!(
        posted[0].body,
        json!({
            "query": "rust 1.95", "type": "auto", "numResults": 5,
            "contents": {"highlights": {"maxCharacters": 1000}},
        })
    );
}

#[tokio::test]
async fn sites_are_passed_on() {
    let (address, posted) = answer(vec![("200 OK", json!({"results": []}))]);
    let sites = Sites {
        allowed: vec!["docs.rs/serde".into()],
        blocked: vec!["x.example".into(), "y.example".into()],
    };
    assert_eq!(search(&address, &sites).await, Ok(Vec::new()));
    let body = &posted.lock().unwrap()[0].body;
    assert_eq!(body["includeDomains"], json!(["docs.rs/serde"]));
    assert_eq!(body["excludeDomains"], json!(["x.example", "y.example"]));
}

/// 一时出错的再问，最多两次；请求本身有错的马上告诉模型。
#[tokio::test]
async fn only_a_passing_failure_is_asked_again() {
    let found = || ("200 OK", json!({"results": []}));
    let busy = || ("503 Service Unavailable", json!(null));
    let many = || ("429 Too Many Requests", json!({"error": "Slow down"}));
    let dropped = || ("", json!(null));
    let refused = json!({"error": "Invalid API key", "tag": "INVALID_API_KEY"});
    for (replies, times, expected) in [
        (vec![busy(), many(), found()], 3, Ok(Vec::new())),
        (vec![dropped(), found()], 2, Ok(Vec::new())),
        (
            vec![busy(), many(), busy(), found()],
            3,
            Err("HTTP 503 Service Unavailable"),
        ),
        (
            vec![("401 Unauthorized", refused), found()],
            1,
            Err("HTTP 401 Unauthorized: Invalid API key"),
        ),
    ] {
        let (address, posted) = answer(replies);
        let result = search(&address, &Sites::default()).await;
        assert_eq!(result, expected.map_err(str::to_owned));
        let posted = posted.lock().unwrap();
        assert_eq!(posted.len(), times);
        assert!(posted.iter().all(|post| post.body == posted[0].body));
    }
}

#[tokio::test]
async fn what_went_wrong_is_said() {
    // 没有人在听。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = format!("http://{}/search", listener.local_addr().unwrap());
    drop(listener);
    let error = search(&nobody, &Sites::default()).await.unwrap_err();
    assert!(error.contains("Connection refused"), "{error}");

    let (address, posted) = answer(Vec::new());
    let driver = Driver::new().unwrap();
    for blank in [None, Some(" ".to_owned())] {
        let exa = Exa {
            address: Url::parse(&address).unwrap(),
            ..Exa::new(blank)
        };
        assert!(!exa.has_key());
        let error = exa.search(&driver, "x", &Sites::default()).await;
        assert!(error.unwrap_err().starts_with("EXA_API_KEY is not set. "));
    }
    assert!(posted.lock().unwrap().is_empty(), "没有密钥就不发请求");
    assert_eq!(
        read(b"<html>").unwrap_err(),
        "The answer could not be read: expected value at line 1 column 1"
    );
}
