//! 一个子代理从排队到交报告。

use crate::{Call, Crew, Ending, Hired, Reply, Report, Stopper, admit, ticket::State};
use ahx_core::{Agent, AgentEvent, CancellationToken, Message, TurnEndReason};
use std::{path::PathBuf, sync::Arc, time::Instant};
use tokio::sync::{oneshot, watch};

/// 要做的事。
pub(crate) struct Work {
    /// 派活的一方说的话；用户直接说的已经放进它的队列，这里没有。
    pub(crate) message: Option<String>,
    pub(crate) state: watch::Sender<State>,
    /// 轮到它时收到一次。
    pub(crate) turn: oneshot::Receiver<()>,
    pub(crate) cancel: CancellationToken,
}

pub(crate) async fn run(crew: Crew, hired: Hired, work: Work) {
    let id = work.state.borrow().progress.id.clone();
    // 另起一个任务跑：它崩溃了，报告也还交得出去。
    let work = tokio::spawn(carry_out(crew.clone(), hired.agent, work));
    let (ending, text) = work.await.unwrap_or_else(|_| {
        let crashed = Ending::Failed("the subagent crashed".into());
        (crashed, String::new())
    });
    crew.finish(&id, ending, text, hired.transcript);
}

/// 返回怎么结束的，以及最后说的话。
async fn carry_out(crew: Crew, mut agent: Agent, work: Work) -> (Ending, String) {
    let Work {
        message,
        state,
        turn,
        cancel,
    } = work;
    let id = state.borrow().progress.id.clone();
    let go = tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        turn = turn => turn.is_ok(),
    };
    if !go {
        return (crew.stopped(&id), String::new());
    }

    let started = Instant::now();
    state.send_modify(|state| state.progress.started = Some(started));
    let mut said = String::new();
    let mut observe = |event| {
        if let Ok(recruiter) = crew.recruiter() {
            recruiter.heard(&id, &event);
        }
        observe(&crew, &state, &mut said, event);
    };
    let first = match message {
        Some(message) => Some(agent.run_turn(&message, cancel.clone(), &mut observe).await),
        None => agent.run_queued(cancel.clone(), &mut observe).await,
    };
    // 队列里有话却没跑，是刚好停下了。
    let Some(mut result) = first else {
        return (crew.stopped(&id), String::new());
    };
    // 说完最后一句之后又有话送来，接着做。
    while !crew.close(&id, &result.end_reason) {
        match agent.run_queued(cancel.clone(), &mut observe).await {
            Some(more) => result = more,
            None => break,
        }
    }

    let ending = match &result.end_reason {
        TurnEndReason::Completed => Ending::Completed,
        TurnEndReason::Length => Ending::Truncated,
        TurnEndReason::ToolRoundLimit => Ending::RoundLimit,
        TurnEndReason::Error { message } => Ending::Failed(message.clone()),
        TurnEndReason::Interrupted => crew.stopped(&id),
    };
    if let Ok(recruiter) = crew.recruiter() {
        recruiter.closed(&id, &mut agent, &result, &ending, started.elapsed());
    }
    if ending == Ending::Completed {
        return (ending, result.response);
    }
    // 没做完时最后一条回复常常是空的，取它前面说过的。
    let last = Some(result.response).filter(|text| !text.trim().is_empty());
    (ending, last.unwrap_or(said))
}

fn observe(crew: &Crew, state: &watch::Sender<State>, said: &mut String, event: AgentEvent) {
    match event {
        AgentEvent::ToolCallStarted {
            name, arguments, ..
        } => state.send_modify(|state| {
            state.progress.tools += 1;
            state.progress.doing = Some(Arc::new(Call { name, arguments }));
        }),
        AgentEvent::ContextUsageChanged { context_usage } => state.send_modify(|state| {
            state.progress.tokens = context_usage.used_tokens;
        }),
        AgentEvent::MessageAdded {
            message: Message::Assistant(reply),
        } => {
            let text = reply.text();
            if !text.trim().is_empty() {
                *said = text;
            }
            crew.count(Reply {
                provider: reply.provider,
                model: reply.model,
                usage: reply.usage,
            });
        }
        _ => {}
    }
}

impl Crew {
    fn count(&self, reply: Reply) {
        self.0.replies.lock().expect("crew poisoned").push(reply);
    }

    /// 不再收话，准备交报告；还有没读的话时返回 false，出错的也再试一次。
    fn close(&self, id: &str, reason: &TurnEndReason) -> bool {
        let mut members = self.members();
        let Some(member) = members.iter_mut().find(|member| member.id == id) else {
            return true;
        };
        let more = *reason != TurnEndReason::Interrupted && member.queue.has_items();
        member.closing = !more;
        member.closing
    }

    /// 停下了，看是谁让停的。
    fn stopped(&self, id: &str) -> Ending {
        let members = self.members();
        let member = members.iter().find(|member| member.id == id);
        let by = member.and_then(|member| member.stopped_by);
        Ending::Stopped(by.unwrap_or(Stopper::Leaving))
    }

    /// 交报告，并从名单里去掉。
    fn finish(&self, id: &str, ending: Ending, text: String, transcript: Option<PathBuf>) {
        let mut members = self.members();
        let Some(at) = members.iter().position(|member| member.id == id) else {
            return;
        };
        let member = members.remove(at);
        admit(&mut members);
        let told = member.told.into_iter();
        let report = Arc::new(Report {
            transcript,
            told: told
                .filter(|told| !told.receipt.waiting())
                .map(|told| told.text)
                .collect(),
            ..member.state.borrow().progress.report(ending, text)
        });
        if let Some(notice) = member.notice {
            self.deliver(&report, notice);
        }
        member
            .state
            .send_modify(|state| state.report = Some(report));
    }
}
