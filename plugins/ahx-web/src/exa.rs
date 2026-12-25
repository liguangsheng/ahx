//! Exa 的搜索接口：请求怎么写，回复里取哪些，哪些错误值得再问一次。
//! 接口见 <https://docs.exa.ai/reference/search>。

use crate::driver::Driver;
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use std::time::Duration;

/// 密钥放在这个环境变量里。
pub const SEARCH_KEY: &str = "EXA_API_KEY";

const ADDRESS: &str = "https://api.exa.ai/search";

/// 平常一秒左右就有结果。
const TIMEOUT: Duration = Duration::from_secs(20);

/// 没连上、限流、服务端出错时，隔这么久再问。
const PAUSES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

/// 只要最切题的几个：结果会一直留在对话里，每次请求都要带着。
/// 拿 20 条真实的查询试过，能答上来的 15 条里，14 条的依据都在前 5 个。
const PAGES: usize = 5;

/// 平均每个网页摘多少字。
const EXCERPT: usize = 1_000;

pub(crate) struct Exa {
    address: Url,
    key: Option<String>,
    pauses: [Duration; 2],
}

/// 只要这些网站的，和不要这些网站的，例如 `docs.rs`、`docs.rs/serde`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sites {
    pub(crate) allowed: Vec<String>,
    pub(crate) blocked: Vec<String>,
}

/// 搜到的一个网页。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub(crate) title: String,
    pub(crate) url: String,
    /// 例如 `2026-10-19`，不少网页没有。
    pub(crate) date: Option<String>,
    /// 和查询有关的几段原文，中间用 `...` 隔开。
    pub(crate) excerpt: String,
}

impl Exa {
    pub(crate) fn new(key: Option<String>) -> Self {
        let key = key.map(|key| key.trim().to_owned());
        Self {
            address: Url::parse(ADDRESS).expect("a valid address"),
            key: key.filter(|key| !key.is_empty()),
            pauses: PAUSES,
        }
    }

    /// 换成测试用的服务，不用等。
    #[cfg(test)]
    pub(crate) fn at(address: &str) -> Self {
        Self {
            address: Url::parse(address).unwrap(),
            pauses: [Duration::ZERO; 2],
            // 从文件里读来的常常带着换行。
            ..Self::new(Some("secret\n".into()))
        }
    }

    pub(crate) fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// 出错时返回原因，给模型看。
    pub(crate) async fn search(
        &self,
        driver: &Driver,
        query: &str,
        sites: &Sites,
    ) -> Result<Vec<Hit>, String> {
        let Some(key) = &self.key else {
            return Err(format!(
                "{SEARCH_KEY} is not set. Ask the user to get a key from https://exa.ai and to set it in the environment ahx is started from"
            ));
        };
        let body = request(query, sites);
        let mut pauses = self.pauses.into_iter();
        loop {
            let answer = driver.post(&self.address, ("x-api-key", key), &body, TIMEOUT);
            let (reason, passing) = match answer.await {
                Ok((status, reply)) if status.is_success() => return read(&reply),
                Ok((status, reply)) => {
                    let busy = status == StatusCode::TOO_MANY_REQUESTS;
                    (refusal(status, &reply), busy || status.is_server_error())
                }
                Err(reason) => (reason, true),
            };
            match pauses.next().filter(|_| passing) {
                Some(pause) => tokio::time::sleep(pause).await,
                None => return Err(reason),
            }
        }
    }
}

fn request(query: &str, sites: &Sites) -> Value {
    let mut body = json!({
        "query": query,
        "type": "auto",
        "numResults": PAGES,
        "contents": {"highlights": {"maxCharacters": EXCERPT}},
    });
    for (key, names) in [
        ("includeDomains", &sites.allowed),
        ("excludeDomains", &sites.blocked),
    ] {
        if !names.is_empty() {
            body[key] = json!(names);
        }
    }
    body
}

fn read(reply: &[u8]) -> Result<Vec<Hit>, String> {
    let reply: Value = serde_json::from_slice(reply)
        .map_err(|error| format!("The answer could not be read: {error}"))?;
    let results = reply["results"].as_array().into_iter().flatten();
    let hits = results.filter_map(|result| {
        let url = result["url"].as_str()?;
        let title = result["title"].as_str().unwrap_or_default();
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let date = result["publishedDate"].as_str();
        let passages = result["highlights"].as_array().into_iter().flatten();
        let passages: Vec<_> = passages.filter_map(Value::as_str).map(str::trim).collect();
        Some(Hit {
            title: match title.is_empty() {
                true => url.to_owned(),
                false => title,
            },
            url: url.to_owned(),
            // `2026-10-19T00:00:00.000Z` 只留日期。
            date: date.and_then(|date| Some(date.get(..10)?.to_owned())),
            excerpt: passages.join("\n\n...\n\n"),
        })
    });
    Ok(hits.collect())
}

/// 例如 `HTTP 401 Unauthorized: Invalid API key`。
fn refusal(status: StatusCode, reply: &[u8]) -> String {
    let reply: Value = serde_json::from_slice(reply).unwrap_or_default();
    match reply["error"].as_str() {
        Some(reason) => format!("HTTP {status}: {reason}"),
        None => format!("HTTP {status}"),
    }
}

#[cfg(test)]
mod tests;
