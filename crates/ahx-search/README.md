# ahx-search

模型接口自带的联网搜索，各协议公共的样子：服务端去搜、去读，模型把看到的说出来，这边只发一次请求。

请求怎么写、网址在回复的哪里，各协议不一样，由适配器实现 `Search`：

| 适配器 | 实现了 `Search` |
| --- | --- |
| `ahx_anthropic::Anthropic` | 是 |
| `ahx_openai::OpenAiResponses` | 是 |
| `ahx_google::Google` | 是 |
| `ahx_openai::OpenAiCompatible` | 没有，Chat Completions 没有这个功能 |

`web_search` 工具在 [`ahx-web`](../../plugins/ahx-web/README.md)。它不直接用这里的 `Search`：问哪个模型、失败了怎么再试，由 `ahx-host` 的 `src/web.rs` 决定。

## 用法

```rust
use ahx_core::{CompletionRequest, Message, ModelError, ThinkingLevel, UserMessage};
use ahx_search::{Domains, Search};

/// 只在 docs.rs 里查一次，返回模型说的话和看过的网页。
async fn look_up(model: &dyn Search, query: &str) -> Result<(String, Vec<String>), ModelError> {
    let messages = [Message::User(UserMessage {
        content: query.into(),
    })];
    let request = CompletionRequest {
        system_prompt: "Search the web, then answer in a few sentences.",
        messages: &messages,
        tools: &[],
        temperature: None,
        thinking_level: ThinkingLevel::Low,
        max_output_tokens: None,
        // 只发一次的请求不留编号，适配器就不写缓存。
        session_id: None,
    };
    let domains = Domains {
        allowed: vec!["docs.rs".into()],
        ..Domains::default()
    };
    let found = model.search(request, &domains, &mut |_| {}).await?;
    let pages = found.hits.into_iter().map(|hit| hit.url).collect();
    Ok((found.reply.text(), pages))
}
```

## 接口

| 名字 | 用途 |
| --- | --- |
| `Search::search` | 同 `Model::complete_with_deltas`，只是模型可以先联网搜索 |
| `Domains` | 只要这些网站的，或者不要这些网站的，例如 `docs.rs`。两个列表最多用一个，接口不收两个。Gemini 不能按网站过滤，所以话里也要说一遍 |
| `Found` | 模型的回复，和搜到的网页 |
| `Hit` | 标题和网址；没有给标题时标题就是网址 |
| `Hits` | 适配器从回复里陆续收网页用：同一个网址只留第一次 |

全部内容在 `src/lib.rs`。各协议发出什么、怎么读回来，由适配器自己的测试检查，例如 `crates/ahx-anthropic/src/tests/search.rs`。
