//! 三个工具：派出子代理，对派出过的一个说话，停下一个在后台跑的。

use crate::{SEND_TOOL, STOP_TOOL, Shared, TOOL_NAME, input, report};
use ahx_core::{Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolPrompt, async_trait};
use ahx_crew::{Progress, Sent, Step, Stopper, Ticket};
use serde_json::{Value, json};
use std::sync::Arc;

const ABOUT: &str = "\
Start a subagent: a separate agent with its own context that works on one task and returns a final report. It sees only the prompt you write, not this conversation, the files you have read, or the user's messages.

Use it when:
- the work can run on its own while you do something else, or several independent pieces can run at the same time
- answering means reading many files and you only need the conclusion
- you want a second look that is not anchored on your own reasoning; give it the code and the question, not your conclusion

Do it yourself when a few tool calls are enough or you already know where to look. Each subagent spends its own tokens, and you only see its summary.

In the prompt, state the goal, what you already know or ruled out, where to look, what not to touch, and what to report. Copy in any rules it must follow.

- To run several at once, make several calls in the same reply. Do not let two of them edit the same files.
";

const IN_BACKGROUND: &str = "\
- By default it runs in the background: the call returns right away and the report arrives later as a message. Until then you know nothing about its findings. Do not guess them or repeat its work. Continue with other work, or end your turn if there is nothing else to do; never sleep or poll to wait.
- Set run_in_background to false only when you can do nothing useful until the report is in.
";

const ENDING: &str = "\
- The user does not see the report. Tell them what matters.";

pub(crate) struct AgentTool(pub(crate) Arc<Shared>);

#[async_trait]
impl Tool for AgentTool {
    fn definition(&self) -> ToolDefinition {
        let background = self.0.background;
        let middle = if background { IN_BACKGROUND } else { "" };
        ToolDefinition {
            name: TOOL_NAME.into(),
            description: format!("{ABOUT}{middle}{ENDING}"),
            parameters: input::schema(&self.0.roles, &self.0.models, background),
        }
    }

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt {
            snippet: Some("Hand a self-contained task to a subagent with its own context".into()),
            guidelines: Vec::new(),
        }
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let request = input::request(&input, &self.0.roles).map_err(ToolError::Direct)?;
        let ticket = self
            .0
            .crew
            .start(request.order)
            .map_err(ToolError::Direct)?;
        self.0
            .settle(ticket, request.background, report::started, &context)
            .await
    }
}

impl Shared {
    /// 刚跑起来的一个：放到后台并返回 `launched` 写的话，或者等它的报告。
    async fn settle(
        &self,
        ticket: Ticket,
        background: bool,
        launched: fn(&Progress) -> ToolOutput,
        context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        if self.background && background {
            let output = launched(&ticket.progress());
            ticket.deliver(report::notice);
            return Ok(output);
        }
        self.wait(ticket, context).await
    }

    /// 等报告。中断时它跟着停；用户插话时不再等，它转到后台接着跑。
    async fn wait(
        &self,
        mut ticket: Ticket,
        context: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        context.report_progress(report::ongoing(&ticket.progress()));
        loop {
            let step = tokio::select! {
                biased;
                () = context.cancellation_token().cancelled() => {
                    self.crew.stop(ticket.id(), Stopper::User);
                    // 等它收尾，它启动的命令才都停了。
                    ticket.report().await;
                    return Err(ToolError::Direct("cancelled".into()));
                }
                step = ticket.next() => step,
                () = self.crew.interrupted(), if self.background => {
                    let output = report::moved(&ticket.progress());
                    ticket.deliver(report::notice);
                    return Ok(output);
                }
            };
            match step {
                Step::Progress(progress) => context.report_progress(report::ongoing(&progress)),
                Step::Done(done) => return report::handed_back(&done),
            }
        }
    }
}

pub(crate) struct SendTool(pub(crate) Arc<Shared>);

#[async_trait]
impl Tool for SendTool {
    fn definition(&self) -> ToolDefinition {
        let mut properties = json!({
            "agent": {
                "type": "string",
                "description": "The subagent's ID, e.g. 3fa9c1d2."
            },
            "message": {
                "type": "string",
                "description": "What to tell it. It still cannot see this conversation."
            }
        });
        if self.0.background {
            properties["run_in_background"] = input::in_background();
        }
        ToolDefinition {
            name: SEND_TOOL.into(),
            description: "Send a message to a subagent you started earlier. If it is still running, it reads the message before its next step. If it has finished or was stopped, it continues with everything it already knows and reports again. Use it to correct a running task or to follow up on a report; start a new subagent for unrelated work.".into(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["agent", "message"],
                "properties": properties
            }),
        }
    }

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt {
            snippet: Some("Correct a running subagent or follow up with a finished one".into()),
            guidelines: Vec::new(),
        }
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let given = |key: &str| {
            let missing = || ToolError::Direct(format!("{key} is required"));
            input::text(&input, key).ok_or_else(missing)
        };
        let sent = self.0.crew.send(given("agent")?, given("message")?).await;
        match sent.map_err(ToolError::Direct)? {
            Sent::Heard(progress) => Ok(report::heard(&progress)),
            Sent::Resumed(ticket) => {
                let background = input::background(&input);
                self.0
                    .settle(ticket, background, report::resumed, &context)
                    .await
            }
        }
    }
}

pub(crate) struct StopTool(pub(crate) Arc<Shared>);

#[async_trait]
impl Tool for StopTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: STOP_TOOL.into(),
            description: "Stop a subagent that is running in the background, when its work is no longer needed or it was given the wrong task. Returns the last thing it said.".into(),
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["agent"],
                "properties": {
                    "agent": {
                        "type": "string",
                        "description": "The subagent's ID, e.g. 3fa9c1d2."
                    }
                }
            }),
        }
    }

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt {
            snippet: Some("Stop a running subagent".into()),
            guidelines: Vec::new(),
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        let crew = &self.0.crew;
        let id = input::text(&input, "agent").unwrap_or_default();
        // 报告改由这次调用带回，不再另送一条通知。
        let Some(ticket) = crew.claim(id) else {
            let running = crew.list();
            return Err(ToolError::Direct(report::not_running(id, &running)));
        };
        crew.stop(id, Stopper::Parent);
        let report = ticket.report().await;
        report::handed_back(&report)
    }
}
