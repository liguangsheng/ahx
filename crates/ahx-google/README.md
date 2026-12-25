# ahx-google

Gemini 的 `generateContent` 协议，实现 `ahx_core::Model` 和 `ahx_search::Search`。设置里的 `api` 是 `google-generative-ai`。

平常不用直接建：`ahx-host` 按 `settings.json` 建好，写法见[根 README 的“配置”](../../README.md#配置)。

## 用法

```rust
use ahx_core::{Model, ThinkingSettings};
use ahx_google::{Google, GoogleConfig};
use reqwest::header::HeaderMap;
use std::time::Duration;

let model = Google::new(GoogleConfig {
    base_url: "https://generativelanguage.googleapis.com".into(),
    api_key: Some("…".into()),
    headers: HeaderMap::new(),
    provider: "google".into(),
    model: "gemini-2.5-flash".into(),
    display_name: None,
    context_window: 1_000_000,
    max_tokens: 65_536,
    idle_timeout: Duration::from_secs(300),
    thinking: ThinkingSettings {
        reasoning: true,
        ..ThinkingSettings::default()
    },
    stream: true,
})
.unwrap();
assert_eq!(model.api(), Some("google-generative-ai"));
```

- `base_url` 不带版本时用 `/v1beta`。模型名和方法写在路径里：流式是 `:streamGenerateContent?alt=sse`，否则是 `:generateContent`。
- `thinking.level_map` 为空时，按模型名给出它支持的档位，例如 Gemini 3 用档位，更早的按 token 预算。
- `headers`、`idle_timeout` 和 `stream` 的意思同 [`ahx-anthropic`](../ahx-anthropic/README.md)。

## 协议里要留意的

- 思考的签名只在同一个 provider、同一个模型之间带回去，换了模型就不带，格式不对的也不带。
- 工具参数的 JSON Schema 里，`const` 改成只有一个值的 `enum`，同 Pi。
- 有的网关出错时状态码也是 200，原来的状态码写在正文里，照样读出来分类。
- 工具结果里的图片，接在全部结果后面。
- 联网搜索用 `google_search`，不能按网站过滤，`Domains` 不起作用，只能在话里说。

三个适配器共同的规矩，例如用量一读到就要报、流式和整条读出来要一样，见 [AGENTS.md](../../AGENTS.md#模型) 的“模型”一节。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 配置、各模型默认的思考档位、收发、错误分类 |
| `src/request.rs` | 把消息、工具和思考档位写成请求 |
| `src/reply.rs` | 读回复 |

## 测试

`src/tests.rs` 用本机的临时服务端，不访问外网。`tests/fixtures/pi_google_golden.json` 是 Pi 发出的请求和读出的结果，逐字段对照。
