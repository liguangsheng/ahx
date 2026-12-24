//! `/goal`，和输入框上方写着目标的那一行。

use super::*;
use ahx_host::goals::Command;

/// 写着目标的那一行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GoalLine {
    pub(crate) condition: String,
    /// 用时和轮数；请求一直失败停着时，前面写几点再试。
    pub(crate) progress: Vec<String>,
    /// 没有在跑，也没有在等后台的结果或者过一阵再试：等着用户说话。
    pub(crate) paused: bool,
}

impl App {
    /// `/goal`，在输入框里打的，或者启动时带的。
    pub(super) async fn goal_command(&mut self, command: Result<Command, String>) {
        let Some(goal) = self.goal.clone() else {
            return;
        };
        match command {
            Err(error) => self.main.transcript.push(Item::error(error)),
            Ok(Command::Set(condition)) => {
                self.name_after(&condition);
                goal.set(&condition);
                self.main.queued_messages = self.agent_queue.snapshot();
                self.start_queued_turn();
            }
            Ok(Command::Clear) => self.remove_goal().await,
            Ok(Command::Show) => match goal.describe() {
                Some(status) => self.main.show_aside(&status),
                None => self.no_goal(),
            },
        }
        self.poll_goal();
    }

    /// 去掉目标。正在做的这一轮接着做完，做完就停。
    pub(super) async fn remove_goal(&mut self) {
        let removed = self.goal.as_ref().and_then(Goal::clear);
        if removed.is_none() {
            self.no_goal();
            return;
        }
        self.main.queued_messages = self.agent_queue.snapshot();
        self.poll_goal();
        self.settle_notices().await;
    }

    fn no_goal(&mut self) {
        let text = "No goal set. /goal <condition> to set one";
        self.main.transcript.status(text);
    }

    /// 更新写着目标的那一行；有变化时返回 true。
    pub(crate) fn poll_goal(&mut self) -> bool {
        let status = self.goal.as_ref().and_then(Goal::status);
        let line = status.map(|status| {
            let retry = status.retry.as_ref();
            let retry = retry.map(|(at, _)| format!("trying again at {at}"));
            GoalLine {
                // 刚中断过时，后台的结果来了也先留着。
                paused: !self.main.busy && retry.is_none() && (!status.waiting || self.quiet),
                progress: retry.into_iter().chain(status.progress()).collect(),
                condition: status.condition,
            }
        });
        let changed = line != self.goal_line;
        self.goal_line = line;
        changed
    }
}
