# ahx-background

`bash_background` 工具：长命令放到后台跑，结束时把退出码和输出的末尾送进对话。`bash_stop` 停下一条。

怎么启用、在界面里怎么看，见[根 README](../../README.md#后台命令)。

进程、排队的通知和输出文件都由 [`ahx-tools`](../../crates/ahx-tools/README.md) 的 `jobs::Jobs` 管；这里只管参数、给模型的措辞，以及在对话流里怎么写。

## 接到宿主上

```rust
use ahx_background::{BackgroundPlugin, WORDING};
use ahx_core::{Agent, AgentConfig, Model, ToolRegistry};
use ahx_tools::{Shell, jobs::Jobs};

fn assemble(model: impl Model + 'static) -> (Agent, Jobs) {
    let jobs = Jobs::default();
    let shell = Shell::new(None, None).with_jobs(jobs.clone());

    let mut registry = ToolRegistry::new();
    registry.register_tools(shell.tools()).unwrap();
    registry
        .register_plugin(BackgroundPlugin::new(jobs.clone(), shell))
        .unwrap();

    // 接上主会话，结果才有地方送；`bash` 等着的命令也才会在用户插话时转过来。
    let agent = Agent::new(model, registry, AgentConfig::default());
    jobs.report_to(agent.queue_handle(), WORDING);
    (agent, jobs)
}
```

`jobs` 的另一份交给界面，用来列名单、看输出、停下。没有界面时宿主不提供这个工具：没有人接收晚到的结果。

## 工具

| 工具 | 参数 |
| --- | --- |
| `bash_background` | `command`、`description`；可选 `timeout`，单位是秒，默认不限 |
| `bash_stop` | `id` |

用户选了第一个，第二个自动带上。命令执行之前和 `bash` 一样，要先过 `Shell::permit`。

## 留在会话里的

启动的结果、结束的通知，以及 `bash` 转到后台时的结果，都带 `details`。界面照着它画；续接和换分支之后，也靠它认出哪些结果还没送到。改字段时要让旧会话还读得懂。

```json
{"job": "3fa9c1d2", "label": "Full test suite", "state": "background", "file": "/tmp/ahx-bash-….log"}
{"job": "3fa9c1d2", "label": "Full test suite", "state": "exited", "code": 0, "tookMs": 130000, "file": "…", "cut": false}
```

结束时的 `state` 是 `exited`、`timed_out`、`stopped`、`failed`，或者 `lost`：启动过，却等不到结果了，例如中途退出过 ahx。`cut` 表示输出没有全带上。

| 消息的来源标识 | 是什么 |
| --- | --- |
| `bash_background` | 结束时的通知，输出超过 8 KB 时只带末尾 |
| `bash-running` | 压缩之后提醒模型还有哪些在跑，不显示 |

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 插件本身：换分支时停下哪些、补上哪些结果 |
| `src/tool.rs` | 两个工具 |
| `src/report.rs`、`src/record.rs` | 给模型的文字和 `details`；对话流里的记录 |

测试在 `tests/background.rs`，从启动到送达的整个过程在 `crates/ahx-host/tests/background.rs`。容易做错的地方见 [AGENTS.md](../../AGENTS.md#后台命令) 的“后台命令”一节。
