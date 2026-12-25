# ahx-memory

持久记忆：偏好、约定和决定跨会话留下来，按项目分开放。机制和文件格式同 Claude Code。

怎么打开、和 Claude Code 有什么不同，见[根 README](../../README.md#持久记忆)。

没有工具，模型用现成的 `read`、`write`、`edit` 管理。这个插件做三件事：

| 什么 | 从哪里送 | 为什么 |
| --- | --- | --- |
| 怎么记 | 系统提示词 | 固定不变的说明 |
| 记着什么 | `on_boundary`，用户的话之前 | `MEMORY.md` 索引。放进系统提示词的话，它一变，整段对话的缓存就作废 |
| 读写时的规矩 | 实现 `ahx_tools::FileRules` | 旧的提醒先核实，没读过的不让整个覆盖，写入时补上来历 |

## 接到宿主上

```rust
use ahx_core::ToolRegistry;
use ahx_memory::Memory;
use ahx_tools::{FileRules, FileTools};
use std::{error::Error, path::Path, sync::Arc};

fn register(
    registry: &mut ToolRegistry,
    home: &Path,
    workspace: &Path,
) -> Result<(), Box<dyn Error>> {
    let memory = Memory::new(&home.join("memory"), workspace);
    // 文件工具不认识记忆，读写时来问它。
    let rules: Arc<dyn FileRules> = Arc::new(memory.clone());
    registry.register_tools(FileTools::new(workspace, Some(rules))?.tools())?;
    registry.register_plugin(memory.plugin())?;
    Ok(())
}
```

- 子代理登记 `memory.for_subagent()`：只看得到索引，不带怎么记的说明。
- 界面用 `directory`、`index` 和 `list` 列出记着什么，`problem` 是启动时要告诉用户的。

## 放在哪里

```text
<root>/<项目路径，字母数字以外的换成 ->/
  MEMORY.md        索引，一条一行
  sync-to-win.md   一条记忆：开头是 name、description、metadata，后面是正文
```

项目取往上最近的 Git 仓库根目录，worktree 算主仓库的，没有仓库时就是工作目录。

## 要注意的

- 索引最多放前 200 行或 25,000 个字符。Claude Code 的文档写的是 25 KB，它实际按字符数算。
- 看过什么按会话编号记：文件工具是主会话和子代理共用的，混在一起的话，子代理读过的主会话也算读过。压缩和换分支之后清空。
- 送索引的消息来源标识是 `memory`，不显示；`details.index` 是当时的那一版，续接时据此知道模型看到的是哪一版，只说改了哪几行。
- 用 `bash` 改的不经过文件工具，这些规矩都不管。

别的见 [AGENTS.md](../../AGENTS.md#持久记忆) 的“持久记忆”一节。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/lib.rs` | 插件和文件规矩 |
| `src/store.rs` | 放在哪个目录，怎么读，怎么找 |
| `src/index.rs` | 索引放多少进对话，两版之间差了什么 |
| `src/front.rs` | 一条记忆开头的说明：读出来，和补上来历 |
| `src/seen.rs`、`src/wording.rs` | 一段对话看过什么；写给模型的话 |

测试在 `tests/memory.rs`，期望值来自 Claude Code 2.1.358 实际发出的请求；接上宿主之后的在 `crates/ahx-host/tests/memory.rs`。
