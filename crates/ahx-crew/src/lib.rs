//! 会话里的子代理：启动、排队、看进度、说话、停下、取报告。
//!
//! 子代理就是同一个进程里的另一个 [`Agent`]，有自己的上下文。宿主建一个 [`Crew`]，一份交给派活的插件，
//! 一份交给界面。它用什么模型、工具和提示词由宿主的 [`Recruiter`] 决定，派给谁、怎么措辞由插件决定。

mod run;
mod spoken;
mod ticket;

pub use spoken::Spoken;
pub use ticket::{Step, Ticket};

use ahx_core::{
    Agent, AgentEvent, AgentQueue, AssistantMessage, CancellationToken, CustomMessage, Receipt,
    ThinkingLevel, TurnResult, Usage, new_entry_id,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};
use ticket::State;
use tokio::sync::{oneshot, watch};

/// 同时最多跑几个，多的排队。再多容易碰到服务端的并发上限。
const SLOTS: usize = 8;

/// 退出时等它们收尾的时间。
const FAREWELL: Duration = Duration::from_secs(5);

/// 派一个子代理要说清的事。
#[derive(Clone, Debug)]
pub struct Order {
    /// 任务名，三五个词，给用户看。
    pub label: String,
    /// 角色名，例如 "explore"。
    pub role: String,
    /// 角色的要求，接在基础提示词后面。
    pub instructions: String,
    pub tools: Tools,
    /// 用哪个模型；没写时同派活的一方。
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    /// 完整的任务，子代理只知道这些。
    pub task: String,
}

/// 派活的一方开着的工具里，子代理能用哪些。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tools {
    All,
    Except(Vec<String>),
    Only(Vec<String>),
}

/// 造子代理的一方，由宿主实现。
pub trait Recruiter: Send + Sync {
    /// 造一个新的，编号是 `id`。错误说明会交给模型看。
    fn hire(&self, id: &str, order: &Order) -> Result<Hired, String>;

    /// 把以前派出、已经结束的一个找回来，接着它的会话记录往下。
    fn recall(&self, id: &str) -> Result<Hired, String>;

    /// 它跑的时候发生的每件事，宿主可以转给正在看它的人。
    fn heard(&self, id: &str, event: &AgentEvent);

    /// 它跑完一次，在自己的会话记录末尾记下结局。
    fn closed(
        &self,
        id: &str,
        agent: &mut Agent,
        result: &TurnResult,
        ending: &Ending,
        took: Duration,
    );

    /// 以前派出的一个最后怎么样了，从它的会话记录里读；没有记录时为 None。
    fn past(&self, id: &str) -> Option<Report>;
}

/// 准备好、还没开始跑的子代理。
pub struct Hired {
    pub agent: Agent,
    /// 用的模型和派活的一方不同时，写给用户看的名字。
    pub model: Option<String>,
    /// 完整的过程写在哪个文件；不写文件时为 None。
    pub transcript: Option<PathBuf>,
}

/// 一个子代理现在怎么样。
#[derive(Clone, Debug)]
pub struct Progress {
    pub id: String,
    pub role: String,
    pub label: String,
    /// 见 [`Hired::model`]。
    pub model: Option<String>,
    /// 没有人在等它，报告会作为通知送达。
    pub background: bool,
    /// 已经让它停了，正在收尾。
    pub stopping: bool,
    /// 什么时候开始跑的；还在排队时为 None。
    pub started: Option<Instant>,
    /// 调用过几次工具。
    pub tools: usize,
    /// 它自己的上下文占了多少。
    pub tokens: u64,
    /// 最近一次工具调用。
    pub doing: Option<Arc<Call>>,
}

/// 一次工具调用。
#[derive(Debug)]
pub struct Call {
    pub name: String,
    pub arguments: Value,
}

/// 对子代理说的一句话。
#[derive(Clone, Debug)]
pub enum Words {
    /// 派活的一方说的。
    Parent(String),
    /// 用户直接对它说的：原话，和写明了来历、给它看的写法。
    User {
        text: String,
        message: CustomMessage,
    },
}

impl From<&str> for Words {
    fn from(text: &str) -> Self {
        Self::Parent(text.into())
    }
}

/// 子代理结束时交回来的东西。
#[derive(Clone, Debug)]
pub struct Report {
    pub id: String,
    pub role: String,
    pub label: String,
    pub model: Option<String>,
    pub ending: Ending,
    /// 要交回去的话，见 [`Spoken`]；没说过时为空。
    pub text: String,
    pub tools: usize,
    pub tokens: u64,
    pub took: Duration,
    pub transcript: Option<PathBuf>,
    /// 这一次里用户直接对它说过的话，它没来得及读的不算。
    pub told: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    Completed,
    /// 最后一条回复太长，被截断了。
    Truncated,
    /// 到了工具轮数上限，没做完。
    RoundLimit,
    Failed(String),
    Stopped(Stopper),
}

/// 谁让它停的。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopper {
    /// 派活的一方。
    Parent,
    User,
    /// 要退出，或者换到了别的会话。
    Leaving,
}

/// 对一个子代理说了话之后。
pub enum Sent {
    /// 它正在跑或者排队，下一步之前会读到。
    Heard(Progress),
    /// 它已经结束，带着原来的上下文接着往下做。
    Resumed(Ticket),
}

/// 报告怎么写成给派活的一方的通知。
pub type Notice = fn(&Report) -> CustomMessage;

/// 不在主会话里的一条回复用了多少，例如子代理的。
#[derive(Clone, Debug)]
pub struct Reply {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
}

impl From<&AssistantMessage> for Reply {
    fn from(reply: &AssistantMessage) -> Self {
        Self {
            provider: reply.provider.clone(),
            model: reply.model.clone(),
            usage: reply.usage.clone(),
        }
    }
}

/// 正在跑和排队的子代理。克隆出来的几份是同一批。
#[derive(Clone)]
pub struct Crew(Arc<Shared>);

struct Shared {
    recruiter: OnceLock<Arc<dyn Recruiter>>,
    /// 派活的一方，后台的报告送到这里。
    parent: OnceLock<AgentQueue>,
    members: Mutex<Vec<Member>>,
    /// 找回一个以前派出的，同时只有一处在找。
    recalling: tokio::sync::Mutex<()>,
    /// 送出去的报告，派活的一方读到之前留着。
    reported: Mutex<Vec<Unread>>,
    /// 等界面取走，计入合计。
    replies: Mutex<Vec<Reply>>,
}

/// 结束时先交报告，再从名单里去掉。
struct Member {
    id: String,
    state: watch::Sender<State>,
    /// 对它说的话放在这里。
    queue: AgentQueue,
    /// 其中用户直接说的。
    told: Vec<Told>,
    cancel: CancellationToken,
    stopped_by: Option<Stopper>,
    /// 还在排队，轮到它时放行；已经开始的没有。
    turn: Option<oneshot::Sender<()>>,
    /// 做完了，正在交报告。
    closing: bool,
    /// 没有人在等时，报告写成什么通知。
    notice: Option<Notice>,
}

struct Unread {
    report: Arc<Report>,
    receipt: Receipt,
    /// 见 [`State::expected`]。
    expected: bool,
}

/// 用户直接对它说的一句话。
struct Told {
    text: String,
    receipt: Receipt,
    /// 这一次就是为这句话跑起来的。
    opens: bool,
}

impl Default for Crew {
    fn default() -> Self {
        Self(Arc::new(Shared {
            recruiter: OnceLock::new(),
            parent: OnceLock::new(),
            members: Mutex::default(),
            recalling: tokio::sync::Mutex::default(),
            reported: Mutex::default(),
            replies: Mutex::default(),
        }))
    }
}

// 宿主接线
impl Crew {
    /// 由谁来造子代理。只在启动时接一次。
    pub fn set_recruiter(&self, recruiter: Arc<dyn Recruiter>) {
        let _ = self.0.recruiter.set(recruiter);
    }

    /// 后台的报告送给谁。没接上时只能等报告。
    pub fn report_to(&self, parent: AgentQueue) {
        let _ = self.0.parent.set(parent);
    }

    /// 取走上次之后各条回复的用量。
    pub fn take_replies(&self) -> Vec<Reply> {
        std::mem::take(&mut *self.0.replies.lock().expect("crew poisoned"))
    }
}

// 派活
impl Crew {
    /// 派出一个。马上返回，它在自己的任务里跑。
    pub fn start(&self, order: Order) -> Result<Ticket, String> {
        let recruiter = self.recruiter()?;
        let id = new_entry_id(|id| {
            let running = self.members().iter().any(|member| member.id == id);
            running || recruiter.past(id).is_some()
        });
        let hired = recruiter.hire(&id, &order)?;
        let progress = Progress::new(id, order.role, order.label, hired.model.clone());
        let started = self.begin(progress, hired, Words::Parent(order.task));
        started.ok_or_else(|| "the subagent could not be started".into())
    }

    /// 对以前派出的一个说话：在跑的读到之后调整，已经结束的接着往下做。
    pub async fn send(&self, id: &str, words: impl Into<Words>) -> Result<Sent, String> {
        let words = words.into();
        loop {
            // 正在停下或者交报告的，等它结束再接着用。
            while let Some(mut leaving) = self.leaving(id) {
                while leaving.changed().await.is_ok() {}
            }
            // 同时对它说了几句时一句句来：前一句让它跑起来，后一句它就听得到，不会找回两个。
            let _turn = self.0.recalling.lock().await;
            if let Some(progress) = self.tell(id, &words) {
                return Ok(Sent::Heard(progress));
            }
            if self.leaving(id).is_some() {
                continue;
            }
            let recruiter = self.recruiter()?;
            let past = recruiter.past(id).ok_or_else(|| unknown(id))?;
            let hired = recruiter.recall(id)?;
            let progress = Progress::new(past.id, past.role, past.label, past.model);
            if let Some(ticket) = self.begin(progress, hired, words.clone()) {
                return Ok(Sent::Resumed(ticket));
            }
        }
    }

    /// 正在跑和排队的，按派出的先后。
    pub fn list(&self) -> Vec<Progress> {
        let members = self.members();
        let progress = |member: &Member| member.state.borrow().progress.clone();
        members.iter().map(progress).collect()
    }

    /// 派活的一方可以等的：派到了后台，结束时报告会送来。
    pub fn awaited(&self) -> Vec<Progress> {
        let members = self.members();
        let awaited = members.iter().filter_map(|member| {
            let state = member.state.borrow();
            let progress = &state.progress;
            let comes = state.expected && progress.background && !progress.stopping;
            comes.then(|| progress.clone())
        });
        awaited.collect()
    }

    /// 已经送出、派活的一方还没读到的报告。
    pub fn reported(&self) -> Vec<Arc<Report>> {
        let unread = self.unread();
        unread.iter().map(|unread| unread.report.clone()).collect()
    }

    /// 用户直接对它说了、它还没读到的话。
    pub fn waiting(&self, id: &str) -> Vec<String> {
        let members = self.members();
        let member = members.iter().find(|member| member.id == id);
        let told = member.into_iter().flat_map(|member| &member.told);
        told.filter(|told| told.receipt.waiting())
            .map(|told| told.text.clone())
            .collect()
    }

    /// 取回它还没读到的话。它就是为那句话跑起来的，取不回来。
    pub fn take_back(&self, id: &str) -> Vec<String> {
        let mut members = self.members();
        let Some(member) = members.iter_mut().find(|member| member.id == id) else {
            return Vec::new();
        };
        let Member { told, queue, .. } = member;
        told.extract_if(.., |told| !told.opens && queue.retract(&told.receipt))
            .map(|told| told.text)
            .collect()
    }

    /// 已经结束的一个最后怎么样了，见 [`Recruiter::past`]。
    pub fn past(&self, id: &str) -> Option<Report> {
        self.recruiter().ok()?.past(id)
    }

    /// 让它停下；已经结束时返回 false。它收尾之后照样交报告。
    pub fn stop(&self, id: &str, by: Stopper) -> bool {
        let mut members = self.members();
        let member = members.iter_mut().find(|member| member.id == id);
        member.map(|member| member.stop(by)).is_some()
    }

    /// 改为自己等它的报告，不再送通知。
    pub fn claim(&self, id: &str) -> Option<Ticket> {
        let mut members = self.members();
        let member = members.iter_mut().find(|member| member.id == id)?;
        member.deliver(None);
        let state = member.state.subscribe();
        Some(Ticket::new(self.clone(), id.to_owned(), state))
    }

    /// 全部停下。
    pub fn stop_all(&self, by: Stopper) {
        let mut members = self.members();
        members.iter_mut().for_each(|member| member.stop(by));
    }

    /// 换了分支或会话：不在 `ids` 里的都停下，报告也不要了；还没送到的报告收回。
    /// 返回还在后台跑的，它们的报告以后会送来；`ids` 里别的那些该不该补，由派活的一方看历史决定。
    pub fn keep(&self, ids: &HashSet<String>) -> HashSet<String> {
        // 交报告时也要拿这把锁：每一份要么在这里收回，要么以后才送来。
        let mut members = self.members();
        if let Some(parent) = self.0.parent.get() {
            self.unread().retain(|unread| {
                // 用户直接让它接着做的，派活的一方的历史里没有痕迹，收回就补不上了。
                let stays = !unread.expected && ids.contains(&unread.report.id);
                stays || !parent.retract(&unread.receipt)
            });
        }
        members
            .iter_mut()
            .filter(|member| !ids.contains(&member.id))
            .for_each(Member::dismiss);
        let running = members.iter().filter(|member| member.notice.is_some());
        running.map(|member| member.id.clone()).collect()
    }

    /// 要退出了：全部停下，并等它们收尾。
    pub async fn shutdown(&self) {
        let leaving: Vec<_> = {
            let mut members = self.members();
            members.iter_mut().for_each(Member::dismiss);
            members.iter().map(|m| m.state.subscribe()).collect()
        };
        let all_gone = async {
            for mut state in leaving {
                while state.changed().await.is_ok() {}
            }
        };
        let _ = tokio::time::timeout(FAREWELL, all_gone).await;
    }

    /// 等到用户对派活的一方插话。
    pub async fn interrupted(&self) {
        match self.0.parent.get() {
            Some(parent) => parent.steered().await,
            None => std::future::pending().await,
        }
    }

    /// 登记并开始跑；同一个编号的已经在跑时返回 None，它们会写进同一份记录。
    fn begin(&self, progress: Progress, hired: Hired, words: Words) -> Option<Ticket> {
        let id = progress.id.clone();
        let state = watch::Sender::new(State {
            progress,
            report: None,
            expected: matches!(words, Words::Parent(_)),
        });
        let cancel = CancellationToken::new();
        let (go, turn) = oneshot::channel();
        let mut members = self.members();
        if members.iter().any(|member| member.id == id) {
            return None;
        }
        let queue = hired.agent.queue_handle();
        let (message, told) = match words {
            Words::Parent(text) => (Some(text), Vec::new()),
            Words::User { text, message } => {
                let told = Told {
                    receipt: queue.steer_as(message, &text),
                    text,
                    opens: true,
                };
                (None, vec![told])
            }
        };
        members.push(Member {
            id: id.clone(),
            state: state.clone(),
            queue,
            told,
            cancel: cancel.clone(),
            stopped_by: None,
            turn: Some(go),
            closing: false,
            notice: None,
        });
        admit(&mut members);
        let ticket = Ticket::new(self.clone(), id, state.subscribe());
        let work = run::Work {
            message,
            state,
            turn,
            cancel,
        };
        tokio::spawn(run::run(self.clone(), hired, work));
        Some(ticket)
    }

    /// 还在名单里、但已经不会再读新的话的，等它的状态不再变化就是走了。
    fn leaving(&self, id: &str) -> Option<watch::Receiver<State>> {
        let members = self.members();
        let member = members.iter().find(|member| member.id == id)?;
        let leaving = member.closing || member.stopped_by.is_some();
        leaving.then(|| member.state.subscribe())
    }

    /// 给在跑的一个插话；它不在跑时返回 None。
    fn tell(&self, id: &str, words: &Words) -> Option<Progress> {
        let mut members = self.members();
        let mut members = members.iter_mut();
        let member = members
            .find(|member| member.id == id && !member.closing && member.stopped_by.is_none())?;
        match words {
            Words::Parent(text) => {
                member.queue.steer(text);
                member.state.send_modify(|state| state.expected = true);
            }
            Words::User { text, message } => member.told.push(Told {
                text: text.clone(),
                receipt: member.queue.steer_as(message.clone(), text),
                opens: false,
            }),
        }
        Some(member.state.borrow().progress.clone())
    }

    fn recruiter(&self) -> Result<&dyn Recruiter, String> {
        let recruiter = self.0.recruiter.get().map(Arc::as_ref);
        recruiter.ok_or_else(|| "subagents are not available here".into())
    }

    fn members(&self) -> MutexGuard<'_, Vec<Member>> {
        self.0.members.lock().expect("crew poisoned")
    }

    /// 报告写成通知送给派活的一方。没有在等的，和用户自己停掉的，不必马上为它起一轮。
    fn deliver(&self, report: &Arc<Report>, notice: Notice, expected: bool) {
        let Some(parent) = self.0.parent.get() else {
            return;
        };
        let receipt = if expected && report.ending != Ending::Stopped(Stopper::User) {
            parent.post(notice(report))
        } else {
            parent.leave(notice(report))
        };
        self.unread().push(Unread {
            report: report.clone(),
            receipt,
            expected,
        });
    }

    /// 读到了的顺手去掉。
    fn unread(&self) -> MutexGuard<'_, Vec<Unread>> {
        let mut reported = self.0.reported.lock().expect("crew poisoned");
        reported.retain(|unread| unread.receipt.waiting());
        reported
    }
}

/// 有空位时按派出的先后放行。
fn admit(members: &mut [Member]) {
    let running = members.iter().filter(|member| member.turn.is_none());
    let free = SLOTS.saturating_sub(running.count());
    let waiting = members.iter_mut().filter_map(|member| member.turn.take());
    for turn in waiting.take(free) {
        // 收不到的是刚被停下的，它马上就走。
        let _ = turn.send(());
    }
}

fn unknown(id: &str) -> String {
    format!("There is no subagent \"{id}\" in this session.")
}

impl Member {
    fn stop(&mut self, by: Stopper) {
        self.stopped_by.get_or_insert(by);
        self.state
            .send_modify(|state| state.progress.stopping = true);
        self.cancel.cancel();
    }

    fn dismiss(&mut self) {
        self.deliver(None);
        self.stop(Stopper::Leaving);
    }

    fn deliver(&mut self, notice: Option<Notice>) {
        self.notice = notice;
        let background = notice.is_some();
        self.state
            .send_modify(|state| state.progress.background = background);
    }
}
