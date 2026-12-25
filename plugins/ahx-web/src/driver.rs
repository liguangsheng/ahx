//! 用 HTTP 取一个网址，或者发一份 JSON。只管取回来，不管里面是什么。

use flate2::read::MultiGzDecoder;
use reqwest::{Client, Response, StatusCode, Url, header, redirect};
use serde_json::Value;
use std::{error::Error, io::Read, time::Duration};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// 从开始到读完最多这么久。
const TIMEOUT: Duration = Duration::from_secs(60);

const MAX_REDIRECTS: usize = 10;

const MAX_BYTES: usize = 10 << 20;

/// 先要 Markdown：不少文档站点有现成的，不用从网页转。
const ACCEPT: &str = "text/markdown, text/html;q=0.9, */*;q=0.8";

/// 取回来的东西。
#[derive(Debug)]
pub(crate) struct Fetched {
    /// 跳转之后停在哪里。
    pub(crate) url: Url,
    /// `Content-Type` 原样，没有时为空。
    pub(crate) content_type: String,
    pub(crate) body: Vec<u8>,
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Fetched(Fetched),
    /// 要去别的网站，没有跟过去。
    Moved {
        status: StatusCode,
        to: Url,
    },
    /// 例如 404；正文没有读。
    Refused(StatusCode),
}

pub(crate) struct Driver(Client);

impl Driver {
    pub(crate) fn new() -> Result<Self, String> {
        // 跳转自己处理，要看去的是不是同一个网站。
        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(redirect::Policy::none())
            .user_agent(concat!("ahx/", env!("CARGO_PKG_VERSION")))
            .build();
        client.map(Self).map_err(|error| reason(&error))
    }

    pub(crate) async fn get(&self, url: Url) -> Result<Outcome, String> {
        within(TIMEOUT, self.follow(url)).await
    }

    /// 发一份 JSON，把回的都读完，不管是什么状态。`key` 是带着密钥的头。
    pub(crate) async fn post(
        &self,
        url: &Url,
        key: (&'static str, &str),
        body: &Value,
        limit: Duration,
    ) -> Result<(StatusCode, Vec<u8>), String> {
        let request = self.0.post(url.clone()).header(key.0, key.1).json(body);
        within(limit, async {
            let response = request.send().await.map_err(|error| reason(&error))?;
            let status = response.status();
            Ok((status, read(url.clone(), response).await?.body))
        })
        .await
    }

    async fn follow(&self, mut url: Url) -> Result<Outcome, String> {
        for _ in 0..=MAX_REDIRECTS {
            let request = self.0.get(url.clone()).header(header::ACCEPT, ACCEPT);
            // 网页压过之后只有几分之一，有的网站不压还要等上几秒。
            let request = request.header(header::ACCEPT_ENCODING, "gzip");
            let response = request.send().await.map_err(|error| reason(&error))?;
            let status = response.status();
            let location = response.headers().get(header::LOCATION);
            let location = location.filter(|_| status.is_redirection());
            if let Some(to) = location.and_then(|to| url.join(to.to_str().ok()?).ok()) {
                if !same_site(&url, &to) {
                    return Ok(Outcome::Moved { status, to });
                }
                url = to;
            } else if status.is_success() {
                return read(url, response).await.map(Outcome::Fetched);
            } else {
                return Ok(Outcome::Refused(status));
            }
        }
        Err(format!("Redirected more than {MAX_REDIRECTS} times"))
    }
}

async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err(format!("No answer within {}s", limit.as_secs())))
}

async fn read(url: Url, mut response: Response) -> Result<Fetched, String> {
    let named = |name: header::HeaderName| {
        let value = response.headers().get(name);
        let value = value.and_then(|value| value.to_str().ok());
        value.unwrap_or_default().to_owned()
    };
    let content_type = named(header::CONTENT_TYPE);
    let encoding = named(header::CONTENT_ENCODING);
    let mut body = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|error| reason(&error))? {
        if body.len() + part.len() > MAX_BYTES {
            return Err(too_large());
        }
        body.extend_from_slice(&part);
    }
    if matches!(&*encoding, "gzip" | "x-gzip") {
        body = unzip(&body)?;
    }
    Ok(Fetched {
        url,
        content_type,
        body,
    })
}

/// 解到放不下为止：几 KB 可以解出几个 GB。
fn unzip(packed: &[u8]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut reader = MultiGzDecoder::new(packed).take(MAX_BYTES as u64 + 1);
    let read = reader.read_to_end(&mut body);
    read.map_err(|error| format!("It could not be unpacked: {error}"))?;
    match body.len() > MAX_BYTES {
        true => Err(too_large()),
        false => Ok(body),
    }
}

fn too_large() -> String {
    format!("It is larger than {} MB", MAX_BYTES >> 20)
}

/// 同一个网站：主机名只差开头的 `www.`，端口一样。不能从 https 退回 http。
fn same_site(from: &Url, to: &Url) -> bool {
    let host = |url: &Url| {
        let host = url.host_str().unwrap_or_default();
        host.strip_prefix("www.").unwrap_or(host).to_owned()
    };
    host(from) == host(to)
        && from.port_or_known_default() == to.port_or_known_default()
        && from.scheme() == to.scheme()
}

/// 最里面的那句，例如 `invalid peer certificate: UnknownIssuer`；最外面只说请求没发成。
fn reason(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return "The connection timed out".into();
    }
    let mut innermost: &dyn Error = error;
    while let Some(source) = innermost.source() {
        innermost = source;
    }
    innermost.to_string()
}

#[cfg(test)]
mod tests;
