use crate::CustomMessage;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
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

/// 从外面递给 Agent 的东西：用户忙时说的话，和后台的事的结果。克隆出来的几份是同一个队列。
#[derive(Clone)]
pub struct AgentQueue {
    state: Arc<Mutex<QueueState>>,
    changes: tokio::sync::watch::Sender<QueueSnapshot>,
}

impl Default for AgentQueue {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(QueueState::default())),
            changes: tokio::sync::watch::channel(QueueSnapshot::default()).0,
        }
    }
}

#[derive(Default)]
struct QueueState {
    steering: VecDeque<String>,
    follow_up: VecDeque<String>,
    /// 后台的事的结果，不是用户说的话，界面取回用户消息时不动它。
    notices: VecDeque<CustomMessage>,
}

impl QueueState {
    fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            steering: self.steering.iter().cloned().collect(),
            follow_up: self.follow_up.iter().cloned().collect(),
        }
    }
}

impl AgentQueue {
    pub fn steer(&self, message: impl Into<String>) -> QueueSnapshot {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.steering.push_back(message.into());
        self.changes.send_replace(state.snapshot());
        state.snapshot()
    }

    pub fn follow_up(&self, message: impl Into<String>) -> QueueSnapshot {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.follow_up.push_back(message.into());
        self.changes.send_replace(state.snapshot());
        state.snapshot()
    }

    /// 送来后台的事的结果。Agent 正在跑时随下一次请求送达；空闲时由宿主用
    /// [`run_queued`](crate::Agent::run_queued) 再起一轮。
    pub fn post(&self, notice: CustomMessage) {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.notices.push_back(notice);
    }

    pub fn has_notices(&self) -> bool {
        let state = self.state.lock().expect("agent queue poisoned");
        !state.notices.is_empty()
    }

    /// 逐个看还没送到的通知。
    pub fn each_notice(&self, visit: impl FnMut(&CustomMessage)) {
        let state = self.state.lock().expect("agent queue poisoned");
        state.notices.iter().for_each(visit);
    }

    /// 收回还没送到的某一类通知，例如换了分支，没有人要它们了。
    pub fn withdraw(&self, custom_type: &str) {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state
            .notices
            .retain(|notice| notice.custom_type != custom_type);
    }

    pub(crate) fn take_notices(&self) -> Vec<CustomMessage> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        state.notices.drain(..).collect()
    }

    /// 等到用户插话；已经有插话在排队时马上返回。
    pub async fn steered(&self) {
        let mut changes = self.changes.subscribe();
        // 发送的一端在自己手里，不会先关掉。
        let _ = changes.wait_for(|queued| !queued.steering.is_empty()).await;
    }

    pub fn snapshot(&self) -> QueueSnapshot {
        self.state.lock().expect("agent queue poisoned").snapshot()
    }

    /// 取回还没送出的用户消息，例如中断后放回输入框；通知留着。
    pub fn clear(&self) -> QueueSnapshot {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let pending = QueueSnapshot {
            steering: state.steering.drain(..).collect(),
            follow_up: state.follow_up.drain(..).collect(),
        };
        self.changes.send_replace(state.snapshot());
        pending
    }

    /// 换了会话，全部不要了。
    pub(crate) fn reset(&self) {
        self.clear();
        self.take_notices();
    }

    /// 有用户消息在排队；通知另见 [`has_notices`](Self::has_notices)。
    pub fn has_items(&self) -> bool {
        let state = self.state.lock().expect("agent queue poisoned");
        !state.steering.is_empty() || !state.follow_up.is_empty()
    }

    pub(crate) fn subscribe(&self) -> tokio::sync::watch::Receiver<QueueSnapshot> {
        self.changes.subscribe()
    }

    pub(crate) fn pop_steering(&self) -> Option<String> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let message = state.steering.pop_front();
        if message.is_some() {
            self.changes.send_replace(state.snapshot());
        }
        message
    }

    pub(crate) fn pop_follow_up(&self) -> Option<String> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let message = state.follow_up.pop_front();
        if message.is_some() {
            self.changes.send_replace(state.snapshot());
        }
        message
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
        assert_eq!(queue.pop_steering().as_deref(), Some("guide"));
        assert_eq!(queue.pop_steering(), None);
        assert_eq!(queue.pop_follow_up().as_deref(), Some("after"));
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
            });
        };
        queue.steer("guide");
        post("job");
        // 放回输入框的只有用户的话。
        assert_eq!(queue.clear().steering, ["guide"]);
        assert!(queue.has_notices() && !queue.has_items());

        post("other");
        queue.withdraw("job");
        assert_eq!(queue.take_notices().len(), 1);
        post("job");
        queue.reset();
        assert!(!queue.has_notices());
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
}
