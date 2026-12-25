//! 工具向用户提问的通道。宿主建一个 [`Questions`]，一份交给会提问的插件，用来提问并等待回答；
//! 一份交给界面，用来取走问题、交回答案。

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Question {
    /// 短标签，例如 "Auth method"；可以为空。
    pub header: String,
    pub text: String,
    /// 为空时用户只能自己写回答。
    pub options: Vec<QuestionOption>,
    /// 可以选多项。
    pub multiple: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
    /// Markdown，用户看到这一项时一并显示，例如界面草图。
    pub preview: Option<String>,
}

/// 对一组问题的回应。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// 与问题一一对应，没答的为 None。
    pub answers: Vec<Option<Answer>>,
    /// 写给整组问题的备注。
    pub note: Option<String>,
    /// 用户放弃了；已经答过的仍在 `answers` 里。
    pub cancelled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    /// 选中的是第几项，从 0 起。
    pub chosen: Vec<usize>,
    /// 用户自己写的回答。
    pub text: Option<String>,
    pub note: Option<String>,
}

/// 等待回答的问题；克隆出来的几份共用同一个队列。
#[derive(Clone, Default)]
pub struct Questions(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    asked: u64,
    pending: VecDeque<Pending>,
    /// 累计等了用户多久，不含正在等的这一段。
    waited: Duration,
    waiting_since: Option<Instant>,
}

struct Pending {
    id: u64,
    questions: Arc<[Question]>,
    reply: oneshot::Sender<Reply>,
}

impl Questions {
    /// 最早提出、还没有回答的一组，和它的编号。
    pub fn pending(&self) -> Option<(u64, Arc<[Question]>)> {
        let state = self.lock();
        let first = state.pending.front()?;
        Some((first.id, Arc::clone(&first.questions)))
    }

    /// 交回答案。这组问题已经撤回（例如本轮被中断）时返回 false。
    pub fn answer(&self, id: u64, reply: Reply) -> bool {
        self.take(id)
            .is_some_and(|pending| pending.reply.send(reply).is_ok())
    }

    /// 累计等了用户多久。
    pub fn waited(&self) -> Duration {
        let state = self.lock();
        let ongoing = state.waiting_since.map(|since| since.elapsed());
        state.waited + ongoing.unwrap_or_default()
    }

    /// 提问并一直等到有回答，没有时限。不再等待时丢弃这个 future，问题随之撤回。
    pub async fn ask(&self, questions: Vec<Question>) -> Reply {
        let (reply, answer) = oneshot::channel();
        let id = {
            let mut state = self.lock();
            state.asked += 1;
            let id = state.asked;
            state.pending.push_back(Pending {
                id,
                questions: questions.into(),
                reply,
            });
            state.waiting_since.get_or_insert_with(Instant::now);
            id
        };
        // 前端看到问题撤回，就关掉对话框。
        let _withdraw = Withdraw(self, id);
        answer.await.unwrap_or_else(|_| Reply {
            cancelled: true,
            ..Reply::default()
        })
    }

    fn take(&self, id: u64) -> Option<Pending> {
        let mut state = self.lock();
        let at = state.pending.iter().position(|pending| pending.id == id)?;
        let pending = state.pending.remove(at);
        if state.pending.is_empty()
            && let Some(since) = state.waiting_since.take()
        {
            state.waited += since.elapsed();
        }
        pending
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().expect("questions poisoned")
    }
}

struct Withdraw<'a>(&'a Questions, u64);

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        self.0.take(self.1);
    }
}
