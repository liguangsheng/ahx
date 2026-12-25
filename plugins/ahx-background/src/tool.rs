//! 两个工具：在后台启动一条命令，停下一条。

use crate::{STOP_TOOL, Shared, TOOL_NAME, report};
use ahx_core::{Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolPrompt, async_trait};
use ahx_tools::jobs::{Stopper, label_of};
use serde_json::{Value, json};
use std::sync::Arc;

const ABOUT: &str = "\
Run a bash command in the background. The call returns right away; when the command exits, its exit code and the end of its output arrive as a message.

Use it instead of bash when the command takes more than about a minute, or never exits by itself: test suites, builds, dev servers, watchers.

- Until that message arrives you do not know how it went. Continue with work that does not depend on the result, or end your turn if there is nothing else to do: you will be called again when it exits. Never sleep or poll to wait.
- Do not change files it is still reading, such as the sources of a running build.
- Its output so far is in the file named in the result. Read that only when you need something from a command that keeps running, such as the address of a dev server.
- Do not add & or nohup. It is stopped when ahx exits.";

pub(crate) struct StartTool(pub(crate) Arc<Shared>);

#[async_trait]
impl Tool for StartTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: TOOL_NAME.into(),
            description: ABOUT.into(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["command", "description"],
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Shell command to execute"
                    },
                    "description": {
                        "type": "string",
                        "description": "A 3-5 word name for the command, shown to the user."
                    },
                    "timeout": {
                        "type": "number",
                        "description": "Stop it after this many seconds (optional, no limit by default). Leave it out for a server or watcher that should keep running."
                    }
                }
            }),
        }
    }

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt {
            snippet: Some("Run a long shell command in the background".into()),
            guidelines: vec![format!(
                "Use {TOOL_NAME} instead of bash for commands that take more than about a minute, such as test suites, builds and dev servers"
            )],
        }
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let command = input["command"].as_str().unwrap_or_default();
        if command.trim().is_empty() {
            return Err(ToolError::Direct("command is required".into()));
        }
        let label = match text(&input, "description") {
            Some(label) => label.replace('\n', " "),
            None => label_of(command),
        };
        let (shell, root) = (&self.0.shell, &context.working_dir);
        let permit = shell.permit(command, &context).await?;
        let timeout = seconds(&input["timeout"]);
        let job = self.0.jobs.start(shell, root, command, label, timeout);
        let started = job.map(|job| report::started(&job));
        permit.remark(started.map_err(ToolError::Direct))
    }
}

pub(crate) struct StopTool(pub(crate) Arc<Shared>);

#[async_trait]
impl Tool for StopTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: STOP_TOOL.into(),
            description: "Stop a command that is running in the background, when it is no longer needed or has hung. Returns the end of its output.".into(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["id"],
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The command's ID, e.g. 3fa9c1d2."
                    }
                }
            }),
        }
    }

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt {
            snippet: Some("Stop a background command".into()),
            guidelines: Vec::new(),
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        let jobs = &self.0.jobs;
        let id = text(&input, "id").unwrap_or_default();
        match jobs.take(id, Stopper::Model).await {
            Some(report) => Ok(report::stopped(&report)),
            None => Err(ToolError::Direct(report::not_running(id, &jobs.list()))),
        }
    }
}

/// 去掉首尾空白；没写或者只有空白时为 None。
fn text<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    let text = input[key].as_str()?.trim();
    (!text.is_empty()).then_some(text)
}

/// 有的模型把数字写成字符串，或者不限时写成 0。
fn seconds(value: &Value) -> Option<f64> {
    let written = || value.as_str()?.trim().parse().ok();
    value
        .as_f64()
        .or_else(written)
        .filter(|seconds| *seconds != 0.0)
}
