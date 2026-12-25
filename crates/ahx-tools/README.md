# ahx-tools

内置工具：`read`、`write`、`edit`、`ls`、`grep`、`find` 和 `bash`，名字、参数和输出同 Pi。输入框的 `!` 命令和后台命令的登记处也在这里。

各个工具的参数、上限，以及和 Pi 有意不同的地方，见[根 README](../../README.md#workspace)。哪些工具给模型用，由宿主选。

## 用法

```rust
use ahx_core::ToolRegistry;
use ahx_tools::{FileTools, Shell};
use std::path::Path;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let files = FileTools::new(".", None)?;
    let shell = Shell::new(None, None);

    let mut registry = ToolRegistry::new();
    registry.register_tools(files.tools())?;
    registry.register_tools(shell.tools())?;
    assert_eq!(
        registry.names(),
        ["ls", "read", "grep", "write", "edit", "find", "bash"]
    );

    // 用户自己用 `!` 执行的，和 bash 工具同一套 shell、前缀和截断规则。
    let here = Path::new(".");
    let run = shell.run(here, "echo hi", None, &mut |_| {}).await?;
    assert_eq!(run.output.trim(), "hi");
    Ok(())
}
```

`FileTools::new` 的目录只用来解析相对路径，不限制能访问哪里。

## 接口

| 类型 | 用途 |
| --- | --- |
| `FileTools` | 文件工具。改同一个文件的调用在里面排队，所以主会话和子代理要共用一个 |
| `Shell` | 用哪个 shell、每条命令前加什么。`with_jobs` 接上后台命令，`with_rules` 接上执行之前的规矩 |
| `jobs::Jobs` | 后台命令的登记处 |
| `FileRules` | 有些文件读写时另有规矩：读到时接一句话，写入时改掉内容或者不让写。例子是 [`ahx-memory`](../../plugins/ahx-memory/README.md) |
| `CommandRules` | 模型的命令执行之前先过一道。例子是 [`ahx-strict`](../../plugins/ahx-strict/README.md) |

规矩由宿主在建工具时交进来，工具不认识具体的插件。

自己写会执行模型命令的工具时，先问 `Shell::permit`，再执行：

```rust
use ahx_core::{ToolContext, ToolError, ToolOutput};
use ahx_tools::{Shell, jobs::Jobs};

async fn start(
    shell: &Shell,
    jobs: &Jobs,
    command: &str,
    context: &ToolContext,
) -> Result<ToolOutput, ToolError> {
    let permit = shell.permit(command, context).await?;
    let job = jobs.start(shell, &context.working_dir, command, "My job".into(), None);
    let started = job.map(|job| ToolOutput {
        content: format!("Started {}", job.id),
        images: Vec::new(),
        details: None,
    });
    // 规矩有话要说时，成功失败都接上。
    permit.remark(started.map_err(ToolError::Direct))
}
```

## 后台命令

`Jobs` 由宿主建好，分给 `bash`、[`ahx-background`](../../plugins/ahx-background/README.md) 和界面。

| 谁用 | 方法 |
| --- | --- |
| 宿主 | `report_to` 接上主会话和给模型的措辞；`shutdown` 退出时全部停下，最多等 5 秒 |
| 插件 | `start` 启动；`take` 停下并取回结果；`keep` 换分支时留下哪些；`past` 看怎么结束的 |
| 界面 | `list` 名单，`reported` 送出还没读到的结果，`follow` 从头跟着读输出，`stop` 停下 |

- 没有接上主会话时，`bash` 不会把等着的命令交出去，和 Pi 一样。接上之后，用户插了话，5 秒内没跑完的转到后台。
- 停下时先发 SIGTERM，3 秒后还没走的发 SIGKILL，都发给整个进程组。
- 输出写在临时目录的 `ahx-bash-*.log`，超过 1 GB 就停下。内存里只留末尾，要看全的用 `follow` 从文件读。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/files/tools.rs`、`src/files/driver.rs` | 参数和文本；实际读写 |
| `src/files/edit_diff.rs`、`src/files/search.rs` | `edit` 的匹配和 diff；`grep`、`find` |
| `src/shell/tools.rs`、`src/shell/direct.rs` | `bash` 工具；用户的 `!` 命令 |
| `src/shell/driver.rs` | 选 shell，起进程，停下整个进程组。进程只经过这里 |
| `src/shell/jobs.rs`、`src/shell/jobs/follow.rs` | 后台命令；跟着输出文件往下读 |
| `src/files/rules.rs`、`src/shell/rules.rs` | `FileRules`；`CommandRules` 和 `Shell::permit` |
| `src/shell/accumulator.rs`、`src/truncate.rs` | 收输出；截断规则 |

## 测试

`tests/files.rs`、`tests/bash.rs` 拿 `tests/fixtures/` 里 Pi 1.9.0 的输出逐字对照；`tests/jobs.rs` 启动真的进程。容易做错的地方见 [AGENTS.md](../../AGENTS.md#后台命令) 的“后台命令”一节。
