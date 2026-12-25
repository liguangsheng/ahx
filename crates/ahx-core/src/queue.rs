use crate::{CustomMessage, Message, Model, ReplyUsage, ThinkingLevel, UserMessage};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, Weak},
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QueueSnapshot {
    pub steering: Vec<String>,
    pub follow_up: Vec<String>,
}

impl QueueSnapshot {
    pub fn is_empty(&self) -> bool {
        self.steering.is_empty() && self.follow_up.is_empty()
    }
}

/// 递进去的一条的回执。
#[derive(Clone, Debug)]
pub struct Receipt(Weak<()>);

impl Receipt {
    /// 还没有读到，也没有收回。
    pub fn waiting(&self) -> bool {
        self.0.strong_count() > 0
    }
}

/// 会话的新名字：自动起的，或者用户写的。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Naming {
    /// 自动起的没有起成时为 None。
    pub name: Option<String>,
    /// 为它另发的请求各用了多少，没起成的也计费。
    pub asked: Vec<ReplyUsage>,
}

/// 用户选的模型，和随它一起变的。
pub struct ChosenModel {
    pub model: Box<dyn Model>,
    pub temperature: Option<f32>,
    pub max_tool_rounds: Option<usize>,
    /// 换上时怎么记进会话，见 [`EntryPayload::ModelChange`](crate::EntryPayload::ModelChange)。
    pub provider: String,
    pub model_id: String,
    pub alias: Option<String>,
}

/// 用户选了、还没有换上的。
#[derive(Default)]
pub(crate) struct Choices {
    pub(crate) model: Option<ChosenModel>,
    pub(crate) thinking_level: Option<ThinkingLevel>,
}

/// 从外面递给 Agent 的东西：用户忙时说的话，后台的事的结果，会话的新名字，和用户选的模型。
/// 克隆出来的几份是同一个队列。
#[derive(Clone)]
pub struct AgentQueue {
    state: Arc<Mutex<QueueState>>,
    changes: tokio::sync::watch::Sender<QueueSnapshot>,
    /// 有下一次请求要送的：用户插的话，或者值得起一轮的通知。
    due: tokio::sync::watch::Sender<bool>,
}

impl Default for AgentQueue {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(QueueState::default())),
            changes: tokio::sync::watch::channel(QueueSnapshot::default()).0,
            due: tokio::sync::watch::channel(false).0,
        }
    }
}

#[derive(Default)]
struct QueueState {
    steering: VecDeque<Posted<Speech>>,
    follow_up: VecDeque<String>,
    /// 后台的事的结果，不是用户说的话，界面取回用户消息时不动它。
    notices: VecDeque<Posted<Notice>>,
    naming: Option<Naming>,
    choices: Choices,
}

/// 队列里的一条；取走之后，它的回执就不再有效。
struct Posted<T> {
    item: T,
    held: Arc<()>,
}

/// 插进当前这一轮的一句话。
enum Speech {
    User(String),
    /// 写明了来历的，例如用户直接对子代理说的。
    Attributed {
        message: CustomMessage,
        /// 用户的原话。
        shown: String,
    },
}

struct Notice {
    message: CustomMessage,
    /// 空闲时值得为它起一轮。
    wakes: bool,
}

impl QueueState {
    fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            steering: self.steering.iter().map(|said| said.item.text()).collect(),
            follow_up: self.follow_up.iter().cloned().collect(),
        }
    }

    fn due(&self) -> bool {
        !self.steering.is_empty() || self.notices.iter().any(|notice| notice.item.wakes)
    }

    fn take_notices(&mut self) -> Vec<CustomMessage> {
        let notices = self.notices.drain(..);
        notices.map(|notice| notice.item.message).collect()
    }
}

impl<T> Posted<T> {
    fn new(item: T) -> (Self, Receipt) {
        let held = Arc::new(());
        let receipt = Receipt(Arc::downgrade(&held));
        (Self { item, held }, receipt)
    }

    fn holds(&self, receipt: &Receipt) -> bool {
        std::ptr::eq(Arc::as_ptr(&self.held), receipt.0.as_ptr())
    }
}

impl Speech {
    fn text(&self) -> String {
        match self {
            Self::User(text) | Self::Attributed { shown: text, .. } => text.clone(),
        }
    }
}

impl From<Speech> for Message {
    fn from(speech: Speech) -> Self {
        match speech {
            Speech::User(content) => Self::User(UserMessage { content }),
            Speech::Attributed { message, .. } => Self::Custom(message),
        }
    }
}

impl AgentQueue {
    pub fn steer(&self, message: impl Into<String>) -> QueueSnapshot {
        self.interject(Speech::User(message.into()));
        self.snapshot()
    }

    /// 插一句写明了来历的话，和 [`steer`](Self::steer) 的排在一起；排队时和取回时都写成 `shown`。
    pub fn steer_as(&self, message: CustomMessage, shown: impl Into<String>) -> Receipt {
        let shown = shown.into();
        self.interject(Speech::Attributed { message, shown })
    }

    fn interject(&self, speech: Speech) -> Receipt {
        let (posted, receipt) = Posted::new(speech);
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.steering.push_back(posted);
        self.publish(&state);
        receipt
    }

    pub fn follow_up(&self, message: impl Into<String>) -> QueueSnapshot {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.follow_up.push_back(message.into());
        self.changes.send_replace(state.snapshot());
        state.snapshot()
    }

    /// 送来后台的事的结果。Agent 正在跑时随下一次请求送达；空闲时由宿主用
    /// [`run_queued`](crate::Agent::run_queued) 再起一轮。
    pub fn post(&self, notice: CustomMessage) -> Receipt {
        self.notify(notice, true)
    }

    /// 留一条不急的：随下一次请求送达，不为它起一轮，也不为它多请求一次。空闲时宿主可以用
    /// [`settle_notices`](crate::Agent::settle_notices) 先把它记进会话。
    pub fn leave(&self, notice: CustomMessage) -> Receipt {
        self.notify(notice, false)
    }

    fn notify(&self, message: CustomMessage, wakes: bool) -> Receipt {
        let (posted, receipt) = Posted::new(Notice { message, wakes });
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.notices.push_back(posted);
        self.due.send_replace(state.due());
        receipt
    }

    /// 递进会话的新名字：下一次请求之前记进会话，空闲时同 [`leave`](Self::leave) 留下的。
    /// 记下之前又递了一个的，以后递的为准，花费都记下。
    pub fn name(&self, naming: Naming) {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let waiting = state.naming.get_or_insert_default();
        waiting.name = naming.name.or(waiting.name.take());
        waiting.asked.extend(naming.asked);
    }

    pub(crate) fn take_naming(&self) -> Option<Naming> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.naming.take()
    }

    /// 换成用户选的模型。请求进行中也能递：这一轮照旧，下一轮开始时换上，那时才记进会话。
    /// 换上之前又选了一次的，以后来的为准。空闲时想马上换，接着调用
    /// [`settle_choices`](crate::Agent::settle_choices)。
    pub fn choose_model(&self, chosen: ChosenModel) {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.choices.model = Some(chosen);
    }

    /// 换成用户选的 thinking 档位，同上。
    pub fn choose_thinking_level(&self, level: ThinkingLevel) {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.choices.thinking_level = Some(level);
    }

    pub(crate) fn take_choices(&self) -> Choices {
        let mut state = self.state.lock().expect("agent queue poisoned");
        std::mem::take(&mut state.choices)
    }

    /// 有值得起一轮的通知；[`leave`](Self::leave) 留下的不算。
    pub fn has_notices(&self) -> bool {
        let state = self.state.lock().expect("agent queue poisoned");
        state.notices.iter().any(|notice| notice.item.wakes)
    }

    /// 排着的都是不急的：[`leave`](Self::leave) 留下的，和会话名。
    pub fn has_only_left(&self) -> bool {
        let state = self.state.lock().expect("agent queue poisoned");
        let waiting = !state.notices.is_empty() || state.naming.is_some();
        waiting && state.notices.iter().all(|notice| !notice.item.wakes)
    }

    /// 收回还没读到的一句插话，或者还没送到的一条通知；已经晚了时返回 false。
    pub fn retract(&self, receipt: &Receipt) -> bool {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let mut notices = state.notices.iter();
        if let Some(at) = notices.position(|notice| notice.holds(receipt)) {
            state.notices.remove(at);
            self.due.send_replace(state.due());
            return true;
        }
        let mut steering = state.steering.iter();
        let Some(at) = steering.position(|said| said.holds(receipt)) else {
            return false;
        };
        state.steering.remove(at);
        self.publish(&state);
        true
    }

    pub(crate) fn take_notices(&self) -> Vec<CustomMessage> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let notices = state.take_notices();
        self.due.send_replace(state.due());
        notices
    }

    /// 排着的都是 [`leave`](Self::leave) 留下的时全部取走，否则不动。
    pub(crate) fn take_left(&self) -> Vec<CustomMessage> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        if state.notices.iter().any(|notice| notice.item.wakes) {
            return Vec::new();
        }
        state.take_notices()
    }

    /// 等到用户插话；已经有插话在排队时马上返回。
    pub async fn steered(&self) {
        let mut changes = self.changes.subscribe();
        // 发送的一端在自己手里，不会先关掉。
        let _ = changes.wait_for(|queued| !queued.steering.is_empty()).await;
    }

    /// 等到有下一次请求要送的；已经有时马上返回。[`leave`](Self::leave) 留下的不算。
    pub(crate) async fn due(&self) {
        // 发送的一端在自己手里，不会先关掉。
        let _ = self.due.subscribe().wait_for(|due| *due).await;
    }

    /// 告诉等着的一方。在锁里调用，先后次序才不会反。
    fn publish(&self, state: &QueueState) {
        self.changes.send_replace(state.snapshot());
        self.due.send_replace(state.due());
    }

    pub fn snapshot(&self) -> QueueSnapshot {
        self.state.lock().expect("agent queue poisoned").snapshot()
    }

    /// 取回还没送出的用户消息，例如中断后放回输入框；通知留着。
    pub fn clear(&self) -> QueueSnapshot {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let pending = state.snapshot();
        state.steering.clear();
        state.follow_up.clear();
        self.publish(&state);
        pending
    }

    /// 换了会话，全部不要了。
    pub(crate) fn reset(&self) {
        self.clear();
        self.take_notices();
        self.take_naming();
        self.take_choices();
    }

    /// 有用户消息在排队；通知另见 [`has_notices`](Self::has_notices)。
    pub fn has_items(&self) -> bool {
        let state = self.state.lock().expect("agent queue poisoned");
        !state.steering.is_empty() || !state.follow_up.is_empty()
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<QueueSnapshot> {
        self.changes.subscribe()
    }

    pub(crate) fn pop_steering(&self) -> Option<Message> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let said = state.steering.pop_front()?;
        self.publish(&state);
        Some(said.item.into())
    }

    pub(crate) fn pop_follow_up(&self) -> Option<Message> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let content = state.follow_up.pop_front()?;
        self.changes.send_replace(state.snapshot());
        Some(Message::User(UserMessage { content }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_snapshots_clear_and_pop_in_steering_priority() {
        let queue = AgentQueue::default();
        assert_eq!(
            queue.steer("guide"),
            QueueSnapshot {
                steering: vec!["guide".into()],
                follow_up: vec![]
            }
        );
        assert_eq!(
            queue.follow_up("after"),
            QueueSnapshot {
                steering: vec!["guide".into()],
                follow_up: vec!["after".into()]
            }
        );
        let user = |content: &str| {
            let content = content.to_owned();
            Some(Message::User(UserMessage { content }))
        };
        assert_eq!(queue.pop_steering(), user("guide"));
        assert_eq!(queue.pop_steering(), None);
        assert_eq!(queue.pop_follow_up(), user("after"));
        assert!(!queue.has_items());
        queue.steer("restore");
        assert_eq!(queue.clear().steering, ["restore"]);
        assert!(queue.snapshot().is_empty());
    }

    #[test]
    fn notices_are_kept_apart_from_user_messages() {
        let queue = AgentQueue::default();
        let post = |custom_type: &str| {
            queue.post(CustomMessage {
                custom_type: custom_type.into(),
                content: "done".into(),
                display: true,
                details: None,
            })
        };
        queue.steer("guide");
        let job = post("job");
        // 放回输入框的只有用户的话。
        assert_eq!(queue.clear().steering, ["guide"]);
        assert!(queue.has_notices() && !queue.has_items());

        let other = post("other");
        assert!(queue.retract(&job) && !queue.retract(&job));
        assert!(!job.waiting() && other.waiting());
        assert_eq!(queue.take_notices().len(), 1);
        assert!(!other.waiting());
        let last = post("job");
        queue.reset();
        assert!(!queue.has_notices() && !last.waiting());
    }

    #[tokio::test]
    async fn steered_waits_for_the_user_to_speak() {
        let queue = AgentQueue::default();
        queue.follow_up("later");
        let mut waiting = std::pin::pin!(queue.steered());
        assert!(futures::poll!(&mut waiting).is_pending());
        queue.steer("now");
        waiting.await;
        // 已经在排队的也算。
        queue.steered().await;
    }

    #[tokio::test]
    async fn due_means_something_for_the_next_request() {
        let queue = AgentQueue::default();
        let notice = || CustomMessage {
            custom_type: "job".into(),
            content: "done".into(),
            display: true,
            details: None,
        };
        // 等这一轮结束再发的话、不急的通知都不算。
        queue.follow_up("later");
        queue.leave(notice());
        let mut waiting = std::pin::pin!(queue.due());
        assert!(futures::poll!(&mut waiting).is_pending());
        let posted = queue.post(notice());
        waiting.await;

        queue.retract(&posted);
        let mut waiting = std::pin::pin!(queue.due());
        assert!(futures::poll!(&mut waiting).is_pending());
        queue.steer("now");
        waiting.await;
        queue.pop_steering();
        assert!(futures::poll!(std::pin::pin!(queue.due())).is_pending());
    }

    /// 名字不急，也不为它起一轮；几次的花费合在一起，没起成的那次不冲掉起成的。
    #[test]
    fn a_name_waits_like_a_notice_that_is_not_urgent() {
        let asked = |tokens| {
            vec![ReplyUsage {
                usage: crate::Usage {
                    total_tokens: tokens,
                    ..Default::default()
                },
                ..Default::default()
            }]
        };
        let queue = AgentQueue::default();
        assert!(!queue.has_only_left());
        for (name, tokens) in [(None, 1), (Some("名字"), 2), (None, 3)] {
            queue.name(Naming {
                name: name.map(str::to_owned),
                asked: asked(tokens),
            });
        }
        assert!(queue.has_only_left() && !queue.has_notices() && !queue.has_items());
        queue.post(CustomMessage {
            custom_type: "job".into(),
            content: "done".into(),
            display: true,
            details: None,
        });
        assert!(!queue.has_only_left());
        let expected = Naming {
            name: Some("名字".into()),
            asked: [asked(1), asked(2), asked(3)].concat(),
        };
        assert_eq!(queue.take_naming(), Some(expected));
        queue.name(Naming::default());
        queue.reset();
        assert_eq!(queue.take_naming(), None);
    }

    #[test]
    fn an_attributed_message_is_shown_the_way_the_user_wrote_it() {
        let queue = AgentQueue::default();
        let message = CustomMessage {
            custom_type: "goal".into(),
            content: "The user set a goal".into(),
            display: true,
            details: None,
        };
        queue.steer_as(message.clone(), "/goal tests pass");
        assert_eq!(queue.snapshot().steering, ["/goal tests pass"]);
        assert_eq!(queue.pop_steering(), Some(Message::Custom(message)));
    }
}
