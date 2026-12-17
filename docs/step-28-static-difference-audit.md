# 第 28 步：Pi 1.9.0 与 AHX 差异盘点

## 范围与口径

这是只读静态盘点，基准为 Pi 1.9.0 与 AHX 提交 `ffa065c`（第 27 步完成后、第 29 步前）。因此它描述的是当时的差异，不是第 40 步之后的现状。按对任务完成度、上下文连续性、集成和日常操作的影响排序；行号对应下列固定源码版本。

Pi 路径前缀：`/home/lgs/.pi/agent/install/releases/1.9.0/node_modules/@earendil-works/`。AHX 路径均为仓库相对路径，按 `ffa065c` 检出时的行号。

## 差异（高影响到低影响）

1. **会话只有进程内历史，无法崩溃恢复或跨进程续接。** Pi 将 JSONL 会话落盘，条目用 `id` / `parentId` 形成树，并提供 continue/resume；当时 AHX 是 `Vec<Message>`，只有查询及清空接口。进程退出即失去历史。
   - Pi：`pi-coding-agent/docs/session-format.md:3-14`；`pi-coding-agent/docs/sessions.md:7-21,38-50`
   - AHX：`crates/ahx-core/src/agent.rs:22,90-100`

2. **没有自动或手动上下文压缩，长会话只能耗尽模型窗口。** Pi 在 `contextWindow - reserveTokens` 阈值压缩，亦支持 `/compact` 和溢出恢复；当时 AHX 的 `AgentConfig` 没有压缩设置或阈值恢复路径。
   - Pi：`pi-coding-agent/docs/compaction.md:20,29-41`
   - AHX：`crates/ahx-core/src/types.rs:297-306`；`crates/ahx-core/src/agent.rs:120-180`

3. **运行时只支持 `openai-completions`。** Pi 的 API 类型和 provider adapters 覆盖多个协议；当时 AHX 会拒绝其他 `api`，不能在同一对话里切换 Anthropic、Responses 或 Google 模型。
   - Pi：`pi-ai/dist/types.d.ts:21-25`；`pi-ai/dist/api/openai-completions.js:78`；`pi-ai/dist/api/anthropic-messages.js:462`；`pi-ai/dist/api/openai-responses.js:108`；`pi-ai/dist/api/google-generative-ai.js:14`
   - AHX：`crates/ahx-host/src/config.rs:17,367`；`crates/ahx-host/src/models.rs:106-112`

4. **忙时输入被拒绝，没有 steering / follow-up 队列。** Pi 的 Enter 消息会在工具批次边界送达，Alt+Enter follow-up 在当前任务完成后送达；Esc 取消时可将排队文本还给编辑器。当时 AHX 在忙时 Enter 直接提示“请求进行中”。
   - Pi：`pi-agent-core/dist/agent-loop.js:89-120,196-201`；`pi-coding-agent/docs/usage.md:36-40`；`pi-coding-agent/docs/keybindings.md:165-167`
   - AHX：`crates/ahx-cli/src/app/keys.rs:96-98`

5. **多工具调用串行执行，延长同批任务延迟。** Pi 默认并行执行无 `sequential` 限制的调用，并按原始调用顺序收集结果；AHX 对 `calls` 逐个 `await self.execute(...)`。
   - Pi：`pi-agent-core/dist/agent-loop.js:373-378,414-455`
   - AHX：`crates/ahx-core/src/agent.rs:334-399`

6. **没有长驻 JSON-RPC 控制接口。** Pi RPC 可接收 JSONL 命令、关联响应并持续发送事件，面向 IDE 和外部 UI；当时 AHX 仅有 TUI、一次性 print、一次性 JSON 三种运行路径。
   - Pi：`pi-coding-agent/docs/cli.md:32,47-53`；`pi-coding-agent/docs/rpc.md:3-15,35-44`
   - AHX：`crates/ahx-cli/src/main.rs:30,190-214`

7. **插件扩展面窄于 Pi extensions。** Pi extension 可监听生命周期、注册工具、命令、provider 等；当时 AHX 的 `Plugin` 主要注册 `Tool` 并提供提示词，没有等价的生命周期 hook、命令注册或运行时 provider 注册。
   - Pi：`pi-coding-agent/docs/extensions.md:3-16,188-213,233-250`
   - AHX：`crates/ahx-core/src/plugin.rs:34-57,91-93`

8. **read 不支持图片附件。** Pi 可处理图片、按模型能力缩放/转换并作为 image block 传入；AHX 在 driver 层识别图片后直接返回“不支持”错误。对需要视觉检查的代码/设计任务是功能缺口。
   - Pi：`pi-coding-agent/dist/core/tools/read.js:177,204-227`
   - AHX：`plugins/ahx-workspace/src/driver.rs:135-139`

9. **历史消息没有协议身份、缓存用量或签名元数据。** Pi 的 assistant message 带 `api/provider/model`，Usage 有 `cacheRead/cacheWrite`，thinking/text/tool parts 可携带签名；AHX 当时的数据结构没有这些字段，跨模型上下文无法保留或按来源过滤这些数据。
   - Pi：`pi-ai/dist/types.d.ts:280-311,404-406`
   - AHX：`crates/ahx-core/src/types.rs:167-211,262-268`

10. **系统提示词没有 Pi 文档段和 skills 注入。** Pi 会加入可按需读取的 harness 文档说明，并将已发现 skills 格式化进提示词；当时 AHX 明确跳过 `<docs>`，也未发现、列出或读取 skills。
    - Pi：`pi-coding-agent/dist/core/system-prompt.js:88-107`
    - AHX：`crates/ahx-host/src/prompt.rs:288-308`

11. **grep/find 的实现与 Pi 的 rg/fd 参数语义、输出顺序不完全相同。** AHX 为避免外部二进制使用 `regex` / `globset` 与 `WalkBuilder`，并显式按路径排序；Pi 调用 rg/fd，其 glob、遍历及结果到达顺序由这些工具的规则决定。相同树上的匹配/排序边缘情形不能假设完全一致。
    - Pi：`pi-coding-agent/dist/core/tools/grep.js:90-102`；`pi-coding-agent/dist/core/tools/find.js:133-184,211-255`
    - AHX：`plugins/ahx-workspace/src/search.rs:85-105,255-265,306-344`

12. **bash 提示模型可读 `PI_*` 环境变量，但实际没有注入。** Pi 会为子进程设置 session ID/file、provider、model 和 reasoning level；AHX 保留了同一条 guideline，但当时 shell driver 不提供这些值，提示和执行环境不一致。
    - Pi：`pi-coding-agent/dist/core/tools/bash.js:159-180`
    - AHX：`plugins/ahx-shell/src/tools.rs:66-68`

13. **bash 缺少 Pi 的程序化 structuredContent 结果。** Pi 的 bash 结果除文本外还提供 `output`、`truncated`、`exit_code`、`wall_time_seconds` 和完整输出路径，供 codemode 等调用方使用；当时 AHX 的通用 `ToolOutput` 只有文本与自由格式 `details`，没有同形 structuredContent 接口。
    - Pi：`pi-coding-agent/dist/core/tools/bash.js:323-343`
    - AHX：`crates/ahx-core/src/plugin.rs:34-39`；`plugins/ahx-shell/src/tools.rs:120-153`

14. **内置 slash command 集合明显较少。** Pi 提供 settings、会话命令、compact、export、reload、hotkeys 等；当时 AHX 自动补全只有 model、thinking、clear、motion、help、quit 等七项。
    - Pi：`pi-coding-agent/docs/slash-commands.md:11,23-30,38,50-51`
    - AHX：`crates/ahx-cli/src/app/complete.rs:7-14,163-175`

15. **没有按工具注册的结果 renderer。** Pi tool component 会按工具解析专用 `resultRenderer`（可由 extension 提供）；当时 AHX 的渲染主要按通用工具卡片处理，仅对 bash、edit 等硬编码特例。
    - Pi：`pi-coding-agent/dist/modes/interactive/components/tool-execution.js:247-263`；`pi-coding-agent/dist/core/extensions/types.d.ts:1749`
    - AHX：`crates/ahx-cli/src/ui/conversation.rs:132-134,292-315`

16. **TUI 的 theme 与 keybinding 不可像 Pi 那样配置。** Pi 有 system/dark/light 与自定义 theme，且用命名 action 映射用户 keybindings；当时 AHX 使用编译期固定颜色，并在 `keys.rs` 中直接匹配终端事件。
    - Pi：`pi-coding-agent/docs/themes.md:3-14,26-38`；`pi-coding-agent/docs/keybindings.md:3-21`
    - AHX：`crates/ahx-cli/src/ui/theme.rs:7-18`；`crates/ahx-cli/src/app/keys.rs:60-120`

17. **Esc 只取消当前工作，不恢复待发文本或处理 Pi 的双 Esc 导航。** Pi 会在 abort 时把 steering/follow-up 队列放回 editor，并支持配置的 double-Escape 动作；当时 AHX 忙时 Esc 仅调用 `cancel_turn()`，且还没有队列。
    - Pi：`pi-coding-agent/dist/modes/interactive/interactive-mode.js:1637,2591-2618,4126-4140`
    - AHX：`crates/ahx-cli/src/app/keys.rs:60-62`；`crates/ahx-cli/src/app/events.rs:264-278`

18. **未知工具错误文本不一致。** Pi 返回 `Tool <name> not found`，AHX 返回 `unknown tool '<name>'`；若上层或测试按结果文本分支，会出现兼容差异，实际影响较低。
    - Pi：`pi-agent-core/dist/agent-loop.js:488-493`
    - AHX：`crates/ahx-core/src/agent.rs:453-460`
