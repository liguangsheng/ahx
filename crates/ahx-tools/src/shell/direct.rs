//! 用户直接执行的 shell 命令：复用工具那套进程与截断实现，但不返回工具结果。

use super::{
    BashRun, Shell,
    accumulator::{Decoder, FullOutputFile, OutputAccumulator},
    driver::ExecError,
};
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub(crate) async fn run(
    shell: &Shell,
    cwd: &Path,
    command: &str,
    cancellation: Option<&CancellationToken>,
    on_chunk: &mut (dyn FnMut(&str) + Send),
) -> Result<BashRun, String> {
    let mut run = shell.launch(cwd, command, None)?;
    let mut decoder = Decoder::new();
    let mut on_output = |_: &mut OutputAccumulator, chunk: &[u8]| {
        let text = decoder.decode(chunk, true);
        if !text.is_empty() {
            on_chunk(&text);
        }
    };
    let result = run.wait(cancellation, &mut on_output).await;
    let mut output = run.output;
    output.finish();
    output.close_temp_file();
    let snapshot = output.snapshot(true);

    let (exit_code, cancelled) = match result {
        Ok(code) => (Some(code), false),
        Err(ExecError::Aborted) => (None, true),
        Err(error) => return Err(error.to_string()),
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
