//! `/goal`：用户写下一个完成条件。模型每次停下来，就接着现在的对话另问一次模型，让它当旁观者
//! 判断条件满足了没有；没满足的话，带着“还差什么”接着跑。
//!
//! 没有工具，模型看不到也改不了目标。目标的每件事都是会话里的一条消息，状态从它们重建，
//! 所以续接和换分支都不用另外存什么。

mod audit;
mod check;
mod command;
mod note;
mod record;
mod state;
mod verdict;
mod wording;

pub use command::Command;
pub use note::{KIND, Spent};
pub use record::record;

use ahx_core::{
    AgentQueue, Boundary, CustomMessage, Entry, History, Plugin, PluginManifest, Receipt,
    ReplyUsage, Stop, Stopping, Tool, Unanswered, new_entry_id, now_unix_ms,
};
use ahx_crew::Crew;
use async_trait::async_trait;
use audit::Outcome as Audited;
use note::{Event, Note};
use state::{Active, Moment, State};
use std::{
    fmt,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};
use tokio::{runtime::Handle, sync::watch, task::AbortHandle};
use verdict::Verdict;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// 连着这么多次说没达成，之间却没有用过工具，就停下来等用户。
const MAX_IDLE: usize = 8;

/// 等后台等满多久，让模型去看一眼：第一次、第二次、第三次。用户再次说话之前不再有第四次。
const CHECK_INS: [Duration; 3] = [
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
    Duration::from_secs(2 * 60 * 60),
];

/// 评估要用到、又不归目标管的事，由宿主告诉它。
pub trait Surroundings: Send + Sync {
    /// 一条回复的费用（美元）；模型没有配价格时为 None。
    fn price(&self, reply: &ReplyUsage) -> Option<f64>;

    /// 一个时刻（Unix 毫秒）的本地时间，例如 "2026-12-24 03:12"。
    fn local_time(&self, unix_ms: u64) -> String;

    /// 在后台跑、结束时会送来结果的。
    fn running(&self) -> Vec<Running>;

    /// 累计等了用户多久。
    fn waited(&self) -> Duration;
}

/// 在后台跑的一样东西。
#[derive(Clone, Debug)]
pub struct Running {
    pub label: String,
    /// 例如 "bash"、"explore subagent"。
    pub kind: String,
    /// 跑了多久；还在排队时为 None。
    pub time: Option<Duration>,
}

/// 用户设下的目标。克隆出来的几份是同一个：一份登记成插件，一份给界面。
#[derive(Clone)]
pub struct Goal(Arc<Shared>);

struct Shared {
    around: Arc<dyn Surroundings>,
    /// 复核的子代理从这里派出。
    crew: Crew,
    /// 主会话的队列。
    queue: OnceLock<AgentQueue>,
    state: Mutex<State>,
    /// 设下了、还没记进会话的。
    proposed: Mutex<Vec<(Receipt, String)>>,
    /// 为评估另发过的请求，还没记进会话的。评估中途放下时先留着，记在下一条里；
    /// 换了分支或会话就不要了，不能算到别的目标上。
    asked: Mutex<Vec<ReplyUsage>>,
    /// 用户每去掉一次目标加一，正在做的评估随之放下。
    removed: watch::Sender<u64>,
    /// 停着的时候，过多久再动：等后台等久了去看一眼，或者请求一直失败时再试。
    alarm: Mutex<Option<AbortHandle>>,
}

/// 目标现在怎么样。
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub condition: String,
    pub spent: Spent,
    /// 最近一次评估说还差什么，或者在等什么；还没评估过时为 None。
    pub missing: Option<String>,
    /// 停下来等用户的原因；一轮因为别的事结束时没有。
    pub paused: Option<String>,
    /// 一轮已经结束，在等后台的事。
    pub waiting: bool,
    /// 请求一直失败，几点自己再试，例如 "03:12"，以及最后的错误。
    pub retry: Option<(String, String)>,
}

impl Status {
    /// 为什么停下、还差什么，每样一句。
    fn known(&self) -> Vec<String> {
        let last = if self.waiting { "Waiting" } else { "Not yet" };
        let retry = self.retry.as_ref();
        let retry = retry.map(|(at, error)| format!("Trying again at {at}: {error}"));
        let known = [("Paused", &self.paused), (last, &self.missing)];
        let known = known.into_iter().filter_map(|(name, reason)| {
            let reason = reason.as_ref()?;
            Some(format!("{name}: {reason}"))
        });
        retry.into_iter().chain(known).collect()
    }

    /// 用时和评估过几次，例如 `2h 14m`、`12 turns`；还没评估过时只有用时。
    pub fn progress(&self) -> Vec<String> {
        let Spent { turns, time, .. } = self.spent;
        let turns = (turns > 0).then(|| wording::counted(turns, "turn"));
        std::iter::once(wording::lasting(time))
            .chain(turns)
            .collect()
    }
}

/// 条件、还差什么和花了多少，各占一行。
impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", self.condition)?;
        for known in self.known() {
            writeln!(f, "{known}")?;
        }
        write!(f, "{}", wording::facts(&self.spent).join(" · "))
    }
}

/// 跑完之后目标怎么样了。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Met,
    /// 没有达成，附带还差什么或者为什么停下。
    Unmet(String),
}

// 宿主接线
impl Goal {
    pub fn new(around: Arc<dyn Surroundings>, crew: Crew) -> Self {
        Self(Arc::new(Shared {
            around,
            crew,
            queue: OnceLock::new(),
            state: Mutex::default(),
            proposed: Mutex::default(),
            asked: Mutex::default(),
            removed: watch::Sender::new(0),
            alarm: Mutex::default(),
        }))
    }

    /// 主会话从哪里收话。只在启动时接一次。
    pub fn report_to(&self, queue: AgentQueue) {
        let _ = self.0.queue.set(queue);
    }

    /// 子代理的一条回复用了多少。它不在主会话的条目里，但也是为目标花的。
    pub fn spend(&self, reply: &ReplyUsage) {
        let price = self.0.around.price(reply);
        self.0.state().spend(reply, price);
    }

    /// 这段对话是从别的会话复制出来的，目标留在那边。
    pub fn leave_behind(&self) {
        self.0.remove(|note| CustomMessage {
            display: false,
            ..note.message(wording::left_behind(&note.condition))
        });
    }
}

// 界面上的操作
impl Goal {
    /// 设下目标，旧的随之作废。和用户的话一起排队，送到了才算数；空闲时由宿主为它起一轮。
    pub fn set(&self, condition: &str) {
        let Some(queue) = self.0.queue.get() else {
            return;
        };
        let mut proposed = self.0.proposed();
        proposed.retain(|(receipt, _)| receipt.waiting());
        // 前一个可能也还排着。
        let replaces = !proposed.is_empty() || self.0.state().goal.is_some();
        let id = new_entry_id(|_| false);
        let said = format!("/goal {condition}");
        let note = Note {
            text: Some(said.clone()),
            ..Note::new(Event::Set, &id, condition, Spent::default())
        };
        let message = note.message(wording::set(condition, replaces));
        proposed.push((queue.steer_as(message, said), condition.into()));
    }

    /// 去掉目标，还在排队的也收回。返回去掉的是什么；本来就没有时为 None。
    pub fn clear(&self) -> Option<String> {
        let queue = self.0.queue.get()?;
        let mut withdrawn = None;
        for (receipt, condition) in self.0.proposed().drain(..) {
            if queue.retract(&receipt) {
                withdrawn = Some(condition);
            }
        }
        let removed = |note: &Note| note.message(wording::cleared(&note.condition));
        let current = self.0.remove(removed);
        withdrawn.or(current)
    }

    /// 目标现在怎么样，写成一条消息：只给界面显示，不写进会话。
    pub fn describe(&self) -> Option<CustomMessage> {
        let status = self.status()?;
        let note = Note {
            reason: status.known().join("\n"),
            ..Note::new(Event::Status, "", &status.condition, status.spent)
        };
        Some(note.message(status.to_string()))
    }

    pub fn status(&self) -> Option<Status> {
        let now = self.0.now();
        let goal = self.0.state().goal.clone()?;
        let retry = goal.stall.as_ref().map(|stall| {
            let at = self.0.around.local_time(stall.until);
            // 只写几点几分。
            let at = at.rsplit(' ').next().unwrap_or_default().to_owned();
            (at, stall.error.clone())
        });
        Some(Status {
            retry,
            spent: goal.spent(now),
            waiting: goal.waiting && !self.0.around.running().is_empty(),
            missing: goal.missing,
            paused: goal.paused,
            condition: goal.condition,
        })
    }

    /// 目标最后怎么样了；打开会话之后没有过目标，或者用户去掉了，为 None。
    pub fn outcome(&self) -> Option<Outcome> {
        let state = self.0.state();
        if let Some(goal) = &state.goal {
            let failed = goal.stall.as_ref().map(|stall| &stall.error);
            let known = failed.into_iter().chain(&goal.paused).chain(&goal.missing);
            let known: Vec<&str> = known.map(String::as_str).collect();
            return Some(Outcome::Unmet(known.join("; ")));
        }
        Some(match state.ended.as_ref()? {
            (Event::Met, _) => Outcome::Met,
            (_, reason) => Outcome::Unmet(reason.clone()),
        })
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("goal poisoned")
    }

    fn proposed(&self) -> MutexGuard<'_, Vec<(Receipt, String)>> {
        self.proposed.lock().expect("goal poisoned")
    }

    fn asked(&self) -> MutexGuard<'_, Vec<ReplyUsage>> {
        self.asked.lock().expect("goal poisoned")
    }

    fn now(&self) -> Moment {
        Moment {
            unix_ms: now_unix_ms(),
            waited: self.around.waited(),
        }
    }

    /// 去掉现在的目标，马上生效；会话里的记录随下一次请求送达，空闲时由宿主先记下来。
    fn remove(&self, record: impl Fn(&Note) -> CustomMessage) -> Option<String> {
        let spent = self.spent();
        let goal = self.state().goal.take()?;
        self.removed.send_modify(|times| *times += 1);
        self.set_alarm(None);
        let mut note = Note::new(Event::Cleared, &goal.id, &goal.condition, spent);
        self.settle_asked(&mut note);
        if let Some(queue) = self.queue.get() {
            queue.leave(record(&note));
        }
        Some(goal.condition)
    }

    /// 到现在为止花了多少。
    fn spent(&self) -> Spent {
        let now = self.now();
        let state = self.state();
        let goal = state.goal.as_ref();
        goal.map(|goal| goal.spent(now)).unwrap_or_default()
    }

    /// 另发过的请求记在这一条里。
    fn settle_asked(&self, note: &mut Note) {
        note.asked = std::mem::take(&mut *self.asked());
        for reply in &note.asked {
            note.spent.add(&reply.usage, self.around.price(reply));
        }
    }

    /// 一轮要结束时该不该评估；停下来等用户的不评。
    fn due(&self) -> Option<Active> {
        let goal = self.state().goal.clone();
        goal.filter(|goal| goal.paused.is_none())
    }

    async fn check(&self, goal: &Active, stop: &Stop<'_>) -> Stopping {
        let show = |event| {
            let doing = Note::new(event, &goal.id, &goal.condition, self.spent());
            stop.show(doing.message(String::new()));
        };
        show(Event::Checking);
        let running = self.around.running();
        let now = self.now();
        let mut spent = goal.spent(now);
        // 正在评的这一次也算。
        spent.turns += 1;
        let [set, now] = [goal.set, now].map(|at| self.around.local_time(at.unix_ms));
        let question = wording::question(&goal.condition, &spent, [&set, &now], &running);
        let count = |reply| self.asked().push(reply);
        let mut verdict = check::ask(stop, question, count).await;

        let mut audit = None;
        if let Ok(met) = &mut verdict
            && met.event == Event::Met
        {
            show(Event::Auditing);
            let (done, findings) =
                audit::run(&self.crew, &goal.condition, &met.reason, stop.entries()).await;
            if done.outcome == Audited::Failed {
                *met = Verdict {
                    event: Event::NotYet,
                    reason: findings,
                };
            }
            audit = Some(done);
        }

        // 问的时候子代理可能又花了一些，复核的也在里面。
        let mut spent = self.spent();
        spent.turns += u64::from(verdict.is_ok());
        let (event, reason, missing) = settled(verdict, goal, &running);
        let mut note = Note {
            reason,
            missing,
            audit,
            ..Note::new(event, &goal.id, &goal.condition, spent)
        };
        self.settle_asked(&mut note);
        let message = note.message(wording::checked(&note));
        match event {
            Event::NotYet => Stopping::Continue(message),
            _ => Stopping::Allow(Some(message)),
        }
    }

    /// 状态变了，看看闹钟还要不要。在等后台，或者请求一直失败停着时上好，不等了就取消。
    fn wind(self: &Arc<Self>) {
        let state = self.state();
        let delay = state.goal.as_ref().and_then(|goal| match &goal.stall {
            Some(stall) => Some(stall.pause),
            None if goal.waiting => CHECK_INS.get(goal.check_ins).copied(),
            None => None,
        });
        drop(state);

        let wound = self.alarm.lock().expect("goal poisoned").is_some();
        match delay {
            Some(delay) if !wound => {
                let shared = Arc::downgrade(self);
                let alarm = async move {
                    tokio::time::sleep(delay).await;
                    if let Some(shared) = shared.upgrade() {
                        shared.check_in(delay);
                        shared.resume();
                    }
                };
                let handle = Handle::try_current();
                self.set_alarm(handle.ok().map(|handle| handle.spawn(alarm).abort_handle()));
            }
            Some(_) => {}
            None => self.set_alarm(None),
        }
    }

    fn set_alarm(&self, alarm: Option<AbortHandle>) {
        let mut current = self.alarm.lock().expect("goal poisoned");
        if let Some(previous) = std::mem::replace(&mut *current, alarm) {
            previous.abort();
        }
    }

    /// 等了这么久还没有结果，让模型去看一眼。
    fn check_in(&self, waited: Duration) {
        let running = self.around.running();
        let now = self.now();
        let state = self.state();
        let goal = state.goal.as_ref().filter(|goal| goal.waiting);
        if let Some(goal) = goal
            && !running.is_empty()
            && let Some(queue) = self.queue.get()
        {
            let spent = goal.spent(now);
            let mut note = Note::new(Event::CheckIn, &goal.id, &goal.condition, spent);
            note.reason = wording::lasting(waited);
            queue.post(note.message(wording::check_in(&goal.condition, waited, &running)));
        }
    }

    /// 停了一阵，再起一轮。
    fn resume(&self) {
        let now = self.now();
        let state = self.state();
        if let Some(goal) = &state.goal
            && let Some(stall) = &goal.stall
            && let Some(queue) = self.queue.get()
        {
            let spent = goal.spent(now);
            let mut note = Note::new(Event::Resumed, &goal.id, &goal.condition, spent);
            note.reason = wording::lasting(stall.pause);
            queue.post(note.message(wording::resumed(&goal.condition, stall)));
        }
    }
}

/// 结论怎么算数：发生了什么、理由，以及停下来等用户时还差什么。
fn settled(
    verdict: Result<Verdict, Unanswered>,
    goal: &Active,
    running: &[Running],
) -> (Event, String, String) {
    let Verdict { event, reason } = match verdict {
        Ok(verdict) => verdict,
        Err(Unanswered { message, costly }) => {
            let event = if costly {
                Event::Paused
            } else {
                Event::Unchecked
            };
            return (event, message, String::new());
        }
    };
    let event = match event {
        // 后台什么都没有，等也等不来。
        Event::Waiting if running.is_empty() => Event::NotYet,
        event => event,
    };
    if event == Event::NotYet && goal.idle_checks() >= MAX_IDLE {
        let idle = format!("{MAX_IDLE} checks in a row without any work");
        return (Event::Paused, idle, reason);
    }
    (event, reason, String::new())
}

#[async_trait]
impl Plugin for Goal {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "goal".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Keeps working until a condition holds".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }

    fn kinds(&self) -> Vec<String> {
        vec![KIND.into()]
    }

    fn load_branch(&self, history: History<'_>) {
        let price = |reply: &ReplyUsage| self.0.around.price(reply);
        let mut state = State::default();
        let mut last = Moment::default();
        for entry in history.iter() {
            last.unix_ms = entry.timestamp_ms;
            state.read(entry, last, price);
        }
        state.settle(last);
        *self.0.state() = state;
        self.0.asked().clear();
        self.0.wind();
    }

    fn on_entry(&self, entry: &Entry) {
        let now = self.0.now();
        let price = |reply: &ReplyUsage| self.0.around.price(reply);
        self.0.state().read(entry, now, price);
        self.0.wind();
    }

    fn on_boundary(&self, _: &Boundary) -> Vec<CustomMessage> {
        let now = self.0.now();
        let mut state = self.0.state();
        state.work(now);
        let reminder = state.goal.as_ref().filter(|goal| !goal.told).map(|goal| {
            let missing = goal.missing.as_deref();
            let spent = goal.spent(now);
            Note::new(Event::Reminder, &goal.id, &goal.condition, spent)
                .message(wording::reminder(&goal.condition, missing))
        });
        drop(state);
        self.0.wind();
        reminder.into_iter().collect()
    }

    async fn before_stop(&self, stop: &Stop<'_>) -> Stopping {
        let mut removed = self.0.removed.subscribe();
        let Some(goal) = self.0.due() else {
            return Stopping::Allow(None);
        };
        tokio::select! {
            biased;
            // 评到一半，用户把目标去掉了。
            _ = removed.changed() => Stopping::Allow(None),
            answer = self.0.check(&goal, stop) => answer,
        }
    }
}

/// 目标的这条消息为评估另发过哪些请求；用量要算进会话的合计。
pub fn asked(message: &CustomMessage) -> Vec<ReplyUsage> {
    Note::read(message).map_or_else(Vec::new, |note| note.asked)
}

/// 会话里的这条消息是用户设下目标：返回当时打的那一行。
pub fn said_by_user(message: &CustomMessage) -> Option<&str> {
    let details = message.details.as_ref()?;
    let text = details["text"].as_str();
    text.filter(|_| message.custom_type == KIND)
}
