# ahx-goal

`/goal`：用户写下一个完成条件。模型每次停下来，就接着现在的对话另问一次模型，让它当旁观者判断条件满足了没有；没满足的话，带着“还差什么”接着跑。

怎么写条件、什么时候会停下来等人，见[根 README](../../README.md#目标)。

没有工具，总是启用，模型看不到也改不了目标。

## 接到宿主上

```rust
use ahx_core::{Agent, AgentConfig, Model, ReplyUsage, ToolRegistry};
use ahx_crew::Crew;
use ahx_goal::{Goal, Running, Surroundings};
use std::{sync::Arc, time::Duration};

/// 评估要用到、又不归目标管的事。
struct Around;

impl Surroundings for Around {
    fn price(&self, _: &ReplyUsage) -> Option<f64> {
        // 没有配价格。
        None
    }

    fn local_time(&self, unix_ms: u64) -> String {
        format!("{unix_ms} ms")
    }

    fn running(&self) -> Vec<Running> {
        // 后台没有要等的。
        Vec::new()
    }

    fn waited(&self) -> Duration {
        Duration::ZERO
    }
}

fn assemble(model: impl Model + 'static) -> (Agent, Goal) {
    // 复核的子代理从 crew 派出。
    let goal = Goal::new(Arc::new(Around), Crew::default());
    let mut registry = ToolRegistry::new();
    registry.register_plugin(goal.clone()).unwrap();

    let agent = Agent::new(model, registry, AgentConfig::default());
    goal.report_to(agent.queue_handle());
    // 界面上：goal.set("测试全部通过")，空闲时再用 agent.run_queued 起一轮。
    (agent, goal)
}
```

界面用另一份：`set`、`clear` 设下和去掉，`status`、`describe` 看现在怎么样，`outcome` 看最后怎么样了。

## 一次评估

1. 一轮要结束时，core 调用 `before_stop`。没有目标，或者停着等用户时，直接放行。
2. 接着现在的对话问一次，回答是一个 JSON。答得不能用的，指出哪里不对再问一次。
3. 说达成了，就派一个只读的子代理去工作区复核。没通过的算没达成，带着它的意见接着跑；没查成的照达成算，写明没有复核。
4. 结论写成一条消息放进会话。没达成的接着跑，其余的结束这一轮。

| 结论 | 之后 |
| --- | --- |
| 没达成 | 带着还差什么接着跑。连着 8 次之间没有用过工具，就停下等用户 |
| 在等后台的事 | 结束这一轮，结果送来再接着跑；等满 30 分钟让模型看一眼，之后隔 1 小时、2 小时 |
| 达成、到了上限、不可能 | 目标结束 |
| 缺用户给的东西，或者用户说先停 | 停下等用户，目标还在 |
| 请求一直失败 | 多半没计费的，隔 1、5、15、30、60 分钟自己再试；多半计费的停下等用户 |

## 留在会话里的

目标的每件事都是会话里的一条消息，来源标识是 `goal`。状态只从会话里的条目重建，所以续接和换分支不用另外存什么。字段在 `src/note.rs`：`event`、`goal`、`condition`、`reason`，到那时为止的 `turns`、`timeMs`、`tokens`、`cost`，复核的结果在 `audit`，为评估另发的请求在 `asked`。

## 改的时候要注意

- 评估的请求只能在末尾加消息。系统提示词、工具、思考档位动一点，整段对话的缓存就作废。改完核对 `crates/ahx-host/tests/goal.rs`。
- `before_stop` 的 future 随时会丢掉。派出去的复核靠 `Drop` 停下，已经问过的请求先留着，记在下一条里。
- 加新的状态时，先想清楚压缩之后还算不算得出。

别的见 [AGENTS.md](../../AGENTS.md#目标) 的“目标”一节。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 插件和界面用的操作，一次评估的过程，停着时的闹钟 |
| `src/state.rs`、`src/note.rs` | 现在怎么样；留在会话里的记录 |
| `src/check.rs`、`src/verdict.rs` | 问一次；从回答里读出结论 |
| `src/audit.rs` | 复核 |
| `src/command.rs` | `/goal` 后面写的是什么 |
| `src/wording.rs`、`src/record.rs` | 给模型看的话；对话流里的记录 |

测试在 `tests/goal.rs`，由脚本扮演模型；发出的请求在 `crates/ahx-host/tests/goal.rs`。
