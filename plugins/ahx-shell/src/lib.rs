mod accumulator;
mod driver;
mod tools;
mod truncate;

use ahx_core::{Plugin, PluginManifest, Tool};
use std::path::PathBuf;
use tools::BashTool;

/// 提供 `bash` 工具，名字同 Pi。是否声明给模型由宿主的工具选择决定。
pub struct ShellPlugin {
    shell_path: Option<PathBuf>,
    command_prefix: Option<String>,
}

impl ShellPlugin {
    pub fn new(shell_path: Option<PathBuf>, command_prefix: Option<String>) -> Self {
        Self {
            shell_path,
            command_prefix,
        }
    }
}

impl Default for ShellPlugin {
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl Plugin for ShellPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "shell".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Shell commands".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(BashTool::new(
            self.shell_path.clone(),
            self.command_prefix.clone(),
        ))]
    }
}

mod direct;

use std::path::Path;
use tokio_util::sync::CancellationToken;

/// 用户直接执行的 shell 命令（`!` / `!!`）的结果，形状同 Pi 的 BashExecutionMessage。
pub struct BashRun {
    pub output: String,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub truncated: bool,
    pub full_output_path: Option<String>,
    pub full_output_error: Option<String>,
}

/// 执行一条用户命令：同样的 shell 解析、前缀、进程组与截断规则；不投射成工具结果。
pub async fn execute_bash(
    shell_path: Option<&Path>,
    command_prefix: Option<&str>,
    cwd: &Path,
    command: &str,
    cancellation: Option<&CancellationToken>,
    on_chunk: &mut (dyn FnMut(&str) + Send),
) -> Result<BashRun, String> {
    direct::run(
        shell_path,
        command_prefix,
        cwd,
        command,
        cancellation,
        on_chunk,
    )
    .await
}
