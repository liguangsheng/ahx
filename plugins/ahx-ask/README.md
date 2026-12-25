# ahx-ask

`ask_user_question` 工具：让模型把拿不准的地方列成选项问用户。参数、措辞和结果照 Pi 的扩展 `@juicesharp/rpiv-ask-user-question` 2.16.0。

怎么启用、怎么作答，见[根 README](../../README.md#向用户提问)。

这里只管参数和给模型的话。提问的通道在 [`ahx-view`](../../crates/ahx-view/README.md#向用户提问)，对话框在 `ahx-cli` 的 `src/app/ask.rs` 和 `src/ui/ask.rs`。

## 接到宿主上

```rust
use ahx_ask::{AskPlugin, TOOL_NAME};
use ahx_core::ToolRegistry;
use ahx_view::question::Questions;

// 另一份交给界面，由它取走问题、交回答案。
let questions = Questions::default();

let mut registry = ToolRegistry::new();
registry
    .register_plugin(AskPlugin::new(questions.clone()))
    .unwrap();
assert_eq!(registry.names(), [TOOL_NAME]);
```

没有界面时宿主不提供这个工具：没有人回答，它会一直等下去。

## 参数

一次最多 4 个问题，每个至少 2 个选项。

- 形状有偏差但看得懂的照常接受，省得模型重写一遍，例如把整个数组写成了 JSON 字符串。
- 不能拿给用户看的退回去说明原因：没有问题、问题太多、问题或选项重复、选项太少，或者选项叫 `Other`、`Type something.`、`Next`。前两个和对话框自己加的那行重复，后一个是多选题的“下一题”。
- 选项可以带 `preview`，单选时连同用户选中的那份一起告诉模型。

## 留在会话里的

结果的 `details` 形状同原扩展，对话流里的记录照着它画：

```json
{
  "answers": [
    {"questionIndex": 0, "question": "用哪种缓存策略？", "kind": "option", "answer": "LRU", "notes": "只在开发环境"}
  ],
  "cancelled": false
}
```

`kind` 是 `option`、`multi`（选中的在 `selected`）或 `custom`（用户自己写的）。没答的题号在 `unanswered`，写给整组问题的备注在 `globalNote`；被退回的有 `error`。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 工具的说明和参数；提问，中断时停止等待 |
| `src/parse.rs` | 读参数，检查能不能拿给用户看 |
| `src/report.rs`、`src/record.rs` | 给模型的话和 `details`；对话流里的记录 |

## 测试

`tests/ask.rs` 逐字对照原扩展的结果。样本由它生成，对话框的样本（`crates/ahx-cli/tests/fixtures/pi_ask.json`）也在这时一起生成：

```sh
node scripts/pi_ask_fixtures.mjs <@juicesharp/rpiv-ask-user-question 目录> <Pi 的 node_modules 目录>
```
