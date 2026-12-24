use super::*;
use ahx_view::Output;
use serde_json::json;

/// 标题一行的字，和写在后面的结果。
fn heading(record: &Record) -> (String, Option<(Role, String)>) {
    let row = &record.rows[0];
    assert!(!row.wraps, "标题只占一行");
    let words: Vec<_> = row.text.iter().map(|part| part.text.as_str()).collect();
    let result = record.result.clone().map(|part| (part.role, part.text));
    (words.join(" "), result)
}

fn body(record: &Record) -> Vec<(Role, &str)> {
    let rows = record.rows[1..].iter();
    rows.map(|row| (row.text[0].role, row.text[0].text.as_str()))
        .collect()
}

#[test]
fn a_search_shows_what_was_looked_for_and_how_many_pages_came_back() {
    let arguments = json!({"query": " rust 1.95 "});
    let call = |details: &Value, failed: bool, expanded: bool| {
        search(&Call {
            arguments: &arguments,
            output: Some(Output {
                text: "Search failed: HTTP 503: busy\nmore",
                details,
            }),
            failed,
            expanded,
        })
        .unwrap()
    };
    let running = search(&Call {
        arguments: &arguments,
        output: None,
        failed: false,
        expanded: false,
    });
    assert_eq!(
        heading(&running.unwrap()),
        ("Search rust 1.95".into(), None)
    );

    for (count, role, words) in [
        (0, Role::Warning, "no pages"),
        (1, Role::Muted, "1 page"),
        (8, Role::Muted, "8 pages"),
    ] {
        let hits = json!({"hits": vec![json!({"title": "a", "url": "b"}); count]});
        let record = call(&hits, false, false);
        assert_eq!(heading(&record).1, Some((role, words.into())));
        assert!(body(&record).is_empty());
    }

    let failed = call(&Value::Null, true, true);
    assert_eq!(
        heading(&failed).1,
        Some((Role::Error, "HTTP 503: busy".into()))
    );
    assert_eq!(
        body(&failed),
        [
            (Role::Error, "Search failed: HTTP 503: busy"),
            (Role::Error, "more")
        ]
    );
}

#[test]
fn a_page_shows_where_it_is_and_what_became_of_it() {
    let arguments = json!({"url": "https://docs.rs/serde/", "prompt": "what is new"});
    let call = |details: Value| {
        let output = Some(Output {
            text: "answer",
            details: &details,
        });
        fetch(&Call {
            arguments: &arguments,
            output,
            failed: false,
            expanded: false,
        })
        .unwrap()
    };
    for (details, role, words) in [
        (json!({"bytes": 1_177_191}), Role::Muted, "1.1 MB"),
        (
            json!({"bytes": 2048, "file": "/tmp/a.pdf"}),
            Role::Muted,
            "2 KB, saved as a file",
        ),
        (json!({"status": 404}), Role::Warning, "HTTP 404"),
        (
            json!({"status": 302, "moved": "https://b.example/"}),
            Role::Muted,
            "redirects to another site",
        ),
    ] {
        let (title, result) = heading(&call(details));
        assert_eq!(title, "Fetch docs.rs/serde");
        assert_eq!(result, Some((role, words.into())));
    }

    for (text, reason) in [
        (
            "Could not be read: Connection refused",
            "Connection refused",
        ),
        ("prompt is required", "prompt is required"),
    ] {
        let failed = fetch(&Call {
            arguments: &arguments,
            output: Some(Output {
                text,
                details: &Value::Null,
            }),
            failed: true,
            expanded: false,
        });
        let result = heading(&failed.unwrap()).1;
        assert_eq!(result, Some((Role::Error, reason.into())));
    }

    // 展开后先写问了什么，再写答了什么。
    let open = fetch(&Call {
        arguments: &arguments,
        output: Some(Output {
            text: "It is\nout.",
            details: &json!({"bytes": 2048}),
        }),
        failed: false,
        expanded: true,
    });
    assert_eq!(
        body(&open.unwrap()),
        [
            (Role::Dim, "what is new"),
            (Role::Output, "It is"),
            (Role::Output, "out.")
        ]
    );
}

/// 参数是模型写的，形状可能不对。
#[test]
fn odd_arguments_still_make_a_record() {
    for arguments in [Value::Null, json!([1]), json!({"query": 3, "url": {}})] {
        for view in [search, fetch] {
            let call = Call {
                arguments: &arguments,
                output: None,
                failed: false,
                expanded: true,
            };
            assert!(view(&call).is_some());
        }
    }
}
