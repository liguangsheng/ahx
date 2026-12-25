# ahx-cli

命令行入口和全屏界面。包名和程序名都是 `ahx`。

```sh
cargo run -p ahx -- --workspace .            # 全屏
cargo run -p ahx -- --print "总结这个仓库"   # 只打印最后的回复
cargo run -p ahx -- --mode json "检查一下"   # 每件事一行 JSON
```

怎么用见[根 README](../../README.md)，这里说代码怎么分。会话、模型和工具都由 [`ahx-host`](../ahx-host/README.md) 准备好，这边只管收按键、画画面。插件的工具在对话流里写什么由插件给，这边不按名字判断。

## 从按键到画面

```text
main.rs        主循环：按键、Agent 的事件、退出信号和定时，来了哪样处理哪样
  app/         状态和操作：按键做什么，一轮怎么开始和结束
  transcript/  对话流：一项一项的内容，排成终端行
  ui/          画一帧：对话区、名单、输入框、状态栏、对话框
  text/ theme/ 折行、Markdown、代码高亮、diff；颜色
  terminal.rs  终端驱动：进出全屏，查询颜色
```

- 有更新时最快 33 毫秒画一帧；有光在走时 50 毫秒，只有转圈时 80 毫秒，空闲时 200 毫秒看一眼有没有新的事。
- `App` 里，一段对话自己的状态都在 `Conversation`：主会话是 `main`，进去看的子代理在 `visit`。看后台命令时（`viewed`）只换掉对话区，输入框和状态栏还是主会话的。写代码时先想清楚说的是哪一段，见 [AGENTS.md](../../AGENTS.md#子代理) 的“子代理”一节。
- 长会话展开后有几十万行，所以只排视口附近的几项，其余滚动到了再排。
- `ui/` 画的时候记下各部分的位置，`app/mouse.rs` 照着它判断点到了什么。

## 要改什么，看哪里

| 要改 | 看 |
| --- | --- |
| 命令行选项，三种模式怎么选、退出码是多少 | `src/main.rs` |
| 一轮的开始和结束，事件怎么变成对话流 | `src/app/events.rs`、`src/app/conversation.rs` |
| `/命令`、补全菜单 | `src/app/commands.rs`、`src/app/complete.rs` |
| 快捷键 | `src/app/keys.rs`、`src/editor/keys.rs`；说明在 `src/app/hotkeys.md` |
| 鼠标 | `src/app/mouse.rs`、`src/selection.rs` |
| 输入框里打字 | `src/editor.rs` 和 `src/editor/` |
| 忙时排队的消息，`!` 命令 | `src/app/queue.rs`、`src/app/shell.rs` |
| 命令行里的 `@文件`，启动时的提问 | `src/files.rs`、`src/startup.rs` |
| 会话树、会话选择器 | `src/app/tree.rs`、`src/ui/tree.rs`；`src/app/sessions.rs` |
| 模型和 thinking 的选择器 | `src/app/dialog.rs`、`src/app/model.rs`、`src/ui/dialogs.rs` |
| `/goal`、`/strict`、`/memory`、`/rename` | `src/app/goal.rs`、`src/app/strict.rs`、`src/app/memory.rs`、`src/app/naming.rs` |
| 提问的对话框 | `src/app/ask.rs`、`src/ui/ask.rs` |
| 进到子代理、后台命令里看 | `src/app/visit.rs`；`src/app/job_view.rs`、`src/transcript/job.rs` |
| 对话流里每种内容怎么画 | `src/transcript/item.rs`、`src/transcript/block.rs` |
| 工具调用怎么画 | `src/transcript/tool.rs` 和 `src/transcript/tool/` |
| 步骤怎么并成一行 | `src/transcript/turn.rs` |
| 输入框、刻度尺、状态栏 | `src/ui/composer.rs`、`src/ui/ruler.rs`、`src/ui/footer.rs` |
| 后台的名单 | `src/app/subagents.rs`、`src/ui/roster.rs` |
| 折行、Markdown、代码高亮、diff | `src/text/wrap.rs`、`src/text/markdown.rs`、`src/text/highlight.rs`、`src/text/diff.rs` |
| 颜色 | `src/theme.rs`、`src/theme/system.rs`、`src/theme/dark.json`、`src/theme/light.json` |
| 剪贴板、退出信号、git 状态 | `src/clipboard.rs`、`src/signals.rs`、`src/git.rs` |

恢复终端和退出的路径上不要用 `println!`、`eprintln!`：终端可能已经关掉，写不出去就会 panic。

## 测试

| 测试 | 查什么 |
| --- | --- |
| `src/` 里的 `tests.rs`、`*_tests.rs` | 单元测试，画面画在内存里检查；支架在 `src/test_support.rs` |
| `src/ui/random_tests.rs` | 随机按键、鼠标、内容和窗口尺寸，不应崩溃 |
| `tests/modes.rs`、`tests/errors.rs` | 启动真的程序：对着模拟服务跑打印和 JSON 模式；出错时的报错和退出码 |
| `make smoke` | 在真实的伪终端里跑全屏界面，不访问外部模型 |

改动大时多跑几组随机操作，再到真实终端里看一遍宽窄和忙闲：

```sh
AHX_RANDOM_SEEDS=200 cargo test -p ahx random_input
```

`tests/fixtures/` 是 Pi 自己的组件画出来的，逐字、逐格对照。排版、颜色和高亮的由 `node scripts/pi_ui_fixtures.mjs <Pi 的 node_modules 目录>` 生成，提问对话框的由 `scripts/pi_ask_fixtures.mjs` 生成，见 [`ahx-ask`](../../plugins/ahx-ask/README.md)。
