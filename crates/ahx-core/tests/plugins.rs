//! 插件钩子的语义：状态跟随分支、请求边界上的插话、启用条件。
use ahx_core::{
    Agent, AgentConfig, AgentEvent, AgentQueue, AssistantMessage, Boundary, CancellationToken,
    CompactionSettings, CompletionRequest, ContentBlock, CustomMessage, Entry, EntryPayload,
    Message, Model, ModelError, Plugin, PluginManifest, PluginView, SessionId, StopReason,
    TextSink, Tone, Tool, ToolCall, ToolContext, ToolDefinition, ToolError, ToolOutput,
    ToolRegistry, TurnEndReason, Usage, ViewLine, async_trait,
};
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
        id: ahx_core::new_entry_id(),
        name: "plan".into(),
        arguments: json!({ "plan": plan }),
    });
    reply(vec![call], StopReason::ToolUse, 7)
}

/// 状态随工具结果的 details 存盘，从活动分支恢复；压缩后补发一次。
#[derive(Clone, Default)]
struct Plan {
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

    fn load_branch(&self, branch: &[Entry]) {
        *self.current.lock().unwrap() =
            branch.iter().rev().find_map(|entry| match &entry.payload {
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

    fn view(&self) -> PluginView {
        let panel = self
            .current
            .lock()
            .unwrap()
            .iter()
            .map(|plan| ViewLine {
                text: plan.clone(),
                tone: Tone::Active,
            })
            .collect();
        PluginView {
            status: None,
            panel,
        }
    }
}

struct Rig {
    agent: Agent,
    script: Arc<Mutex<Script>>,
    plan: Plan,
}

fn rig(keep_tools: bool) -> Rig {
    let (script, plan) = (Arc::<Mutex<Script>>::default(), Plan::default());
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
    agent.begin_session();
    Rig {
        agent,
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

    fn shown(&self) -> Option<String> {
        let views = self.agent.plugins().views();
        views[0].panel.first().map(|line| line.text.clone())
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
    assert_eq!(rig.shown().as_deref(), Some("second"));

    rig.agent.navigate_to(Some(&first)).unwrap();
    assert_eq!(rig.shown().as_deref(), Some("first"));

    let entries = rig.agent.entries().to_vec();
    rig.agent.start_new_session(SessionId::now_v7());
    assert_eq!(rig.shown(), None);

    rig.agent.replace_session(SessionId::now_v7(), entries);
    assert_eq!(rig.shown().as_deref(), Some("second"));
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
    let entries = rig.agent.entries().to_vec();
    rig.agent.replace_session(SessionId::now_v7(), entries);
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
    assert!(rig.agent.plugins().views().is_empty());
    assert!(rig.agent.plugins().manifests().is_empty());
}
