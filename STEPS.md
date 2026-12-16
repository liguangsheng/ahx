# AHX 后续开发步骤

## 第 17 步：合并重复的模糊匹配，实测连接超时

- `crates/ahx-cli/src/fuzzy.rs` 与 `crates/ahx-host/src/fuzzy.rs` 合成一份，留在 host，作为模型目录的检索接口；cli 改为调用它。行为不变。
- 用不可路由地址（如 `--base-url http://10.255.255.1:9/v1`）实测连接超时：报错应写明是连接超时和秒数。有问题就修。这个实测不进 CI。

完成标准：`/model` 补全与 `--model` 模糊选择不变；汇报实测的报错原文。

## 第 18 步：core 支持工具进度输出与协作取消（为 bash 做准备）

- `ToolContext` 增加取消令牌和进度回调。工具可多次上报部分结果（文本，可带 details），core 转成 `AgentEvent::ToolCallUpdated`。
- 取消：Esc 时先触发令牌，等工具自行返回，最多等 5 秒，超时再丢弃。结果文本仍是 `Tool execution cancelled.`。
- JSON 模式输出 `tool_execution_update`，字段照 docs/json.md 和 Pi 源码。打印模式不变。
- 全屏界面：运行中的工具卡片显示最新部分结果的末尾几行。
- 现有工具不需要上报进度。用测试里的模拟工具覆盖：事件顺序、取消后 1 秒内返回、忽略令牌的工具在上限后被丢弃、JSON 事件形状。

完成标准：发给模型的请求逐字节不变。

## 第 19 步：文件工具去掉工作区限制，删除 `--allow-write`

- workspace 插件的 driver 层从 cap-std 换成普通文件系统，路径解析逐条照 `dist/core/tools/path-utils.js`：相对路径按工作区解析，绝对路径和 `~` 照常可用，其余规则同 Pi。
- 删除 `--allow-write`、`allow_write` 设置、`AHX_ALLOW_WRITE`，以及工具选择里对应的那一层。配置或环境里仍出现时启动报错，说明已移除，并给出 `default_tools` / `--tools` 的写法，不静默忽略。
- README 的 Workspace、安全边界两节改写：没有沙箱和审批，同 Pi（docs/security.md）。删掉不再需要的依赖。

完成标准：工作区外的绝对路径、`~/` 路径可用；write 是否可用只由工具选择决定；有测试。

## 第 20 步：read 对齐 Pi

- 参数、描述、行为、全部结果与报错文本逐字照 `dist/core/tools/read.js`、`truncate.js`：按行分页，offset 从 1 起；默认最多 2000 行或 50KB，先到者为准；续读提示、超长单行、offset 越界、目录、空文件的处理同 Pi。替换掉现在按字符分页的实现。
- 图片：ahx 还没有图片内容块，遇到图片返回明确的“暂不支持”错误。
- details 记路径与截断信息；界面卡片显示读取的行区间。

完成标准：3000 行文件、单行超过 50KB、offset 越界、中文、CRLF 各有测试，期望文本取自 Pi。

## 第 21 步：新增 edit 工具，放在 workspace 插件里

- 参数 schema、描述、匹配规则、全部结果与报错文本逐字照 `dist/core/tools/edit.js`、`edit-diff.js`：`edits` 数组，每段 oldText 在原文中恰好出现一次且互不重叠；精确匹配失败时按 Pi 的规则宽松匹配；保留 BOM 与换行风格；成功文本形如 `Successfully replaced N block(s) in <path>.`。
- details 带 diff 和首个改动行；Ctrl+O 展开卡片时显示带颜色的 diff。
- 本步不改默认工具集合，经 `--tools` 可启用。

完成标准：找不到、多处匹配、重叠、宽松命中、CRLF、BOM、多段编辑各有测试，期望文本取自 Pi。

## 第 22 步：write 对齐 Pi

- 参数、描述、结果与报错文本逐字照 `dist/core/tools/write.js`：自动创建父目录，覆盖写。
- Pi 用 `file-mutation-queue.js` 串行化同一文件的写入。先确认 ahx 会不会并行执行工具调用：会就照搬，不会就不加，汇报结论。

完成标准：新建、覆盖、深层目录、中文路径各有测试，期望文本取自 Pi。

## 第 23 步：新增 bash 工具，新插件 `plugins/ahx-shell`

- driver 层管进程：shell 选择和 `shell_path`、`shell_command_prefix` 设置照 Pi（`dist/core/tools/bash.js`、docs/shell-aliases.md、settings.md）；cwd 为工作区；新进程组；取消（第 18 步的令牌）和超时都结束整个进程组。
- tools 层管 schema 与文本，逐字照 bash.js：stdout、stderr 合并；输出经进度回调流式上报；尾部截断（2000 行或 50KB），截断时全文写入临时文件并在结果里给出路径（照 `output-accumulator.js`）；非 0 退出为错误结果，含 `Command exited with code N`；超时文本、非 UTF-8 输出的处理同 Pi。
- host 注册该插件。本步不改默认工具集合，经 `--tools` 可启用。

完成标准：大输出、非 0 退出、超时、取消后整个进程组都已结束、非 UTF-8 输出各有测试，期望文本取自 Pi。

## 第 24 步：grep、ls 对齐 Pi，新增 find

- Pi 调外部 rg、fd。ahx 用 `ignore`、`regex`、`globset` 等 crate 原生实现，遵循 .gitignore，不依赖、不下载外部二进制。
- 参数、描述、默认上限、排序、输出格式、截断与提示文本逐字照 `dist/core/tools/grep.js`、`find.js`、`ls.js`；grep 单行最多 500 字符。路径格式照 Pi，去掉现在多出的 `./`。
- 匹配语义（大小写、隐藏文件、二进制文件、glob）以 Pi 实际传给 rg、fd 的参数为准，仍有差别的在汇报里列出。

完成标准：同一夹具树（.gitignore、隐藏文件、二进制文件、长行、中文）上三个工具的输出与 Pi 一致。

## 第 25 步：默认工具与开关对齐 Pi

- 默认工具改为 read、bash、edit、write（Pi 的 DEFAULT_TOOL_NAMES）。`--tools`、`--exclude-tools`、`--no-tools`、`default_tools` 接受全部 7 个工具，规则同 Pi（`dist/core/sdk.js`、`settings-manager.js`）。
- README 的工具说明与示例配置更新。

完成标准：无配置启动时发给模型的 tools 列表与 Pi 默认一致（名字、顺序、描述、参数 schema）；各开关组合有测试。

## 第 26 步：系统提示词与上下文文件对齐 Pi

- 默认系统提示词照 `dist/core/system-prompt.js`：正文、工具列表与各工具的说明片段、随启用工具变化的准则、日期、cwd，格式和顺序同 Pi。
- AGENTS.md、CLAUDE.md 的发现顺序与拼接格式照 Pi（全局目录对应 `~/.ahx/`，再从根到 cwd 逐级）。项目内文件的信任确认照 `dist/core/project-trust.js`，与 ahx 现有信任机制合成一套。
- SYSTEM.md（替换）、APPEND_SYSTEM.md（追加）的位置与优先级照 Pi，映射到 `~/.ahx/` 和项目内 `.ahx/`，与现有 SYSTEM.md 支持合成一套；行为变化写进汇报。
- `--system-prompt`、`--append-system-prompt`、不加载上下文文件的开关，名字以 docs/cli.md 为准。README 更新。

完成标准：同样的工具集、目录和上下文文件下，system 消息除日期、路径外与 Pi 一致；有测试。

## 第 27 步：工具卡片与 `!` 命令

- bash 卡片：运行中滚动显示输出尾部，结束后显示退出码与耗时，Ctrl+O 展开全部；edit 卡片展开显示 diff；write 显示路径与大小。沿用现有卡片风格。
- 输入框 `!cmd` 执行命令并把命令和输出放进上下文，`!!cmd` 执行但不进上下文。日志里用单独的消息类型，投影给模型的文本格式和忙时行为照 Pi（docs/message-types.md 及源码）。
- PTY 冒烟脚本补用例。

完成标准：JSON 与打印模式输出不变；`!`、`!!` 之后下一个请求里的内容与 Pi 一致。

## 第 28 步：差距盘点，不写代码

我接下来会 `make install`，用 ahx 自己完成一个真实任务。请列出 ahx 与 Pi 在工具、提示词、界面上仍有的差别，按影响排序，每条给出处（Pi 文件:行、ahx 文件:行）。只汇报，不改代码。

## 第 29 步：core 日志改为条目，为会话落盘做准备

- 日志从消息列表改为条目：消息、模型切换、thinking 档位切换，之后会加压缩点。每条带 id、parentId（暂时线性）和时间，形状照 docs/session-format.md。
- 投影、占用估算改为基于条目；core 提供从条目恢复 Agent 的接口，不读写文件。宿主和界面相应改动，行为不变。

完成标准：发给模型的请求逐字节不变；条目序列有测试。

## 第 30 步：会话落盘

- host 新增会话存储：`~/.ahx/sessions/--<cwd 编码>--/<时间>_<id>.jsonl`，目录编码照 session-manager.js 的 getDefaultSessionDirPath。首行 header，之后每个条目即写即刷，结构照 docs/session-format.md。
- 系统提示词照 Pi 的做法作为条目记录；没有有效回复时，占用估算计入它（补上第 16b 步留下的差别）。
- `--no-session`、`--session-dir`；打印和 JSON 模式是否落盘照 Pi；JSON 模式的 session 事件与文件 header 一致。README 增加会话一节。

完成标准：进程被 kill -9 后文件仍可逐行解析；三种模式的文件内容有测试。

## 第 31 步：会话续接

- `-c/--continue`、`-r/--resume`、`--session <路径或 id 前缀>`、`--fork`，语义和组合限制照 docs/sessions.md、cli.md。
- 全屏：`/resume` 选择器（本目录会话，按时间排，显示名称或首条用户消息，可过滤）；`/new` 开新会话，取代 `/clear`，不留别名；`/session` 显示会话信息；`/name` 命名。照 docs/slash-commands.md。
- 续接时恢复历史显示、模型、thinking 档位、占用显示。

完成标准：续接后第一个请求的消息前缀与续接前最后一个请求逐字节一致；有测试。

## 第 32 步：上下文压缩

- `/compact [指令]` 手动压缩；占用超过“窗口 − reserve_tokens”时自动压缩。默认 reserve_tokens 16384、keep_recent_tokens 20000，设置放 `[compaction]`，含 enabled。
- 切点、轮中切分、摘要提示词、压缩条目字段（摘要、firstKeptEntryId、压缩前 token 数）、投影方式全部照 `dist/core/compaction/` 与 docs/compaction.md，提示词逐字照搬。
- 压缩后占用未知，顶栏显示 `?/窗口`，直到下一条有效回复。
- 上下文溢出报错（判断照 pi-ai 的 `utils/overflow.js`）时自动压缩并重试一次。
- JSON 事件照 docs/json.md；界面显示压缩卡片。

完成标准：阈值触发、溢出触发、带指令的手动压缩、续接已压缩的会话各有测试；压缩后的请求结构与 Pi 一致。

## 第 33 步：忙时排队

- 忙时提交不再提示“请求进行中”，按 Pi 的两种排队处理：引导消息在当前工具调用结束后、下一次模型调用前送达；后续消息在整轮结束后送达。键位、排队显示、Esc 时把排队文本放回输入框，以 docs/usage.md、keybindings.md 和源码为准。
- core 提供排队接口，在轮次边界取用；界面只管输入和显示。

完成标准：PTY 冒烟里在工具执行中提交两种消息，核对送达时机与请求顺序。

## 第 34 步（可选）：会话树

`/tree` 浏览并切换分支，`/fork` 从某条消息分叉，照 docs/sessions.md 与源码。parentId 从这一步起真正分叉。

## 第 35 步：为多协议补齐 core 数据模型

- assistant 消息记录 api、provider、model；Usage 增加 cache_read、cache_write；thinking 块增加 signature 与 redacted 标记。会话文件同步。
- 占用口径改为 total_tokens，为 0 时取 input + output + cache_read + cache_write，同 Pi 的 calculateContextTokens。
- completions 适配器按 pi-ai 的 openai-completions 实现解析缓存用量。

完成标准：发给模型的请求不变；占用测试更新后全过。

## 第 36 步：跨协议消息转换

- 把 pi-ai `api/transform-messages.js` 的规则移进 core，在投影之后、交给适配器之前执行：不同模型产生的 thinking 与签名的处理、工具调用 id 规范化等；现有的“补缺失结果”“跳过出错回复”并到同一处。
- 适配器声明自己的 api、provider，转换据此判断。

完成标准：每条规则有单元测试；现有请求不变。

## 第 37 步：anthropic-messages 适配器，新 crate `ahx-anthropic`

- 照 pi-ai 的 anthropic 实现：请求构造（system、内容块、tool_use/tool_result、cache_control）、SSE 解析、thinking 档位映射、签名与 redacted thinking 回放、含缓存的用量、错误分类（可重试、上下文溢出、Retry-After）。
- HTTP/SSE 放 driver 层；host 按 `api = "anthropic-messages"` 选用；`/model` 里这类模型不再标不可用。

完成标准：同一段对话发出的请求体与 Pi 一致；流解析用录下的真实 SSE 样本测试。

## 第 38 步：openai-responses 适配器，作为 `ahx-openai` 内的新模块

照 pi-ai 的 openai-responses 实现：input items、function_call 与 call_id、reasoning 项与 encrypted_content、store、prompt_cache_key、reasoning 摘要转 thinking、用量与错误分类。

完成标准：同第 37 步。

## 第 39 步：google-generative-ai 适配器，新 crate `ahx-google`

照 pi-ai 的 google 实现：contents/parts、functionCall/functionResponse、thoughtSignature、thinkingConfig、用量与错误分类。

完成标准：同第 37 步。

## 第 40 步：多协议收尾

同一会话在 completions、anthropic、responses、google 模型之间来回切换，每个请求都合法；用模拟服务补端到端测试。README 的协议说明更新，去掉“只支持 openai-completions”的说法。

## 差分测试脚本（第 20 步前在单独的 Pi 会话完成）

工作目录 `~/.cache/ahx-orchestrate/kit`，不碰 `~/Projects/ahx`，不读写真实的 `~/.pi` 和 `~/.ahx`。

编写 `diff_pi.py`：同一份模拟模型脚本分别驱动 Pi 和 ahx，比较两边发回模型的内容。

- 本地起 openai-completions 模拟服务，按脚本依次回复文本或工具调用，记录每个请求体。参考同目录 `drive.py`。
- Pi：`PI_CODING_AGENT_DIR` 指向临时目录，放 `models.json`，定义指向模拟服务的 provider（写法见 Pi 的 docs/models-configuration.md、custom-provider.md）；在夹具目录里用 `pi -p` 运行，不落会话、不联网，参数查 docs/cli.md、environment-variables.md。
- ahx：`AHX_HOME` 指向临时目录，同样指向模拟服务，用 `-p` 运行。
- 输出：同名工具的描述与参数 schema 的差异；每条 tool 消息 content 的差异；可选比较 system 消息（去掉日期、路径）。
- 用法：`diff_pi.py <ahx 二进制> <场景.json> [--tools ...]`。写完用 read、ls 场景跑通一次，给我看结果。
