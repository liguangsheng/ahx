//! 联网的两个工具：`web_search` 到 Exa 查一次，交回最切题的几个网页和里面有关的原文；
//! `web_fetch` 取一个网页，短的直接给原文，长的让模型读完再答。
//!
//! 搜索、取网页、转成文字、怎么跟模型说都在这里；读长页要另问一次模型，问谁、怎么连由宿主管，
//! 见 [`Helper`]。

mod cache;
mod driver;
mod exa;
mod fetch;
mod page;
mod record;
mod search;
#[cfg(test)]
mod test_support;

use ahx_core::{Plugin, PluginManifest, Tool, ToolContext, async_trait};
use ahx_view::ToolView;
use cache::Cache;
use driver::Driver;
use exa::{Exa, Hit, Sites};
use fetch::FetchTool;
use search::SearchTool;
use std::{
    hash::{BuildHasher, RandomState},
    sync::{Arc, OnceLock},
};

pub use exa::SEARCH_KEY;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub const SEARCH_TOOL: &str = "web_search";
pub const FETCH_TOOL: &str = "web_fetch";

/// 这两个工具在对话流里怎么显示。
pub fn tool_view(name: &str) -> Option<ToolView> {
    match name {
        SEARCH_TOOL => Some(record::search),
        FETCH_TOOL => Some(record::fetch),
        _ => None,
    }
}

/// 替工具另问一次模型。
#[async_trait]
pub trait Helper: Send + Sync {
    /// 返回它的回答。哪个模型在用工具写在 `context` 里；另发的请求各用了多少，报给它。
    /// 出错时说明原因，给模型看。
    async fn ask(&self, question: Question<'_>, context: &ToolContext) -> Result<String, String>;
}

pub struct Question<'a> {
    pub system: &'a str,
    pub message: String,
}

/// 两个工具要用的：怎么连网，怎么搜，和抓来的网页。主会话和子代理共用，克隆出来的是同一份。
#[derive(Clone)]
pub struct Web(Arc<Shared>);

struct Shared {
    /// 用到时才建，多数会话用不上。
    driver: OnceLock<Result<Driver, String>>,
    exa: Exa,
    cache: Cache,
}

impl Web {
    /// `key` 是 Exa 的密钥，平常取自环境变量 [`SEARCH_KEY`]。没有时搜不了，读网页照常。
    pub fn new(key: Option<String>) -> Self {
        Self::with(Exa::new(key))
    }

    fn with(exa: Exa) -> Self {
        Self(Arc::new(Shared {
            driver: OnceLock::new(),
            exa,
            cache: Cache::default(),
        }))
    }

    /// 有密钥，搜得了。
    pub fn searches(&self) -> bool {
        self.0.exa.has_key()
    }

    /// `month` 是现在的年月，例如 `December 2026`：模型以为的“最近”常常是一两年前。
    pub fn plugin(&self, month: String, helper: Arc<dyn Helper>) -> WebPlugin {
        WebPlugin {
            web: self.clone(),
            month,
            helper,
        }
    }

    fn driver(&self) -> Result<&Driver, String> {
        let driver = self.0.driver.get_or_init(Driver::new);
        driver.as_ref().map_err(String::clone)
    }

    async fn search(&self, query: &str, sites: &Sites) -> Result<Vec<Hit>, String> {
        self.0.exa.search(self.driver()?, query, sites).await
    }
}

pub struct WebPlugin {
    web: Web,
    month: String,
    helper: Arc<dyn Helper>,
}

impl Plugin for WebPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "web".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Search the web and read pages".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![
            Box::new(SearchTool {
                web: self.web.clone(),
                month: self.month.clone(),
            }),
            Box::new(FetchTool {
                web: self.web.clone(),
                helper: Arc::clone(&self.helper),
            }),
        ]
    }
}

/// 去掉首尾空白；没写或者只有空白时为 None。
fn text<'a>(input: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    let text = input[key].as_str()?.trim();
    (!text.is_empty()).then_some(text)
}

/// 别人写的字夹在一次性的标记里：名字猜不到，里面写什么都关不掉它。
fn quote(name: &str, text: &str) -> String {
    let mark = RandomState::new().hash_one(text) as u32;
    format!("<{name}-{mark:08x}>\n{text}\n</{name}-{mark:08x}>")
}
