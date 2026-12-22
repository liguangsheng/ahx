mod accumulator;
mod direct;
mod driver;
mod tools;

use ahx_core::Tool;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;
use tools::BashTool;

/// 用哪个 shell、每条命令前加什么。模型的 `bash` 工具和用户的 `!` / `!!` 共用一份。
#[derive(Clone, Default)]
pub struct Shell {
    path: Option<PathBuf>,
    command_prefix: Option<String>,
}

impl Shell {
    pub fn new(path: Option<PathBuf>, command_prefix: Option<String>) -> Self {
        Self {
            path,
            command_prefix,
        }
    }

    /// `bash` 工具，名字同 Pi。是否声明给模型由宿主的工具选择决定。
    pub fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(BashTool::new(
            self.path.clone(),
            self.command_prefix.clone(),
        ))]
    }

    /// 执行一条用户命令：同样的 shell 解析、前缀、进程组与截断规则；不投射成工具结果。
    pub async fn run(
        &self,
        cwd: &Path,
        command: &str,
        cancellation: Option<&CancellationToken>,
        on_chunk: &mut (dyn FnMut(&str) + Send),
    ) -> Result<BashRun, String> {
        direct::run(
            self.path.as_deref(),
            self.command_prefix.as_deref(),
            cwd,
            command,
            cancellation,
            on_chunk,
        )
        .await
    }
}

/// 用户直接执行的 shell 命令（`!` / `!!`）的结果，形状同 Pi 的 BashExecutionMessage。
pub struct BashRun {
    pub output: String,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub truncated: bool,
    pub full_output_path: Option<String>,
    pub full_output_error: Option<String>,
}
