# ahx-todo

`todo` 工具：分阶段的任务计划，行为照 Pi 的扩展 `@pi9/todo` 0.4.0。

怎么启用、面板什么样，见[根 README](../../README.md#任务计划)。

## 接到宿主上

```rust
use ahx_core::ToolRegistry;
use ahx_todo::{TOOL_NAME, TodoPlugin};
use ahx_view::LiveView;
use std::sync::Arc;

let todo = TodoPlugin::default();
let mut registry = ToolRegistry::new();
registry.register_plugin(todo.clone()).unwrap();
assert_eq!(registry.names(), [TOOL_NAME]);

// 克隆出来的是同一份计划，交给界面画面板；还没有计划时是空的。
let panel: LiveView = Arc::new(move || todo.view());
assert!(panel().panel.is_empty());
```

## 动作

| `action` | 做什么 |
| --- | --- |
| `set` | 换掉整份计划，任务都是 `pending` |
| `add` | 加任务，已有的不动 |
| `transition` | 改状态：`pending`、`in_progress`、`completed`、`cancelled`；`workingOn` 写正在做什么 |
| `view` | 看完整的计划，带每个任务的说明 |

有一处不合规矩就整个退回，计划不变。报错的文字也照原扩展。

## 留在会话里的

每次成功的结果，`details` 里都有整份计划：`{"action": …, "state": …, "changedTasks": …}`。换分支、续接和分叉之后，取这条分支上最后一份，不用另外存什么。

提醒和压缩后补发的计划是来源标识为 `todo` 的隐藏消息，界面不显示，但仍占上下文。节奏在 `src/cadence.rs`：连续 8 次请求没碰过计划，或者 4 次以上、输出又满了 16,000 个 token，就提醒一次，每轮最多 5 次。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 工具的说明和参数，状态怎么恢复 |
| `src/plan.rs` | 计划和状态变化的规则，不涉及参数、文字和界面 |
| `src/action.rs`、`src/text.rs` | 读参数；给模型看的文字 |
| `src/cadence.rs` | 什么时候提醒 |
| `src/view.rs`、`src/record.rs` | 输入框上方的面板；对话流里的记录 |

## 测试

`tests/todo.rs` 逐字对照原扩展的结果，样本由它生成：

```sh
node scripts/pi_todo_fixtures.mjs <@pi9/todo 目录> <Pi 的 node_modules 目录>
```
