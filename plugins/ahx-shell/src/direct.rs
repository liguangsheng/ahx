//! 用户直接执行的 shell 命令：复用工具那套进程与截断实现，但不返回工具结果。

use crate::{
    BashRun,
    accumulator::{Decoder, FullOutputFile, OutputAccumulator},
    driver::{self, ExecError},
};
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub(crate) async fn run(
    shell_path: Option<&Path>,
    command_prefix: Option<&str>,
    cwd: &Path,
    command: &str,
    cancellation: Option<&CancellationToken>,
    on_chunk: &mut (dyn FnMut(&str) + Send),
) -> Result<BashRun, String> {
    let shell = driver::resolve_shell(shell_path)?;
    let command = match command_prefix {
        Some(prefix) if !prefix.is_empty() => format!("{prefix}\n{command}"),
        _ => command.to_owned(),
    };
    let mut accumulator = OutputAccumulator::new("ahx-bash");
    let mut decoder = Decoder::new();
    let mut on_data = |chunk: &[u8]| {
        accumulator.append(chunk);
        let text = decoder.decode(chunk, true);
        if !text.is_empty() {
            on_chunk(&text);
        }
    };
    let result = driver::exec(&shell, &command, cwd, None, cancellation, &mut on_data).await;
    drop(on_data);
    accumulator.finish();
    accumulator.close_temp_file();
    let snapshot = accumulator.snapshot(true);

    let (exit_code, cancelled) = match result {
        Ok(code) => (Some(code), false),
        Err(ExecError::Aborted) => (None, true),
        Err(error) => return Err(exec_message(error)),
    };
    let (full_output_path, full_output_error) = match snapshot.full_output_file {
        Some(FullOutputFile::Saved(path)) => (Some(path.display().to_string()), None),
        Some(FullOutputFile::Failed(error)) => (None, Some(error)),
        None => (None, None),
    };
    Ok(BashRun {
        output: snapshot.content,
        exit_code,
        cancelled,
        truncated: snapshot.truncation.truncated,
        full_output_path,
        full_output_error,
    })
}

fn exec_message(error: ExecError) -> String {
    match error {
        ExecError::WorkingDirectory(cwd) => format!(
            "Working directory does not exist: {}\nCannot execute bash commands.",
            cwd.display()
        ),
        ExecError::InvalidTimeout(message) => message.into(),
        ExecError::Io(error) => error.to_string(),
        ExecError::Aborted => "Command aborted".into(),
        ExecError::TimedOut { .. } => "Command timed out".into(),
    }
}
