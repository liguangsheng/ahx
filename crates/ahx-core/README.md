# ahx-core

对话循环：把用户的话交给模型，执行它要的工具，把结果交回去，直到它说完。`Model`、`Tool`、`Plugin` 三个 trait 定在这里，由别的 crate 实现。

不依赖别的 ahx crate。配置、会话文件和界面它都不知道，由 [`ahx-host`](../ahx-host/README.md) 接上。

## 跑一轮

```rust
use ahx_core::{
    Agent, AgentConfig, AgentEvent, AssistantMessage, CancellationToken, CompletionRequest,
    ContentBlock, Model, ModelError, StopReason, TextSink, ToolRegistry, TurnEndReason, Usage,
    async_trait,
};

/// 只会说一句话的模型。真的模型见 ahx-openai、ahx-anthropic 和 ahx-google。
struct Parrot;

#[async_trait]
impl Model for Parrot {
    fn name(&self) -> &str {
        "parrot"
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        on_text("hello");
        Ok(AssistantMessage {
            api: None,
            provider: None,
            model: None,
            content: vec![ContentBlock::Text {
                text: "hello".into(),
                text_signature: None,
            }],
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        })
    }
}

#[tokio::main]
async fn main() {
    let mut agent = Agent::new(Parrot, ToolRegistry::new(), AgentConfig::default());
    let mut shown = String::new();
    let turn = agent.run_turn("hi", CancellationToken::new(), |event| {
        // 界面照着事件画。
        if let AgentEvent::TextDelta(text) = event {
            shown.push_str(&text);
        }
    });
    let result = turn.await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, shown);
}
```

## 写一个插件

工具放进插件，插件放进登记表。不属于插件的工具用 `register_tools`。

```rust
use ahx_core::{
    Plugin, PluginManifest, Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolRegistry,
    async_trait,
};
use serde_json::{Value, json};

struct Count;

#[async_trait]
impl Tool for Count {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "count".into(),
            description: "Count the characters in a text".into(),
            parameters: json!({
                "type": "object",
                "required": ["text"],
                "properties": {"text": {"type": "string"}}
            }),
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        // 参数是模型写的，形状可能不对；说明原因，它会改了再试。
        let Some(text) = input["text"].as_str() else {
            return Err(ToolError::Direct("text is required".into()));
        };
        Ok(ToolOutput {
            content: text.chars().count().to_string(),
            images: Vec::new(),
            details: None,
        })
    }
}

struct Counting;

impl Plugin for Counting {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "counting".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Counts characters".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(Count)]
    }
}

let mut registry = ToolRegistry::new();
registry.register_plugin(Counting).unwrap();
assert_eq!(registry.names(), ["count"]);
```

插件还能跟着会话恢复状态、在每次请求之前插话、拦住一轮不让结束，各个方法什么时候调用见[根 README 的表](../../README.md#workspace)。

## 接口

| 类型 | 用途 |
| --- | --- |
| `Agent` | 一段对话。`run_turn` 跑一轮，`run_queued` 为排着的话或后台的结果起一轮，`compact` 压缩，`set_model` 换模型，`open_branch` 换分支 |
| `AgentEvent` | 跑的时候发生的每件事 |
| `AgentQueue` | 从外面递进去的东西：`steer` 插进这一轮，`follow_up` 等这一轮结束，`post`、`leave` 送后台的结果，`name` 送会话名，`choose_model`、`choose_thinking_level` 送用户选好的，下一轮开始换上 |
| `EntryLog` | 会话的全部条目存在哪里，由宿主实现；`Agent` 只留着上下文用得到的 |
| `Model` | 适配器实现它。增量只用于显示，返回的整条回复才进历史 |
| `ToolRegistry` | 先登记全部工具，再用 `retain_ordered` 留下选中的。工具一个都没选中的插件不启用，本来就没有工具的总是启用 |
| `ToolContext` | 工具执行时手上的东西：会话编号、工作目录、取消令牌、上报进度和花费 |
| `ask_aside` | 发一次不进对话的请求，用掉多少照样记账 |

## 行为

- 一条回复里的几个工具调用同时执行，结果按调用的先后写进会话。
- 取消之后，工具自己响应 `ToolContext::cancellation_token`，最多再等 5 秒。已经写进会话的不回滚。
- 失败的请求默认重发 3 次，间隔从 2 秒起翻倍，最多 60 秒。模型拒绝回答的，设置里写多少都最多重发 10 次。
- 离窗口上限不到 16,384 个 token 时先压缩，留下最近约 20,000 个 token 的原文。
- 出错和中断的回复留在会话里，不再发给模型。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/agent.rs`、`src/agent/stop.rs` | 循环本身；一轮要结束时怎么问插件 |
| `src/context.rs` | 从会话条目得出发给模型的消息，估算占了多少 |
| `src/compaction/` | 什么时候压缩、留下哪些、摘要怎么写 |
| `src/retry.rs` | 哪些失败值得重发，隔多久 |
| `src/queue.rs` | 从外面递进来的话、通知和选好的模型 |
| `src/model.rs`、`src/plugin.rs`、`src/types.rs` | 各个 trait 和数据类型 |

## 测试

`tests/` 按主题分文件，模型都由脚本扮演。`tests/fixtures/` 是用 Pi 生成的期望值，对照压缩和历史转换。

容易做错的地方见 [AGENTS.md](../../AGENTS.md) 的“分层”和“模型”两节。
