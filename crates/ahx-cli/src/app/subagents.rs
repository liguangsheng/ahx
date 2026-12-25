//! 后台的名单，里面是子代理和命令；`/stop`，以及换会话时停下哪些。
//! 子代理的用量计入合计。

use super::*;
use crate::{
    text::plain,
    transcript::{Env, Fold, ToolCall},
};
use ahx_host::{
    crew::{Call, Ending, Progress, Report, Stopper},
    jobs::{self, Job, Past},
};

/// 名单里的一个：在跑的、排队的，或者做完了、主会话还没读到结果的。
#[derive(Clone, Debug)]
pub(crate) struct Member {
    pub(crate) kind: MemberKind,
    pub(crate) id: String,
    /// 子代理的角色；命令写 `$`。
    pub(crate) role: String,
    pub(crate) label: String,
    /// 用的模型和主会话不同时才写。
    pub(crate) model: Option<String>,
    pub(crate) state: MemberState,
    pub(crate) tools: usize,
    pub(crate) tokens: u64,
    /// 最近一次工具调用，写成一行字；命令是输出的最后一行。
    pub(crate) doing: Option<String>,
    /// `doing` 写的是哪一次，变了才重写。
    pub(crate) call: Option<Arc<Call>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemberKind {
    Subagent,
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemberState {
    /// 同时跑的已经够多，排着队。
    Waiting,
    /// 跑了几秒。
    Running(u64),
    Stopping,
    /// 结束了，怎么结束的。
    Ended(&'static str),
}

impl PartialEq for Member {
    fn eq(&self, other: &Self) -> bool {
        let key = |member: &Self| (member.state, member.tools, member.tokens);
        self.id == other.id && key(self) == key(other) && self.doing == other.doing
    }
}

impl Member {
    pub(crate) fn running(&self) -> bool {
        !matches!(self.state, MemberState::Ended(_))
    }

    fn of_running(progress: Progress) -> Self {
        Self {
            kind: MemberKind::Subagent,
            state: match progress.started {
                _ if progress.stopping => MemberState::Stopping,
                Some(started) => MemberState::Running(started.elapsed().as_secs()),
                None => MemberState::Waiting,
            },
            id: progress.id,
            role: progress.role,
            label: progress.label,
            model: progress.model,
            tools: progress.tools,
            tokens: progress.tokens,
            doing: None,
            call: progress.doing,
        }
    }

    fn of_ended(report: &Report) -> Self {
        Self {
            kind: MemberKind::Subagent,
            id: report.id.clone(),
            role: report.role.clone(),
            label: report.label.clone(),
            model: report.model.clone(),
            state: MemberState::Ended(match report.ending {
                Ending::Completed => "finished",
                Ending::Truncated | Ending::RoundLimit => "incomplete",
                Ending::Failed(_) => "failed",
                Ending::Stopped(_) => "stopped",
            }),
            tools: report.tools,
            tokens: report.tokens,
            doing: None,
            call: None,
        }
    }

    fn of_command(id: String, label: String, state: MemberState) -> Self {
        Self {
            kind: MemberKind::Command,
            id,
            role: "$".into(),
            label,
            model: None,
            state,
            tools: 0,
            tokens: 0,
            doing: None,
            call: None,
        }
    }

    fn of_running_command(job: Job) -> Self {
        let state = if job.stopping {
            MemberState::Stopping
        } else {
            MemberState::Running(job.started.elapsed().as_secs())
        };
        // 只有颜色之类的控制字符时，看上去也是空的。
        let last = plain(&job.last_line);
        Self {
            doing: (!last.trim().is_empty()).then_some(last),
            ..Self::of_command(job.id, job.label, state)
        }
    }

    fn of_ended_command(past: &Past) -> Self {
        let state = MemberState::Ended(match past.ending {
            Some(jobs::Ending::Exited(0)) => "finished",
            None | Some(jobs::Ending::Stopped(_)) => "stopped",
            _ => "failed",
        });
        Self::of_command(past.id.clone(), past.label.clone(), state)
    }
}

/// 在后台跑的各有几个，正在收尾的不算。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Headcount {
    pub(super) subagents: usize,
    pub(super) commands: usize,
}

impl Headcount {
    /// 例如 `2 subagents, 1 command`；一个都没有时为 None。
    fn counted(self) -> Option<String> {
        let counted = |count: usize, unit: &str| {
            let plural = if count == 1 { "" } else { "s" };
            (count > 0).then(|| format!("{count} {unit}{plural}"))
        };
        let subagents = counted(self.subagents, "subagent");
        let commands = counted(self.commands, "command");
        let counted: Vec<String> = subagents.into_iter().chain(commands).collect();
        (!counted.is_empty()).then(|| counted.join(", "))
    }
}

impl App {
    pub(crate) fn set_subagents(&mut self, subagents: Subagents) {
        self.subagents = Some(subagents);
    }

    /// 看一遍它们的情况，接上正在看的那个。返回是否需要重画。
    pub(crate) async fn poll_subagents(&mut self) -> bool {
        let Some(subagents) = &self.subagents else {
            return false;
        };
        // 新用掉的计入合计。
        let replies = subagents.take_replies();
        for reply in &replies {
            self.add_usage(reply);
        }
        let sent = self.reap_words().await;
        let seen = self.poll_visit() || self.poll_view();
        self.poll_roster() || seen || sent || !replies.is_empty()
    }

    /// 更新名单。原来就在的留在原处，新来的接在后面；正在看的那个，结束了也留着。
    pub(super) fn poll_roster(&mut self) -> bool {
        let Some(subagents) = &self.subagents else {
            return false;
        };
        let running = subagents.list().into_iter().map(Member::of_running);
        let commands = self.jobs.list().into_iter().map(Member::of_running_command);
        let mut roster: Vec<Member> = running.chain(commands).collect();
        for report in subagents.reported() {
            // 用户自己停掉的不必再告诉他；上一份报告还没读到、又接着跑起来的，看现在这一次。
            let known = report.ending == Ending::Stopped(Stopper::User)
                || roster.iter().any(|member| member.id == report.id);
            if !known {
                roster.push(Member::of_ended(&report));
            }
        }
        let reported = self.jobs.reported().into_iter();
        let reported =
            reported.filter(|report| report.ending != jobs::Ending::Stopped(jobs::Stopper::User));
        roster.extend(reported.map(|report| Member::of_ended_command(&Past::from(&*report))));
        if let Some(Visit { id, .. }) = &self.visit
            && !roster.iter().any(|member| member.id == *id)
        {
            let mut known = self.roster.iter();
            let known = known.find(|member| member.id == *id).cloned();
            let ended = known.filter(|member| !member.running());
            roster.extend(ended.or_else(|| Some(Member::of_ended(&subagents.past(id)?))));
        }
        if let Some(JobView { id, past, .. }) = &self.viewed
            && !roster.iter().any(|member| member.id == *id)
        {
            // 刚才去看它的时候还在跑。
            let just_now = || Some(Past::from(&self.jobs.past(id)?));
            let past = past.clone().or_else(just_now);
            roster.extend(past.as_ref().map(Member::of_ended_command));
        }
        let place = |id: &str| {
            let mut known = self.roster.iter();
            known.position(|member| member.id == id)
        };
        roster.sort_by_key(|member| place(&member.id).unwrap_or(usize::MAX));

        for member in &mut roster {
            let Some(call) = &member.call else {
                continue;
            };
            // 参数可能很长，还是那次调用就沿用写好的。
            let mut known = self.roster.iter();
            let known = known.find(|known| {
                let same = |known: &Arc<Call>| Arc::ptr_eq(known, call);
                known.id == member.id && known.call.as_ref().is_some_and(same)
            });
            member.doing = match known {
                Some(known) => known.doing.clone(),
                None => Some(self.brief(call)),
            };
        }
        let changed = roster != self.roster;
        self.roster = roster;
        changed
    }

    fn brief(&self, call: &Call) -> String {
        let env = Env {
            theme: &self.theme,
            width: 0,
            fold: Fold::Usual,
            hide_thinking: true,
            workspace: &self.workspace,
            home: self.home.as_deref(),
        };
        ToolCall::new(call.name.clone(), call.arguments.clone()).brief(&env)
    }

    /// 主会话换到了别的会话：之后派出的写在新会话旁边，还没计入的用量属于原来那个。
    pub(super) fn move_subagents(&mut self) {
        self.forget_visits();
        if let Some(subagents) = &self.subagents {
            subagents.take_replies();
            subagents.follow(&self.log);
        }
    }

    pub(super) fn running(&self) -> Headcount {
        let jobs = self.jobs.list();
        Headcount {
            subagents: self.subagents.as_ref().map_or(0, Subagents::running),
            commands: jobs.iter().filter(|job| !job.stopping).count(),
        }
    }

    /// 换会话或分支时跟着停了几个，接在操作结果后面；`before` 是换之前在跑的。
    pub(super) fn stopped_since(&self, before: Headcount) -> String {
        let now = self.running();
        let stopped = Headcount {
            subagents: before.subagents.saturating_sub(now.subagents),
            commands: before.commands.saturating_sub(now.commands),
        };
        let stopped = stopped.counted();
        stopped.map_or_else(String::new, |stopped| format!(" · stopped {stopped}"))
    }

    /// `/stop`：在一个子代理或者命令里时只停它，在主会话时后台的全部停下。
    pub(super) async fn stop_command(&mut self) {
        if self.stop_viewed() {
            return;
        }
        if let Some(visit) = &self.visit {
            let id = visit.id.clone();
            if !self.stop_subagent(&id).await {
                self.here_mut().transcript.status("Not running");
            }
            return;
        }
        let Some(running) = self.running().counted() else {
            let text = "Nothing is running in the background";
            self.main.transcript.status(text);
            return;
        };
        let subagents = self.subagents.iter();
        let ids: Vec<String> = subagents
            .flat_map(Subagents::list)
            .map(|member| member.id)
            .collect();
        for id in ids {
            self.stop_subagent(&id).await;
        }
        for job in self.jobs.list() {
            self.jobs.stop(&job.id, jobs::Stopper::User);
        }
        self.main.transcript.status(format!("Stopped {running}"));
    }

    /// 停下名单里的一个。
    pub(super) async fn stop_member(&mut self, id: &str) {
        let mut roster = self.roster.iter();
        match roster
            .find(|member| member.id == id)
            .map(|member| member.kind)
        {
            Some(MemberKind::Subagent) => {
                self.stop_subagent(id).await;
            }
            Some(MemberKind::Command) => {
                self.jobs.stop(id, jobs::Stopper::User);
            }
            None => {}
        }
    }
}
