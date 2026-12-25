# ahx-strict

弱一些的模型执行收不回来的命令之前，先问用户，例如推送、部署、改数据库。

怎么启用、哪些模型不受约束，见[根 README](../../README.md#严格约束)。

没有工具，也不改对话。严格约束有两部分，这里只管后一部分：

| 什么 | 在哪里 |
| --- | --- |
| 多读一份 `AGENTS.strict.md`；对哪些模型生效 | `ahx-host` 的 `src/prompt.rs` 和 `src/strict.rs` |
| 认出命令，问用户 | 这里 |

## 接到宿主上

```rust
use ahx_core::ToolRegistry;
use ahx_question::Questions;
use ahx_strict::Strict;
use ahx_tools::{CommandRules, Shell};
use std::sync::Arc;

let questions = Questions::default();
// 认不出是哪个模型时，也受约束。
let binds = |model: Option<&str>| !model.is_some_and(|id| id.starts_with("claude-opus-"));
let strict = Strict::new(binds, Some(questions));

// 命令经 CommandRules 到这里；登记成插件只是为了列出来。
let rules: Arc<dyn CommandRules> = Arc::new(strict.clone());
let shell = Shell::new(None, None).with_rules(Some(rules));

let mut registry = ToolRegistry::new();
registry.register_tools(shell.tools()).unwrap();
registry.register_plugin(strict).unwrap();
assert_eq!(registry.names(), ["bash"]);
```

第二个参数是提问的通道。没有界面时给 `None`，要用户同意的一律不执行。子代理用 `strict.for_subagents()`，它问不到用户，由它把命令写进报告。

## 认哪些命令

| 种类 | 例子 |
| --- | --- |
| 推送、部署、安装或发布 | `git push`、`kubectl apply`、`make install` |
| 改数据库 | `psql -c "DELETE FROM users"` |
| 丢弃改动、删除目录 | `git reset --hard`、`rm -r src` |
| 按名字结束进程 | `pkill node` |
| 启停容器和服务，清理 Docker | `docker compose down`、`systemctl restart nginx` |
| 重启桌面、结束登录会话、关机或重启 | `reboot` |

- 只认常见写法，认不出的宁可漏掉。防的是想不到后果，不防有意绕过。
- 引号里的字、heredoc 的正文不当命令；`ssh`、`docker exec`、`sh -c` 里面套着的会接着看，最多 8 层，不然很深的写法会把栈用完。
- 测试用的库、临时目录和容器里的文件不问。
- 只管模型要执行的，用户自己用 `!` 执行的不过这里。

规则和 Pi 的扩展 strict 是同一套，改了两边一起改，再拿真实会话里的命令回放，看有没有乱弹。

## 怎么问

- 对话框的第一项是“不执行”，光标停在上面，误按的回车不会放行。可以放行一次，或者这个会话里同一种都放行。
- 60 秒没有人应就不执行。同时来几条时一条一条问。
- 不执行的理由写在结果的最后一行：失败的命令在对话流里收成一行时，显示的是最后一行。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 问用户，记住放行过哪些 |
| `src/commands.rs` | 从一段 shell 文本里找出收不回来的命令 |
| `src/split.rs` | 把 shell 文本拆成一条条简单命令 |

单元测试在各模块旁边和 `src/tests.rs`；换模型、派子代理时的在 `crates/ahx-host/tests/strict.rs`。
