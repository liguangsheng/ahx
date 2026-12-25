# AHX

AHX 是一个用 Rust 编写的极简 agent harness：会话、工具循环、OpenAI-compatible 模型适配和 fullscreen TUI 只有一个清晰边界，扩展不使用动态加载。

## 运行

```sh
export AHX_API_KEY='...'
cargo run --release -- \
  --model gpt-4o-mini \
  --workspace .
```

兼容本地或网关服务：

```sh
cargo run -- --base-url http://127.0.0.1:8000/v1 --model local-model
```

内置工具有 `read`、`bash`、`edit`、`write`、`grep`、`find`、`ls`，插件提供 `todo`（见[任务计划](#任务计划)）、`ask_user_question`（见[向用户提问](#向用户提问)）、`agent`（见[子代理](#子代理)）、`bash_background`（见[后台命令](#后台命令)），以及 `web_search` 和 `web_fetch`（见[联网](#联网)）。默认工具与 Pi 相同：`read`、`bash`、`edit`、`write`。启用其余工具、或去掉默认工具时，用工具选择：

```sh
ahx --tools '+grep,+find'  # 在默认选择上加入 grep 和 find
ahx --tools read,grep,find # 白名单选择，取代默认
ahx --tools -bash          # 从默认选择里去掉 bash
```

工具选择规则同 Pi：

```sh
ahx --tools read,ls        # 白名单，取代默认选择
ahx --tools 're*'          # 条目可以是模式，* 匹配任意字符
ahx --tools -grep,+write   # 只有 +名字 / -名字 时，在默认选择上按顺序增删
ahx --exclude-tools write  # 最后剔除，只接受名字或模式
ahx --no-tools --tools +read  # 默认选择变为空，--tools 照常生效
```

- `--tools` 里的名字不能和 `+名字` / `-名字` 混用；`+` / `-` 条目只接受确切名字，不接受模式。
- `--exclude-tools` 没有增删语义，带 `+` / `-` 前缀的条目直接报错。
- 求值顺序：默认选择（`defaultTools` 或内置默认）→ `--tools` → `--exclude-tools`。`--no-tools` 只清空默认选择，之后的 `--tools` 仍生效。
- 每个工具是否可用只由最终工具选择决定。未选择的工具不会声明给模型；即使模型直接调用，也按未知工具拒绝。启动画面的 `[Tools]` 和 `[Plugins]` 列出这次启用的工具，以及插件和它的版本。
- 顺序同 Pi：白名单里的确切名字按给出的顺序排在前，随后是模式命中的工具（按 Pi 注册顺序 `read`、`bash`、`edit`、`write`、`grep`、`find`、`ls`，插件工具在后）；`+名字` 追加到末尾，`-名字` 就地删除。
- 旧设置键 `allowWrite` 与环境变量 `AHX_ALLOW_WRITE` 会启动时报错，并提示改用 `defaultTools` 或 `--tools`。
- 未知的确切名字在启动时报错并指出名字，`--tools`、`--exclude-tools`、`defaultTools` 都检查；Pi 是静默忽略。模式不匹配任何工具不算错。
- 不提供 Pi 的 `--no-builtin-tools` 和短参数 `-xt`、`-nt`。

```sh
# 构建 release
make build

# 默认安装到 ~/.local/bin/ahx
make install

# 覆盖安装前缀或目录
make install PREFIX=/opt
make install BINDIR=/custom/bin

# 如果 ~/.local/bin 不在 PATH 中：
export PATH="$HOME/.local/bin:$PATH"
```

`make install` 会先执行 `cargo build --locked --release -p ahx`，然后以 `0755` 权限安装 `ahx`。也可以用 `make uninstall` 删除用户目录中的已安装版本。

## 配置

ahx 默认读取用户设置：

```text
~/.ahx/settings.json
```

也可以通过 `AHX_HOME` 指定配置目录，或用 `--config path/to/settings.json` 指定文件。`--config` 指向的文件必须存在；默认文件不存在时使用内置默认值。配置使用标准 JSON，键名与 Pi 一样使用 camelCase；`providers` 与各 provider 下的 `models` 键名是用户自定义别名。

示例（未列出的值使用内置默认值）：

```json
{
  "defaultProvider": "hosted",
  "defaultModel": "hosted-coder",
  "workspace": "~/Projects",
  "maxToolRounds": 8,
  "defaultThinkingLevel": "medium",
  "defaultTools": ["+grep", "-bash"],
  "shellPath": "~/bin/bash",
  "shellCommandPrefix": "shopt -s expand_aliases\nsource ~/.bash_aliases",
  "noMotion": false,
  "providers": {
    "hosted": {
      "api": "openai-completions",
      "baseUrl": "https://api.example.com/v1",
      "apiKeyEnv": "HOSTED_API_KEY",
      "timeoutSeconds": 120,
      "compat": {
        "thinkingFormat": "openai",
        "supportsReasoningEffort": true,
        "requiresReasoningContentOnAssistantMessages": false
      },
      "models": {
        "hosted-coder": {
          "model": "vendor/coder-model",
          "contextWindow": 200000
        },
        "hosted-reasoner": {
          "model": "vendor/reasoning-model",
          "reasoning": true,
          "thinkingLevelMap": {
            "off": "none",
            "minimal": false,
            "xhigh": "xhigh",
            "max": "max"
          },
          "compat": {
            "requiresReasoningContentOnAssistantMessages": true
          }
        }
      }
    },
    "local": {
      "api": "openai-completions",
      "baseUrl": "http://127.0.0.1:8000/v1",
      "apiKeyEnv": "LOCAL_API_KEY",
      "timeoutSeconds": 600,
      "models": {
        "local-coder": {
          "model": "qwen3-coder",
          "apiKeyEnv": "CODER_API_KEY",
          "timeoutSeconds": 900,
          "temperature": 0.2
        }
      }
    }
  }
}
```

`maxToolRounds` 可选；省略时不限制工具轮数，显式值为非负整数。`defaultThinkingLevel` 支持 off、minimal、low、medium、high、xhigh、max。`defaultTools` 可用普通名称取代默认工具，也可用 `+名字` / `-名字` 按顺序增删。`shellPath` 默认使用 `/bin/bash`，否则查找 PATH 中的 bash，最后回退到 sh；`shellCommandPrefix` 会在每条命令前执行，支持用 `\n` 分隔多条命令。

模型和 provider 的选择：

```sh
ahx --model local-coder
ahx --provider hosted --model vendor/coder-model
ahx --model hosted-reasoner --thinking high
ahx --api-key-env PROJECT_LLM_KEY
```

provider/model 清单可以参照 Pi 的 `models.json` 填写：`name` 是显示名，`api` 是协议类型，`baseUrl` 与 Pi 使用相同名称，模型的 `id` 对应 `model`；模型放在所属 provider 的 `models` 对象中，`api`、`baseUrl` 和 `stream` 既可以写在 provider 上，也可以写在单个模型上，模型优先。`defaultModel` 指默认 provider 下的模型别名。`contextWindow`、价格与 thinking 配置见下文。密钥使用 `apiKeyEnv` 引用环境变量：Pi 里写成 `"$NAME"` 的 `apiKey` 对应 `apiKeyEnv: "NAME"`，不要把明文密钥抄进配置文件。旧配置中顶层 `models` 仍可读取，但建议迁移到 `providers.<provider>.models`；旧模型的 `provider` 字段迁移时不再需要。

同一个别名出现在多个 provider 时，选择器用 `provider/别名` 区分；同一个模型 ID 出现在多个 provider 时，也可直接用 `provider/模型ID` 查找。`api` 决定使用的 adapter；目前支持 `openai-completions`、`anthropic-messages`、`openai-responses` 和 `google-generative-ai`。未支持的协议会在启动前报错，不会把请求发到错误端点；`/model` 中暂未支持的模型会标为不可用。

各协议的默认服务地址与认证方式：

| `api` | 默认 `baseUrl` | 认证 |
| --- | --- | --- |
| `openai-completions` | `https://api.openai.com/v1` | `Authorization: Bearer` |
| `anthropic-messages` | `https://api.anthropic.com` | `x-api-key` |
| `openai-responses` | `https://api.openai.com/v1` | `Authorization: Bearer` |
| `google-generative-ai` | `https://generativelanguage.googleapis.com/v1beta` | `x-goog-api-key` |

兼容端点可以在 provider 或单个 model 上覆盖 `baseUrl`。一个网关在同一个地址上支持几种协议时，放进同一个 provider，模型各自写 `api`；地址不同就分成几个 provider。例如：

```json
"gateway": {
  "baseUrl": "https://gateway.example.com/v1",
  "apiKeyEnv": "GATEWAY_API_KEY",
  "models": {
    "gpt": { "model": "vendor/gpt", "api": "openai-responses" },
    "gpt-chat": { "model": "vendor/gpt", "api": "openai-completions", "stream": false },
    "claude": { "model": "vendor/claude", "api": "anthropic-messages" }
  }
}
```

- `anthropic-messages` 的地址带不带 `/v1` 都可以，所以能和 OpenAI 的两种协议共用一个。`google-generative-ai` 的地址不带版本时用 `/v1beta`。
- 同一个模型 ID 可以有几种配法，例如上面的 `gpt` 和 `gpt-chat`。选择器和补全用别名区分它们，续接会话时换回当时用的那一个。

`stream` 默认是 `true`。写成 `false` 时整条回复生成完才一次给出，用于流式有问题的上游；这时 `timeoutSeconds` 是等一条回复最长多久，思考久、输出长的模型要调大。Pi 没有这个设置。

`openai-responses` 声明工具时写明 `strict: false`。不写的话服务端按严格模式处理，GPT 会把可选的参数也都填上，例如 `read` 每次都带行数上限。Pi 默认不写，这里有意不同。

请求 Header 使用 `headers` 对象配置，键和值都必须是字符串。可写在顶层、provider 或 model 上；逐项合并，同名项按 model > provider > 顶层覆盖，名称不区分大小写。发送给上游前，合并后的值会覆盖协议自动生成的同名 Header，包括 `Authorization`、`x-api-key`、`x-goog-api-key`、`Content-Type` 和 `anthropic-version` 等。例如：

```json
{
  "headers": {
    "User-Agent": "my-ahx-client"
  },
  "providers": {
    "hosted": {
      "headers": {
        "X-Project": "my-project"
      },
      "models": {
        "hosted-coder": {
          "headers": {
            "X-Project": "coding"
          }
        }
      }
    }
  }
}
```

上述片段合并到已有配置后，`hosted-coder` 请求中的 `X-Project` 为 `coding`，其他模型继承 provider 的 `my-project`；所有请求都使用顶层的 `User-Agent`。值按原样发送，不展开环境变量。同层大小写不同的重复 Header、非法名称或含换行的值会在加载配置时报错。直接在 `headers` 中提供认证信息时，无需另配 `apiKey` / `apiKeyEnv`：OpenAI 使用 `Authorization`，Anthropic 使用 `x-api-key` 或 `Authorization`，Google 使用 `x-goog-api-key` 或 `Authorization`。

`model` 既可以是 `providers.<provider>.models.<alias>` 中的别名，也可以直接是 provider 接受的模型 ID。指明了 provider 时，登记过的模型 ID 用它登记的设置，例如 `--provider hosted --model vendor/coder-model`；同一个 ID 有几种配法时写别名。`apiKeyEnv` 只保存环境变量名，不保存密钥本身；优先级为模型、provider、顶层。命令行 `--api-key-env` 和 `AHX_API_KEY_ENV` 可覆盖配置；明文 `--api-key` / `AHX_API_KEY` 在 API key 配置中优先级最高。若 `headers` 显式设置了同名认证头，发送时仍以 `headers` 为准。

`defaultThinkingLevel` 默认是 `medium`。`--thinking <level>` 为本次运行选择档位，非法值会报错；模型不支持所选档位时，AHX 收敛到最近的受支持档位并提示。交互界面可输入 `/thinking` 打开档位选择，或用 `/thinking high` 直接切换；`Shift+Tab` 在当前模型支持的档位间循环。模型级 `reasoning` 默认 `false`；`thinkingLevelMap` 接受字符串或 `false`（隐藏档位）。未配置的 `off` 到 `high` 使用同名值，`xhigh`、`max` 只有显式映射字符串后才可选。provider 和模型都可设 `compat`，模型级覆盖 provider 级；目前支持 `thinkingFormat: "openai"`（默认）与 `"zai"`、`supportsReasoningEffort`（默认 `true`）及 `requiresReasoningContentOnAssistantMessages`（默认 `false`）。其他 thinking 格式的模型仍列在 `/model` 中，但标为不可用。

Claude 4.6 及以后的模型自己决定想多久，按 effort 档位调节：在 `compat` 里打开 `forceAdaptiveThinking`（同 Pi），`thinkingLevelMap` 写档位名。更早的 Claude 模型按 token 预算思考，不开这个开关，`xhigh`、`max` 写数字，例如 `"max": "32000"`；写成档位名时模型会标为不可用。例如：

```json
"claude-opus-5-6": {
  "model": "claude-opus-5-6",
  "contextWindow": 1000000,
  "maxTokens": 128000,
  "input": ["text", "image"],
  "reasoning": true,
  "thinkingLevelMap": { "off": false, "minimal": false, "xhigh": "xhigh", "max": "max" },
  "compat": { "forceAdaptiveThinking": true }
}
```

- 思考也占 `maxTokens`，它省略时是 `16384`，高档位容易把回复截断。
- Opus 5.6、Fable 5.2 这类较新的模型不能关闭思考，把 `off` 写成 `false`。
- 它们的思考还只在产生它的那段历史里有效：压缩、更换工具或修改 `AGENTS.md` 之后，旧思考由服务端丢弃，对话照常继续。

`contextWindow` 是模型级元数据，省略时为 `128000`；不会作为 `maxTokens` 发给服务端。`input` 是模型接受的输入模态；默认没有 image 能力，视觉模型需显式设置 `"input": ["text", "image"]`，否则 AHX 会在本地拒绝图片请求，避免把图像发给不支持的端点。例如，在模型条目中添加：

```json
"vision-model": {
  "model": "vendor/vision-model",
  "input": ["text", "image"]
}
```

`cost` 是模型的价格，格式同 Pi，单位是每百万 token 多少美元；配置后状态栏和 `/session` 显示本会话累计的费用，没有配置的模型不计：

```json
"hosted-coder": {
  "model": "vendor/coder-model",
  "cost": { "input": 5, "output": 25, "cacheRead": 0.5, "cacheWrite": 6.25 }
}
```

分档计价的模型再加 `tiers`，例如 `"tiers": [{ "inputTokensAbove": 272000, "input": 10, "output": 50, "cacheRead": 1, "cacheWrite": 12.5 }]`：输入（含缓存）超过门槛时，整个请求按这一档计价。

合计里算上每一次请求：子代理的、压缩写摘要的、`/goal` 评估的、起会话名的、联网搜索和读网页的，以及没用上的，例如断在半路、按 Esc 中断、出错后重试掉的。后几种照服务端已经报出的用量算；没报的，例如没连上，或者 OpenAI 的流断在结束之前，就不知道花了多少，不计。

输入框的下边线显示上下文占用：粗的一段是已用的，后面写用了多少，右端写窗口大小；超过 70% 变成警告色，超过 90% 变成错误色。占用从日志末尾查找最近一条有效 assistant 用量：优先 `total_tokens`，为 0 时用输入加输出；之后的日志消息按字符数除以 4 向上估算。没有有效用量时估算全部日志；错误和中断回复的用量不拿来量占用，但其内容仍参与估算。启动时和 `/new` 后只有系统提示词的估算。切换模型会更新窗口并保留占用。图片估算按每张 1200 token 计，不做自动缩放。

`openai` 格式在启用 reasoning effort 时发送映射值作为 `reasoning_effort`；`off` 仅在映射了值时发送，例如 `"none"`。`zai` 格式发送 `thinking = {type = "enabled", clear_thinking = false}` 或 `{type = "disabled"}`，并在支持时一并发送 `reasoning_effort`。不支持 reasoning 的模型不会发送推理参数。历史 assistant 的 thinking 块不会回放给 completions；若兼容项要求且推理已启用，回放消息会补空 `reasoning_content`。

`timeoutSeconds` 是空闲超时，不是总时限：等响应头的最长时间，以及流式响应相邻两段数据之间的最长间隔。只要数据还在来，长回复和推理模型就不会被切断；非流式时回复生成完才有数据，它就是等一条回复最长多久。默认 300 秒，同 Pi 的 `httpIdleTimeoutMs`；取值 1–3600，优先级为模型、provider、顶层，`--timeout-seconds` / `AHX_TIMEOUT_SECONDS` 可覆盖。连接超时固定 30 秒，地址不通时不必等满空闲超时。超时的报错写明是哪一种、多少秒，例如 `timed out waiting for stream data after 300s (idle timeout)`。

模型请求失败时，自动重试策略通过 `retry.strategy` 统一选择：`partial`（默认，只重试 transient 错误）、`all`（重试所有模型请求错误）或 `none`（不自动重试）。可配置重试次数和固定间隔：

```json
{
  "retry": {
    "strategy": "partial",
    "maxRetries": 5,
    "intervalSeconds": 5
  }
}
```

`maxRetries` 是首次请求之外的重试次数；`intervalSeconds` 是每次重试前等待的秒数。服务端的 `Retry-After` 会与该间隔取较大值，并受 `maxDelayMs` 限制（默认 60 秒；当固定间隔更长时上限随之增加）。`partial` 会重试 HTTP 408、409、429、500、502、503、504、520、524、525、529，以及网络错误、流中断和超时；写在流里的错误没有状态码，按类型和文字判断，服务端故障、过载、限流和网关的 `gateway_queue_full`、`upstream_error` 会重试。认证、参数、额度/账单耗尽等其他错误不会重试。`all` 会重试这些错误，可能重复请求无效认证或额度错误。模型拒绝回答时最多重发 10 次，不管 `maxRetries` 写多少：拒绝多半也计费，真实记录里后来肯回答的几乎都在 10 次以内。上下文溢出在任何策略下都不重发原请求：启用上下文压缩时先压缩再继续，压缩后仍溢出则报错。压缩的摘要请求使用同一套策略；摘要是空的也算失败，不会拿它替掉历史（Pi 会照用）。失败 assistant 会保留在日志中，但不会进入下一次请求上下文。重试等待可被 Esc 或 SIGINT 取消；全屏界面显示状态，打印模式写 stderr，JSON 模式发 `auto_retry_start` / `auto_retry_end` 事件。

有几种错误原样重发多少次都一样，因为每次都带着同一段历史。遇到它们时先改再发，不用管：

- Responses 接口说旧推理的密文验不过，或者历史里的编号它不认（多半是网关换了上游）：之后不再带这些，说过的话和工具的结果都还在。改过之后，服务端的缓存要重新建立一次。
- Anthropic 接口的网关不收工具结果里的图片：之后把图片放在工具结果后面。
- 上下文超长，或者网关限制一个会话里模型回复多少轮（`session_turn_limit_exceeded`）：压缩后接着跑。

前两种改完后按 `retry` 重发，`strategy` 是 `none` 时要你再说一句话；第三种要打开自动压缩。Pi 没有前两种和轮次这一条。

有的网关先用心跳占住连接，之后才出错，这时错误只能直接写在流里。ahx 照样读出来，再决定是压缩、重发还是停下；Pi 只看得到流断了。

为兼容旧配置，`enabled`、`baseDelayMs` 和 `maxDelayMs` 仍可使用：`enabled: false` 等同于 `strategy: "none"`，旧的 `baseDelayMs` 配置保留指数退避；设置 `intervalSeconds` 时则使用固定间隔。

`defaultTools` 对应 Pi 的 `defaultTools`，决定启动时的默认工具选择：

- `defaultTools` 的普通名字（也可以是 `*` 模式）组成选择，取代内置默认 `read`、`bash`、`edit`、`write`；随后 `+名字` / `-名字` 按顺序增删，例如 `["grep", "+find"]` 得到 `grep`、`find`。
- 只有增删条目时在内置默认上修改，例如 `["-bash", "+grep"]` 得到 `read`、`edit`、`write`、`grep`。
- 空列表 `[]` 表示全部禁用。
- 未知的确切名字启动即报错；`+` / `-` 条目不接受模式。
- 命令行的 `--no-tools` 清空默认选择；之后的 `--tools` 可以重新选择工具。

配置优先级：

```text
命令行参数 > AHX_* 环境变量 > ~/.ahx/settings.json > 内置默认值
```

没有配置默认模型时，先用上次切换的模型（见[切换模型](#切换模型)），再用配置里第一个能用的：次序同 `/model` 的列表，写了 `defaultProvider` 就只在它里面找，取不到密钥的往后放。一个能用的模型都没配，或者命令行另外给了地址、密钥时，才用内置默认值。

密钥通过 `apiKeyEnv` 或 `AHX_API_KEY` 显式指定，不会自动读取其他 provider 的环境变量。配置文件中的 `"workspace": "~"` 会展开为当前用户的 home 目录。

## 系统提示词

与 Pi 相同，系统提示词由若干段拼成，段落与顺序照 `dist/core/system-prompt.js`：

1. **preamble**：`--system-prompt` > 已信任的 `<workspace>/.ahx/SYSTEM.md` > `~/.ahx/SYSTEM.md` > Pi 的内置开头。
2. **`<tools>`**：选中工具的 snippet，按工具选择顺序，例如 `- read: Read file contents`。
3. **`<rules>`**：只有 bash 时给出 `Use bash for file operations like ls, rg, find`，随后是各启用工具的准则，最后是 `Be concise in your responses`、`Show file paths clearly when working with files`。
4. **`<addendum>`**：`--append-system-prompt`（可多次，空行拼接）> 已信任的项目 `.ahx/APPEND_SYSTEM.md` > `~/.ahx/APPEND_SYSTEM.md`。
5. **`<project_context>`**：上下文文件，见下；受[严格约束](#严格约束)的模型末尾多一份约定。
6. **`<skills>`**：可用技能的名称、描述和绝对路径，供模型按需读取；需要启用 `read` 或 `bash`。
7. **`<model>`**：当前模型的显示名、模型 ID 和 provider；显示名与 ID 相同时省略重复 ID。启动、切换模型和恢复会话时使用当前选择。
8. **`<cwd>`**：工作区路径。

- 自定义 preamble 存在时，仍保留 addendum、project_context、skills、model、cwd，不输出默认 `<tools>` 与 `<rules>`。希望保留默认工具说明时，把额外约束放进 `APPEND_SYSTEM.md`，而不是 `SYSTEM.md`。
- 不输出 Pi 的 `<docs>` 段：那是指向 Pi 安装包文档的路径，ahx 没有等价文件。`bash` 的“可以查看 `PI_*` 环境变量”准则按 Pi 原样保留，但 ahx 目前不注入这些变量。
- 同名提示词文件不合并：已信任的项目文件存在时取代全局同名文件；文件为空则使用内置 preamble，不回落到全局文件。
- `--system-prompt <TEXT|PATH>` 优先于所有 `SYSTEM.md`；`--append-system-prompt <TEXT|PATH>` 可多次给出，取代 `APPEND_SYSTEM.md`。参数指向已存在的文件时读文件，否则按字面文本处理。旧参数 `--system` 仍可用。
- 启动时的 `[Context]` 一栏列出实际生效的文件，例如 `~/.ahx/AGENTS.md, .ahx/SYSTEM.md`。
- OpenAI 的指令角色按 Pi 的规则选择：推理模型的 Responses 默认使用 `developer`；Chat Completions 在 `openai` provider 或官方端点默认使用 `developer`，其他兼容端点默认使用 `system`。provider / model 的 `compat.supportsDeveloperRole` 可显式覆盖，模型级优先；非推理模型始终使用 `system`。选择 `--thinking off` 不会改变模型本身的角色规则。
- Pi 1.10 对照样本可用 `node scripts/pi_developer_fixtures.mjs <Pi 的 node_modules 目录>` 重新生成；完整 tools / skills / model 组合用 `node scripts/pi_skills_fixtures.mjs <Pi 的 node_modules 目录>`。测试本身不依赖本机安装 Pi。

### 技能

AHX 按 Agent Skills 格式发现技能：目录内的 `SKILL.md` 使用 YAML frontmatter 提供 `name`、`description`；省略 `name` 时取父目录名称。只有元信息进入 `<skills>`，正文由模型在匹配任务时用 `read`（优先）或 `bash` 按需读取。没有这两种工具时不输出技能段。

默认扫描 `~/.ahx/skills/`、`~/.agents/skills/`，以及受信任项目中的 `.ahx/skills/` 和 `.agents/skills/`。项目 `.agents/skills/` 从工作目录向上发现，到最近的 Git 仓库根目录停止；没有仓库时到文件系统根目录。`AHX_HOME` 可替换 `~/.ahx`。

可在全局 `settings.json` 的 `"skills": ["~/my-skills", "extra-skills"]` 增加目录或 Markdown 文件；相对路径基于 AHX 配置目录。命令行 `--skill <路径>` 可重复，相对路径基于工作目录。`--no-skills` 禁用自动发现和 settings 中的路径，显式 `--skill` 仍生效。`--no-context-files` 只控制 AGENTS / CLAUDE，不会禁用技能。

显式路径优先，其次是项目技能，再是全局技能；同名保留先发现的技能并提示。同一真实文件通过符号链接重复发现时只保留一次，目录循环会跳过。递归扫描遵循 `.gitignore`、`.ignore`、`.fdignore`，跳过隐藏目录和 `node_modules`；找到 `SKILL.md` 后不再扫描其子目录。`disable-model-invocation: true` 的技能不出现在提示词中。缺少 description 或 YAML 无效的文件会跳过并提示；提示中的名称、描述和路径按 XML 转义。

### 上下文文件

与 Pi 相同的发现顺序：先看全局目录 `~/.ahx/`，再从工作区根目录到 cwd 逐级各取一个；每级按 `AGENTS.override.md`、`AGENTS.md`、`AGENTS.MD`、`CLAUDE.md`、`CLAUDE.MD` 的顺序取第一个存在的文件。内容原样放进 `<project_context>`，带绝对路径；`--no-context-files` 关闭发现。上下文文件不受项目信任限制（同 Pi）。

项目文件可能来自克隆的仓库，因此加载前需要信任决定，规则同 Pi：

1. `--approve`（`-a`）或 `--no-approve` 仅对本次进程生效；
2. 否则查 `~/.ahx/trust.json`，当前目录或最近祖先目录的决定生效；
3. 否则按 `defaultProjectTrust`（`ask` / `always` / `never`，默认 `ask`）。

`ask` 时启动会先问：信任此目录、信任上级目录、仅本次信任、不信任、仅本次不信任。`Esc` 等同仅本次不信任。只有存在本次会用到的项目文件时才询问；未信任时跳过项目文件并提示。工作区就是 home 时，`.ahx` 即全局目录，不需要信任。`trust.json` 与 Pi 同格式，权限 0600。

## 全屏工作台

配色、按键和选择器与 Pi 1.11.0 的全屏模式一致。对话流、输入框和状态栏是自己的画法。

- **对话流**：一步一行，写做了什么、结果如何，左边用竖线连起来；失败的一步竖线变红，后面写原因。用鼠标点标题展开那一步，再点一下收起，`Ctrl-O` 全部展开；能点的地方指上去会提亮，空白处和展开的内容点了没有反应。

- **改动直接列出来**：`edit` 和覆盖已有文件的 `write` 列出 diff，一行里改动的词反色标出；新建的文件列前 10 行，点末尾的 `… 15 more lines` 看全部。点标题收成一行，再点恢复。

- **零碎的步骤并成一行**：规则照 Claude Code。说的话、文件改动和你做的事（插话、回答提问、`!` 命令）一直显示；它们之间的思考、读文件、搜索和命令做完就并进一行，点一下展开，再点一下收起。正在做的和刚做完的一步单独一行，点开看着的也留着；只有一步时不并。同一类只有一个时写出来，多了只写个数，失败了几步写在最后。失败或中断的一轮，停在哪一步看得见。

  ```text
  ▌  看看配置解析有没有问题

     先看一下入口和配置解析。

   ▸ Read 2 files, searched for /unwrap/
   ⠹ $ cargo test  Compiling ahx v0.1.0                  12s
  ```

  结尾的一行写这一轮用了多久、改了几个文件，只用于显示，不进入请求。

  ```text
     非数字的 retries 会让程序崩溃，改成按 0 处理。

   │ Edit src/config.rs  +1 −1
   │    7 fn retries(text: &str) -> u32 {
   │   -8     text.trim().parse().unwrap()
   │   +8     text.trim().parse().unwrap_or(0)
   │    9 }
   │
   │ $ cargo test  test result: ok. 12 passed           8.2s

     修好了。

   ● Completed in 2m 13s · 1 file +1 −1 · 18:10:38 · 42k tokens · 4 rounds
  ```

- **输入框**：上边线左端写这一轮用了多久，右端是会话名，忙时有光沿着线流过；下边线是上下文的刻度尺，粗的一段是已用的，右端是窗口大小。提示符、光标和流光的颜色随 thinking 档位变化；以 `!` 开头时换成另一种颜色，`!` 画在提示符的位置。插件的面板（例如任务计划）、[目标](#目标)、[子代理](#子代理)和[后台命令](#后台命令)的名单、排队的消息显示在输入框上方。

  ```text
   ⠹ 15.3s ────────────────────────────────── 导出功能
   › 把导出改成流式写入
   ━━━━━━━━━━ 34k ───────────────────────────────── 200k
     Opus 5.6  max   $0.09       ~/Projects/ahx  main ±2
  ```

- **状态栏**：固定一行，左边是模型、thinking 档位、费用和插件的标签，右边是目录、git 分支和有改动的文件数。放不下时依次去掉插件标签和费用，再从头部省略路径。费用只在模型配置了价格时显示；缓存命中在 `/session` 里看。
- **滚动**：向上滚动后，新内容不会把视图拉回底部；按 `Ctrl-End` 或点“Jump to latest message”回到最新。展开或收起时标题停在原处：收起后剩下的不满一屏，末尾就先空着，新内容从那里接着写。

退出后会打印回到这个会话的命令。

### 命令

| 命令 | 作用 |
| --- | --- |
| `/model [词]`、`/thinking [档位]` | 切换模型、thinking 档位，见下文 |
| `/tree`、`/fork` | 浏览会话树并跳到某一处；从某条用户消息分叉出新会话 |
| `/new`、`/resume`、`/session` | 新建、续接会话，查看会话信息 |
| `/rename`、`/name <名字>` | 照最近几轮重新起[会话名](#会话名)；直接写一个。`/rename <名字>` 同 `/name` |
| `/compact [指令]` | 压缩上下文 |
| `/goal <完成条件>` | 一直做下去，直到条件满足；`/goal` 看现在怎么样，`/goal clear` 去掉，见[目标](#目标) |
| `/copy` | 复制最后一条回复 |
| `/stop` | 停下全部子代理和后台命令；进到一个子代理或命令里时只停它 |
| `/memory` | 查看这个项目的[持久记忆](#持久记忆)；`/memory search <词>` 查找，`/memory read` 看索引原文 |
| `/hotkeys` | 列出全部快捷键，同 `F1` |
| `/plugins`、`/motion`、`/quit` | 查看插件、开关动画、退出 |

`!命令` 直接执行一条 shell 命令，命令和输出会进入之后的请求；`!!命令` 只显示，不进入请求。

### 快捷键

| 操作 | 快捷键 |
| --- | --- |
| 发送；忙时插进当前这一轮 | `Enter` |
| 忙时等这一轮结束再发 | `Alt-Enter` |
| 取回排队的消息 | `Alt-Up` |
| 换行 | `Shift-Enter` / `Ctrl-J` |
| 取消当前请求或 `!` 命令 | `Esc` |
| 进到下一个[子代理](#子代理)或[后台命令](#后台命令)里（输入框为空时） | `Tab` |
| 从里面回到主会话 | `Esc` |
| 打开会话树（输入框为空时） | `Esc` `Esc` |
| 清空输入框；再按一次退出 | `Ctrl-C` |
| 退出（输入框为空时） | `Ctrl-D` |
| 浏览输入历史 | `↑` / `↓` |
| 补全命令、`@文件` 或路径 | `Tab` |
| 用外部编辑器写消息 | `Ctrl-G` |
| 复制最后一条回复 | `Ctrl-X` |
| 粘贴文字；剪贴板里是图片时粘贴它的路径 | `Ctrl-V` |
| 展开 / 收起全部步骤和工具输出 | `Ctrl-O` |
| 显示 / 隐藏 thinking | `Ctrl-T` |
| 切换 thinking 档位 | `Shift-Tab` |
| 选择模型；下一个 / 上一个模型 | `Ctrl-L`；`Ctrl-P` / `Shift-Ctrl-P`（或 `Alt-P`） |
| 滚动 | `PageUp` / `PageDown` / 滚轮 |
| 上一条 / 下一条用户消息 | `Ctrl-Up` / `Ctrl-Down` |
| 开头 / 最新消息 | `Ctrl-Home` / `Ctrl-End` |
| 挂起到后台 | `Ctrl-Z` |

编辑用的快捷键（按词移动、删除、撤销等）见 `/hotkeys`。`Shift-Enter`、`Shift-Ctrl-P` 靠 kitty 键盘协议与 `Enter`、`Ctrl-P` 区分；不支持该协议的终端用 `Ctrl-J` 和 `Alt-P`。

鼠标拖选后松开就会复制，双击选词，三击选行；按住 `Shift` 可以用终端自己的选择。复制用 `wl-copy`、`xclip`、`xsel` 或 `pbcopy`；远程会话和没有桌面的环境由终端写剪贴板（OSC 52），在 tmux 里要打开 `set-clipboard`。

会话树里直接输入即可搜索；`Ctrl-D` / `Ctrl-T` / `Ctrl-U` / `Ctrl-A` 依次是默认、不含工具、只看用户消息、全部，`Ctrl-X` 复制选中的条目。会话选择器里 `Tab` 在当前目录和所有目录之间切换。

### 界面设置

写在 `settings.json` 顶层，键名同 Pi：

| 键 | 含义 |
| --- | --- |
| `theme` | `system`（默认，由终端自己的配色推出整套颜色）、`dark`、`light`，或 `~/.ahx/themes/<名字>.json`，格式同 Pi 的主题文件；写成 `浅色主题/深色主题` 时按终端背景选一个 |
| `hideThinkingBlock` | `true` 时 thinking 只显示一行，例如 `Thought for 12.3s`，点一下看全文 |
| `externalEditor` | `Ctrl-G` 用的编辑器，例如 `"code --wait"`；省略时依次取 `VISUAL`、`EDITOR`、`nano` |

`--no-motion`、`AHX_NO_MOTION=true` 或设置里的 `noMotion` 关闭动画，运行时用 `/motion` 切换。

配色、折行、Markdown 排版、代码高亮和 diff 的对照样本由 Pi 自己的界面代码生成：`node scripts/pi_ui_fixtures.mjs <Pi 的 node_modules 目录>`；测试本身不依赖本机安装 Pi。模型回复里的 Markdown 记号不显示：代码块去掉围栏、铺一层底色，标题去掉 `###`，列表用圆点；用户自己写的内容保持原样。

### 切换模型

除了是否记住所选模型（见本节最后一段），`/model` 的行为与 Pi 相同：

- `/model`：打开选择器。当前模型（✓）和 `defaultModel`（标 `default`）排在最前；协议尚无 adapter 的颜色暗一些，排在最后，选中时显示原因。
- 输入 `/model ` 后的词时，输入框下方实时列出模糊匹配的模型（最多 5 行）。`↑↓` 选择，`Tab` 或 `Enter` 把 `provider/模型ID` 补进输入框，再按 `Enter` 切换；`Esc` 关闭菜单，`Tab` 重新打开。输入 `/` 时同样列出命令，`Enter` 补全并执行。这套按键与 Pi 一致。
- 不补全、直接提交 `/model <词>`：精确命中别名、`provider/别名`、`provider/模型ID` 或唯一的模型 ID 时直接切换；否则以该词为筛选词打开选择器。
- `Ctrl-L` 等同 `/model`。`Ctrl-P` / `Shift+Ctrl-P` 按目录顺序在可用模型间切到下一个 / 上一个，到头循环；当前模型不在目录里时从第一个（或最后一个）开始。
- 筛选是模糊匹配（`nucleo-matcher`）：按空格或 `/` 拆词，每个词的字符都要在 `provider/模型ID`、显示名和别名里依次出现。结果按匹配度排序，不可用的沉底；输入 `default` 的前缀时默认模型置顶。例如 `/model glm 54`、`/model compat/flash`。
- 选择器里直接输入继续筛选。`↑↓` 或 `Ctrl-P` / `Ctrl-N` 移动，到头循环；`PgUp` / `PgDn` 翻页；`Enter` 切换，`Ctrl-U` 清空，`Esc` 关闭。

切换保留已提交的会话历史，下一轮请求起使用新模型；请求进行中不能切换模型，thinking 档位可以改，下一轮生效。端点只取 `settings.json` 中该模型的配置：`--provider`、`--base-url`、`--api-key`、`--api-key-env` 及对应环境变量只作用于启动模型，避免把密钥发往别的 provider。`--temperature`、`--max-tool-rounds`、`--timeout-seconds` 是会话级调优，切换后仍优先于 settings。不可用的模型只列出，不能切换；配置了 `apiKeyEnv` 而环境变量不存在时，切换后会提示。

`settings.json` 没有写默认模型和 provider（`defaultModel`、`defaultProvider`，或旧键 `model`、`provider`）时，ahx 把每次切换到的模型记在 `~/.ahx/state.json`，下次启动沿用；写了就以配置为准，不读也不写这个文件。用 `--config` 另指配置文件时同样不读不写。启动时命令行或环境变量指定了 provider、模型、base URL 或密钥，就不用这条记录；续接会话仍用会话自己的模型，也不会改变记录。provider 改过名、并进了别的时，按模型 ID 找到它现在的位置。记下的模型不能用了（例如已从配置里删掉）时，启动会说明原因，并改用配置里第一个能用的。这里与 Pi 不同：Pi 的切换只影响当前会话，在选择器里按 `Ctrl+S` 才存为默认模型；ahx 不改写 `settings.json`。


### 任务计划

`todo` 让模型把较长的工作拆成分阶段的计划，行为照 Pi 的扩展 `@pi9/todo`。默认不启用，在设置里加上：

```json
{
  "defaultTools": ["+todo"]
}
```

- 计划显示在输入框上方：每个阶段一行，当前阶段展开正在做的事和未完成的任务。全部结束后保留 5 秒。
- 计划随每次工具结果存进会话，`/tree` 切换分支、续接和分叉后显示对应的那一份。
- 模型连续 8 次请求没有更新计划，或 4 次以上且输出已满 16000 token 时，提醒它一次，每轮最多 5 次。压缩后的第一次请求会补发完整计划。
- 提醒和补发的计划以隐藏的 `custom_message` 写进会话，界面不显示，但仍占上下文。`@pi9/todo` 只拼进当次请求，不留记录。
- 对照样本由 `node scripts/pi_todo_fixtures.mjs <@pi9/todo 目录> <Pi 的 node_modules 目录>` 生成；测试本身不依赖本机安装 Pi。

### 向用户提问

`ask_user_question` 让模型在拿不准时列出选项问你，而不是自己猜，行为照 Pi 的扩展 `@juicesharp/rpiv-ask-user-question`。默认不启用，在设置里加上：

```json
{
  "defaultTools": ["+ask_user_question"]
}
```

- 一次最多四个问题，每题一页，最后一页核对并提交。选项可以带预览（草图、代码），窗口宽 100 列以上时显示在右边。
- `↑↓` 移动，`Enter` 选定，数字键直接选；多选题用 `Space` 或 `Enter` 勾选。`Tab` 切换题目。
- 最后一行可以自己写回答：`Shift-Enter` 换行，`Ctrl-G` 用外部编辑器写。`n` 给回答加备注。
- `Esc` 放弃回答，模型会知道你没有答，这一轮继续；再按一次 `Esc` 才中断这一轮。
- 回答时可以照常滚动对话；`Ctrl-]` 把对话框收成一行。
- 弹出时响一声铃，没有时限。正在打字时会等你停下再弹出，免得手上的键被当成回答。等你的时间不计入这一轮的用时。
- 打印和 JSON 模式没有人能回答，不提供这个工具。
- 对照样本由 `node scripts/pi_ask_fixtures.mjs <@juicesharp/rpiv-ask-user-question 目录> <Pi 的 node_modules 目录>` 生成。

### 子代理

`agent` 把一件事交给子代理做：它有自己的上下文，做完只把报告交回来。Pi 没有内置这项功能，做法照 Claude Code。默认不启用，在设置里加上：

```json
{
  "defaultTools": ["+agent"]
}
```

启用后模型还能用 `agent_send`（对派出过的一个说话）和 `agent_stop`（停下一个）。

- 一条回复里可以派几个，同时跑。最多八个，多的排队。
- 默认在后台跑，派出后对话照常继续，报告做完了自动送来；空闲时会为它起一轮。模型也可以选择等报告，等的时候你一说话，它就转到后台，先回应你。
- 自带两个角色：`general` 什么都能做，`explore` 只读，用来搜索、阅读和检查。只读靠提示词约束，它仍然能用 `bash`。
- 对话流里每个占一行，点开看任务和报告；在跑的在输入框上方各有一行，写用时、用量和正在做什么。做完了、报告还没送到的也留在那里。

  ```text
   │ Agent explore  Map the entry point  12 tools · 45k tokens          1m 20s

   general  Fix the flaky retry · 48s · 8 tools · 31k tokens · $ cargo test
  ```

- `Esc` 只中断当前这一轮，和它正在等的子代理；后台的接着跑，报告等你说下一句话时一起送达。`/stop` 全部停下，模型会知道是你停的。
- `/new`、`/resume`，以及用 `/tree`、`/fork` 去到派出它之前的位置，会停下它。退出时也停下，续接后告诉模型它没做完。
- 子代理看不到这段对话。它的系统提示词和主会话同样来自 `SYSTEM.md`、`APPEND_SYSTEM.md` 和 `AGENTS.md`，加上角色的要求；没有技能清单，要用哪个技能由主会话把文件路径写进任务。工具同主会话，但不能再往下派，也不能向你提问。
- 模型和 thinking 档位同派出它的那条回复，也可以另外指定。用量计入状态栏和 `/session` 的合计。
- 打印和 JSON 模式没有后台，一律等报告。

可以进到一个子代理里，看它的过程，直接对它说话：

- 点输入框上方它的名字；或者输入框空着时按 `Tab`，按名单的次序切换，后台命令也在内，到头后回主会话。已经结束、不在名单里的，在对话流里点开它那一行，再点下面的 `… 12 steps`。
- 里面的画法和主会话一样，派给它的任务用暗色的竖线标出。输入框的上边线右端写着在跟谁说话，左端是它的用时，下边线量的是它的上下文，状态栏里是它的模型。
- 打字回车就是对它说：在跑的做完手上这一步就读到，`Alt-Up` 可以在那之前取回来；已经结束的接着往下做，报告直接记进主会话，不为它起一轮，模型在你下次说话时读到。报告里都写明你对它说过什么。
- 指着名单里的一行，点右端的 `×` 停下它；在里面输入 `/stop` 也只停这一个。它还没读到的话放回输入框。
- `Esc` 或者点第一行的 `main` 回主会话，它不会因此停下。主会话要你回答问题时，那一行写着 `waiting for you`，回去再答。
- 换模型、`/new`、`!` 命令这些是对主会话做的，在里面不能用。

自己的角色写成 Markdown 文件，放在 `~/.ahx/agents/` 或者项目的 `.ahx/agents/`，格式同 Claude Code；项目里的要先信任。启动画面列出载入了哪些，有问题的文件会说明原因。

```markdown
---
name: vision
description: reads screenshots and other images
tools: read, bash
model: claude-opus-5-6
thinking: low
---
Describe only what you can see. Quote text exactly.
```

只有 `description` 必须写，模型靠它决定什么时候用；其余没写时同主会话，`name` 取文件名。`tools` 只能从主会话启用的工具里选。和自带的角色同名时取代它，项目里的取代全局的。

每个子代理的完整过程写在主会话文件旁边，例如 `<主会话文件名>.agents/3fa9c1d2.jsonl`，格式与普通会话相同，不出现在会话选择器里。

与 Claude Code 有意不同的地方：`Esc` 之后报告不会自己起一轮；等报告时插话不用按别的键；子代理不能再往下派；同时最多八个而不是 64 个；没有独立工作区和带着整段对话的分身。

### 后台命令

`bash_background` 把要跑很久的命令放到后台：模型接着做别的，命令退出时自动收到退出码和输出的末尾。默认不启用，在设置里加上：

```json
{
  "defaultTools": ["+bash_background"]
}
```

启用后模型还能用 `bash_stop` 停下一条。`bash` 的参数和说明不变。

- 结果随下一次请求送达，不等这一轮结束；空闲时会为它起一轮。输出超过 8 KB 时只带末尾，完整的写在临时目录的文件里，还在跑的时候就能看。
- 模型正用 `bash` 等一条命令时你说了话，5 秒内没跑完的也转到后台，先回应你。
- 在跑的在输入框上方各有一行，和子代理排在一起，写用时和最近一行输出；指着它点右端的 `×` 停下。对话流里启动算执行了一条命令，和前后的步骤并成一行；结束时单独一行，点开看输出。

  ```text
   │ $ Full test suite  test result: ok. 680 passed                    2m 10s

   $  Dev server · 12m 4s · GET /assets/app.js 200
  ```

- 点它的名字，或者输入框空着时按 `Tab`，进到里面看：命令钉在最上面，下面是实时的输出，结束后写明怎么结束的。`Esc` 或者点第一行的 `main` 回主会话，它不会因此停下。

  ```text
  ▌  $ cargo test --workspace
  ▌    started 18:08:28 · stops after 15m · /tmp/ahx-bash-3fa9c1.log

     test config::reads_the_file ... ok
     test net::retry::backs_off ... FAILED

   ● Exit 101 after 2m 10s · 18:10:38 · 3.4KB
  ```

- 往上翻的时候，新的输出不会把视图拉回去；一直不停的，界面里只留末尾一两兆，完整的在文件里。输出按终端的样子排：写满一行就折，`\r` 之后的盖掉原来那一行。复制折开的一行，得到的还是一行。
- 在里面输入框还是主会话的：打的字是说给它的，回车就回去看它怎么答，它提的问题也照样弹出来；只有 `/stop` 说的是正在看的这条命令。
- 结束的命令，模型读到结果之后就不在名单里了，正在看的一直留着。
- 在主会话里按 `Esc` 不影响它们，按过之后结果等你说下一句话时一起送达。`/stop` 全部停下，模型会知道是你停的。
- `/new`、`/resume`，以及用 `/tree`、`/fork` 去到启动它之前的位置，会停下它。退出时也停下，续接后告诉模型没有等到结果。
- 停下时先发 SIGTERM，3 秒后还没走的发 SIGKILL，都发给整个进程组。输出超过 1 GB 的也会停下。
- 子代理没有这个工具。打印和 JSON 模式没有人接收结果，也不提供。

与 Pi 的扩展 `pi-background-tasks` 有意不同的地方：结果不等整轮结束就送达，直接带上输出；没有查状态、看日志的工具，还在跑的用 `read` 看输出文件；换会话和退出时一律停下。

### 联网

`web_search` 搜索网页，`web_fetch` 读一个网页，做法照 Claude Code。搜索用模型接口自带的，不用另外配密钥。默认不启用，在设置里加上：

```json
{
  "defaultTools": ["+web_search", "+web_fetch"]
}
```

- 搜索另发一次请求，让会话的模型去查，交回几句话和搜到的网页。Claude、GPT（`openai-responses`）和 Gemini 的接口自带搜索，`openai-completions` 没有。
- 网页由 ahx 自己去取，转成 Markdown。不超过 1 万字的把原文给模型；更长的另发一次请求，让模型照它的问题读完再答，一次读 10 万字，可以接着往下读。
- 另发的请求 thinking 开到最低，没连上、限流和服务端出错时再试两次。花费记在那次调用上，计入状态栏、`/session` 和目标的合计；搜索按次另收的钱不在里面。
- `webModel` 指定专门来搜、来读长页的模型，写法同 `/model`，例如 `"webModel": "gateway/claude-haiku-5-5"`。会话的模型不能搜，或者想省一些时用：一个长页有四五万个 token，读它不需要多强的模型。
- 先要 Markdown，没有才转网页。不执行 JavaScript，靠它才画得出来的页面读到的多半是空的，这时会告诉模型。
- `http` 升成 `https`，写了端口的除外。要跳到别的网站时只告诉模型去了哪里。本机、局域网和要登录的读不了，让模型用 `curl`、`gh`。代理照环境变量 `https_proxy`、`http_proxy` 和 `no_proxy`。
- PDF、图片等存到临时目录，告诉模型在哪里。最多等 60 秒、取 10 MB；同一个网址 15 分钟内不重新取。
- 子代理也能用，用它自己的模型。

与 Claude Code 有意不同的地方：短网页不管是哪个网站都直接给原文；搜索和读网页不跟着会话的 thinking 档位；PDF 和图片只存文件，不把内容当文字给模型。

### 目标

`/goal <完成条件>` 让 ahx 一直做下去，直到条件满足。条件写明做到什么算完、从哪里看得出来，也可以带上限：

```text
/goal 测试全部通过，改动都已提交
/goal 按 STEPS.md 完成第 17–40 步，每步单独提交，make verify 全绿；或者跑到早上八点
```

做法照 Claude Code：模型每次停下来，就接着这段对话另问一次模型，让它当旁观者判断条件满足了没有。没满足时，带着“还差什么”接着跑；说满足了，再派一个只读的子代理去工作区复核，通过了才算达成。总是可用，不用在设置里打开，复核也不需要启用 `agent`。

- 忙的时候也能设，插进当前这一轮；新的取代旧的。`/goal` 看现在怎么样，`/goal clear` 去掉，也可以指着输入框上方写着目标的那一行，点右端的 `×`。
- 每次评估在对话流里占一行，点开看全部理由；结束的那一行点开还有用量，以及复核的子代理是怎么查的。

  ```text
   ○ Not yet  net::timeout 还没过，改动也没有提交
   ○ Waiting  等全量测试跑完，别的都做好了
   ● Goal met  680 项全部通过，git status 没有输出                     2h 14m

   ◎ 测试全部通过，改动都已提交 · 1h 50m · 11 turns
  ```

- 评估只看对话，所以条件要能从命令的输出里看出来，例如“`make verify` 全绿”比“代码质量好”管用。复杂的先聊清楚，让模型写进文件，再让目标指着那个文件。最长 8,000 字。
- **没有上限的目标会一直花钱**。上限写在条件里，轮数、用时、token、费用和现在几点由程序告诉它，例如“20 轮后停下”“花到 50 美元就停”。一次评估算一轮；模型停下来时才看，所以会超出一些。
- 条件不可能满足、到了上限时结束，写明原因。下面几种情况停下来等你，目标还在，那一行写着 `paused`，你说句话就继续：
  - 你说了“先停一下”；
  - 剩下的事缺你才给得了的东西，例如密码，或者条件里写了要先问你；
  - 连着 8 次评估之间没有用过工具；
  - 你按了 `Esc`；
  - 请求一直失败，而且多半照样计费，例如模型每次都拒绝回答：再试只会接着花钱。
- 请求一直失败、但没有计费时，例如网关断线，`retry` 的次数用完后停下，隔 1、5、15、30、60 分钟自己再试，之后每小时一次，直到好了或者你说话。那一行写着几点再试：

  ```text
   ◎ 测试全部通过，改动都已提交 · trying again at 03:12 · 1h 50m · 11 turns
  ```

  打印模式和 JSON 模式不等，直接以失败退出。
- 剩下的事都在等后台时，这一轮先结束，结果送来再接着跑；等满 30 分钟让模型去看一眼，之后隔 1 小时、2 小时，你说话之前最多三次。
- 压缩之后把目标和最近一次“还差什么”再告诉模型一遍。续接时目标还在，不自己开始，断线停着的也一样，数字接着累计；`/tree` 跟着分支走，`/fork` 和 `--fork` 出来的不带。
- 评估用当前的模型和 thinking 档位，请求的前面部分和平常一字不差，用得上已有的缓存；用量计入状态栏和 `/session` 的合计。

与 Claude Code 有意不同的地方：评估不另起一段提示词，也不关掉工具，否则整段对话的缓存都作废；达成之前多一步复核；后台有东西在跑时照样评估；没计费的失败一直隔一阵再试，不是三次之后停下；你说先停一下，或者缺你才给得了的东西时，停着等你，不算不可能；续接时数字不清零；打印模式没达成时退出码不是 0。

### 会话名

新会话自动起名，写在输入框的边线、终端标题和 `/resume` 的列表里。你说第一句话的同时，用当前的模型另发一个很小的请求，thinking 开到最低，不进对话，花费计入会话合计。第一句话看不出要做什么的，例如“继续”，先不起，连同下一句再问，最多三次。

默认用英文起，最长 60 个字符，在 `settings.json` 里改：

```json
{ "autoName": { "language": "中文", "maxLength": 10 } }
```

- `language` 原样写给模型看，例如 `中文`、`Japanese`。你用别的语言说话时，名字也用它；代码里的名字不翻译。
- `maxLength` 是最多多少个字符，汉字、字母和空格都各算一个。模型起长了就带着字数再问一次，还是长的截断，末尾是 `…`。
- 不要自动起名时写 `"enabled": false`，`/rename` 照样能用。

`/rename` 照最近 5 轮的问答重新起，取代原来的名字，语言和长度同上；做的事变了，或者自动起的不合适时用。`/name`、`/rename <名字>` 和 `--name` 写的原样用，不管长度。这几个命令忙时也能用。

续接的会话、已经有名字的会话不自动起。打印模式和 JSON 模式不起名。

### 持久记忆

偏好、约定和决定可以跨会话留下来，机制同 Claude Code 的 auto memory。默认关闭，在 `settings.json` 里打开：

```json
{ "memory": true }
```

- 放在 AHX 配置目录的 `memory` 下面，每个项目一个目录，例如 `/home/me/Projects/spore` 的在 `~/.ahx/memory/-home-me-Projects-spore/`。项目取往上最近的 Git 仓库根目录，worktree 算主仓库的，没有仓库时就是工作目录；换个项目读不到。
- 一条记忆一个 Markdown 文件，`MEMORY.md` 是索引，一条一行。格式同 Claude Code。
- 没有专门的工具，模型用 `read`、`write`、`edit` 自己记、自己查。怎么记写在系统提示词里，固定不变；索引放在第一句话之前，正文要用时才读。
- 索引最多放前 200 行或 25000 个字符。写索引时到了八成就提醒模型收短，超过时告诉它后面的看不到，启动时也会告诉你。
- 索引在别处改过，下一句话之前告诉模型去掉和加上了哪几行，续接时也一样；没变就什么都不加，前面的缓存一直用得上。压缩之后重新放一份。
- 写一条记忆时自动记下来自哪个会话、什么时候改的。整个覆盖一个文件之前要先读过现在这一版，免得丢掉别的会话写的；满 2 天没改过的，读到时提醒先核实。这些只管 `read`、`write`、`edit`，用命令改的不管。
- 子代理看得到索引，不带怎么记的说明。

与 Claude Code 不同的地方：默认关闭；没有后台自动提取、按相关性召回和定期整理，这几样都要另发模型请求；索引变得太多时重放整份，不逐行说；子代理没有各自的记忆目录。

### 严格约束

推理弱一些的模型，多半不是不听规则，是想不到后果。可以单独给它们加一层约束，好的模型不受影响。默认没有；放一份 `~/.ahx/AGENTS.strict.md` 就启用，不受约束的模型写在 `settings.json` 里：

```json
{ "agentsStrict": { "exempt": ["claude-opus-*", "gpt-*-sol*"] } }
```

- `exempt` 按模型 ID 匹配，不分大小写，`*` 代表任意字符。没列出的都受约束，新加的模型也是。
- 受约束的模型，在各份 `AGENTS.md` 之后多读到 `AGENTS.strict.md`。项目的 `AGENTS.md` 旁边也可以放一份，只管那个项目。
- 它们执行收不回来的命令之前先问你：推送、部署、安装或发布、改数据库、丢弃没提交的改动、删除目录、按名字结束进程、启停容器和服务、重启桌面、关机。对话框默认停在“不执行”；可以放行一次，或者这个会话里同一种都放行，也可以直接写下要它怎么做。
- 60 秒没人应就不执行。打印模式、JSON 模式和子代理里问不到你，一律不执行。模型会把命令和原因写给你。
- 换模型时跟着变。子代理看它自己用的模型，和派活的是谁无关。
- 只认 `bash` 和 `bash_background` 里的常见写法；测试用的库、临时目录和容器里的文件不问，你自己用 `!` 执行的也不问。防的是想不到后果，不防有意绕过。

## 无界面运行

无界面模式沿用同一套配置、工具和 Agent 组装，不进入终端会话，也不依赖 TUI。

```sh
# 一次运行，把最终 assistant 文本写到 stdout
ahx --print "总结这个仓库"

# stdin 会拼在第一条消息之前
printf '请关注错误处理' | ahx --print "审查这次改动"

# 多条消息按顺序运行，共用同一段历史
ahx --print "先读取 README" "再总结重点"

# 把文本文件和图片附加到首条消息（图片作为 base64 附件）
ahx --print @README.md @screenshot.png "总结这些内容"

# JSONL：stdout 只包含协议事件，诊断写到 stderr
ahx --mode json "检查工具调用" > events.jsonl
```

位置参数是消息；用 `--` 可以让以 `-` 开头的消息停止选项解析。`--print` 和 `--mode json` 总是选择无界面路径。没有显式选择模式时，只要 stdin 或 stdout 任一不是终端，就使用打印模式；两者都是终端时，`ahx "消息"` 进入全屏界面并自动提交首条消息。打印或 JSON 模式既没有消息参数也没有 stdin 内容时会报错。

打印模式的 stdout 只有最后一条 assistant 回复文本；警告和错误写 stderr。出错、中断、长度截断和工具轮数上限都会返回非零退出码，其中长度截断仍输出已收到的文本。`ahx -p "/goal …"` 跑到[目标](#目标)结束才退出，没有达成时返回 1，原因写在 stderr；stdin 和 `@文件` 的内容接在条件后面。JSON 模式的 stdout 是以 LF 结尾的 JSONL：首行为 `session`，随后是 `agent_start`、消息和工具生命周期事件，最后是 `agent_end`；工具自己另发过请求的，例如读长网页，`tool_execution_end` 带着 `usage`；assistant 出错或中断只体现在事件中，不单独导致非零退出码。收到 SIGINT、SIGTERM 或 SIGHUP 会协作式取消当前运行，结束正在执行的命令，按正常事件规则收尾后以 130、143、129 退出；用 `nohup` 启动时忽略 SIGHUP。全屏界面对这三个信号同样正常退出，关闭终端不会留下仍在运行的命令。

无界面模式不能弹出项目文件信任对话框：`--approve` / `--no-approve` 优先；否则使用已保存决定。没有保存决定时，`defaultProjectTrust: "always"` 才加载项目 `.ahx` 提示词，`ask` 和 `never` 跳过并向 stderr 发出提示。

## 会话

默认会话按工作目录存放在 `~/.ahx/sessions/--<cwd 编码>--/<时间>_<id>.jsonl`，目录编码与 Pi 一致：cwd 去掉开头分隔符，`/`、`\`、`:` 换成 `-`，两侧加 `--`。会话开始时先只在内存中记录 header 和初始化条目，首次用户或 assistant 消息到来时才创建目录与文件；空启动后退出不会留下空会话。

- 首行 header 形如 `{"type":"session","version":3,"id":"…","timestamp":"…","cwd":"…"}`；之后每个条目一行，带 8 位十六进制 `id`、`parentId` 和 ISO 8601 `timestamp`，连成一条链。文件名由 header 时间戳（`:`、`.` 换成 `-`）和会话 id 组成。
- 条目类型：`message`（user、assistant、toolResult、bashExecution，以及会话开始时记录系统提示词的 system 消息）、`model_change`、`thinking_level_change`、`compaction`、`context_edit`、`custom_message`（插件写入的消息，字段同 Pi；`display` 为 `false` 的只给模型看，界面不显示，压缩时也不进摘要）、`compaction_failure`（压缩失败的原因，不进入模型上下文）。
- 每条写完立即刷盘；进程被 kill -9 后，已写出的行仍可逐行解析。
- 派出子代理的会话旁边有一个同名的 `.agents` 目录，里面是各个子代理的会话，见[子代理](#子代理)。
- 不认识的条目（例如由更新的版本写入）会跳过，其前后的历史照常接续。最后一行没写完（例如写到一半断电）时也跳过它，之后的条目另起一行。
- 内存里只留上下文用得到的条目：最近一次压缩的摘要、它保留的部分和之后的。更早的历史和别的分支只在会话文件里，`/tree`、`/fork`、`/session` 用到时再读，所以会话跑多少天、压缩多少次，占用的内存都差不多。`--no-session` 没有文件可读，全部留在内存里；写文件失败后的条目也留在内存里。这里与 Pi 不同：Pi 把整个会话留在内存里。
- 打印、JSON、全屏三种模式默认都落盘；`--no-session` 只留在内存，`--session-dir <DIR>` 改存放位置。运行 `ahx -c`（等同 `--continue`）继续当前工作目录最近的会话；全屏交互下 `ahx -r` 打开会话选择器，`--session <PATH|ID>` 指定会话。JSON 模式的首条 `session` 记录与文件 header 是同一个对象。
- 续接时换回会话最后用的模型。原来的 provider 里没有它了，例如改过名、并进了别的，就按模型 ID 在其余的里找，并提示改用了哪个；这和换模型一样，之前的思考不再发给它，正文和工具结果都在。都没有时用当前的模型，同样提示。别名和模型 ID 不同时，`model_change` 多记一个 `alias`，用来分清同一个 ID 的几种配法，这个字段 Pi 没有。
- `/compact [指令]` 生成结构化摘要并保留最近上下文；`compaction` 可配置自动压缩的 `enabled`、`reserveTokens`、`keepRecentTokens`。压缩只追加检查点，不删除原始条目。
- 没有有效回复时，上下文占用会把系统提示词一起估算；有模型用量后以用量为准。

## Workspace

点名字看各自的 README：公开的接口、怎么接、文件分工和测试。

| `crates/` | 内容 |
| --- | --- |
| [`ahx-core`](crates/ahx-core/README.md) | Model/Tool/Plugin trait、消息、会话与工具循环 |
| [`ahx-host`](crates/ahx-host/README.md) | 配置、模型目录、提示词、信任、工具选择与 Agent 组装 |
| [`ahx-cli`](crates/ahx-cli/README.md) | 命令行入口与 fullscreen ratatui 前端 |
| [`ahx-openai`](crates/ahx-openai/README.md) | OpenAI 的 Chat Completions 和 Responses 适配器 |
| [`ahx-anthropic`](crates/ahx-anthropic/README.md) | Anthropic Messages 适配器 |
| [`ahx-google`](crates/ahx-google/README.md) | Gemini 适配器 |
| [`ahx-search`](crates/ahx-search/README.md) | 模型接口自带的联网搜索，由各协议的适配器实现 |
| [`ahx-sse`](crates/ahx-sse/README.md) | 读服务端用 SSE 发来的回复，适配器共用 |
| [`ahx-tools`](crates/ahx-tools/README.md) | 内置工具：read、bash、edit、write、grep、find、ls，以及输入框的 !命令、后台命令的登记处 |
| [`ahx-diff`](crates/ahx-diff/README.md) | 逐行和逐词比较，供 edit、write 工具和界面使用 |
| [`ahx-crew`](crates/ahx-crew/README.md) | 子代理的登记处：启动、排队、进度、说话、停下、交报告 |
| [`ahx-question`](crates/ahx-question/README.md) | 插件向用户提问的通道 |
| [`ahx-view`](crates/ahx-view/README.md) | 插件给界面的内容：工具调用怎么显示，状态栏标签和面板 |

| `plugins/` | 内容 |
| --- | --- |
| [`ahx-todo`](plugins/ahx-todo/README.md) | todo 工具：分阶段的任务计划 |
| [`ahx-ask`](plugins/ahx-ask/README.md) | ask_user_question 工具：把拿不准的地方列成选项问用户 |
| [`ahx-agent`](plugins/ahx-agent/README.md) | agent 工具：把一件事交给子代理做 |
| [`ahx-background`](plugins/ahx-background/README.md) | bash_background 工具：长命令放到后台跑 |
| [`ahx-web`](plugins/ahx-web/README.md) | web_search、web_fetch 工具：搜索网页，读一个网页 |
| [`ahx-goal`](plugins/ahx-goal/README.md) | /goal：一直做下去，直到条件满足 |
| [`ahx-memory`](plugins/ahx-memory/README.md) | 持久记忆：把按项目分开的笔记索引送进对话 |
| [`ahx-rename`](plugins/ahx-rename/README.md) | 会话名：新会话自动起，/rename 重新起 |
| [`ahx-strict`](plugins/ahx-strict/README.md) | 严格约束：弱一些的模型执行收不回来的命令之前先问用户 |

`plugins/` 只放去掉后不影响基本使用的功能，`/plugins` 列出的也只有它们；读写文件和执行命令属于基本功能，放在 `crates/`。

工作区路径仅作为相对路径的解析基准；文件工具使用普通文件系统，绝对路径和 `~/` 路径也可用。它不构成访问隔离边界。

`read` 的参数和输出与 Pi 对齐：`offset` 从 1 起，`limit` 按行选择；默认最多 2000 行或 50KB，超限时只返回完整行并在文本末尾给出续读 offset，截断信息放在 `details.truncation`。PNG、JPEG、GIF 和 WebP 图片会作为 base64 图片附件传给支持视觉的模型；其他图片格式返回明确错误。

`edit` 同 Pi：`edits` 里每段 `oldText` 在原文中恰好出现一次且互不重叠，精确匹配失败时按 Pi 的规则宽松匹配；保留 BOM 与未触碰行的换行风格，成功文本为 `Successfully replaced N block(s) in <path>.`，`details` 带 `diff`、`patch` 与 `firstChangedLine`，界面据此显示改动。

`write` 同 Pi：自动建父目录，存在则覆盖，成功文本为 `Successfully wrote to <path>`，不限制内容大小，错误带系统调用与绝对路径。覆盖文本文件时 `details` 带 `diff`，写法同 `edit`，这一处 Pi 没有；原文件超过 1MB 或增删超过 2000 行时不带。`details` 只给界面用，不发给模型。

`ls`、`grep`、`find` 的参数、默认上限、输出格式与提示文本同 Pi，但全部用 Rust 原生 crate（`ignore`、`globset`、`regex`）实现，不调用也不下载 rg、fd：`ls` 默认 500 条、`grep` 默认 100 个匹配且每行截到 500 字符、`find` 默认 1000 个结果，三者都受 50KB 上限约束；`grep`、`find` 遵循 `.gitignore`，`grep` 跳过含 NUL 的二进制文件。与 Pi 仍有几处语义差异：结果顺序（rg/fd 并行遍历，非确定；ahx 按路径排序）、`ls` 排序（Pi 用随 locale 变化的 `localeCompare`，ahx 用 Unicode 小写码点序；C locale 下一致）、`grep` 二进制判定只看前 8KB、非 UTF-8 输入按替换字符解码。

`bash` 默认启用（同 Pi）；`--tools -bash` 或 `defaultTools: ["-bash"]` 关闭。参数、描述与文本同 Pi：stdout 与 stderr 合并；输出经进度回调流式上报；保留最后 2000 行或 50KB（先到者为准），截断时把全文写入临时文件并在结果里给出路径；非 0 退出、超时和取消都以错误结果交回模型，文本分别带 `Command exited with code N`、`Command timed out after N seconds`、`Command aborted`。每个命令单独一个进程组，超时和 Esc 都结束整个组。`shellPath` 与 `shellCommandPrefix` 同 Pi 的 `shellPath`、`shellCommandPrefix`。ahx 不注入 Pi 的 `PI_*` 会话变量。

依赖单向流动：`ahx-cli` 通过 `ahx-host` 获取组装好的 Agent、模型目录和结构化提示词来源；`ahx-host` 依赖 `ahx-core` 并显式注册 adapter、内置工具与插件，不依赖终端或界面库。新增打印 / JSON 前端可复用宿主入口，不需要引入 ratatui 或 crossterm。

内置工具用 `register_tools` 注册，插件用 `register_plugin`。两者都先注册全部工具，宿主再用 `ToolRegistry::retain` 按名字保留子集；`names()` 列出注册过的全部工具名，供匹配和校验。未保留的工具不出现在 `definitions()` 里，`get()` 也取不到，模型调用时按未知工具处理。

```rust
use ahx_core::{Plugin, PluginManifest, Tool, ToolRegistry};

pub struct MyPlugin;

impl Plugin for MyPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "my-plugin".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "one application-specific capability".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![/* Box::new(MyTool) */]
    }
}

// host startup:
registry.register_plugin(MyPlugin)?;
```

插件还可以实现下面几个方法，都有默认实现。插件至少有一个工具被选中时才启用，未启用的不会被调用；没有工具的总是启用：

| 方法 | 何时调用 | 用途 |
| --- | --- | --- |
| `load_branch(History)` | 会话开始后，以及每次 `/tree` 切换分支后 | 从活动分支重建状态。把状态放进工具结果的 `details`，切换、续接和分叉后都能恢复。给出的是会话编号、上下文里的条目，以及更早的、插件工具的结果；其余压缩掉的内容不在里面 |
| `kinds()` | 取分支时 | 自己写进会话的消息也要用来重建状态时，返回它们的来源标识，更早的也会给出 |
| `on_entry(&Entry)` | 会话里新写了一条 | 接着 `load_branch` 往下更新状态 |
| `system_prompt()` | 拼系统提示词时 | 返回的一段接在系统提示词后面。写固定不变的话：它一变，整段对话的缓存就作废；会变的内容用 `on_boundary` 送 |
| `on_boundary(&Boundary)` | 每次请求模型之前 | 返回的消息写入会话，排在用户的话之前，随这次请求发出 |
| `before_stop(&Stop)` | 模型停下来，一轮就要结束时 | 返回可以停，或者带着一条消息接着跑。可以用 `Stop::ask` 接着现在的对话另问模型，问和答都不进历史 |

除了 `before_stop`，都是同步调用，只应读写内存，最多读一个小文件，例如 `plugins/ahx-memory` 读索引；插件和它的工具通过 `Arc` 共用状态。`before_stop` 可以等，但用户说了话、后台有了结果或者中断时，它的 future 会直接丢掉，要收尾的靠 `Drop`；例子见 `plugins/ahx-goal`。插件消息对模型是一条 user 消息。

后台的事有了结果时，用 `AgentQueue::post` 送进对话：Agent 正在跑时随下一次请求送达，排在用户的话之前；空闲时界面用 `Agent::run_queued` 为它起一轮。不值得为它起一轮的用 `leave`：随下一次请求送达，空闲时界面用 `Agent::settle_notices` 先把它记进会话。例子见 `crates/ahx-crew` 和 `crates/ahx-tools/src/shell/jobs.rs`。

插件要向用户提问时，在构造时接收一个 `ahx_question::Questions`，工具执行时用它的 `ask` 提问并等待回答，本轮中断时停止等待；例子见 `plugins/ahx-ask`。这个通道由宿主创建，另一份交给界面取问题、交答案；没有界面时宿主不提供这样的工具。`ahx-core` 不经手提问。

有些文件读写时另有规矩的，实现 `ahx_tools::FileRules`，由宿主在建文件工具时交进去：可以在读到的结果后面接一句话，改掉要写进去的内容，或者不让写。文件工具不认识具体的插件；例子见 `plugins/ahx-memory`。

工具调用在对话流里默认一步一行，写名字、参数和输出的第一行，展开后列出全部。插件想换一种写法时，提供一个 `ahx_view::ToolView`：输入一次调用的参数和结果，返回一条 `Record`，里面是几行文字和每段文字的作用，返回 `None` 时不显示。`Record` 还要说明这条记录是普通的一步、执行了一条命令、单独的一件事、正在等用户、用户的答复，还是对前面这些事的旁注；前两种做完后和前后的步骤并成一行，普通的一步可以自己说那时怎么写，例如 `fetched 3 pages`，其余一直显示，旁注单独成段，左边画插件给的记号。晚到的结果也用它画：插件写进会话的消息，来源标识和工具名相同时，当作一次没有参数的调用。宿主在 `tool_view` 里按工具名登记；折行、对齐和颜色由界面决定，界面不认识具体的插件。例子见 `plugins/ahx-todo/src/record.rs`。

状态栏标签和输入框上方的面板随时会变：插件提供一个返回 `ahx_view::PluginView` 的方法，宿主创建插件时把它作为 `LiveView` 交给界面，界面每次刷新时读取。`ahx-core` 不经手界面的内容；例子见 `TodoPlugin::view`。

插件边界是静态 Rust ABI：后续扩展直接增加 workspace member crate，并在宿主显式注册。没有运行时扫描、`libloading`、脚本执行或隐式权限提升。

## 安全边界

ahx 与 Pi 一样没有内置沙箱或逐次操作审批；[严格约束](#严格约束)只对一部分模型问几类命令，不是安全边界。工具以当前操作系统用户的权限运行；工作区只决定相对路径的解析基准，不限制文件工具能访问的路径。绝对路径、`~/` 路径和符号链接均可访问。项目文件信任只控制提示词资源是否加载，不构成文件访问边界。

- `--tools`、`defaultTools` 与 `--exclude-tools` 只决定模型能调用哪些工具，不限制已启用工具的文件系统访问能力，也不会回滚外部副作用。需要隔离时使用操作系统权限、容器或其他沙箱。
- 默认工具是 `read`、`bash`、`edit`、`write`（同 Pi），因此默认就能读写文件并执行 shell 命令；要收紧权限，用 `--tools` / `defaultTools` 移除它们。每个工具只有被选中才声明给模型，直接调用未选中的工具会作为未知工具拒绝。
- 同一轮模型返回的独立工具调用会并行执行，结果按调用顺序追加到会话；`edit` / `write` 对同一文件串行化，不同文件仍可并行修改。
- 文件工具仍有各自的输入、输出和搜索数量限制；它们不是安全边界。
- 工具名写错在启动时报错退出，不会静默地少开或多开工具。
- 模型返回的工具参数必须是对象；未知工具、失败和非法参数都会作为 tool 消息交回模型。工具结果是面向模型的纯文本；可选结构化 `details` 保存在工具结果日志并交给界面，不进入模型上下文，失败时模型收到错误文本。
- 会话消息和工具结果通过只追加事件写入日志；按 Esc 会请求取消，已写入的消息不回滚。下一轮上下文投影跳过出错或中断的 assistant，并为悬空工具调用补一条错误结果。已开始的阻塞操作无法中途打断；已经发生的写入等外部副作用不回滚。`/new` 清空当前上下文并开启新会话，之前的会话文件保留。

## 验证

```sh
make verify
```

依次运行下面四项，任何一项失败即停止：

| 目标 | 内容 |
| --- | --- |
| `make fmt-check` | `cargo fmt --all -- --check` |
| `make lint` | `cargo clippy --locked --workspace --all-targets -- -D warnings` |
| `make test` | `cargo test --locked --workspace` |
| `make smoke` | 构建 release，再用本地模拟模型和真实伪终端运行 `scripts/ui_smoke.py`；仅 Linux / macOS，无需 API key |
