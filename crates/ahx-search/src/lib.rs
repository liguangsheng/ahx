//! 模型接口自带的联网搜索：服务端去搜、去读，模型把看到的说出来，这边只发一次请求。
//! 请求怎么写、网址在回复的哪里，由各协议的适配器实现 [`Search`]；Chat Completions 没有这个功能。

use ahx_core::{AssistantMessage, CompletionRequest, DeltaSink, ModelError, async_trait};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[async_trait]
pub trait Search: Send + Sync {
    /// 同 `Model::complete_with_deltas`，只是模型可以先联网搜索。
    async fn search(
        &self,
        request: CompletionRequest<'_>,
        domains: &Domains,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<Found, ModelError>;
}

/// 只要这些网站的，或者不要这些网站的，例如 `docs.rs`；两个列表最多用一个，接口不收两个。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Domains {
    pub allowed: Vec<String>,
    pub blocked: Vec<String>,
}

/// 模型说的话，和它搜到的网页。
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub reply: AssistantMessage,
    pub hits: Vec<Hit>,
}

/// 搜到的一个网页。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// 没有给标题时就是网址。
    pub title: String,
    pub url: String,
}

/// 从回复里陆续读到的网页，按先后，同一个网址只留第一次。
#[derive(Debug, Default)]
pub struct Hits(Vec<Hit>);

impl Hits {
    pub fn add(&mut self, title: Option<&str>, url: &str) {
        if url.is_empty() || self.0.iter().any(|hit| hit.url == url) {
            return;
        }
        let title = title.map(str::trim).filter(|title| !title.is_empty());
        self.0.push(Hit {
            title: title.unwrap_or(url).to_owned(),
            url: url.to_owned(),
        });
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_vec(self) -> Vec<Hit> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_kept_once_and_always_has_a_title() {
        let mut hits = Hits::default();
        assert!(hits.is_empty());
        hits.add(Some(" Rust 1.95 "), "https://a.example/");
        hits.add(Some("again"), "https://a.example/");
        hits.add(Some(" "), "https://b.example/");
        hits.add(None, "");
        let hits = hits.into_vec();
        let seen: Vec<_> = hits.iter().map(|hit| (&*hit.title, &*hit.url)).collect();
        assert_eq!(
            seen,
            [
                ("Rust 1.95", "https://a.example/"),
                ("https://b.example/", "https://b.example/")
            ]
        );
    }
}
