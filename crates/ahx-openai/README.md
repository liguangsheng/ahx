# ahx-openai

OpenAI 的两种协议，各实现一个 `ahx_core::Model`：

| 类型 | 协议 | 设置里的 `api` |
| --- | --- | --- |
| `OpenAiCompatible` | Chat Completions，各种兼容的网关和本地服务也用它 | `openai-completions` |
| `OpenAiResponses` | Responses，另外实现了 `ahx_search::Search` | `openai-responses` |

平常不用直接建：`ahx-host` 按 `settings.json` 建好，写法见[根 README 的“配置”](../../README.md#配置)。

## 用法

```rust
use ahx_core::{Model, ThinkingSettings};
use ahx_openai::{OpenAiConfig, OpenAiResponses};
use reqwest::header::HeaderMap;
use std::time::Duration;

let model = OpenAiResponses::new(OpenAiConfig {
    base_url: "https://api.openai.com/v1".into(),
    api_key: Some("sk-…".into()),
    headers: HeaderMap::new(),
    model: "gpt-4o-mini".into(),
    provider: Some("openai".into()),
    display_name: None,
    thinking: ThinkingSettings::default(),
    context_window: 128_000,
    max_tokens: 16_384,
    idle_timeout: Duration::from_secs(300),
    supports_developer_role: None,
    stream: true,
})
.unwrap();
assert_eq!(model.api(), Some("openai-responses"));
```

两种协议共用 `OpenAiConfig`，几个字段要说明一下：

| 字段 | 说明 |
| --- | --- |
| `base_url` | 后面接上 `/chat/completions` 或 `/responses`；里面不能带账号、查询参数和片段 |
| `headers` | 最后写进请求，取代同名的，认证用的也一样 |
| `idle_timeout` | 等响应头最长多久，和相邻两段数据之间最长隔多久。不限制总时长，长回复不会被切断 |
| `supports_developer_role` | 系统提示词用 `developer` 还是 `system`。没写时 Responses 用 `developer`，Chat Completions 只有官方地址和名叫 `openai` 的 provider 用；不会推理的模型一律用 `system` |
| `stream` | 写成 `false` 时整条回复生成完才一次给出，`idle_timeout` 就是最多等它多久 |

## 协议里要留意的

- Chat Completions 不带回以前的思考。`ThinkingFormat::Zai` 换成另一套写法，用 `thinking` 字段开关。
- Responses 写明 `store: false`，每次都由这边带全历史，推理带的是密文。
- Responses 的工具写明 `strict: false`。不写的话服务端按严格模式处理，模型会把可选的参数也都填上。
- 推理的密文和各项的编号只有当初那个上游认得。网关换了上游，整个请求就会被拒，原样重发也一样；`src/responses/replay.rs` 把被拒的那次带过的都记下来，以后不再带，再报成可重试的错误。
- 工具结果里的图片，接在全部结果后面另发一条 user 消息。

三个适配器共同的规矩，例如用量一读到就要报、流式和整条读出来要一样，见 [AGENTS.md](../../AGENTS.md#模型) 的“模型”一节。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs`、`src/reply.rs` | Chat Completions 的收发和请求；读回复。配置和错误分类两种协议共用 |
| `src/responses.rs`、`src/responses/request.rs` | Responses 的收发；写请求 |
| `src/responses/reply.rs`、`src/responses/reply/wire.rs` | 读回复；服务端发来的数据长什么样 |
| `src/responses/replay.rs` | 对方不认的旧推理和编号 |

## 测试

`tests/timeouts.rs` 用本机的临时服务端检查超时和断流，不访问外网。`tests/fixtures/` 里 `pi_` 开头的是 Pi 发出的请求和读出的结果，逐字段对照；其中 `pi_developer_messages.json` 由 `node scripts/pi_developer_fixtures.mjs <Pi 的 node_modules 目录>` 生成。
