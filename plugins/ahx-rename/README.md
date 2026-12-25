# ahx-rename

会话名。新会话照用户说的话自动起一个，`/rename` 照最近几轮重新起。

语言、长度怎么设，见[根 README](../../README.md#会话名)。

没有工具，模型不知道有名字这回事。说过什么从插件的钩子里听；起名时另发一个很小的请求，不进对话。

## 接到宿主上

```rust
use ahx_core::{CustomMessage, Model, ToolRegistry};
use ahx_rename::{Rename, Rules, Surroundings, Using};
use std::sync::Arc;

/// 起名要用到、又不归它管的事。
struct Around;

impl Surroundings for Around {
    /// 连上会话正在用的模型。
    fn connect(&self, using: Option<&Using>) -> Result<Box<dyn Model>, String> {
        Err(format!("没有配置 {using:?}"))
    }

    /// 插件消息其实是用户说的，例如 `/goal` 设下的目标。
    fn said_by_user<'a>(&self, _: &'a CustomMessage) -> Option<&'a str> {
        None
    }
}

let rules = Rules {
    // 没有界面时关掉。
    auto: true,
    language: "中文".into(),
    max_length: 10,
};
let rename = Rename::new(rules, Arc::new(Around));

let mut registry = ToolRegistry::new();
registry.register_plugin(rename.clone()).unwrap();
assert!(registry.names().is_empty());
```

建好 `Agent` 之后用 `report_to` 接上它的队列，名字从那里写进会话。

## 界面怎么用

| 方法 | 做什么 |
| --- | --- |
| `again` | 照最近 5 轮重新起；还没有说过话时返回 `false` |
| `news` | 取走最近一次的结果：自动起的，或者 `/rename` 起的 |
| `leave` | 换会话、退出、用户自己起了名字之前调用：正在问的停下，花掉的照样记账 |

换会话之前漏掉 `leave`，还在问的名字和花费会落到下一个会话头上。

## 行为

- 只给从头开始的会话自动起，续接的和已经有名字的不起。
- 用户说第一句话就问。看不出要做什么的，例如“继续”，模型回答一个 `-`，连同下一句再问，最多三次。
- 太长的带着字数再问一次，还是长就截断，末尾是 `…`。长过 60 个字符的，是没有照要求答，不用。
- 没连上、限流时隔 5 秒、20 秒再试。
- 思考档位开到最低，不是关掉：有的网关不许关。

名字和花费经 `AgentQueue::name` 交给 `Agent` 写成 `session_info` 条目。不要从外面直接写会话文件，`Agent` 的下一条会接不上。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 插件和界面用的操作，什么时候该问 |
| `src/turns.rs` | 最近几轮说了什么 |
| `src/ask.rs` | 问模型，把答的整理成名字 |

测试在 `tests/rename.rs`；发出的请求、名字和花费怎么留在会话里，在 `crates/ahx-host/tests/naming.rs`。自动起名会多发一个请求，别的测试里要关掉。
