//! bash 工具的 schema 与文本，照 Pi 1.9.0 的 `dist/core/tools/bash.js`。

use super::{
    accumulator::{FullOutputFile, OutputAccumulator, Snapshot},
    driver::{self, ExecError},
};
use crate::truncate::{MAX_BYTES, format_size};
use ahx_core::{Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolPrompt, async_trait};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// 同 Pi 的 BASH_UPDATE_THROTTLE_MS。
const UPDATE_THROTTLE: Duration = Duration::from_millis(100);
const TEMP_FILE_PREFIX: &str = "ahx-bash";

pub(super) struct BashTool {
    shell_path: Option<PathBuf>,
    command_prefix: Option<String>,
}

impl BashTool {
    pub(super) fn new(shell_path: Option<PathBuf>, command_prefix: Option<String>) -> Self {
        Self {
            shell_path,
            command_prefix,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashInput {
    command: String,
    #[serde(default)]
    timeout: Option<f64>,
}

fn parse(input: Value) -> Result<BashInput, ToolError> {
    serde_json::from_value(input).map_err(|error| ToolError::InvalidInput(error.to_string()))
}

#[async_trait]
impl Tool for BashTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "bash".into(),
            description: "Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last 2000 lines or 50KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds.".into(),
            parameters: json!({
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": {"type": "string", "description": "Shell command to execute"},
                    "timeout": {"type": "number", "description": "Timeout in seconds (optional, no default timeout)"}
                }
            }),
        }
    }

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt {
            snippet: Some("Execute bash commands (ls, grep, find, etc.)".into()),
            // 照 Pi 原样：ahx 尚未注入 PI_* 变量，这条准则暂时只是文案。
            guidelines: vec![
                "You can inspect PI_* environment variables for current model and session details."
                    .into(),
            ],
        }
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let BashInput { command, timeout } = parse(input)?;
        let shell = driver::resolve_shell(self.shell_path.as_deref()).map_err(ToolError::Direct)?;
        if let Err(error) = driver::validate_timeout(timeout) {
            return Err(start_up_error(error));
        }
        let command = match &self.command_prefix {
            Some(prefix) if !prefix.is_empty() => format!("{prefix}\n{command}"),
            _ => command,
        };

        let mut accumulator = OutputAccumulator::new(TEMP_FILE_PREFIX);
        let mut last_update: Option<Instant> = None;
        context.report_progress(ToolOutput {
            content: String::new(),
            images: Vec::new(),
            details: None,
        });
        let mut on_data = |chunk: &[u8]| {
            accumulator.append(chunk);
            let now = Instant::now();
            let due = last_update.is_none_or(|last| now.duration_since(last) >= UPDATE_THROTTLE);
            if due {
                last_update = Some(now);
                let snapshot = accumulator.snapshot(true);
                let (_, details) = format_output(&snapshot, accumulator.last_line_bytes(), "");
                context.report_progress(ToolOutput {
                    content: snapshot.content,
                    images: Vec::new(),
                    details,
                });
            }
        };
        let result = driver::exec(
            &shell,
            &command,
            &context.working_dir,
            timeout,
            Some(context.cancellation_token()),
            &mut on_data,
        )
        .await;
        drop(on_data);

        accumulator.finish();
        accumulator.close_temp_file();
        let snapshot = accumulator.snapshot(true);
        let last_line_bytes = accumulator.last_line_bytes();
        context.report_progress(ToolOutput {
            content: snapshot.content.clone(),
            images: Vec::new(),
            details: format_output(&snapshot, last_line_bytes, "").1,
        });

        match result {
            Ok(0) => {
                let (text, details) = format_output(&snapshot, last_line_bytes, "(no output)");
                Ok(ToolOutput {
                    content: text,
                    images: Vec::new(),
                    details,
                })
            }
            Ok(code) => {
                let (text, _) = format_output(&snapshot, last_line_bytes, "(no output)");
                Err(ToolError::Direct(append_status(
                    &text,
                    &format!("Command exited with code {code}"),
                )))
            }
            Err(ExecError::Aborted) => {
                let (text, _) = format_output(&snapshot, last_line_bytes, "");
                Err(ToolError::Direct(append_status(&text, "Command aborted")))
            }
            Err(ExecError::TimedOut {
                seconds,
                shell_exit,
            }) => {
                let (text, _) = format_output(&snapshot, last_line_bytes, "");
                let mut status = format!("Command timed out after {} seconds", number(seconds));
                if let Some(exit) = shell_exit {
                    status.push_str(&format!(
                        ". The shell exited with code {} after {} seconds, but background processes it started kept writing output until the timeout.",
                        exit.exit_code,
                        number((exit.after_seconds * 10.0).round() / 10.0)
                    ));
                }
                Err(ToolError::Direct(append_status(&text, &status)))
            }
            Err(error) => Err(start_up_error(error)),
        }
    }
}

/// 命令没跑起来时的报错，同 Pi 的文本。
fn start_up_error(error: ExecError) -> ToolError {
    match error {
        ExecError::WorkingDirectory(cwd) => ToolError::Direct(format!(
            "Working directory does not exist: {}\nCannot execute bash commands.",
            cwd.display()
        )),
        ExecError::InvalidTimeout(message) => ToolError::Direct(message.into()),
        ExecError::Io(error) => ToolError::Direct(error.to_string()),
        ExecError::Aborted => ToolError::Direct("Command aborted".into()),
        ExecError::TimedOut { .. } => ToolError::Direct("Command timed out".into()),
    }
}

fn append_status(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_owned()
    } else {
        format!("{text}\n\n{status}")
    }
}

/// JS 数字转字符串：0.2 保持 "0.2"，5 输出 "5"。
fn number(value: f64) -> String {
    format!("{value}")
}

fn format_output(
    snapshot: &Snapshot,
    last_line_bytes: usize,
    empty_text: &str,
) -> (String, Option<Value>) {
    let truncation = &snapshot.truncation;
    let mut text = if snapshot.content.is_empty() {
        empty_text.to_owned()
    } else {
        snapshot.content.clone()
    };
    if !truncation.truncated {
        return (text, None);
    }

    let full = match &snapshot.full_output_file {
        Some(FullOutputFile::Saved(path)) => format!("Full output: {}", path.display()),
        Some(FullOutputFile::Failed(error)) => format!("Could not save the full output: {error}"),
        None => "Full output: (unavailable)".to_owned(),
    };
    let start_line = truncation.total_lines - truncation.output_lines + 1;
    let end_line = truncation.total_lines;
    if truncation.last_line_partial {
        text.push_str(&format!(
            "\n\n[Showing last {} of line {} (line is {}). {}]",
            format_size(truncation.output_bytes),
            start_line,
            format_size(last_line_bytes),
            full
        ));
    } else if truncation.truncated_by == Some("lines") {
        text.push_str(&format!(
            "\n\n[Showing lines {start_line}-{end_line} of {}. {full}]",
            truncation.total_lines
        ));
    } else {
        text.push_str(&format!(
            "\n\n[Showing lines {start_line}-{end_line} of {} ({} limit). {full}]",
            truncation.total_lines,
            format_size(MAX_BYTES)
        ));
    }

    let mut details = json!({"truncation": truncation});
    match &snapshot.full_output_file {
        Some(FullOutputFile::Saved(path)) => {
            details["fullOutputPath"] = json!(path.display().to_string());
        }
        Some(FullOutputFile::Failed(error)) => {
            details["fullOutputError"] = json!(error);
        }
        None => {}
    }
    (text, Some(details))
}
