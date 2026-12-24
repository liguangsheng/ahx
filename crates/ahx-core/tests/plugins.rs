//! 插件钩子的语义：状态跟随分支、请求边界上的插话、启用条件；以及后台的事的结果怎么送达。

mod common;

use ahx_core::{
    Agent, AgentConfig, AgentEvent, AgentQueue, AssistantMessage, Boundary, Branch,
    CancellationToken, CompactionSettings, CompletionRequest, ContentBlock, CustomMessage,
    EntryPayload, History, Message, Model, ModelError, Naming, Plugin, PluginManifest, ReplyUsage,
    SessionId, StopReason, TextSink, Tool, ToolCall, ToolContext, ToolDefinition, ToolError,
    ToolOutput, ToolRegistry, TurnEndReason, Usage, async_trait,
};
use common::Log;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

type Hook = Box<dyn Fn() + Send>;

#[derive(Default)]
struct Script {
    replies: VecDeque<(AssistantMessage, Option<Hook>)>,
    requests: Vec<Vec<String>>,
}

struct Mock(Arc<Mutex<Script>>);

#[async_trait]
impl Model for Mock {
    fn name(&self) -> &str {
        "mock"
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let seen = request
            .messages
            .iter()
            .map(|message| match message {
                Message::User(user) => format!("user:{}", user.content),
                Message::Assistant(reply) => format!("assistant:{}", reply.text()),
                Message::ToolResult(result) => format!("tool:{}", result.content),
                other => panic!("unexpected projected message {other:?}"),
            })
            .collect();
        let (reply, hook) = {
            let mut script = self.0.lock().unwrap();
            script.requests.push(seen);
            script.replies.pop_front().expect("scripted reply")
        };
        if let Some(hook) = hook {
            hook();
        }
        Ok(reply)
    }
}

fn reply(content: Vec<ContentBlock>, stop_reason: StopReason, output: u64) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,
        content,
        usage: Usage {
            output,
            ..Usage::default()
        },
        stop_reason,
        error_message: None,
    }
}

fn say(text: &str) -> AssistantMessage {
    let content = ContentBlock::Text {
        text: text.into(),
        text_signature: None,
    };
    reply(vec![content], StopReason::Stop, 5)
}

fn save_plan(plan: &str) -> AssistantMessage {
    let call = ContentBlock::ToolCall(ToolCall {
        thought_signature: None,
        id: ahx_core::new_entry_id(|_| false),
        name: "plan".into(),
        arguments: json!({ "plan": plan }),
    });
    reply(vec![call], StopReason::ToolUse, 7)
}

/// 状态随工具结果的 details 存盘，从活动分支恢复；压缩后补发一次。
#[derive(Clone, Default)]
struct Plan {
    session: Arc<Mutex<SessionId>>,
    current: Arc<Mutex<Option<String>>>,
    boundaries: Arc<Mutex<Vec<Boundary>>>,
}

struct PlanTool(Plan);

#[async_trait]
impl Tool for PlanTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "plan".into(),
            description: "Save a plan.".into(),
            parameters: json!({"type":"object","properties":{}}),
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        let plan = input["plan"].as_str().unwrap_or_default().to_owned();
        *self.0.current.lock().unwrap() = Some(plan.clone());
        Ok(ToolOutput {
            content: "saved".into(),
            images: vec![],
            details: Some(json!({ "plan": plan })),
        })
    }
}

impl Plugin for Plan {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "plan".into(),
            version: "0".into(),
            description: String::new(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(PlanTool(self.clone()))]
    }

    fn load_branch(&self, history: History<'_>) {
        *self.session.lock().unwrap() = history.session;
        *self.current.lock().unwrap() =
            history.iter().rev().find_map(|entry| match &entry.payload {
                EntryPayload::Message(Message::ToolResult(result))
                    if result.tool_name == "plan" =>
                {
                    Some(result.details.as_ref()?["plan"].as_str()?.to_owned())
                }
                _ => None,
            });
    }

    fn on_boundary(&self, boundary: &Boundary) -> Vec<CustomMessage> {
        self.boundaries.lock().unwrap().push(*boundary);
        let Boundary::Request { compacted, .. } = boundary;
        self.current
            .lock()
            .unwrap()
            .iter()
            .filter(|_| *compacted)
            .map(|plan| CustomMessage {
                custom_type: "plan".into(),
                content: format!("plan is {plan}"),
                display: false,
                details: None,
            })
            .collect()
    }
}

struct Rig {
    agent: Agent,
    log: Log,
    script: Arc<Mutex<Script>>,
    plan: Plan,
}

fn rig(keep_tools: bool) -> Rig {
    let (script, plan) = (Arc::<Mutex<Script>>::default(), Plan::default());
    let log = Log::default();
    let mut tools = ToolRegistry::new();
    tools.register_plugin(plan.clone()).unwrap();
    tools.retain(|_| keep_tools);
    let config = AgentConfig {
        compaction: CompactionSettings {
            keep_recent_tokens: 0,
            ..CompactionSettings::default()
        },
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(Mock(Arc::clone(&script)), tools, config);
    agent.set_log(log.clone());
    agent.begin_session();
    Rig {
        agent,
        log,
        script,
        plan,
    }
}

impl Rig {
    fn then(&self, reply: AssistantMessage) -> &Self {
        self.script.lock().unwrap().replies.push_back((reply, None));
        self
    }

    fn then_with(&self, reply: AssistantMessage, hook: Hook) -> &Self {
        let mut script = self.script.lock().unwrap();
        script.replies.push_back((reply, Some(hook)));
        drop(script);
        self
    }

    async fn turn(&mut self, prompt: &str) -> TurnEndReason {
        self.agent
            .run_turn(prompt, CancellationToken::new(), |_| {})
            .await
            .end_reason
    }

    async fn compact(&mut self) {
        self.then(say("summary")).then(say("summary"));
        self.agent
            .compact(None, CancellationToken::new(), |_| {})
            .await
            .unwrap();
        let mut script = self.script.lock().unwrap();
        script.replies.clear();
        script.requests.clear();
    }

    fn requests(&self) -> Vec<Vec<String>> {
        self.script.lock().unwrap().requests.clone()
    }

    /// 插件恢复出来的计划；它知道的会话总是现在这一个。
    fn current(&self) -> Option<String> {
        assert_eq!(*self.plan.session.lock().unwrap(), self.agent.session_id());
        self.plan.current.lock().unwrap().clone()
    }

    fn boundaries(&self) -> Vec<(usize, u64, bool)> {
        self.plan
            .boundaries
            .lock()
            .unwrap()
            .drain(..)
            .map(|boundary| {
                let Boundary::Request {
                    round,
                    output_tokens,
                    compacted,
                } = boundary;
                (round, output_tokens, compacted)
            })
            .collect()
    }
}

#[tokio::test]
async fn state_follows_the_active_branch_and_session() {
    let mut rig = rig(true);
    rig.then(save_plan("first")).then(say("ok"));
    rig.turn("one").await;
    let first = rig.agent.active_leaf_id().unwrap().to_owned();
    rig.then(save_plan("second")).then(say("ok"));
    rig.turn("two").await;
    assert_eq!(rig.current().as_deref(), Some("second"));

    let entries = rig.log.entries();
    rig.agent.open_branch(Branch::of(&entries, Some(&first)));
    assert_eq!(rig.current().as_deref(), Some("first"));

    rig.agent.start_new_session(SessionId::now_v7());
    assert_eq!(rig.current(), None);

    rig.agent.replace_session(SessionId::now_v7(), entries);
    assert_eq!(rig.current().as_deref(), Some("second"));
}

#[tokio::test]
async fn message_after_compaction_is_logged_and_sent_once_before_the_user() {
    let mut rig = rig(true);
    rig.then(save_plan("ship it")).then(say("ok"));
    rig.turn("one").await;
    rig.compact().await;

    rig.then(say("ok")).then(say("ok"));
    rig.turn("two").await;
    rig.turn("three").await;

    let requests = rig.requests();
    assert_eq!(
        requests[0][requests[0].len() - 2..],
        ["user:plan is ship it", "user:two"]
    );
    let repeats = requests[1]
        .iter()
        .filter(|text| *text == "user:plan is ship it")
        .count();
    assert_eq!(repeats, 1);
    // 隐藏的消息也在日志里：请求内容始终是日志的投影。
    let logged = CustomMessage {
        custom_type: "plan".into(),
        content: "plan is ship it".into(),
        display: false,
        details: None,
    };
    assert!(rig.agent.history().contains(&Message::Custom(logged)));
}

#[tokio::test]
async fn resumed_session_that_ends_with_a_compaction_still_reports_it() {
    let mut rig = rig(true);
    rig.then(save_plan("ship it")).then(say("ok"));
    rig.turn("one").await;
    rig.compact().await;
    let entries = rig.log.entries();
    rig.agent.replace_session(SessionId::now_v7(), entries);
    // 计划在压缩掉的那部分里，照样恢复。
    assert_eq!(rig.current().as_deref(), Some("ship it"));
    rig.boundaries();

    rig.then(say("ok")).then(say("ok"));
    rig.turn("two").await;
    rig.turn("three").await;
    assert_eq!(rig.boundaries(), [(1, 0, true), (1, 5, false)]);
}

#[tokio::test]
async fn rounds_restart_when_the_user_steers() {
    let mut rig = rig(true);
    let queue: AgentQueue = rig.agent.queue_handle();
    let steer: Hook = Box::new(move || {
        queue.steer("adjust");
    });
    rig.then(save_plan("a"))
        .then_with(save_plan("b"), steer)
        .then(save_plan("c"))
        .then(say("ok"));
    rig.turn("go").await;
    assert_eq!(
        rig.boundaries(),
        [(1, 0, false), (2, 7, false), (1, 7, false), (2, 7, false)]
    );
    assert_eq!(rig.requests()[2].last().unwrap(), "user:adjust");
}

#[tokio::test]
async fn cancelled_turn_does_not_reach_the_next_boundary() {
    let mut rig = rig(true);
    let cancellation = CancellationToken::new();
    let cancel = cancellation.clone();
    rig.then(save_plan("a"));
    let result = rig
        .agent
        .run_turn("go", cancellation, move |event| {
            if matches!(event, AgentEvent::ToolCallFinished { .. }) {
                cancel.cancel();
            }
        })
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Interrupted);
    assert_eq!(rig.boundaries().len(), 1);
}

#[tokio::test]
async fn plugin_without_selected_tools_is_inactive() {
    assert_eq!(rig(true).agent.plugins().manifests()[0].name, "plan");

    let mut rig = rig(false);
    rig.then(say("ok"));
    rig.turn("one").await;
    assert!(rig.boundaries().is_empty());
    assert!(rig.agent.plugins().manifests().is_empty());
}

/// 后台的事的结果。
fn notice(text: &str) -> CustomMessage {
    CustomMessage {
        custom_type: "job".into(),
        content: text.into(),
        display: true,
        details: None,
    }
}

/// 模型回复的同时送来一条结果。
fn posting(queue: AgentQueue, text: &'static str) -> Hook {
    Box::new(move || drop(queue.post(notice(text))))
}

#[tokio::test]
async fn notice_while_busy_joins_the_next_request() {
    let mut rig = rig(true);
    let queue = rig.agent.queue_handle();
    let both: Hook = Box::new(move || {
        queue.steer("adjust");
        queue.post(notice("REPORT"));
    });
    rig.then_with(save_plan("a"), both).then(say("ok"));
    rig.turn("go").await;
    // 排在工具结果之后；用户插的话仍是最后一条。
    assert_eq!(
        rig.requests()[1],
        [
            "user:go",
            "assistant:",
            "tool:saved",
            "user:REPORT",
            "user:adjust"
        ]
    );
}

#[tokio::test]
async fn notice_arriving_with_the_last_reply_extends_the_turn() {
    let mut rig = rig(true);
    let hook = posting(rig.agent.queue_handle(), "REPORT");
    rig.then_with(say("bye"), hook).then(say("noted"));
    let result = rig
        .agent
        .run_turn("go", CancellationToken::new(), |_| {})
        .await;
    assert_eq!((result.response.as_str(), result.rounds), ("noted", 2));
    assert_eq!(
        rig.requests()[1],
        ["user:go", "assistant:bye", "user:REPORT"]
    );
}

#[tokio::test]
async fn idle_notices_start_a_turn_of_their_own() {
    let mut rig = rig(true);
    let cancellation = CancellationToken::new;
    assert!(rig.agent.run_queued(cancellation(), |_| {}).await.is_none());

    let queue = rig.agent.queue_handle();
    queue.post(notice("ONE"));
    queue.post(notice("TWO"));
    rig.then(say("noted"));
    let result = rig.agent.run_queued(cancellation(), |_| {}).await.unwrap();
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    // 同时到的合并在一次请求里，不带用户消息。
    assert_eq!(rig.requests(), [["user:ONE", "user:TWO"]]);
    assert!(!queue.has_notices());

    // 用户先说了话，就随那句话送达。
    queue.post(notice("THREE"));
    rig.then(say("ok"));
    rig.turn("next").await;
    let request = rig.requests()[1].clone();
    assert_eq!(request[request.len() - 2..], ["user:THREE", "user:next"]);
}

/// 例如用户自己停掉的子代理：他已经知道了，不值得为它再请求一次。
#[tokio::test]
async fn a_notice_left_for_later_waits_for_the_next_request() {
    let mut rig = rig(true);
    let queue = rig.agent.queue_handle();
    let left = queue.leave(notice("LEFT"));
    let nothing = rig.agent.run_queued(CancellationToken::new(), |_| {}).await;
    assert!(nothing.is_none() && left.waiting());
    rig.then(say("ok"));
    rig.turn("go").await;
    assert_eq!(rig.requests()[0], ["user:LEFT", "user:go"]);
    assert!(!left.waiting());

    // 最后一条回复的同时留下的，也不为它接着请求。
    let hook: Hook = Box::new(move || drop(queue.leave(notice("LATE"))));
    rig.then_with(say("bye"), hook);
    let result = rig
        .agent
        .run_turn("next", CancellationToken::new(), |_| {})
        .await;
    assert_eq!((result.response.as_str(), result.rounds), ("bye", 1));
}

/// 空闲时先记进会话：不请求模型，下一次请求里和直接送达时一样。
#[tokio::test]
async fn a_notice_left_while_idle_can_be_recorded_at_once() {
    let mut rig = rig(true);
    let queue = rig.agent.queue_handle();
    let left = queue.leave(notice("LEFT"));
    assert!(queue.has_only_left() && !queue.has_notices());
    let mut added = 0;
    rig.agent.settle_notices(|event| {
        added += usize::from(matches!(event, AgentEvent::MessageAdded { .. }));
    });
    assert_eq!(added, 1);
    assert!(!left.waiting() && !queue.has_only_left());
    assert!(rig.requests().is_empty());

    // 前面还有要起一轮的在排队时不动，次序不能颠倒。
    let posted = queue.post(notice("POSTED"));
    queue.leave(notice("LATER"));
    assert!(!queue.has_only_left());
    rig.agent.settle_notices(|_| {});
    assert!(posted.waiting());

    rig.then(say("ok"));
    rig.turn("go").await;
    assert_eq!(
        rig.requests(),
        [["user:LEFT", "user:POSTED", "user:LATER", "user:go"]]
    );
}

#[tokio::test]
async fn an_attributed_interjection_is_read_like_any_other() {
    let mut rig = rig(true);
    let queue = rig.agent.queue_handle();
    let said = |text: &str| CustomMessage {
        custom_type: "user".into(),
        ..notice(text)
    };
    let first = queue.steer_as(said("ONE"), "ONE");
    let unsaid = queue.steer_as(said("NEVER MIND"), "NEVER MIND");
    queue.steer("two");
    assert_eq!(queue.snapshot().steering, ["ONE", "NEVER MIND", "two"]);
    assert!(queue.retract(&unsaid) && !queue.retract(&unsaid));
    assert!(first.waiting() && !unsaid.waiting());

    rig.then(say("a")).then(say("b"));
    let mut added = Vec::new();
    let result = rig
        .agent
        .run_queued(CancellationToken::new(), |event| {
            if let AgentEvent::MessageAdded { message } = event {
                added.push(message);
            }
        })
        .await;
    assert_eq!(result.unwrap().rounds, 2);
    assert_eq!(
        rig.requests(),
        [
            vec!["user:ONE"],
            vec!["user:ONE", "assistant:a", "user:two"]
        ]
    );
    // 会话里留着来历。
    let [Message::Custom(message), ..] = added.as_slice() else {
        panic!("{added:?}");
    };
    assert_eq!(message.custom_type, "user");
    assert!(!first.waiting() && !queue.retract(&first));
}

#[tokio::test]
async fn notices_do_not_reach_another_session() {
    let mut rig = rig(true);
    let queue = rig.agent.queue_handle();
    queue.post(notice("STALE"));
    rig.agent.start_new_session(SessionId::now_v7());
    queue.post(notice("STALE"));
    rig.agent
        .replace_session(SessionId::now_v7(), Branch::default());
    rig.then(say("ok"));
    rig.turn("fresh").await;
    assert_eq!(rig.requests(), [["user:fresh"]]);
}

/// 自动起的会话名：一轮当中也按次序记下，模型看不到；空闲时马上记；用户先起了的以用户的为准。
#[tokio::test]
async fn a_given_name_is_recorded_in_order_with_what_it_cost() {
    let asked = vec![ReplyUsage {
        usage: Usage {
            total_tokens: 9,
            ..Usage::default()
        },
        ..ReplyUsage::default()
    }];
    let naming = |name: &str| Naming {
        name: Some(name.into()),
        asked: asked.clone(),
    };
    let recorded = |name: &str| EntryPayload::SessionInfo {
        name: Some(name.into()),
        asked: asked.clone(),
    };
    let mut rig = rig(true);
    let queue = rig.agent.queue_handle();
    let given = naming("起好的\n名字");
    let handle = queue.clone();
    let give: Hook = Box::new(move || handle.name(given.clone()));
    rig.then_with(save_plan("x"), give).then(say("ok"));
    rig.turn("one").await;
    let entries = rig.log.entries();
    let at = |wanted: &EntryPayload| entries.iter().position(|entry| entry.payload == *wanted);
    let at = at(&recorded("起好的 名字")).unwrap();
    assert!(matches!(
        entries[at - 1].payload,
        EntryPayload::Message(Message::ToolResult(_))
    ));
    for pair in entries.windows(2) {
        assert_eq!(pair[1].parent_id.as_ref(), Some(&pair[0].id));
    }
    assert!(!rig.requests()[1].join("\n").contains("名字"));

    queue.name(naming("空闲时"));
    let mut events = Vec::new();
    rig.agent.settle_notices(|event| events.push(event));
    let [event @ AgentEvent::EntryAppended { entry }] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(entry.payload, recorded("空闲时"));
    assert_eq!(event.replies(), asked);

    queue.name(naming("自动的"));
    let own = rig.agent.record_session_name(Some(" 用户的 ".into()));
    assert_eq!(own.as_deref(), Some("用户的"));
    assert_eq!(
        rig.log.entries().last().unwrap().payload,
        recorded("用户的")
    );
    rig.agent.settle_notices(|event| panic!("{event:?}"));
}
