//! 目标现在怎么样。跟着会话里的条目走：平时新写一条就接着算，续接和换分支时从头重算。

use crate::{
    note::{Event, Note, Spent},
    wording::cut,
};
use ahx_core::{AssistantMessage, Entry, EntryPayload, Message, ReplyUsage, StopReason, Usage};
use std::time::Duration;

/// 请求一直失败时停多久再试：第一次、第二次……之后都照最后一个。
/// 真实的断线短的几分钟，长的四个多小时。
const PAUSES: [Duration; 5] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
];

const MAX_ERROR: usize = 300;

/// 一个时刻。等用户回答提问的时间不算在用时里，所以连同累计等过多久一起记。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Moment {
    pub(crate) unix_ms: u64,
    pub(crate) waited: Duration,
}

impl Moment {
    fn since(self, start: Self) -> Duration {
        let wall = Duration::from_millis(self.unix_ms.saturating_sub(start.unix_ms));
        wall.saturating_sub(self.waited.saturating_sub(start.waited))
    }
}

/// 有一轮在跑，或者在等后台时才走的表。
#[derive(Clone, Debug, Default)]
struct Clock {
    running: Option<Moment>,
    /// 停着的时候来了通知。为它起了一轮的话，那一轮从这时算起；只是记下来的不算。
    arrived: Option<Moment>,
}

impl Clock {
    fn start(&mut self, now: Moment) {
        let start = self.arrived.take().unwrap_or(now);
        self.running.get_or_insert(start);
    }

    fn arrive(&mut self, now: Moment) {
        if self.running.is_none() {
            self.arrived = Some(now);
        }
    }

    /// 停下，返回走了多久。
    fn stop(&mut self, now: Moment) -> Duration {
        self.arrived = None;
        let running = self.running.take();
        running.map_or(Duration::ZERO, |start| now.since(start))
    }

    fn read(&self, now: Moment) -> Duration {
        self.running
            .map_or(Duration::ZERO, |start| now.since(start))
    }
}

/// 连着失败的几次请求；成功一次就重新数。
#[derive(Clone, Debug, Default)]
struct Failing {
    count: usize,
    billed: usize,
    error: String,
}

impl Failing {
    fn add(&mut self, reply: &AssistantMessage) {
        self.count += 1;
        self.billed += usize::from(reply.usage != Usage::default());
        self.error = reply.error_message.clone().unwrap_or_default();
    }

    /// 值得过一阵再试。多半都计了费的不算，例如每次都拒绝回答：再试只会接着花钱。
    fn may_pass(&self) -> bool {
        self.count > 0 && self.billed * 2 <= self.count
    }
}

/// 请求一直失败，停下来了，过一阵自己再试。
#[derive(Clone, Debug)]
pub(crate) struct Stall {
    pub(crate) error: String,
    pub(crate) pause: Duration,
    /// 到什么时候（Unix 毫秒）。
    pub(crate) until: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct Active {
    pub(crate) id: String,
    pub(crate) condition: String,
    /// 什么时候设下的。
    pub(crate) set: Moment,
    /// 最近一次评估说还差什么，或者在等什么。
    pub(crate) missing: Option<String>,
    /// 停下来等用户了，附带原因。
    pub(crate) paused: Option<String>,
    /// 这一轮结束在等后台的事。
    pub(crate) waiting: bool,
    /// 用户上次说话之后，提醒过几次去看后台。
    pub(crate) check_ins: usize,
    pub(crate) stall: Option<Stall>,
    /// 用户上次说话、上次评估成了之后，这样自己再试过几次。后台的结果另起的一轮不算，
    /// 不然断线时接连来几个，间隔一下就拉到最长。
    resumes: usize,
    failing: Failing,
    /// 最近一次压缩之后，上下文里有没有再写过目标是什么。
    pub(crate) told: bool,
    /// 连着几次说没达成，之间没有用过工具。
    idle_checks: usize,
    worked: bool,
    /// 不含表上正在走的这一段。
    spent: Spent,
    clock: Clock,
}

impl Active {
    fn new(id: String, condition: String, now: Moment) -> Self {
        Self {
            id,
            condition,
            set: now,
            missing: None,
            paused: None,
            waiting: false,
            check_ins: 0,
            stall: None,
            resumes: 0,
            failing: Failing::default(),
            told: true,
            idle_checks: 0,
            worked: false,
            spent: Spent::default(),
            clock: Clock {
                running: Some(now),
                arrived: None,
            },
        }
    }

    pub(crate) fn spent(&self, now: Moment) -> Spent {
        let time = self.spent.time + self.clock.read(now);
        Spent { time, ..self.spent }
    }

    /// 算上现在这一次，连着几次说没达成却没有动过手。
    pub(crate) fn idle_checks(&self) -> usize {
        if self.worked { 1 } else { self.idle_checks + 1 }
    }

    /// 开始请求模型了。
    fn work(&mut self, now: Moment) {
        self.waiting = false;
        self.stall = None;
        self.clock.start(now);
    }

    fn stop_for_a_while(&mut self, error: String, now: Moment) {
        let pause = PAUSES[self.resumes.min(PAUSES.len() - 1)];
        self.stall = Some(Stall {
            // 有的网关回一整页 HTML。
            error: cut(&error, MAX_ERROR),
            pause,
            until: now.unix_ms + pause.as_millis() as u64,
        });
    }

    fn spend(&mut self, reply: &ReplyUsage, price: Option<f64>) {
        self.spent.add(&reply.usage, price);
    }

    /// 会话里又记了一条目标的事。
    fn note(&mut self, note: Note, now: Moment) {
        self.waiting = note.event == Event::Waiting;
        // 评估问成了。
        if matches!(note.event, Event::NotYet | Event::Waiting | Event::Paused) {
            self.resumes = 0;
        }
        match note.event {
            Event::NotYet => {
                self.idle_checks = self.idle_checks();
                self.worked = false;
                self.paused = None;
                self.missing = Some(note.reason);
            }
            // 等着不算没动手。
            Event::Waiting => self.missing = Some(note.reason),
            Event::Paused => {
                self.paused = Some(note.reason);
                if !note.missing.is_empty() {
                    self.missing = Some(note.missing);
                }
            }
            Event::Unchecked => self.stop_for_a_while(note.reason, now),
            Event::Resumed => self.resumes += 1,
            Event::CheckIn => self.check_ins += 1,
            _ => {}
        }
        // 每一条里都写着目标是什么。
        self.told = true;
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    /// 历史读完了，之后的条目是刚发生的。
    live: bool,
    pub(crate) goal: Option<Active>,
    /// 打开会话之后结束的，是怎么结束的，以及理由；用户去掉的不算。
    pub(crate) ended: Option<(Event, String)>,
}

impl State {
    /// 会话里的下一条。`price` 算一条回复的费用。
    pub(crate) fn read(
        &mut self,
        entry: &Entry,
        now: Moment,
        price: impl Fn(&ReplyUsage) -> Option<f64>,
    ) {
        if let EntryPayload::Message(Message::Custom(message)) = &entry.payload
            && let Some(note) = Note::read(message)
        {
            self.note(note, now, price);
            return;
        }
        let Some(goal) = &mut self.goal else {
            return;
        };
        match &entry.payload {
            EntryPayload::Message(message) => match message {
                Message::User(_) | Message::UserWithImages { .. } => {
                    goal.paused = None;
                    goal.idle_checks = 0;
                    goal.check_ins = 0;
                    goal.resumes = 0;
                    goal.failing = Failing::default();
                    // 之前来的通知没有起过一轮。
                    goal.clock.arrived = None;
                    goal.work(now);
                }
                Message::Assistant(reply) => {
                    let used = ReplyUsage::from(reply);
                    goal.spend(&used, price(&used));
                    goal.work(now);
                    match reply.stop_reason {
                        StopReason::Error => goal.failing.add(reply),
                        _ => goal.failing = Failing::default(),
                    }
                }
                Message::ToolResult(result) | Message::ToolResultWithImages { result, .. } => {
                    for used in &result.asked {
                        goal.spend(used, price(used));
                    }
                    goal.worked = true;
                    goal.work(now);
                }
                Message::Custom(_) => goal.clock.arrive(now),
                _ => {}
            },
            EntryPayload::Compaction(compaction) => {
                goal.told = false;
                for reply in &compaction.asked {
                    goal.spend(reply, price(reply));
                }
            }
            EntryPayload::CompactionFailure { asked, .. } => {
                for reply in asked {
                    goal.spend(reply, price(reply));
                }
            }
            // 等后台的时候，表接着走。
            EntryPayload::TurnStatus { .. } if !goal.waiting => {
                goal.spent.time += goal.clock.stop(now);
                if goal.failing.may_pass() {
                    let error = goal.failing.error.clone();
                    goal.stop_for_a_while(error, now);
                }
            }
            _ => {}
        }
    }

    fn note(&mut self, note: Note, now: Moment, price: impl Fn(&ReplyUsage) -> Option<f64>) {
        if note.event == Event::Set {
            self.ended = None;
            self.goal = Some(Active::new(note.goal, note.condition, now));
            return;
        }
        let current = self.goal.as_mut();
        let Some(goal) = current.filter(|goal| goal.id == note.goal) else {
            return;
        };
        if self.live {
            // 一路算下来的才全：记录里的数字是写好时取的，放进会话之前可能又压缩过。
            goal.spent.turns = note.spent.turns;
            for reply in &note.asked {
                goal.spend(reply, price(reply));
            }
        } else {
            // 之前的条目可能已经压掉了，数字以记录里的为准。
            goal.spent = note.spent;
            goal.clock.stop(now);
            goal.clock.start(now);
        }
        match note.event {
            Event::Met | Event::Limit | Event::Impossible => {
                self.goal = None;
                self.ended = Some((note.event, note.reason));
            }
            Event::Cleared => self.goal = None,
            _ => goal.note(note, now),
        }
    }

    /// 从历史里重算完了，`last` 是最后一条的时间。之后的时间等有一轮跑起来才接着算，
    /// 停着的也不自己再试；历史里缺了普通的工具结果和用户的话，数不清的从头数。
    pub(crate) fn settle(&mut self, last: Moment) {
        self.live = true;
        self.ended = None;
        if let Some(goal) = &mut self.goal {
            goal.spent.time += goal.clock.stop(last);
            goal.idle_checks = 0;
            goal.check_ins = 0;
            goal.stall = None;
            goal.resumes = 0;
            goal.failing = Failing::default();
        }
    }

    /// 即将请求模型。
    pub(crate) fn work(&mut self, now: Moment) {
        if let Some(goal) = &mut self.goal {
            goal.work(now);
        }
    }

    /// 子代理的一条回复，不在这个会话的条目里。
    pub(crate) fn spend(&mut self, reply: &ReplyUsage, price: Option<f64>) {
        if let Some(goal) = &mut self.goal {
            goal.spend(reply, price);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahx_core::{
        AssistantMessage, CompactionEntry, CustomMessage, StopReason, ToolResultMessage, Usage,
        UserMessage,
    };

    /// 发生的事和时间（秒）。
    enum Seen {
        Said,
        Replied,
        /// 后台的事有了结果，或者只是记了一条。
        Told,
        Compacted,
        Ended,
        Noted(Event),
    }

    fn after(events: &[(u64, Seen)]) -> State {
        let mut state = State::default();
        for (seconds, seen) in events {
            let now = at(*seconds, 0);
            let payload = match seen {
                Seen::Said => EntryPayload::Message(Message::User(UserMessage {
                    content: "go on".into(),
                })),
                Seen::Replied => EntryPayload::Message(Message::Assistant(AssistantMessage {
                    api: None,
                    provider: None,
                    model: None,
                    content: Vec::new(),
                    usage: Usage::default(),
                    stop_reason: StopReason::Stop,
                    error_message: None,
                })),
                Seen::Told => EntryPayload::Message(Message::Custom(CustomMessage {
                    custom_type: "job".into(),
                    content: "done".into(),
                    display: true,
                    details: None,
                })),
                Seen::Compacted => EntryPayload::Compaction(CompactionEntry {
                    summary: String::new(),
                    first_kept_entry_id: String::new(),
                    tokens_before: 0,
                    asked: Vec::new(),
                    details: None,
                    from_hook: None,
                    system_message: None,
                }),
                Seen::Ended => EntryPayload::TurnStatus {
                    outcome: "done".into(),
                    ended_at: String::new(),
                    duration_ms: 0,
                    total_tokens: 0,
                    rounds: 1,
                },
                Seen::Noted(event) => {
                    let goal = state.goal.as_ref();
                    let spent = goal.map(|goal| goal.spent(now)).unwrap_or_default();
                    let note = Note::new(*event, "1", "tests pass", spent);
                    EntryPayload::Message(Message::Custom(note.message(String::new())))
                }
            };
            let entry = Entry {
                id: seconds.to_string(),
                parent_id: None,
                timestamp: String::new(),
                timestamp_ms: now.unix_ms,
                payload,
            };
            state.read(&entry, now, |_| None);
        }
        state
    }

    fn at(seconds: u64, waited: u64) -> Moment {
        Moment {
            unix_ms: seconds * 1_000,
            waited: Duration::from_secs(waited),
        }
    }

    fn time(state: &State, now: Moment) -> u64 {
        state.goal.as_ref().unwrap().spent(now).time.as_secs()
    }

    #[test]
    fn time_runs_only_while_a_turn_does() {
        use Seen::*;
        let state = after(&[(100, Noted(Event::Set)), (110, Replied)]);
        assert_eq!(time(&state, at(115, 0)), 15);
        // 等用户回答提问的时间不算。
        assert_eq!(time(&state, at(115, 6)), 9);

        let mut events = vec![(100, Noted(Event::Set)), (110, Replied), (120, Ended)];
        assert_eq!(time(&after(&events), at(500, 0)), 20);
        // 只是记下来一条，没有为它起一轮。
        events.push((200, Told));
        assert_eq!(time(&after(&events), at(500, 0)), 20);
        events.extend([(300, Said), (310, Ended)]);
        assert_eq!(time(&after(&events), at(500, 0)), 30);
        // 为它起了一轮，从它送到时算起，不是从得到回复时。
        events.extend([(400, Told), (450, Replied), (460, Ended)]);
        assert_eq!(time(&after(&events), at(500, 0)), 90);
    }

    #[test]
    fn time_keeps_running_while_waiting_for_the_background() {
        use Seen::*;
        let mut events = vec![
            (0, Noted(Event::Set)),
            (10, Replied),
            (12, Noted(Event::Waiting)),
            (13, Ended),
        ];
        assert_eq!(time(&after(&events), at(60, 0)), 60);
        events.extend([(100, Told), (110, Replied), (111, Noted(Event::NotYet))]);
        assert_eq!(time(&after(&events), at(120, 0)), 120);
        assert!(!after(&events).goal.unwrap().waiting);
    }

    #[test]
    fn nothing_runs_right_after_the_session_is_opened() {
        use Seen::*;
        let events = [
            (0, Noted(Event::Set)),
            (10, Noted(Event::Waiting)),
            (30, Told),
        ];
        let mut state = after(&events);
        state.settle(at(30, 0));
        assert_eq!(time(&state, at(9_000, 0)), 30);
        state.work(at(9_000, 0));
        assert_eq!(time(&state, at(9_005, 0)), 35);
    }

    #[test]
    fn after_a_compaction_any_record_tells_the_goal_again() {
        use Seen::*;
        let compacted = || vec![(0, Noted(Event::Set)), (1, Compacted)];
        assert!(!after(&compacted()).goal.unwrap().told);
        for event in [
            Event::NotYet,
            Event::Waiting,
            Event::Paused,
            Event::CheckIn,
            Event::Reminder,
        ] {
            let mut events = compacted();
            events.push((2, Noted(event)));
            assert!(after(&events).goal.unwrap().told, "{event:?}");
        }
    }

    /// 记录里的数字是写好时取的，放进会话之前可能又压缩过：平时接着自己的数往下加，重建时才照它。
    #[test]
    fn numbers_come_from_a_record_only_when_history_is_read() {
        let used = |tokens| ReplyUsage {
            usage: Usage {
                total_tokens: tokens,
                ..Usage::default()
            },
            ..ReplyUsage::default()
        };
        let entry = |payload| Entry {
            id: String::new(),
            parent_id: None,
            timestamp: String::new(),
            timestamp_ms: 0,
            payload,
        };
        let price = |reply: &ReplyUsage| Some(reply.usage.total_tokens as f64);
        let compaction = entry(EntryPayload::Compaction(CompactionEntry {
            summary: String::new(),
            first_kept_entry_id: String::new(),
            tokens_before: 0,
            asked: vec![used(100)],
            details: None,
            from_hook: None,
            system_message: None,
        }));
        let mut spent = Spent {
            turns: 1,
            time: Duration::from_secs(10),
            ..Spent::default()
        };
        spent.add(&used(7).usage, Some(7.0));
        let mut note = Note::new(Event::NotYet, "1", "tests pass", spent);
        note.asked.push(used(7));
        let checked = entry(EntryPayload::Message(Message::Custom(
            note.message(String::new()),
        )));

        for (live, tokens, seconds) in [(true, 107, 30), (false, 7, 10)] {
            let mut state = after(&[(0, Seen::Noted(Event::Set))]);
            state.live = live;
            state.read(&compaction, at(20, 0), price);
            state.read(&checked, at(30, 0), price);
            let spent = state.goal.unwrap().spent(at(30, 0));
            assert_eq!((spent.turns, spent.tokens), (1, tokens));
            assert_eq!(spent.cost, Some(tokens as f64));
            assert_eq!(spent.time.as_secs(), seconds);
        }
    }

    /// 工具自己另发的请求，例如联网搜索，也算目标花的。
    #[test]
    fn what_a_tool_asks_for_counts_towards_the_goal() {
        let asked = |tokens| ReplyUsage {
            usage: Usage {
                total_tokens: tokens,
                ..Usage::default()
            },
            ..ReplyUsage::default()
        };
        let result = Entry {
            id: String::new(),
            parent_id: None,
            timestamp: String::new(),
            timestamp_ms: 0,
            payload: EntryPayload::Message(Message::ToolResult(ToolResultMessage {
                tool_call_id: "call".into(),
                tool_name: "web_search".into(),
                content: String::new(),
                details: None,
                is_error: true,
                asked: [30, 12].map(asked).into(),
            })),
        };
        let price = |reply: &ReplyUsage| Some(reply.usage.total_tokens as f64);
        let mut state = after(&[(0, Seen::Noted(Event::Set))]);
        state.read(&result, at(1, 0), price);
        let spent = state.goal.unwrap().spent(at(1, 0));
        assert_eq!((spent.tokens, spent.cost), (42, Some(42.0)));
    }

    #[test]
    fn a_late_record_of_an_earlier_goal_is_ignored() {
        use Seen::*;
        let mut state = after(&[(0, Noted(Event::Set))]);
        let late = Note::new(Event::Cleared, "0", "lint is clean", Spent::default());
        state.note(late, at(1, 0), |_| None);
        assert!(state.goal.is_some());
        let own = Note::new(Event::Cleared, "1", "tests pass", Spent::default());
        state.note(own, at(2, 0), |_| None);
        assert!(state.goal.is_none());
    }
}
