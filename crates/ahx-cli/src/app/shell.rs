//! `!命令` 和 `!!命令`：用与 bash 工具相同的 shell、前缀和截断规则直接执行。

use super::{events::truncation_note, *};
use crate::transcript::{ShellRun, ShellStatus};

enum ShellEvent {
    Chunk(String),
    Done(Result<ahx_shell::BashRun, String>),
}

pub(super) struct Running {
    command: String,
    excluded: bool,
    task: JoinHandle<()>,
    cancel: CancellationToken,
    events: mpsc::UnboundedReceiver<ShellEvent>,
}

impl Running {
    pub(super) async fn finish(self) {
        let _ = self.task.await;
    }
}

impl App {
    pub(crate) fn execute_shell(&mut self, command: String, excluded: bool) {
        if self.shell.is_some() {
            self.transcript.push(Item::warning(
                "A bash command is already running. Press Esc to cancel it first.",
            ));
            return;
        }
        self.transcript
            .push(Item::Shell(ShellRun::new(command.clone(), excluded)));
        let cancel = CancellationToken::new();
        let (sender, events) = mpsc::unbounded_channel();
        let shell_path = self.shell_path.clone();
        let prefix = self.shell_command_prefix.clone();
        let workspace = self.workspace.clone();
        let (script, stop) = (command.clone(), cancel.clone());
        let task = tokio::spawn(async move {
            let chunks = sender.clone();
            let mut on_chunk = |chunk: &str| {
                let _ = chunks.send(ShellEvent::Chunk(chunk.to_owned()));
            };
            let result = ahx_shell::execute_bash(
                shell_path.as_deref(),
                prefix.as_deref(),
                &workspace,
                &script,
                Some(&stop),
                &mut on_chunk,
            )
            .await;
            let _ = sender.send(ShellEvent::Done(result));
        });
        self.shell = Some(Running {
            command,
            excluded,
            task,
            cancel,
            events,
        });
    }

    pub(crate) fn shell_running(&self) -> bool {
        self.shell.is_some()
    }

    pub(crate) fn cancel_shell(&mut self) {
        if let Some(shell) = &self.shell {
            shell.cancel.cancel();
        }
    }

    /// 取走本轮到达的输出；命令结束时落成一条会话消息。返回是否需要重画。
    pub(crate) async fn poll_shell(&mut self) -> bool {
        let Some(shell) = &mut self.shell else {
            return false;
        };
        let mut output = String::new();
        let result = loop {
            match shell.events.try_recv() {
                Ok(ShellEvent::Chunk(chunk)) => output.push_str(&chunk),
                Ok(ShellEvent::Done(result)) => break Some(result),
                Err(mpsc::error::TryRecvError::Empty) => break None,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    break Some(Err("shell 任务异常退出".into()));
                }
            }
        };
        let changed = !output.is_empty() || result.is_some();
        if !output.is_empty() {
            self.transcript.update_shell(|run| run.append(&output));
        }
        if let Some(result) = result
            && let Some(shell) = self.shell.take()
        {
            self.finish_shell(shell.command, shell.excluded, result)
                .await;
        }
        changed
    }

    async fn finish_shell(
        &mut self,
        command: String,
        excluded: bool,
        result: Result<ahx_shell::BashRun, String>,
    ) {
        self.git.invalidate();
        let run = match result {
            Ok(run) => run,
            Err(error) => {
                self.transcript
                    .update_shell(|run| run.status = ShellStatus::Finished(None));
                self.transcript
                    .push(Item::error(format!("Bash command failed: {error}")));
                return;
            }
        };
        self.transcript.update_shell(|block| {
            block.output = run.output.clone();
            block.status = if run.cancelled {
                ShellStatus::Cancelled
            } else {
                ShellStatus::Finished(run.exit_code)
            };
            block.truncated = run.truncated.then(|| {
                truncation_note(
                    run.full_output_path.as_deref(),
                    run.full_output_error.as_deref(),
                )
            });
        });
        let message = BashExecutionMessage {
            command,
            output: run.output,
            exit_code: run.exit_code,
            cancelled: run.cancelled,
            truncated: run.truncated,
            full_output_path: run.full_output_path,
            full_output_error: run.full_output_error,
            exclude_from_context: excluded,
        };
        self.pending_bash.push(message);
        self.flush_pending_bash().await;
    }

    /// 忙时执行的命令等整轮结束后再写进会话，避免打断工具调用与结果的对位。
    pub(crate) async fn flush_pending_bash(&mut self) {
        if self.busy || self.pending_bash.is_empty() {
            return;
        }
        let mut agent = self.agent.lock().await;
        for message in self.pending_bash.drain(..) {
            agent.record_message(Message::BashExecution(message));
        }
    }
}
