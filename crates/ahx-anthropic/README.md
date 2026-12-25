# ahx-anthropic

Anthropic 的 Messages 协议，实现 `ahx_core::Model` 和 `ahx_search::Search`。设置里的 `api` 是 `anthropic-messages`。

平常不用直接建：`ahx-host` 按 `settings.json` 建好，写法见[根 README 的“配置”](../../README.md#配置)。

## 用法

```rust
use ahx_anthropic::{Anthropic, AnthropicConfig};
use ahx_core::{Model, ThinkingSettings};
use reqwest::header::HeaderMap;
use std::time::Duration;

let model = Anthropic::new(AnthropicConfig {
    base_url: "https://api.anthropic.com".into(),
    api_key: Some("sk-ant-…".into()),
    headers: HeaderMap::new(),
    provider: "anthropic".into(),
    model: "claude-opus-5-6".into(),
    display_name: Some("Opus 5.6".into()),
    context_window: 1_000_000,
    max_tokens: 128_000,
    idle_timeout: Duration::from_secs(300),
    thinking: ThinkingSettings {
        reasoning: true,
        // 4.6 及以后的模型自己决定想多久，按 effort 档位调节。
        adaptive: true,
        ..ThinkingSettings::default()
    },
    stream: true,
})
.unwrap();
assert_eq!(model.name(), "Opus 5.6");
```

- `base_url` 带不带 `/v1`、`/v1/messages` 都可以，所以能和 OpenAI 的协议共用一个网关地址。
- `headers` 最后写进请求，取代同名的，认证用的也一样。
- `idle_timeout` 只限制多久没有数据，不限制总时长。`stream` 写成 `false` 时，它就是一条回复最多等多久。

## 协议里要留意的

- **缓存**：系统提示词、工具和最后一条消息上写 `cache_control`。`session_id` 为空的请求只发一次，写缓存要多付四分之一，所以不写。
- **思考**：`adaptive` 打开时发 effort 档位；更早的模型按 token 预算，默认是 1024、2048、8192 和 16384，至少给正文留 1024。
- **旧的思考块**只在产生它的那段历史里有效。`adaptive` 的请求写明对不上的由服务端丢掉，否则压缩或者换工具之后，整个请求都会报错。这要一个 beta 头，自动加上。
- **工具结果里的图片**：有的网关不收。它这么说时记下来，以后把图片放在全部结果的后面，并报成可重试的错误。
- **联网搜索**用 `web_search_20250305`，一次请求最多搜 8 次。更新的版本要靠执行代码来过滤，转发的网关多半没有。

三个适配器共同的规矩，例如用量一读到就要报、流式和整条读出来要一样，见 [AGENTS.md](../../AGENTS.md#模型) 的“模型”一节。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 配置、收发、错误分类 |
| `src/request.rs` | 把消息、工具和思考档位写成请求 |
| `src/reply.rs`、`src/reply/blocks.rs` | 读回复；其中的各种内容块 |

## 测试

`src/tests.rs` 用本机的临时服务端，不访问外网。`tests/fixtures/` 是 Pi 发出的请求和一段流，逐字段对照。
