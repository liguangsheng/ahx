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

    pub fn snapshot(&self) -> QueueSnapshot {
        self.state.lock().expect("agent queue poisoned").snapshot()
    }

    pub fn clear(&self) -> QueueSnapshot {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let pending = QueueSnapshot {
            steering: state.steering.drain(..).collect(),
            follow_up: state.follow_up.drain(..).collect(),
        };
        self.changes.send_replace(state.snapshot());
        pending
    }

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

    pub(crate) fn pop_next(&self) -> Option<String> {
        let mut state = self.state.lock().expect("agent queue poisoned");
        let message = state.steering.pop_front().or_else(|| state.follow_up.pop_front());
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
        assert_eq!(queue.pop_next().as_deref(), Some("guide"));
        assert_eq!(queue.pop_steering(), None);
        assert_eq!(queue.pop_next().as_deref(), Some("after"));
        assert!(!queue.has_items());
        queue.steer("restore");
        assert_eq!(queue.clear().steering, ["restore"]);
        assert!(queue.snapshot().is_empty());
    }
}
