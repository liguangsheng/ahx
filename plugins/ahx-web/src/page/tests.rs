use super::*;
use reqwest::Url;

fn fetched(url: &str, content_type: &str, body: impl Into<Vec<u8>>) -> Fetched {
    Fetched {
        url: Url::parse(url).unwrap(),
        content_type: content_type.into(),
        body: body.into(),
    }
}

fn text(content_type: &str, body: impl Into<Vec<u8>>) -> String {
    match read(&fetched("https://a.example/", content_type, body)) {
        Content::Text { text, .. } => text,
        other => panic!("{other:?}"),
    }
}

fn html(body: &str) -> String {
    text("text/html; charset=utf-8", body)
}

#[test]
fn a_page_becomes_markdown() {
    let page = r##"<!doctype html><html><head><title>Guide</title>
        <style>p { color: red }</style><script>track("me")</script></head><body>
        <h1>Install</h1>
        <p>Run <code>cargo add demo</code>, see <a href="/docs">the docs</a>.</p>
        <pre>fn main() {
    println!("*hi*");
}</pre>
        <ul><li>one</li><li>two</li></ul>
        <img src="/logo.png" alt="Logo"><img src="data:image/png;base64,AAAA" alt="Inline">
        <noscript>Works <b>without</b> JavaScript</noscript>
        <svg><text>drawing</text></svg>
        </body></html>"##;
    assert_eq!(
        html(page),
        r#"Guide

# Install

Run `cargo add demo`, see [the docs](/docs).

```
fn main() {
    println!("*hi*");
}
```

* one
* two

![Logo](/logo.png)Inline Works **without** JavaScript"#
    );
}

/// 一个很宽的格子不应当让每一行都补上一样多的空格。
#[test]
fn table_cells_are_not_padded() {
    let wide = "x".repeat(500);
    let table = html(&format!(
        "<table><tr><th>Name</th><th>What</th></tr><tr><td>a</td><td>{wide}</td></tr>\
         <tr><td>b</td><td>c</td></tr></table>"
    ));
    let lines: Vec<_> = table.lines().collect();
    let expected = format!("| a | {wide} |");
    assert_eq!(
        lines,
        ["| Name | What |", "| - | - |", &expected, "| b | c |"]
    );
}

/// 转换是递归的，嵌套太深的部分要丢掉，不能把栈用完；代码块里面是自己读的，也一样。
#[test]
fn a_page_nested_too_deeply_loses_only_the_deep_part() {
    let depth = MAX_OPEN - 2;
    for (open, close) in [("<div>", "</div>"), ("<pre>", "</pre>")] {
        let page = format!(
            "<p>top</p>{open}{}<b>bottom</b>{}{close}<p>end</p>",
            "<div>".repeat(depth),
            "</div>".repeat(depth)
        );
        assert_eq!(sane(&page), page);
        let small = std::thread::Builder::new().stack_size(2 << 20);
        let text = small.spawn(move || html(&page)).unwrap().join().unwrap();
        assert_eq!(text, "top\n\nend");
    }
}

/// 几百万层的要算上几个小时，读到太深的地方就停。
#[test]
fn a_page_of_nothing_but_open_tags_is_cut_short() {
    let bomb = format!("<p>top</p>{}", "<div class=x>".repeat(500_000));
    assert_eq!(sane(&bomb).len(), 10 + 13 * MAX_OPEN);
    assert_eq!(html(&bomb), "top");

    // 正常的写法不算没收尾，写得再多也读完。
    let many = |part: &str| part.repeat(MAX_OPEN + 1);
    for part in [
        "<div><span>x</span></div>",
        "<p>one<br><li>two<tr><td>three",
        "<svg><path d='M0 0'/></svg>",
        "<!-- <div> -->",
        "<script>if (a<b) document.write('<div>')</script>",
        "<STYLE>a<b</STYLE>",
        "1 < 2 <3",
    ] {
        let page = many(part);
        assert_eq!(sane(&page).len(), page.len(), "{part}");
    }
    assert_eq!(sane("<script>a<b"), "<script>a<b");
}

#[test]
fn the_encoding_comes_from_the_header_or_the_page() {
    let (gbk, ..) = encoding_rs::GBK.encode("<p>中文网页</p>");
    assert_eq!(text("text/html; charset=GBK", &*gbk), "中文网页");
    assert_eq!(text("text/html;charset=\"gb2312\"", &*gbk), "中文网页");

    for declared in [
        r#"<meta charset="gbk">"#,
        r#"<meta http-equiv="Content-Type" content="text/html; charset=gbk">"#,
    ] {
        let page = [declared.as_bytes(), &gbk].concat();
        assert_eq!(text("text/html", page), "中文网页");
    }
    // 头里写了的为准。
    let page = r#"<meta charset="gbk"><p>中文</p>"#;
    assert_eq!(html(page), "中文");
    assert_eq!(text("text/plain", "\u{feff}中文"), "中文");
}

#[test]
fn text_is_kept_as_it_is() {
    let config = "[package]\nname = \"<b>x</b>\"";
    for kind in [
        "text/plain; charset=utf-8",
        "text/markdown",
        "application/toml",
        "",
    ] {
        let read = read(&fetched("https://a.example/f", kind, config));
        let expected = Content::Text {
            text: config.into(),
            converted: false,
        };
        assert_eq!(read, expected, "{kind}");
    }
    assert_eq!(text("application/json", "{\"a\": 1}\n"), "{\"a\": 1}");
    // 没写类型的，看着像网页就当网页。
    assert_eq!(text("", "<!DOCTYPE html><h1>Hi</h1>"), "# Hi");
}

#[test]
fn files_are_told_apart_and_named() {
    let png = b"\x89PNG\r\n\x1a\n\0\0".to_vec();
    let extension = |url: &str, kind: &str, body: Vec<u8>| match read(&fetched(url, kind, body)) {
        Content::Binary { extension } => extension,
        other => panic!("{other:?}"),
    };
    let site = "https://a.example";
    for (path, kind, body, expected) in [
        (
            "/pdf/1234",
            "application/pdf",
            b"%PDF-1.4 text".to_vec(),
            "pdf",
        ),
        ("/photo", "image/jpeg", png.clone(), "jpg"),
        (
            "/logo.png?v=2",
            "application/octet-stream",
            png.clone(),
            "png",
        ),
        ("/data.PARQUET", "", png.clone(), "bin"),
        ("/tool.Tar.GZ", "", png.clone(), "gz"),
        ("/", "", png, "bin"),
    ] {
        assert_eq!(
            extension(&format!("{site}{path}"), kind, body),
            expected,
            "{path}"
        );
    }
}

/// 高亮和行号的各种写法，取出来都是同一段代码。
#[test]
fn code_is_read_the_way_a_browser_shows_it() {
    let code = "def f(a_b):\n\n    return 1";
    for (site, page) in [
        (
            "Pygments",
            "<pre><span></span><span class=k>def</span> f(a_b):\n\n    return 1\n</pre>",
        ),
        (
            "Docusaurus",
            "<pre><code><div class=token-line><span>def</span> f(a_b):<br></div><div class=token-line><br></div><div class=token-line>    return 1<br></div></code></pre>",
        ),
        (
            "Expressive Code",
            "<pre><code><div class=ec-line><div class=gutter><div class=ln>1</div></div><div class=code>def f(a_b):</div></div><div class=ec-line><div class=gutter><div class=ln>2</div></div><div class=code>\n</div></div><div class=ec-line><div class=gutter><div class=ln>3</div></div><div class=code>    return 1</div></div></code></pre>",
        ),
        (
            "Hexo",
            "<table><tr><td class=gutter><pre>1<br>2<br>3<br></pre></td><td class=code><pre>def f(a_b):<br><br>    return 1<br></pre></td></tr></table>",
        ),
        (
            "Rouge",
            "<pre><code><table><tr><td class=rouge-gutter><pre class=lineno>1\n2\n3\n</pre></td><td><pre>def f(a_b):\n\n    return 1\n</pre></td></tr></table></code></pre>",
        ),
        (
            "rustdoc",
            "<pre><code><a href=#1 id=1 data-nosnippet>1</a>def f(a_b):\n<a href=#2 id=2 data-nosnippet>2</a>\n<a href=#3 id=3 data-nosnippet>3</a>    return&nbsp;1</code></pre>",
        ),
        (
            "复制按钮",
            "<pre><button>Copy</button><code>def f(a_b):\n\n    return 1</code></pre>",
        ),
    ] {
        assert_eq!(html(page), format!("```\n{code}\n```"), "{site}");
    }
}

#[test]
fn a_code_block_keeps_its_language_and_what_looks_like_markdown() {
    for (page, expected) in [
        (
            "<pre><code class='hljs language-rust'>let a = *b;</code></pre>",
            "```rust\nlet a = *b;\n```",
        ),
        ("<pre class=language-sh>ls</pre>", "```sh\nls\n```"),
        (
            "<pre>````\n```sh\nls\n```\n````</pre>",
            "`````\n````\n```sh\nls\n```\n````\n`````",
        ),
        // `seq 3` 的输出，和标着 `line-numbers` 的代码，都不是行号。
        ("<pre>1\n2\n3</pre>", "```\n1\n2\n3\n```"),
        (
            "<pre class='line-numbers language-js'><code>f(1)</code></pre>",
            "```js\nf(1)\n```",
        ),
        ("<p>a</p><pre> </pre><p>b</p>", "a\n\nb"),
        // 第一行的缩进要留着。
        ("<pre><code>\n  a\n b\n</code></pre>", "```\n  a\n b\n```"),
    ] {
        assert_eq!(html(page), expected, "{page}");
    }
}
