use super::*;
use crate::Answer;
use ahx_core::{CancellationToken, SessionId};
use std::sync::Mutex;

/// 记下问了什么，按写好的回答；没有写时一直不答。
struct Searcher {
    asked: Mutex<Vec<(String, Domains)>>,
    answer: Option<Result<(&'static str, Vec<Hit>), &'static str>>,
}

#[async_trait]
impl Helper for Searcher {
    async fn ask(&self, question: Question<'_>, _: &ToolContext) -> Result<Answer, String> {
        assert_eq!(question.system, SYSTEM);
        let domains = question.search.unwrap().clone();
        self.asked.lock().unwrap().push((question.message, domains));
        let Some(answer) = self.answer.clone() else {
            return std::future::pending().await;
        };
        answer.map_err(str::to_owned).map(|(text, hits)| Answer {
            text: text.into(),
            hits,
        })
    }
}

type Said = Option<Result<(&'static str, Vec<Hit>), &'static str>>;

fn tool(answer: Said) -> (SearchTool, Arc<Searcher>) {
    let searcher = Arc::new(Searcher {
        asked: Mutex::default(),
        answer,
    });
    let tool = SearchTool {
        month: "December 2026".into(),
        helper: Arc::clone(&searcher) as Arc<dyn Helper>,
    };
    (tool, searcher)
}

async fn search(answer: Said, input: Value) -> (Result<ToolOutput, String>, Arc<Searcher>) {
    let (tool, searcher) = tool(answer);
    let context = ToolContext::new(SessionId::now_v7(), "/".into());
    let result = tool.execute(input, context).await;
    (result.map_err(|error| error.to_string()), searcher)
}

fn hit(title: &str, url: &str) -> Hit {
    Hit {
        title: title.into(),
        url: url.into(),
    }
}

#[tokio::test]
async fn the_answer_comes_back_with_the_pages_it_rests_on() {
    let hits = vec![
        hit("Rust 1.95", "https://blog.example/195"),
        hit("[RFC]\n Never  type", "https://rfcs.example/never"),
        hit("https://b.example/", "https://b.example/"),
    ];
    let input = json!({"query": " rust 1.95 "});
    let (output, searcher) = search(Some(Ok(("It is out.\n", hits))), input).await;
    let output = output.unwrap();
    // 标题里的方括号和换行会弄坏链接。
    assert_eq!(
        output.content,
        "Search results for \"rust 1.95\"\n\nIt is out.\n\nPages:\n\
         - [Rust 1.95](https://blog.example/195)\n\
         - [(RFC) Never type](https://rfcs.example/never)\n\
         - https://b.example/"
    );
    assert_eq!(
        output.details.unwrap()["hits"][0],
        json!({"title": "Rust 1.95", "url": "https://blog.example/195"})
    );
    let asked = searcher.asked.lock().unwrap();
    assert_eq!(asked[0].0, "Search the web for: rust 1.95");
    assert!(asked[0].1.allowed.is_empty() && asked[0].1.blocked.is_empty());
}

#[tokio::test]
async fn only_the_first_pages_are_listed() {
    let hits = (0..50).map(|n| hit("A", &format!("https://a.example/{n}")));
    let (output, _) = search(Some(Ok(("Found.", hits.collect()))), json!({"query": "x"})).await;
    let output = output.unwrap();
    assert!(output.content.ends_with("\n- [A](https://a.example/19)"));
    let listed = &output.details.unwrap()["hits"];
    assert_eq!(listed.as_array().unwrap().len(), 20);
}

/// 有的接口不能按网站过滤，所以话里也说一遍。
#[tokio::test]
async fn sites_are_passed_on_and_said_as_well() {
    for (key, said) in [
        ("allowed_domains", "Use only pages from"),
        ("blocked_domains", "Do not use pages from"),
    ] {
        let input = json!({"query": "x", key: ["https://Docs.rs/", "b.example/api"]});
        let (output, searcher) = search(Some(Ok(("Found.", Vec::new()))), input).await;
        assert_eq!(
            output.unwrap().content,
            "Search results for \"x\"\n\nFound.\n\nNo pages were listed."
        );
        let asked = searcher.asked.lock().unwrap();
        let (message, domains) = &asked[0];
        assert_eq!(
            *message,
            format!("Search the web for: x\n\n{said}: docs.rs, b.example/api")
        );
        let (given, other) = match key {
            "allowed_domains" => (&domains.allowed, &domains.blocked),
            _ => (&domains.blocked, &domains.allowed),
        };
        assert_eq!(*given, ["docs.rs", "b.example/api"]);
        assert!(other.is_empty());
    }
}

#[tokio::test]
async fn what_cannot_be_searched_is_said_before_asking() {
    let both =
        json!({"query": "x", "allowed_domains": ["a.example"], "blocked_domains": "b.example"});
    for (input, reason) in [
        (json!({}), "query is required"),
        (json!({"query": " \n"}), "query is required"),
        (both, "Give allowed_domains or blocked_domains, not both"),
    ] {
        let (output, searcher) = search(None, input).await;
        assert_eq!(output.unwrap_err(), reason);
        assert!(searcher.asked.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_search_that_fails_or_finds_nothing_says_so() {
    let input = || json!({"query": "x"});
    let (output, _) = search(Some(Err("HTTP 503: busy")), input()).await;
    assert_eq!(output.unwrap_err(), "Search failed: HTTP 503: busy");

    let (output, _) = search(Some(Ok((" \n", Vec::new()))), input()).await;
    assert_eq!(
        output.unwrap_err(),
        "The search gave no answer. Try again with other words"
    );

    // 没说话，但是列了网页，也用得上。
    let hits = vec![hit("A", "https://a.example/")];
    let (output, _) = search(Some(Ok(("", hits))), input()).await;
    assert_eq!(
        output.unwrap().content,
        "Search results for \"x\"\n\nPages:\n- [A](https://a.example/)"
    );
}

#[tokio::test]
async fn stopping_does_not_wait_for_the_search() {
    let (tool, searcher) = tool(None);
    let stop = CancellationToken::new();
    let context = ToolContext::with_cancellation(SessionId::now_v7(), "/".into(), stop.clone());
    let (result, ()) = tokio::join!(tool.execute(json!({"query": "x"}), context), async {
        while searcher.asked.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        stop.cancel();
    });
    assert_eq!(result.unwrap_err().to_string(), "Cancelled");
}

/// 模型以为的“现在”常常是一两年前，说明里写着今天的年月。
#[test]
fn the_description_says_what_month_it_is() {
    let (tool, _) = tool(None);
    let description = tool.definition().description;
    assert!(
        description.contains("It is December 2026 now."),
        "{description}"
    );
}

#[test]
fn sites_are_written_the_way_the_interfaces_take_them() {
    let given = json!([
        "https://Docs.rs/serde/",
        " rust-lang.org ",
        "http://a.example",
        "",
        3
    ]);
    assert_eq!(
        sites(&given),
        ["docs.rs/serde", "rust-lang.org", "a.example"]
    );
    assert_eq!(sites(&json!("Docs.rs")), ["docs.rs"]);
    assert!(sites(&Value::Null).is_empty());
}
