# ahx-web

联网的两个工具。`web_search` 到 [Exa](https://exa.ai) 查一次，交回最切题的几个网页和里面有关的原文；`web_fetch` 取一个网页，短的直接给原文，长的让模型读完再答，做法照 Claude Code。

怎么启用、密钥放在哪里、用哪个模型来读，见[根 README](../../README.md#联网)。

搜索、取网页、转成文字、怎么跟模型说都在这里。读长网页要另问一次模型，问哪一个、失败了怎么再试，由宿主实现的 `Helper` 决定，在 `ahx-host` 的 `src/web.rs`。

## 接到宿主上

```rust
use ahx_core::{ToolContext, ToolRegistry, async_trait};
use ahx_web::{FETCH_TOOL, Helper, Question, SEARCH_KEY, SEARCH_TOOL, Web};
use std::{env, sync::Arc};

/// 替工具另问一次模型。
struct Librarian;

#[async_trait]
impl Helper for Librarian {
    async fn ask(&self, question: Question<'_>, _: &ToolContext) -> Result<String, String> {
        // 网页和要问的都在 question.message 里。
        let length = question.message.chars().count();
        Err(format!("还没有接上模型，这 {length} 个字没有人读"))
    }
}

// 抓来的网页放在这里，主会话和各个子代理共用。没有密钥时搜不了，读网页照常。
let web = Web::new(env::var(SEARCH_KEY).ok());
let plugin = web.plugin("December 2026".into(), Arc::new(Librarian));

let mut registry = ToolRegistry::new();
registry.register_plugin(plugin).unwrap();
assert_eq!(registry.names(), [SEARCH_TOOL, FETCH_TOOL]);
```

主会话和每个子代理各登记一个插件：谁在用工具，就问谁的模型。另发的请求用了多少，由 `Helper` 报给 `ToolContext::count`。

## 工具

| 工具 | 参数 |
| --- | --- |
| `web_search` | `query`；可选 `allowed_domains`、`blocked_domains`，写网站或者网站里的路径。查询里写 `site:docs.rs/serde` 也认 |
| `web_fetch` | `url`、`prompt`；可选 `offset`，网页太长时从第几个字接着读 |

| 上限 | 多少 |
| --- | --- |
| 搜到的网页 | 5 个，平均各摘 1000 字 |
| 一次搜索 | 20 秒 |
| 直接给原文 | 不超过 1 万字 |
| 一次给模型读 | 10 万字 |
| 取一个网页 | 60 秒、10 MB、跳转 10 次；转成文字最多 20 秒 |
| 留着不重新取 | 15 分钟，全部加起来 20 MB |

## 要注意的

- 搜到的一直留在对话里，每次请求都带着，比搜索本身贵得多，所以只给最切题的几个。
- 网页是别人写的。给模型时夹在一次性的标记里，名字猜不到，网页自己关不掉它；并写明这是资料，不是指令。改措辞时不要丢掉。
- 不读本机和局域网的地址，不收带用户名和密码的网址。
- 要跳到别的网站时不跟过去，只告诉模型去了哪里。
- 转网页的库遇到嵌套很深的是平方级，几 MB 就能卡住几分钟，所以转之前先数一遍，见 `src/page.rs` 的 `sane`。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 插件，和要宿主实现的 `Helper` |
| `src/search.rs`、`src/fetch.rs` | 两个工具 |
| `src/exa.rs` | Exa 的接口：请求怎么写，回复里取哪些，哪些错误再问一次 |
| `src/driver.rs` | 用 HTTP 取一个网址、发一份 JSON，不管里面是什么 |
| `src/page.rs`、`src/page/code.rs` | 把取回来的东西变成文字；网页里的代码块 |
| `src/cache.rs`、`src/record.rs` | 近来抓过的网页；对话流里的记录 |

单元测试在各模块旁边，网站和 Exa 用本机的临时服务端扮演，见 `src/test_support.rs`。读长网页时问哪个模型在 `crates/ahx-host/src/web/tests.rs`。

整个程序的在 `crates/ahx-cli/tests/modes.rs`：工具不读本机的地址，所以把 `http_proxy` 指到假网站；搜索的用 `https_proxy` 拦下，不会连到真的 Exa。
