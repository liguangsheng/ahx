mod accumulator;
mod direct;
mod driver;
pub mod jobs;
mod rules;
mod tools;

use accumulator::OutputAccumulator;
use ahx_core::Tool;
use driver::{ExecError, Process};
use jobs::Jobs;
pub use rules::{CommandRules, Permit};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;
use tools::BashTool;

/// 完整输出写在临时目录里，文件名以它开头。
const TEMP_FILE_PREFIX: &str = "ahx-bash";

/// 用哪个 shell、每条命令前加什么。模型的 `bash` 工具和用户的 `!` / `!!` 共用一份。
#[derive(Clone, Default)]
pub struct Shell {
    path: Option<PathBuf>,
    command_prefix: Option<String>,
    jobs: Jobs,
    rules: Option<Arc<dyn CommandRules>>,
}

impl Shell {
    pub fn new(path: Option<PathBuf>, command_prefix: Option<String>) -> Self {
        Self {
            path,
            command_prefix,
            jobs: Jobs::default(),
            rules: None,
        }
    }

    /// `bash` 等着一条命令时用户插了话，就把命令交给 `jobs`，让它在后台接着跑。
    pub fn with_jobs(self, jobs: Jobs) -> Self {
        Self { jobs, ..self }
    }

    /// 模型要执行的命令先问过 `rules`。
    pub fn with_rules(self, rules: Option<Arc<dyn CommandRules>>) -> Self {
        Self { rules, ..self }
    }

    /// `bash` 工具，名字同 Pi。是否声明给模型由宿主的工具选择决定。
    pub fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(BashTool::new(self.clone()))]
    }

    /// 执行一条用户命令：同样的 shell 解析、前缀、进程组与截断规则；不投射成工具结果。
    pub async fn run(
        &self,
        cwd: &Path,
        command: &str,
        cancellation: Option<&CancellationToken>,
        on_chunk: &mut (dyn FnMut(&str) + Send),
    ) -> Result<BashRun, String> {
        direct::run(self, cwd, command, cancellation, on_chunk).await
    }

    /// 启动一条命令，还没有开始等它。
    fn launch(&self, cwd: &Path, command: &str, timeout: Option<f64>) -> Result<Run, String> {
        let shell = driver::resolve_shell(self.path.as_deref())?;
        let prefix = self.command_prefix.as_deref().unwrap_or_default();
        let script = if prefix.is_empty() {
            command.to_owned()
        } else {
            format!("{prefix}\n{command}")
        };
        let process = Process::spawn(&shell, &script, cwd, timeout);
        Ok(Run {
            command: command.to_owned(),
            process: process.map_err(|error| error.to_string())?,
            output: OutputAccumulator::new(TEMP_FILE_PREFIX),
        })
    }
}

/// 跑着的一条命令，和它到现在为止的输出。
struct Run {
    /// 交代要执行的，不含前缀。
    command: String,
    process: Process,
    output: OutputAccumulator,
}

impl Run {
    /// 等到结束，每次有新的输出都调用 `on_output`。等到一半可以放下，见 [`Process`]。
    async fn wait(
        &mut self,
        cancel: Option<&CancellationToken>,
        on_output: &mut (dyn FnMut(&mut OutputAccumulator, &[u8]) + Send),
    ) -> Result<i32, ExecError> {
        let Self {
            process, output, ..
        } = self;
        let mut on_data = |chunk: &[u8]| {
            output.append(chunk);
            on_output(output, chunk);
        };
        process.wait(cancel, &mut on_data).await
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
