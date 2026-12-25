# ahx-agent

`agent` 工具：把一件事交给子代理做。它有自己的上下文，做完只把报告交回来，做法照 Claude Code。`agent_send` 对派出过的一个说话，`agent_stop` 停下一个。

怎么用、怎么写自己的角色，见[根 README](../../README.md#子代理)。

子代理的事分在三处：

| 在哪里 | 管什么 |
| --- | --- |
| 这里 | 工具的参数，自带的角色，给模型的措辞，对话流里怎么写 |
| [`ahx-crew`](../../crates/ahx-crew/README.md) | 启动、排队、说话、停下、交报告 |
| `ahx-host` 的 `src/subagents.rs` | 用什么模型、工具和提示词，会话记录写在哪里 |

## 接到宿主上

```rust
use ahx_agent::{AgentPlugin, Options, Role, TOOLS};
use ahx_core::ToolRegistry;
use ahx_crew::{Crew, Tools};

// 怎么造子代理由宿主的 Recruiter 决定，另外接在 crew 上。
let crew = Crew::default();
let options = Options {
    // 有界面，晚到的报告有人接收。
    background: true,
    // 角色文件里读出来的；和自带的同名时取代它。
    roles: vec![Role {
        name: "vision".into(),
        description: "reads screenshots and other images".into(),
        instructions: "Describe only what you can see.".into(),
        tools: Tools::Only(vec!["read".into()]),
        model: None,
        thinking: None,
    }],
    models: Vec::new(),
};

let mut registry = ToolRegistry::new();
registry
    .register_plugin(AgentPlugin::new(crew, options))
    .unwrap();
assert_eq!(registry.names(), TOOLS);
```

## 工具

| 工具 | 参数 |
| --- | --- |
| `agent` | `description`、`prompt`；可选 `subagent_type`、`model`、`run_in_background` |
| `agent_send` | `agent`、`message`；可选 `run_in_background` |
| `agent_stop` | `agent` |

- `model` 只在配了不止一个模型时才有，`run_in_background` 只在有后台时才有。没有后台时一律等报告。
- 用户选了 `agent`，另外两个自动带上，见 `companions`；没有后台时用不着停下谁，不带 `agent_stop`。
- 自带的角色在 `src/role.rs`：`general` 什么都能做，`explore` 只读。也认 Claude Code 的叫法 `general-purpose` 和 `plan`。

## 留在会话里的

工具的结果和晚到的报告都带 `details`。界面照着它画；续接和换分支之后，也靠它认出哪些报告还没送到。改字段时要让旧会话还读得懂。

```json
{
  "agent": "3fa9c1d2", "role": "explore", "label": "Map the entry point",
  "model": null, "state": "finished", "tools": 12, "tokens": 45000,
  "tookMs": 80000, "transcript": "/…/3fa9c1d2.jsonl"
}
```

`state` 是 `background` 时报告还没到；到了之后是 `finished`、`partial`、`failed` 或 `stopped`。等报告的时候是 `queued` 和 `running`。

| 消息的来源标识 | 是什么 |
| --- | --- |
| `agent` | 晚到的报告 |
| `agent-running` | 压缩之后提醒模型还有哪些在跑，不显示 |
| `user` | 在子代理自己的会话里：用户直接对它说的话，原话在 `details.text` |

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 插件本身：换分支时停下哪些、补上哪些报告 |
| `src/tool.rs`、`src/input.rs` | 三个工具；读参数，写参数的 schema |
| `src/role.rs`、`src/words.rs` | 角色；用户直接说的话怎么写给它看 |
| `src/report.rs`、`src/record.rs` | 给模型的文字和 `details`；对话流里的记录 |

测试在 `tests/agent.rs`，请求和会话文件的样子在 `crates/ahx-host/tests/subagents.rs`。容易做错的地方见 [AGENTS.md](../../AGENTS.md#子代理) 的“子代理”一节。
