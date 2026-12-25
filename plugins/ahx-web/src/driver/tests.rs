use super::*;
use crate::test_support::{answer, send, serve};
use serde_json::json;
use std::{io::Write, net::TcpListener};

async fn get(url: &str) -> Result<Outcome, String> {
    Driver::new().unwrap().get(Url::parse(url).unwrap()).await
}

#[tokio::test]
async fn a_page_comes_back_with_its_type() {
    let (site, heads) = serve(|_, stream| {
        send(stream, "200 OK", "content-type: text/markdown\r\n", b"# Hi");
    });
    let url = format!("{site}/docs");
    let Ok(Outcome::Fetched(page)) = get(&url).await else {
        panic!();
    };
    assert_eq!(page.url.as_str(), url);
    assert_eq!(page.content_type, "text/markdown");
    assert_eq!(page.body, b"# Hi");
    let head = heads.lock().unwrap().pop().unwrap();
    assert!(head.contains("\naccept: text/markdown, "), "{head}");
    assert!(head.contains("\nuser-agent: ahx/"), "{head}");
}

#[tokio::test]
async fn redirects_are_followed_only_within_the_site() {
    let (site, _) = serve(|path, stream| match path {
        "/old" => send(
            stream,
            "301 Moved Permanently",
            "location: /new?a=1\r\n",
            b"",
        ),
        "/new?a=1" => send(stream, "200 OK", "", b"new"),
        "/away" => {
            let to = "location: http://elsewhere.example/page\r\n";
            send(stream, "302 Found", to, b"");
        }
        "/loop" => send(stream, "307 Temporary Redirect", "location: /loop\r\n", b""),
        // 没说去哪里的跳转，和别的错误一样。
        "/nowhere" => send(stream, "304 Not Modified", "", b""),
        _ => send(stream, "404 Not Found", "", b"no such page"),
    });
    let Ok(Outcome::Fetched(page)) = get(&format!("{site}/old")).await else {
        panic!();
    };
    assert_eq!(page.url.as_str(), format!("{site}/new?a=1"));
    assert_eq!(page.body, b"new");

    let Ok(Outcome::Moved { status, to }) = get(&format!("{site}/away")).await else {
        panic!();
    };
    assert_eq!(
        (status.as_u16(), to.as_str()),
        (302, "http://elsewhere.example/page")
    );

    let error = get(&format!("{site}/loop")).await.unwrap_err();
    assert_eq!(error, "Redirected more than 10 times");
    for (path, code) in [("/nowhere", 304), ("/gone", 404)] {
        let Ok(Outcome::Refused(status)) = get(&format!("{site}{path}")).await else {
            panic!();
        };
        assert_eq!(status.as_u16(), code);
    }
}

#[test]
fn a_site_is_the_same_with_or_without_www() {
    let same =
        |from: &str, to: &str| same_site(&Url::parse(from).unwrap(), &Url::parse(to).unwrap());
    assert!(same(
        "https://rust-lang.org/",
        "https://www.rust-lang.org/learn"
    ));
    assert!(same(
        "https://www.rust-lang.org/",
        "https://rust-lang.org:443/"
    ));
    for to in [
        "http://a.example/",
        "https://a.example:8443/",
        "https://b.example/",
        "https://docs.a.example/",
        "https://a.example.evil.example/",
    ] {
        assert!(!same("https://a.example/", to), "{to}");
    }
    // 端口一样也不能退回 http。
    assert!(!same("https://a.example:8443/", "http://a.example:8443/"));
}

#[tokio::test]
async fn a_body_that_never_ends_is_given_up() {
    let (site, _) = serve(|_, stream| {
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n");
        while stream.write_all(&[b'x'; 64 << 10]).is_ok() {}
    });
    let error = get(&site).await.unwrap_err();
    assert_eq!(error, "It is larger than 10 MB");
}

#[tokio::test]
async fn waiting_for_an_answer_has_an_end() {
    let (address, _posted) = answer(Vec::new());
    let (driver, url) = (Driver::new().unwrap(), Url::parse(&address).unwrap());
    let limit = Duration::from_millis(50);
    let result = driver.post(&url, ("x-key", "x"), &json!({}), limit).await;
    assert_eq!(result.unwrap_err(), "No answer within 0s");
}

#[tokio::test]
async fn a_failure_gives_the_innermost_reason() {
    let closed = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let error = get(&format!("http://{closed}/")).await.unwrap_err();
    assert!(error.contains("refused"), "{error}");
    assert!(!error.contains("error sending request"), "{error}");
}

#[tokio::test]
async fn a_packed_page_is_unpacked() {
    fn pack(text: &[u8]) -> Vec<u8> {
        let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        writer.write_all(text).unwrap();
        writer.finish().unwrap()
    }
    let (site, heads) = serve(|path, stream| {
        let body = match path {
            "/page" => pack(b"# Hi"),
            // 一百多 KB 解出来有几十 MB。末尾是坏的：放不下就停，不会读到那里。
            "/bomb" => {
                let mut bomb = pack(&vec![b' '; MAX_BYTES * 3]);
                bomb.truncate(bomb.len() - 100);
                bomb
            }
            _ => pack(b"cut short")[..12].to_vec(),
        };
        let encoding = "content-encoding: gzip\r\n";
        send(stream, "200 OK", encoding, &body);
    });
    let Ok(Outcome::Fetched(page)) = get(&format!("{site}/page")).await else {
        panic!();
    };
    assert_eq!(page.body, b"# Hi");
    let head = heads.lock().unwrap().pop().unwrap();
    assert!(head.contains("\naccept-encoding: gzip"), "{head}");

    let error = get(&format!("{site}/bomb")).await.unwrap_err();
    assert_eq!(error, "It is larger than 10 MB");
    let error = get(&format!("{site}/broken")).await.unwrap_err();
    assert!(error.starts_with("It could not be unpacked: "), "{error}");
}
