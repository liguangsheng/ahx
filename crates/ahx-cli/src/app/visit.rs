//! 进到一个子代理里：看它的过程，直接对它说话，停下它，再回到主会话。
//! 进出都不影响它和主会话在做的事。进到后台命令里看见 [`super::job_view`]。

use super::*;
use ahx_host::{Moment, Watch, view::Inside};
use std::collections::HashMap;

/// 正在看的子代理。
pub(crate) struct Visit {
    pub(crate) id: String,
    pub(crate) conversation: Conversation,
    events: mpsc::UnboundedReceiver<Moment>,
}

/// 对子代理说了、还没交到它手上的话：它正在收尾时，要等它停好再接着跑。
struct Sending {
    id: String,
    text: String,
    task: JoinHandle<Result<(), String>>,
}

/// 进进出出要记着的。
#[derive(Default)]
pub(super) struct Visits {
    /// 各个子代理的输入框，写了一半的话下次进来还在。
    drafts: HashMap<String, Editor>,
    sending: Vec<Sending>,
    /// 用 `Esc` 出来的时间。有人习惯连按两下，第二下不能打断主会话。
    left: Option<Instant>,
}

impl Visits {
    fn sending_to(&self, id: &str) -> impl Iterator<Item = &str> {
        let sending = self.sending.iter().filter(move |sending| sending.id == id);
        sending.map(|sending| sending.text.as_str())
    }
}

impl App {
    /// 进到名单里编号是 `id` 的子代理或者命令里，在跑的和已经结束的都可以。
    pub(super) fn enter(&mut self, id: &str) {
        let mut roster = self.roster.iter();
        let command = roster.any(|member| member.id == id && member.kind == MemberKind::Command);
        self.go_inside(&match command {
            true => Inside::Command(id.to_owned()),
            false => Inside::Subagent(id.to_owned()),
        });
    }

    /// 同上，从对话流里点的，不一定在名单里。
    pub(super) fn go_inside(&mut self, there: &Inside) {
        match there {
            Inside::Subagent(id) | Inside::Command(id) if self.inside() == Some(id) => {}
            Inside::Subagent(id) => self.enter_subagent(id),
            Inside::Command(id) => self.enter_command(id),
        }
    }

    fn enter_subagent(&mut self, id: &str) {
        let Some(subagents) = &self.subagents else {
            return;
        };
        match subagents.watch(id) {
            Ok(watch) => self.open_visit(id, watch),
            Err(error) => {
                let item = Item::error(format!("无法打开子代理：{error:#}"));
                self.here_mut().transcript.push(item);
            }
        }
    }

    pub(crate) fn open_visit(&mut self, id: &str, watch: Watch) {
        self.close_visit();
        let mut conversation = Conversation::inside(&watch);
        if let Some(draft) = self.visits.drafts.remove(id) {
            conversation.editor = draft;
        }
        // 上次进来说的可能还没读到。看过现场之后再取，之后读到的会从事件里知道。
        let subagents = self.subagents.iter();
        let unread = subagents.flat_map(|subagents| subagents.waiting(id));
        let queued = unread.chain(self.visits.sending_to(id).map(str::to_owned));
        conversation.queued_messages.steering = queued.collect();
        self.visit = Some(Visit {
            id: id.to_owned(),
            conversation,
            events: watch.events,
        });
        self.poll_visit();
        self.poll_roster();
    }

    /// 回到主会话；没进去过时什么也不做。
    pub(super) fn close_visit(&mut self) {
        if let Some(visit) = self.visit.take() {
            let editor = visit.conversation.editor;
            self.visits.drafts.insert(visit.id, editor);
        }
        self.viewed = None;
        // 这些说的都是刚才那一屏。
        self.selection = None;
        self.drag = None;
        self.last_click = None;
        self.completion = None;
        self.scrolled_at = None;
        self.awaiting_files = false;
        self.last_escape = None;
        self.visits.left = None;
    }

    /// 换了会话，原来那些都不要了。
    pub(super) fn forget_visits(&mut self) {
        self.close_visit();
        self.visits = Visits::default();
    }

    pub(super) fn leave_by_escape(&mut self) {
        self.close_visit();
        self.visits.left = Some(Instant::now());
    }

    /// 刚用 `Esc` 出来，紧跟着的几下不算数；一直按着也一样。
    pub(super) fn just_left(&mut self, window: Duration) -> bool {
        let recent = self.visits.left.is_some_and(|at| at.elapsed() < window);
        self.visits.left = recent.then(Instant::now);
        recent
    }

    /// Tab：进到名单里的下一个，到头后回主会话。名单空着时返回 false。
    pub(super) fn visit_next(&mut self) -> bool {
        let mut roster = self.roster.iter();
        let current = self
            .inside()
            .and_then(|id| roster.position(|member| member.id == id));
        let next = current.map_or(0, |current| current + 1);
        match self.roster.get(next).map(|member| member.id.clone()) {
            Some(id) => self.enter(&id),
            None if self.inside().is_some() => self.close_visit(),
            None => return false,
        }
        true
    }

    /// 直接对正在看的子代理说。
    pub(super) fn tell(&mut self, text: String) {
        let (Some(visit), Some(subagents)) = (&mut self.visit, self.subagents.clone()) else {
            return;
        };
        let queued = &mut visit.conversation.queued_messages.steering;
        queued.push(text.clone());
        let (id, said) = (visit.id.clone(), text.clone());
        self.visits.sending.push(Sending {
            id: id.clone(),
            text,
            task: tokio::spawn(async move { subagents.tell(&id, &said).await }),
        });
    }

    /// 停下一个，它还没读到的话放回它的输入框。已经结束时返回 false。
    pub(super) async fn stop_subagent(&mut self, id: &str) -> bool {
        // 先收回：正等着交给它的话，会让它停好之后又跑起来。
        self.take_back(id).await;
        let Some(subagents) = self.subagents.clone() else {
            return false;
        };
        // 剩下的是让它跑起来的那句，还没轮到它，不会读了。
        let unread = subagents.waiting(id);
        let stopped = subagents.stop(id);
        self.put_back(id, unread);
        stopped
    }

    /// 取回对 `id` 说了、它还没读到的话，放回它的输入框，返回条数。
    pub(super) async fn take_back(&mut self, id: &str) -> usize {
        let sending = &mut self.visits.sending;
        let sending: Vec<Sending> = sending.extract_if(.., |sending| sending.id == id).collect();
        let mut unsent = Vec::new();
        for Sending { text, task, .. } in sending {
            task.abort();
            // 刚好已经交到它手上的，下面从它那里取。
            if !matches!(task.await, Ok(Ok(()))) {
                unsent.push(text);
            }
        }
        let subagents = self.subagents.as_ref();
        let mut words = subagents.map_or(Vec::new(), |subagents| subagents.take_back(id));
        words.extend(unsent);
        let count = words.len();
        self.put_back(id, words);
        count
    }

    /// 放回 `id` 的输入框，接在前面。
    fn put_back(&mut self, id: &str, mut words: Vec<String>) {
        if words.is_empty() {
            return;
        }
        let editor = match &mut self.visit {
            Some(visit) if visit.id == id => {
                let queued = &mut visit.conversation.queued_messages.steering;
                queued.retain(|said| !words.contains(said));
                &mut visit.conversation.editor
            }
            _ => self.visits.drafts.entry(id.to_owned()).or_default(),
        };
        let draft = editor.expanded();
        words.extend((!draft.trim().is_empty()).then_some(draft));
        editor.set_text(&words.join("\n\n"));
    }

    /// 没能送到的话放回输入框，并说明原因。
    pub(super) async fn reap_words(&mut self) -> bool {
        let sending = &mut self.visits.sending;
        let done: Vec<Sending> = sending
            .extract_if(.., |sending| sending.task.is_finished())
            .collect();
        let changed = !done.is_empty();
        for Sending { id, text, task } in done {
            let result = task.await.map_err(|error| error.to_string());
            if let Err(error) = result.and_then(|result| result) {
                self.put_back(&id, vec![text]);
                let item = Item::error(format!("没能送到子代理：{error}"));
                self.here_mut().transcript.push(item);
            }
        }
        changed
    }

    /// 接上正在看的子代理后来发生的事。返回是否需要重画。
    pub(crate) fn poll_visit(&mut self) -> bool {
        let Some(visit) = &mut self.visit else {
            return false;
        };
        // 先看它在不在，再取事件：不在了的话，它做过的事都已经送来了。
        let member = self.subagents.as_ref().and_then(|subagents| {
            let mut members = subagents.list().into_iter();
            members.find(|member| member.id == visit.id)
        });
        let (now, chat) = (self.motion.now, &mut visit.conversation);
        let mut changed = false;
        while let Ok((at, event)) = visit.events.try_recv() {
            chat.apply(event, at, now);
            changed = true;
        }

        let running = member.is_some();
        let started = member.and_then(|member| member.started);
        let since = started.map(|started| now.saturating_sub(started.elapsed()));
        changed |= since.is_some() != chat.busy;
        chat.follow(since);

        // 它停下了还排着的，就是没有读到；正要交给它的不算。
        if !running {
            let sending: Vec<&str> = self.visits.sending_to(&visit.id).collect();
            let queued = chat.queued_messages.steering.iter();
            let unread = queued.filter(|text| !sending.contains(&text.as_str()));
            let unread: Vec<String> = unread.cloned().collect();
            changed |= !unread.is_empty();
            let id = visit.id.clone();
            self.put_back(&id, unread);
        }
        changed
    }
}
