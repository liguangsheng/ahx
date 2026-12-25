# ahx-crew

子代理的登记处：启动、排队、看进度、说话、停下、交报告。

子代理就是同一个进程里的另一个 `ahx_core::Agent`，有自己的上下文。宿主建一个 `Crew`，克隆出来的几份是同一批：一份给派活的插件，一份给界面。

分工：

- 用什么模型、工具和提示词，由宿主实现的 `Recruiter` 决定，在 `ahx-host` 的 `src/subagents.rs`。
- 派给谁、怎么跟模型说，由插件决定，见 [`ahx-agent`](../../plugins/ahx-agent/README.md)。[`ahx-goal`](../../plugins/ahx-goal/README.md) 也从这里派一个去复核。
- 名单怎么画、怎么进到里面看，由界面决定。

用户看到的行为见[根 README](../../README.md#子代理)。

## 派一个出去

派出之后拿到一张 `Ticket`，报告的去处二选一：自己等，或者交代写成通知送给派活的一方。两样都不做就丢掉，报告没有人要。

```rust
use ahx_core::CustomMessage;
use ahx_crew::{Crew, Order, Report, Tools};

fn order(task: &str) -> Order {
    Order {
        label: "Map the entry point".into(),
        role: "explore".into(),
        instructions: "This task is read-only.".into(),
        tools: Tools::Except(vec!["edit".into(), "write".into()]),
        // 没写时同派活的一方。
        model: None,
        thinking: None,
        task: task.into(),
    }
}

/// 等它做完，返回它说的话。
async fn wait(crew: &Crew, task: &str) -> Result<String, String> {
    let report = crew.start(order(task))?.report().await;
    Ok(report.text.clone())
}

/// 放到后台，马上返回编号；做完时 `notice` 写的消息送进主会话。
fn leave(crew: &Crew, task: &str) -> Result<String, String> {
    let ticket = crew.start(order(task))?;
    let id = ticket.id().to_owned();
    ticket.deliver(notice);
    Ok(id)
}

fn notice(report: &Report) -> CustomMessage {
    CustomMessage {
        custom_type: "agent".into(),
        content: format!("Subagent {} reports:\n\n{}", report.id, report.text),
        display: true,
        details: None,
    }
}
```

## 接口

| 谁用 | 方法 |
| --- | --- |
| 宿主 | `set_recruiter`、`report_to` 启动时各接一次；`take_replies` 取走用量；`shutdown` 退出时全部停下，最多等 5 秒 |
| 插件 | `start` 派出；`send` 对派出过的说话；`claim` 把送通知改成自己等；`keep` 换分支时留下哪些；`past` 看以前的结局 |
| 界面 | `list` 名单，`reported` 送出还没读到的报告，`waiting`、`take_back` 看和取回还没读到的话，`stop`、`stop_all` 停下 |

`Recruiter` 要实现五个方法：

| 方法 | 做什么 |
| --- | --- |
| `hire` | 造一个新的 |
| `recall` | 找回已经结束的一个，接着它的会话记录往下 |
| `heard` | 它跑的时候发生的每件事，转给正在看它的人 |
| `closed` | 它跑完一次，在自己的记录末尾写下结局 |
| `past` | 从记录里读出以前的一个最后怎么样了 |

## 行为

- 同时最多跑 8 个，多的排队。
- 报告写的是它每次停下来时说的话，不只最后一段，见 `src/spoken.rs`。
- 对在跑的说话，它做下一步之前读到；对已经结束的说话，它带着原来的上下文接着做，再交一份报告。
- 用户自己停掉的，和用户直接追问一个已经结束的，没有人在等报告：送达时用 `AgentQueue::leave`，不为它起一轮。
- 一个子代理崩溃了，报告照样交得出去，不影响别的。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | `Crew`、`Recruiter` 和各种数据类型 |
| `src/run.rs` | 一个子代理从排队到交报告 |
| `src/ticket.rs` | 派出去的凭据：等进展、等报告、改成送通知 |
| `src/spoken.rs` | 它说过的话里哪些写进报告 |

测试在 `tests/crew.rs`，子代理用的模型由脚本扮演。容易做错的地方见 [AGENTS.md](../../AGENTS.md#子代理) 的“子代理”一节。
