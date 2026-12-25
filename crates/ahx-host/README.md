# ahx-host

把设置、模型、提示词、会话、工具和插件拼成一个能跑的 `Agent`。前端只和它打交道，不用知道下面有哪些 crate；它自己不依赖终端和界面库，所以全屏、打印和 JSON 三种模式用的是同一个入口。

## 用法

```rust,no_run
use ahx_host::{
    CancellationToken, StartupOptions, TrustDecider, TrustDecision, TrustPrompt, async_trait,
    prepare,
};

/// 没有人可问：没有信任过的项目，跳过它的提示词和技能。
struct NobodyToAsk;

#[async_trait]
impl TrustDecider for NobodyToAsk {
    async fn decide(&mut self, _: TrustPrompt) -> anyhow::Result<TrustDecision> {
        Ok(TrustDecision::Skip)
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let options = StartupOptions {
        model: Some("local-coder".into()),
        no_session: true,
        ..StartupOptions::default()
    };
    // 用户在启动时的提问里取消了，就没有。
    let Some(mut host) = prepare(options, &mut NobodyToAsk).await? else {
        return Ok(());
    };
    let cancellation = CancellationToken::new();
    let turn = host.agent.run_turn("总结这个仓库", cancellation, |_| {});
    println!("{}", turn.await.response);
    Ok(())
}
```

`StartupOptions` 大体就是命令行选项，另外有两项：`home` 换掉配置目录；`interactive` 为真时，才提供要有人回答、要有人接收结果的工具。`PreparedHost` 里除了 `agent`，还有前端要用的各样东西：待回答的提问、子代理和后台命令的名单、目标、模型目录、会话记录，以及启动时要告诉用户的警告。

## `prepare` 的次序

后一步用得到前一步的结果，挪动时留意：

1. 读 `settings.json` 和上次切换的模型，定下 provider 和模型。
2. 找到要续接或分叉的会话。续接时，工作目录换成会话自己的。
3. 登记工具和插件，按设置和命令行选好。
4. 连上模型。会话里记着的优先，命令行另外指定了才不用。
5. 找出项目自己的提示词、技能和角色文件。有才问信不信任，再拼系统提示词。
6. 登记 `agent` 插件，它要先知道有哪些角色；只留下选中的工具。
7. 建 `Agent`。先接上会话记录，再做会留下条目的事；最后把它的队列交给子代理、后台命令、目标和起名。

## 加一个插件

1. 在 `plugins/` 下建 crate，工作区自动收进来；根 `Cargo.toml` 的 `[workspace.dependencies]` 和这里的 `Cargo.toml` 各加一行。
2. 在 `src/lib.rs` 的 `toolset` 里登记。插件要用别处的东西，例如提问的通道，构造时交给它。
3. 工具在对话流里要有自己的写法，就在 `tool_view` 加一项；有面板或状态栏标签，就放进 `live_views`。
4. 想清楚三件事：子代理用不用得上（`Toolset::for_subagents` 和 `src/subagents.rs`）；没有界面时还给不给；它的消息算不算用户说的（`said_by_user`）。
5. 有工具的默认不启用，由用户写进 `defaultTools`。怎么用写进根 README，怎么写的写进插件自己的 README。

## 配置目录

默认是 `~/.ahx`，`AHX_HOME` 可以换：

| 路径 | 谁写 | 内容 |
| --- | --- | --- |
| `settings.json` | 用户 | 全部设置 |
| `AGENTS.md`、`SYSTEM.md`、`APPEND_SYSTEM.md` | 用户 | 提示词 |
| `AGENTS.strict.md` | 用户 | `/strict` 放进对话的约定 |
| `skills/`、`agents/`、`themes/` | 用户 | 技能、子代理的角色、主题 |
| `state.json`、`trust.json` | ahx | 上次切换的模型；信任过哪些目录 |
| `sessions/` | ahx | 会话，每个工作目录一个子目录 |
| `memory/` | 模型 | 持久记忆，每个项目一个子目录 |

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/config.rs` | 读设置，和命令行合并 |
| `src/models.rs`、`src/last_model.rs` | 模型目录和连接；上次切换的模型 |
| `src/tools.rs` | `--tools`、`defaultTools` 的规则 |
| `src/prompt.rs`、`src/skills.rs`、`src/roles.rs` | 系统提示词；技能；角色文件 |
| `src/trust.rs` | 项目信任 |
| `src/strict.rs` | `/strict` 放进对话的那条消息：来源标识是 `strict`，`details` 里的 `path` 是读的哪个文件 |
| `src/session.rs`、`src/session/` | 会话文件：记录、目录、分支、子代理的记录 |
| `src/subagents.rs`、`src/subagents/watch.rs` | 造子代理；进到里面看 |
| `src/goal.rs`、`src/naming.rs`、`src/web.rs` | 三个插件要知道的别处的事 |
| `src/json.rs`、`src/json_file.rs` | JSON 模式的事件；ahx 自己写的 JSON 文件 |
| `src/fuzzy.rs` | 模糊匹配，模型目录和界面的补全共用 |

## 测试

`tests/` 大多用 `tests/support` 的 `Rig`：一个模拟的服务端，加一个装好设置、规则和技能的临时目录。自己写 `StartupOptions` 时一定要指定 `home`，不然读写的是开发者自己的 `~/.ahx`。

`tests/fixtures/` 是 Pi 拼出的提示词和默认工具，逐字对照。其中两份可以重新生成：

```sh
node scripts/pi_developer_fixtures.mjs <Pi 的 node_modules 目录>
node scripts/pi_skills_fixtures.mjs <Pi 的 node_modules 目录>
```
