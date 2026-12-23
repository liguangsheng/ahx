//! 派出去的子代理的凭据。

use crate::{Crew, Ending, Notice, Progress, Report};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

/// 一个子代理的现状，结束时带上报告。
pub(crate) struct State {
    pub(crate) progress: Progress,
    pub(crate) report: Option<Arc<Report>>,
    /// 派活的一方在等这份报告。只有用户直接对它说过话、让已经结束的它接着做时，没有人在等。
    pub(crate) expected: bool,
}

/// 派出去的一个子代理：自己等它的报告，或者交代报告直接送给派活的一方。
/// 两样都不做就丢掉时，报告没人要。
pub struct Ticket {
    crew: Crew,
    id: String,
    state: watch::Receiver<State>,
}

/// 等的时候发生的事。
pub enum Step {
    Progress(Progress),
    Done(Arc<Report>),
}

impl Ticket {
    pub(crate) fn new(crew: Crew, id: String, state: watch::Receiver<State>) -> Self {
        Self { crew, id, state }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn progress(&self) -> Progress {
        self.state.borrow().progress.clone()
    }

    /// 等到有进展，或者结束。
    pub async fn next(&mut self) -> Step {
        let ongoing = self.state.borrow().report.is_none();
        let gone = ongoing && self.state.changed().await.is_err();
        let state = self.state.borrow();
        match &state.report {
            Some(report) => Step::Done(Arc::clone(report)),
            // 交报告之前就没了，只会是程序正在退出。
            None if gone => Step::Done(Arc::new(state.progress.lost())),
            None => Step::Progress(state.progress.clone()),
        }
    }

    /// 等到结束。
    pub async fn report(mut self) -> Arc<Report> {
        loop {
            if let Step::Done(report) = self.next().await {
                return report;
            }
        }
    }

    /// 不等了：有了报告就写成通知送给派活的一方，已经有了的马上送。
    pub fn deliver(self, notice: Notice) {
        // 交报告时也要拿这把锁，所以不会漏掉，也不会送两次。
        let mut members = self.crew.members();
        match members.iter_mut().find(|member| member.id == self.id) {
            Some(member) => member.deliver(Some(notice)),
            None => {
                let state = self.state.borrow();
                if let Some(report) = &state.report {
                    self.crew.deliver(report, notice, state.expected);
                }
            }
        }
    }
}

impl Progress {
    pub(crate) fn new(id: String, role: String, label: String, model: Option<String>) -> Self {
        Self {
            id,
            role,
            label,
            model,
            background: false,
            stopping: false,
            started: None,
            tools: 0,
            tokens: 0,
            doing: None,
        }
    }

    /// 到现在为止的情况写成报告。
    pub(crate) fn report(&self, ending: Ending, text: String) -> Report {
        Report {
            id: self.id.clone(),
            role: self.role.clone(),
            label: self.label.clone(),
            model: self.model.clone(),
            ending,
            text,
            tools: self.tools,
            tokens: self.tokens,
            took: self
                .started
                .map_or(Duration::ZERO, |started| started.elapsed()),
            transcript: None,
            told: Vec::new(),
        }
    }

    fn lost(&self) -> Report {
        self.report(
            Ending::Failed("the subagent was lost".into()),
            String::new(),
        )
    }
}
