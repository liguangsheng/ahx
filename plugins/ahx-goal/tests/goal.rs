//! 从设下目标到结束，由脚本扮演模型。

use ahx_core::{
    Agent, AgentConfig, AgentEvent, AgentQueue, AssistantMessage, Branch, CancellationToken,
    CompactionSettings, CompletionRequest, ContentBlock, CustomMessage, EntryPayload, Message,
    Model, ModelError, ReplyUsage, RetryConfig, RetryStrategy, StopReason, TextSink, ThinkingLevel,
    Tool, ToolCall, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolRegistry,
    TurnEndReason, TurnResult, Usage, async_trait,
};
use ahx_crew::{Crew, Ending, Hired, Order, Recruiter, Report, Stopper, Tools};
use ahx_goal::{Goal, KIND, Outcome, Running, Surroundings};
use ahx_view::{Call, Output, Record};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

type Hook = Box<dyn FnOnce() + Send>;

/// 模型的一次反应。
enum Turn {
    Says(String),
    /// 想了一阵，什么也没说。
    Thinks,
    /// 用一次工具。
    Works,
    /// 没有回复，不计费。
    Fails(&'static str),
    /// 拒绝回答，照样计费。
    Refuses,
    /// 做一件事，然后一直不回答。
    Hangs(Hook),
}

#[derive(Default)]
struct Script {
    turns: VecDeque<Turn>,
    /// 每次请求的全部消息。
    requests: Vec<Vec<String>>,
}

struct Mock(Arc<Mutex<Script>>);

#[async_trait]
impl Model for Mock {
    fn name(&self) -> &str {
        "mock"
    }

    fn provider(&self) -> Option<&str> {
        Some("here")
    }

    fn model_id(&self) -> Option<&str> {
        Some("mock-1")
    }

    fn context_window(&self) -> u64 {
        100_000
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let messages = request.messages.iter().map(|message| match message {
            Message::User(user) => format!("user:{}", user.content),
            Message::Assistant(reply) => format!("assistant:{}", reply.text()),
            Message::ToolResult(result) => format!("tool:{}", result.content),
            other => panic!("unexpected projected message {other:?}"),
        });
        let turn = {
            let mut script = self.0.lock().unwrap();
            script.requests.push(messages.collect());
            script.turns.pop_front().expect("scripted turn")
        };
        if matches!(turn, Turn::Refuses) {
            return Ok(AssistantMessage {
                api: None,
                provider: None,
                model: None,
                content: Vec::new(),
                usage: Usage {
                    total_tokens: 1_000,
                    ..Usage::default()
                },
                stop_reason: StopReason::Error,
                error_message: Some("The model refused".into()),
            });
        }
        let (content, stop_reason) = match turn {
            Turn::Refuses => unreachable!(),
            Turn::Says(text) => {
                let text_signature = None;
                let text = ContentBlock::Text {
                    text,
                    text_signature,
                };
                (text, StopReason::Stop)
            }
            Turn::Thinks => {
                let thought = ContentBlock::Thinking {
                    thinking: "hm".into(),
                    thinking_signature: None,
                    redacted: false,
                };
                (thought, StopReason::Stop)
            }
            Turn::Works => {
                let call = ToolCall {
                    id: ahx_core::new_entry_id(|_| false),
                    name: "work".into(),
                    arguments: json!({}),
                    thought_signature: None,
                };
                (ContentBlock::ToolCall(call), StopReason::ToolUse)
            }
            Turn::Fails(error) => return Err(ModelError::Api(error.into())),
            Turn::Hangs(hook) => {
                hook();
                return std::future::pending().await;
            }
        };
        Ok(AssistantMessage {
            api: None,
            provider: None,
            model: None,
            content: vec![content],
            usage: Usage {
                input: 900,
                output: 100,
                total_tokens: 1_000,
                ..Usage::default()
            },
            stop_reason,
            error_message: None,
        })
    }
}

struct Work;

#[async_trait]
impl Tool for Work {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "work".into(),
            description: "Work.".into(),
            parameters: json!({"type":"object","properties":{}}),
        }
    }

    async fn execute(&self, _: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput {
            content: "worked".into(),
            images: vec![],
            details: None,
        })
    }
}

/// 每条回复一分钱，后台有什么由测试定。
#[derive(Clone, Default)]
struct Around(Arc<Mutex<Vec<Running>>>);

impl Surroundings for Around {
    fn price(&self, _: &ReplyUsage) -> Option<f64> {
        Some(0.01)
    }

    /// 只写差了几天，看得出给的是哪个时刻就行。
    fn local_time(&self, unix_ms: u64) -> String {
        let days = ahx_core::now_unix_ms().saturating_sub(unix_ms) / 86_400_000;
        format!("day -{days}")
    }

    fn running(&self) -> Vec<Running> {
        self.0.lock().unwrap().clone()
    }

    fn waited(&self) -> Duration {
        Duration::ZERO
    }
}

/// 造复核用的子代理，照自己的脚本回答。
#[derive(Clone, Default)]
struct Bench {
    script: Arc<Mutex<Script>>,
    orders: Arc<Mutex<Vec<Order>>>,
}

impl Recruiter for Bench {
    fn hire(&self, _: &str, order: &Order) -> Result<Hired, String> {
        self.orders.lock().unwrap().push(order.clone());
        let mut registry = ToolRegistry::new();
        registry.register_tools(vec![Box::new(Work)]).unwrap();
        let model = Mock(Arc::clone(&self.script));
        let config = AgentConfig {
            retry: no_retry(),
            ..AgentConfig::default()
        };
        Ok(Hired {
            agent: Agent::new(model, registry, config),
            model: None,
            transcript: None,
        })
    }

    fn recall(&self, _: &str) -> Result<Hired, String> {
        Err("gone".into())
    }

    fn heard(&self, _: &str, _: &AgentEvent) {}

    fn closed(&self, _: &str, _: &mut Agent, _: &TurnResult, _: &Ending, _: Duration) {}

    fn past(&self, _: &str) -> Option<Report> {
        None
    }
}

fn no_retry() -> RetryConfig {
    RetryConfig {
        strategy: RetryStrategy::None,
        ..RetryConfig::default()
    }
}

struct Session {
    agent: Agent,
    goal: Goal,
    crew: Crew,
    queue: AgentQueue,
    around: Around,
    script: Arc<Mutex<Script>>,
    events: Vec<AgentEvent>,
}

impl Session {
    fn new() -> Self {
        let around = Around::default();
        // 没有接上造子代理的一方，复核派不出去，见 `reviewed`。
        let crew = Crew::default();
        let goal = Goal::new(Arc::new(around.clone()), crew.clone());
        let mut registry = ToolRegistry::new();
        registry.register_plugin(goal.clone()).unwrap();
        registry.register_tools(vec![Box::new(Work)]).unwrap();
        let script = Arc::new(Mutex::new(Script::default()));
        let config = AgentConfig {
            system_prompt: "system".into(),
            append_system_prompt: None,
            working_dir: ".".into(),
            max_tool_rounds: None,
            temperature: None,
            thinking_level: ThinkingLevel::Off,
            retry: no_retry(),
            compaction: CompactionSettings {
                keep_recent_tokens: 1,
                ..CompactionSettings::default()
            },
        };
        let agent = Agent::new(Mock(Arc::clone(&script)), registry, config);
        let queue = agent.queue_handle();
        goal.report_to(queue.clone());
        Self {
            agent,
            goal,
            crew,
            queue,
            around,
            script,
            events: Vec::new(),
        }
    }

    /// 达成之前有子代理复核，照 `turns` 回答。
    fn reviewed(turns: impl IntoIterator<Item = Turn>) -> (Self, Bench) {
        let session = Self::new();
        let bench = Bench::default();
        bench.script.lock().unwrap().turns.extend(turns);
        session.crew.set_recruiter(Arc::new(bench.clone()));
        (session, bench)
    }

    /// 一轮结束了，界面记下一条。
    fn end(&mut self) {
        let agent = &mut self.agent;
        agent.record_turn_status("ended".into(), String::new(), 0, 0, 1);
    }

    fn then(&self, turns: impl IntoIterator<Item = Turn>) {
        self.script.lock().unwrap().turns.extend(turns);
    }

    /// 跑排着的那一轮。
    async fn run(&mut self) -> TurnResult {
        let events = &mut self.events;
        let turn = self
            .agent
            .run_queued(CancellationToken::new(), |event| events.push(event));
        let result = turn.await.expect("something is queued");
        assert!(self.script.lock().unwrap().turns.is_empty(), "unused turns");
        result
    }

    async fn say(&mut self, words: &str) -> TurnResult {
        self.queue.steer(words);
        self.run().await
    }

    fn requests(&self) -> Vec<Vec<String>> {
        self.script.lock().unwrap().requests.clone()
    }

    /// 会话里目标的各条消息：发生了什么，和给模型看的话。
    fn notes(&self) -> Vec<(String, String)> {
        let entries = self.agent.entries().iter();
        let notes = entries.filter_map(|entry| match &entry.payload {
            EntryPayload::Message(Message::Custom(message)) if message.custom_type == KIND => {
                let details = message.details.as_ref()?;
                Some((details["event"].as_str()?.into(), message.content.clone()))
            }
            _ => None,
        });
        notes.collect()
    }

    fn note_events(&self) -> Vec<String> {
        self.notes().into_iter().map(|(event, _)| event).collect()
    }

    /// 从头看一遍会话，得到另一份状态。
    fn reopened(&self) -> Session {
        let mut other = Session::new();
        let branch = Branch::from(self.agent.entries().to_vec());
        other.agent.open_branch(branch);
        other
    }
}

fn says(text: &str) -> Turn {
    Turn::Says(text.into())
}

fn verdict(fields: Value) -> Turn {
    Turn::Says(fields.to_string())
}

fn not_yet(reason: &str) -> Turn {
    verdict(json!({"parts": [], "failing": "none", "ok": false, "reason": reason}))
}

fn met(reason: &str) -> Turn {
    verdict(json!({"parts": [], "failing": "none", "ok": true, "reason": reason}))
}

fn waiting(reason: &str) -> Turn {
    verdict(json!({"ok": false, "waiting": true, "reason": reason}))
}

/// 这条消息在对话流里显示的样子。
fn shown(message: &CustomMessage, expanded: bool) -> Option<Record> {
    ahx_goal::record(&Call {
        arguments: &Value::Null,
        output: Some(Output {
            text: &message.content,
            details: message.details.as_ref()?,
        }),
        failed: false,
        expanded,
    })
}

#[tokio::test]
async fn a_goal_keeps_the_turn_going_until_it_is_met() {
    let mut session = Session::new();
    session.goal.set("tests pass and everything is committed");
    // 记进会话才算设下。
    assert_eq!(session.goal.status(), None);
    assert_eq!(
        session.queue.snapshot().steering,
        ["/goal tests pass and everything is committed"]
    );

    session.then([
        says("I think it is done."),
        not_yet("git status still lists 3 files"),
        Turn::Works,
        says("Committed."),
        met("680 passed; git status is empty"),
    ]);
    let result = session.run().await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "Committed.");
    assert_eq!(session.note_events(), ["set", "not_yet", "met"]);
    assert_eq!(session.goal.status(), None);
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));

    let requests = session.requests();
    assert_eq!(requests.len(), 5);
    // 评估接在整段对话后面，前面一字不差；问和答都不留在对话里。
    for (check, before) in [(1, 0), (4, 3)] {
        let (question, conversation) = requests[check].split_last().unwrap();
        assert!(question.contains("a separate reviewer of its work"));
        assert!(question.ends_with("Condition:\ntests pass and everything is committed"));
        let (reply, earlier) = conversation.split_last().unwrap();
        assert_eq!(earlier, requests[before]);
        assert!(reply.starts_with("assistant:"), "{reply}");
    }
    let told = requests[2].last().unwrap();
    assert!(
        told.contains("Goal: tests pass and everything is committed"),
        "{told}"
    );
    assert!(
        told.contains("What is missing: git status still lists 3 files"),
        "{told}"
    );
    assert!(told.contains("not one from the user"), "{told}");
    assert!(
        !requests[4]
            .iter()
            .any(|message| message.contains("separate reviewer")
                && message != requests[4].last().unwrap())
    );

    // 评估的用量也算在这一轮里。
    assert_eq!(result.usage.total_tokens, 5_000);
}

#[tokio::test]
async fn the_check_is_given_the_numbers_it_should_judge_by() {
    let mut session = Session::new();
    session.goal.set("stop after 3 turns or $1");
    session.then([
        says("one"),
        not_yet("a"),
        Turn::Works,
        says("two"),
        verdict(json!({"ok": true, "unfinished": true, "reason": "3 turns are up"})),
    ]);
    session.run().await;

    let requests = session.requests();
    let question = |at: usize| requests[at].last().unwrap().clone();
    assert!(question(1).contains("The goal was set at day -0. Since then: 1 turn, 0s, 1.0k tokens, $0.01. It is now day -0, local time."), "{}", question(1));
    // 上一次评估自己花的也算。
    assert!(
        question(4).contains("2 turns, 0s, 4.0k tokens, $0.04."),
        "{}",
        question(4)
    );
    assert!(
        !question(4).contains("background"),
        "没有在跑的，就不提这种结论"
    );
    assert_eq!(session.note_events(), ["set", "not_yet", "limit"]);
    assert_eq!(
        session.goal.outcome(),
        Some(Outcome::Unmet("3 turns are up".into()))
    );
}

#[tokio::test]
async fn a_model_that_only_talks_is_stopped_after_eight_checks() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    // 中间动过一次手，从那之后重新数。
    session.then([
        says("hm"),
        not_yet("x"),
        Turn::Works,
        says("hm"),
        not_yet("x"),
    ]);
    for _ in 0..7 {
        session.then([says("I cannot go on."), not_yet("tests still fail")]);
    }
    let result = session.run().await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    let events = session.note_events();
    assert_eq!(events.len(), 10);
    assert_eq!(events[8..], ["not_yet", "paused"]);

    // 目标还在；后台的事起的一轮不评估，用户说话之后才继续。
    let status = session.goal.status().unwrap();
    assert_eq!(status.spent.turns, 9);
    assert_eq!(
        status.paused.as_deref(),
        Some("8 checks in a row without any work")
    );
    assert_eq!(status.missing.as_deref(), Some("tests still fail"));
    let told = &session.notes()[9].1;
    assert!(told.contains("Still missing: tests still fail"), "{told}");
    assert!(told.contains("when the user writes again"), "{told}");
    session.queue.post(notice("a job finished"));
    session.then([says("Noted.")]);
    session.run().await;
    session.then([says("Right."), not_yet("x"), says("Done."), met("ok")]);
    session.say("try again").await;
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));
}

fn notice(content: &str) -> CustomMessage {
    CustomMessage {
        custom_type: "job".into(),
        content: content.into(),
        display: true,
        details: None,
    }
}

#[tokio::test]
async fn prose_and_tool_calls_are_answered_and_asked_again() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([
        says("Done."),
        says("Yes, it looks met to me."),
        met("12 passed"),
    ]);
    session.run().await;
    let asked = session.requests().pop().unwrap();
    let [.., question, answer, again] = asked.as_slice() else {
        panic!("{asked:?}");
    };
    assert!(question.contains("Condition:\ntests pass"));
    assert_eq!(answer, "assistant:Yes, it looks met to me.");
    assert!(again.contains("not the JSON object"), "{again}");
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));

    // 调用了工具也不执行，逐个说明不能用。
    session.goal.set("still pass");
    session.then([says("Done."), Turn::Works, Turn::Works]);
    session.run().await;
    let asked = session.requests().pop().unwrap();
    assert!(
        asked
            .last()
            .unwrap()
            .starts_with("tool:Tools are switched off")
    );
    assert!(!asked.contains(&"tool:worked".to_owned()));
    let status = session.goal.status().unwrap();
    assert_eq!(
        status.paused.as_deref(),
        Some("the check gave no usable answer")
    );
    assert_eq!(status.spent.turns, 0, "没有得到结论的不算一次");
    assert_eq!(status.spent.tokens, 3_000, "花掉的照样算");
}

/// 只有思考的回答有的服务端不收，不带上它，原样再问一遍。
#[tokio::test]
async fn an_unspoken_answer_is_asked_again_as_it_was() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([says("Done."), Turn::Thinks, met("12 passed")]);
    session.run().await;
    let requests = session.requests();
    assert_eq!(requests[1], requests[2]);
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));
}

/// 用户让它先停下：不催它接着做，聊几句也不动，说了继续才继续。
#[tokio::test]
async fn the_user_can_hold_the_goal_in_plain_words() {
    let held = || verdict(json!({"ok": false, "held": true, "reason": "you asked it to wait"}));
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([says("Holding."), held()]);
    session.run().await;
    let status = session.goal.status().unwrap();
    assert_eq!(status.paused.as_deref(), Some("you asked it to wait"));

    session.then([says("Because of the lock."), held()]);
    session.say("why this change?").await;
    assert!(session.goal.status().unwrap().paused.is_some());
    session.then([Turn::Works, says("Done."), met("ok")]);
    session.say("go on").await;
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));
    assert_eq!(session.note_events(), ["set", "paused", "paused", "met"]);
}

/// 历史里分不清中间有没有动过手，重新打开之后从头数，不会一上来就停下。
#[tokio::test]
async fn a_reopened_session_counts_idle_checks_afresh() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    for _ in 0..7 {
        session.then([says("I cannot go on."), not_yet("x")]);
    }
    session.then([says("Hm."), Turn::Fails("offline")]);
    session.run().await;

    let mut other = session.reopened();
    // 去掉“停下来等用户”，剩下的和刚跑到一半时一样。
    let branch = other.agent.entries();
    let branch = branch[..branch.len() - 1].to_vec();
    other.agent.open_branch(Branch::from(branch));
    other.queue.post(notice("a job finished"));
    other.then([says("Noted."), not_yet("x"), says("Done."), met("ok")]);
    other.run().await;
    assert_eq!(other.goal.outcome(), Some(Outcome::Met));
}

/// 过多久会再起一轮；一直没有时为 None。
async fn wakes(session: &Session) -> Option<u64> {
    let start = tokio::time::Instant::now();
    while !session.queue.has_notices() {
        if start.elapsed() > Duration::from_secs(48 * 60 * 60) {
            return None;
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    Some(start.elapsed().as_secs() / 60)
}

/// 断线短的几分钟，长的几个小时，都会自己好。
#[tokio::test(start_paused = true)]
async fn an_outage_only_stops_the_goal_for_a_while() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    for minutes in [1, 5, 15, 30, 60, 60] {
        session.then([Turn::Fails("HTTP 502: bad gateway")]);
        session.run().await;
        assert!(session.goal.status().unwrap().retry.is_none(), "还没结束");
        session.end();
        let (_, error) = session.goal.status().unwrap().retry.unwrap();
        assert!(error.contains("HTTP 502"), "{error}");
        assert_eq!(wakes(&session).await, Some(minutes));
    }
    session.then([Turn::Works, says("one"), not_yet("x")]);
    let page: String = format!("HTTP 503: {}", "<br>".repeat(5_000));
    session.then([Turn::Fails(page.leak())]);
    session.run().await;
    let told = &session.requests()[6];
    let told = told.last().unwrap();
    assert!(told.contains("stopped for 1h 0m"), "{told}");
    assert!(told.contains("HTTP 502: bad gateway"), "{told}");
    assert!(told.contains("Goal: tests pass"), "{told}");

    // 好过一次，从头数；用户说了话，就不必再试。
    session.end();
    let (_, error) = session.goal.status().unwrap().retry.unwrap();
    assert!(error.len() < 400, "{}", error.len());
    assert_eq!(wakes(&session).await, Some(1));
    session.then([Turn::Fails("offline")]);
    session.run().await;
    session.end();
    session.then([says("Hello."), met("ok")]);
    session.say("still there?").await;
    session.end();
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));
    assert_eq!(wakes(&session).await, None);
}

/// 断线时后台的结果接连送到，每次另起的一轮也失败：不算自己试过，间隔不变长。
#[tokio::test(start_paused = true)]
async fn other_turns_during_an_outage_do_not_stretch_the_pause() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([Turn::Fails("offline")]);
    session.run().await;
    session.end();
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_secs(20)).await;
        session.queue.post(notice("a job finished"));
        session.then([Turn::Fails("offline")]);
        session.run().await;
        session.end();
    }
    assert_eq!(wakes(&session).await, Some(1));
    session.then([Turn::Fails("offline")]);
    session.run().await;
    session.end();
    assert_eq!(wakes(&session).await, Some(5));
}

/// 干活的请求都好，只有评估一直失败：间隔照样拉长，不能每分钟白跑一轮。
#[tokio::test(start_paused = true)]
async fn a_check_that_fails_is_tried_again_less_and_less_often() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    for minutes in [1, 5, 15] {
        session.then([says("Done."), Turn::Fails("offline")]);
        let result = session.run().await;
        assert_eq!(result.end_reason, TurnEndReason::Completed);
        session.end();
        assert_eq!(session.note_events().pop().unwrap(), "unchecked");
        assert_eq!(wakes(&session).await, Some(minutes));
    }
    let Some(Outcome::Unmet(reason)) = session.goal.outcome() else {
        panic!("not met");
    };
    assert!(reason.contains("offline"), "{reason}");
    session.then([says("Done."), met("ok")]);
    session.run().await;
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));
}

/// 每次都拒绝回答，再试只会接着花钱；用户自己停下的、续接回来的也不自己开始。
#[tokio::test(start_paused = true)]
async fn some_failures_wait_for_the_user() {
    let mut refused = Session::new();
    refused.goal.set("tests pass");
    refused.then([Turn::Refuses]);
    refused.run().await;
    refused.end();
    assert!(refused.goal.status().unwrap().retry.is_none());
    assert_eq!(wakes(&refused).await, None);

    let mut stopped = Session::new();
    stopped.goal.set("tests pass");
    let cancellation = CancellationToken::new();
    let cancel = cancellation.clone();
    stopped.then([Turn::Hangs(Box::new(move || cancel.cancel()))]);
    let turn = stopped.agent.run_queued(cancellation, |_| {});
    turn.await.unwrap();
    stopped.end();
    assert_eq!(wakes(&stopped).await, None);

    let mut offline = Session::new();
    offline.goal.set("tests pass");
    offline.then([Turn::Fails("offline")]);
    offline.run().await;
    offline.end();
    let reopened = offline.reopened();
    assert!(reopened.goal.status().unwrap().retry.is_none());
    assert_eq!(wakes(&reopened).await, None);
}

#[tokio::test]
async fn a_failed_check_pauses_the_goal_until_the_user_speaks() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([says("Done."), Turn::Refuses]);
    let result = session.run().await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(session.note_events(), ["set", "paused"]);
    let Some(Outcome::Unmet(reason)) = session.goal.outcome() else {
        panic!("not met");
    };
    assert!(reason.contains("The model refused"), "{reason}");

    session.then([says("Again."), met("ok")]);
    session.say("I topped it up").await;
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));
}

#[tokio::test(start_paused = true)]
async fn waiting_ends_the_turn_and_looks_in_now_and_then() {
    let mut session = Session::new();
    session.around.0.lock().unwrap().extend([
        Running {
            label: "Full suite".into(),
            kind: "bash".into(),
            time: Some(Duration::from_secs(250)),
        },
        Running {
            label: "Survey".into(),
            kind: "explore subagent".into(),
            time: None,
        },
    ]);
    session.goal.set("tests pass");
    session.then([says("Started them."), waiting("the full suite is running")]);
    session.run().await;
    let question = session.requests().pop().unwrap().pop().unwrap();
    let list = "- Full suite (bash, 4m)\n- Survey (explore subagent, queued)";
    assert!(question.contains(list), "{question}");
    assert!(question.contains("\"waiting\": true"), "{question}");
    let status = session.goal.status().unwrap();
    assert!(status.waiting);
    assert_eq!(status.missing.as_deref(), Some("the full suite is running"));

    // 半小时、一小时、两小时各看一次，之后不再看。
    for minutes in [30, 60, 120] {
        tokio::time::sleep(Duration::from_secs(minutes * 60 - 1)).await;
        assert!(!session.queue.has_notices(), "{minutes}");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(session.queue.has_notices(), "{minutes}");
        session.then([says("Still going."), waiting("the full suite is running")]);
        session.run().await;
        let asked = session.requests();
        let woken = asked[asked.len() - 2].last().unwrap();
        assert!(woken.contains(list), "{woken}");
    }
    tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    assert!(!session.queue.has_notices());

    // 用户说过话，从头数。
    session.then([says("Yes."), waiting("the full suite is running")]);
    session.say("still running?").await;
    tokio::time::sleep(Duration::from_secs(31 * 60)).await;
    assert!(session.queue.has_notices());
    session.then([says("Still going."), waiting("the full suite is running")]);
    session.run().await;

    // 等的东西没有了：既不算在等，也不再去看。
    session.around.0.lock().unwrap().clear();
    assert!(!session.goal.status().unwrap().waiting);
    tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    assert!(!session.queue.has_notices());
}

#[tokio::test]
async fn there_is_no_waiting_for_nothing() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([
        says("Waiting."),
        waiting("the suite"),
        Turn::Works,
        says("Ok."),
        met("ok"),
    ]);
    session.run().await;
    assert_eq!(session.note_events(), ["set", "not_yet", "met"]);
}

#[tokio::test]
async fn removing_the_goal_drops_the_check_in_progress() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    let goal = session.goal.clone();
    let hook = move || assert_eq!(goal.clear().as_deref(), Some("tests pass"));
    session.then([says("Done."), Turn::Hangs(Box::new(hook))]);
    let result = session.run().await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(session.goal.status(), None);

    // 不为它再请求一次；空闲时先记下来，模型下次才读到。
    assert_eq!(session.note_events(), ["set"]);
    assert!(session.queue.has_only_left());
    session.agent.settle_notices(|_| {});
    assert_eq!(session.note_events(), ["set", "cleared"]);
    let looks = looks(&session);
    let removed = (
        "Goal removed".into(),
        "tests pass".into(),
        vec!["tests pass".into()],
    );
    assert_eq!(looks, [removed]);
    assert_eq!(session.reopened().goal.status(), None);

    session.then([says("Hello.")]);
    session.say("hi").await;
    let asked = session.requests().pop().unwrap();
    assert!(
        asked
            .iter()
            .any(|message| message.contains("The user removed the goal"))
    );
    assert_eq!(session.goal.clear(), None);
}

#[tokio::test]
async fn a_goal_still_in_the_queue_can_be_withdrawn() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    assert_eq!(session.goal.clear().as_deref(), Some("tests pass"));
    assert!(session.queue.snapshot().is_empty());
    assert!(!session.queue.has_only_left(), "没有送到过，不必说去掉了");

    // 用户取回去改的，之后就不归它管。
    session.goal.set("lint is clean");
    session.queue.clear();
    assert_eq!(session.goal.clear(), None);

    // 换上新的也算：旧的还在，新的还没送到，两个一起去掉。
    session.goal.set("one");
    session.then([says("Done."), met("ok")]);
    session.run().await;
    session.goal.set("two");
    let goal = session.goal.clone();
    let hook = move || {
        goal.set("three");
        assert_eq!(goal.clear().as_deref(), Some("three"));
    };
    session.then([says("Done."), Turn::Hangs(Box::new(hook))]);
    session.run().await;
    assert_eq!(session.goal.status(), None);
    assert!(session.queue.snapshot().is_empty());
}

#[tokio::test]
async fn a_new_goal_replaces_the_old_one() {
    let mut session = Session::new();
    session.goal.set("one");
    let goal = session.goal.clone();
    // 评到一半用户换了一个：不等评完，马上告诉模型。
    session.then([
        says("Done with one."),
        Turn::Hangs(Box::new(move || goal.set("two"))),
        says("Done with two."),
        met("ok"),
    ]);
    session.run().await;
    assert_eq!(session.note_events(), ["set", "set", "met"]);
    let notes = session.notes();
    assert!(!notes[0].1.contains("replaces"), "{}", notes[0].1);
    assert!(
        notes[1].1.contains("It replaces the earlier goal"),
        "{}",
        notes[1].1
    );

    // 去掉之后马上又设下一个。
    session.goal.set("three");
    session.then([says("Hm."), Turn::Fails("offline")]);
    session.run().await;
    session.goal.clear();
    session.goal.set("four");
    session.then([
        says("On it."),
        not_yet("x"),
        says("Ok."),
        Turn::Fails("offline"),
    ]);
    session.run().await;
    assert_eq!(
        session.note_events()[5..],
        ["cleared", "set", "not_yet", "unchecked"]
    );
    for status in [session.goal.status(), session.reopened().goal.status()] {
        assert_eq!(status.unwrap().condition, "four");
    }

    // 前一个还排着就又设了一个，也要说清楚。
    let mut session = Session::new();
    session.goal.set("one");
    session.goal.set("two");
    session.then([says("On one."), says("Done with two."), met("ok")]);
    session.run().await;
    assert_eq!(session.note_events(), ["set", "set", "met"]);
    let second = &session.notes()[1].1;
    assert!(second.contains("It replaces the earlier goal"), "{second}");
}

#[tokio::test]
async fn the_state_comes_back_from_the_session() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([
        says("one"),
        not_yet("two tests fail"),
        Turn::Works,
        Turn::Works,
        says("two"),
        not_yet("one test fails"),
        says("three"),
        Turn::Fails("offline"),
    ]);
    session.run().await;
    let before = session.goal.status().unwrap();
    assert_eq!(before.spent.turns, 2);
    assert_eq!(before.spent.tokens, 7_000);
    assert!((before.spent.cost.unwrap() - 0.07).abs() < 1e-9);

    // 过了两天再打开。
    let mut other = Session::new();
    let mut entries = session.agent.entries().to_vec();
    for entry in &mut entries {
        entry.timestamp_ms -= 2 * 86_400_000;
    }
    other.agent.open_branch(Branch::from(entries));
    let after = other.goal.status().unwrap();
    assert_eq!(after.condition, "tests pass");
    assert_eq!(after.missing.as_deref(), Some("one test fails"));
    assert_eq!(after.paused, before.paused);
    assert_eq!(after.spent.turns, before.spent.turns);
    assert_eq!(after.spent.tokens, before.spent.tokens);
    assert!((after.spent.cost.unwrap() - before.spent.cost.unwrap()).abs() < 1e-9);

    // 不自己开始；用户说话之后接着评，数字也接着累计。
    assert!(other.queue.snapshot().is_empty() && !other.queue.has_notices());
    other.then([says("four"), met("12 passed")]);
    other.say("go on").await;
    let question = other.requests().pop().unwrap().pop().unwrap();
    assert!(
        question.contains("The goal was set at day -2. Since then: 3 turns"),
        "{question}"
    );
    assert_eq!(other.reopened().goal.status(), None, "达成了的不再回来");
}

#[tokio::test]
async fn the_goal_is_told_again_after_a_compaction() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([
        says("one"),
        not_yet("two tests fail"),
        says("two"),
        Turn::Fails("offline"),
    ]);
    session.run().await;

    let spent = |session: &Session| session.goal.status().unwrap().spent.tokens;
    assert_eq!(spent(&session), 3_000);
    // 写摘要用掉的也是为目标花的，没写成的那次也算。
    for (summary, tokens) in [(Turn::Thinks, 4_000), (says("a summary"), 5_000)] {
        session.then([summary]);
        let cancellation = CancellationToken::new();
        let _ = session.agent.compact(None, cancellation, |_| {}).await;
        assert_eq!(spent(&session), tokens);
    }
    session.then([Turn::Works, says("three"), met("ok")]);
    session.say("go on").await;

    let requests = session.requests();
    let reminders = |request: &[String]| -> Vec<String> {
        let told = |message: &&String| message.contains("was just compacted");
        request.iter().filter(told).cloned().collect()
    };
    let [.., first, second, _] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(first.last().unwrap(), "user:go on");
    let told = &reminders(first)[0];
    assert!(told.contains("still applies"), "{told}");
    assert!(told.contains("tests pass"), "{told}");
    assert!(
        told.contains("Missing at the last check: two tests fail"),
        "{told}"
    );
    assert_eq!(reminders(first).len(), 1);
    assert_eq!(reminders(second).len(), 1, "只说一遍");

    let hidden = session
        .agent
        .entries()
        .iter()
        .find_map(|entry| match &entry.payload {
            EntryPayload::Message(Message::Custom(message))
                if message.content == told["user:".len()..] =>
            {
                Some(message.clone())
            }
            _ => None,
        });
    assert!(!hidden.unwrap().display, "只给模型看");
}

#[tokio::test]
async fn a_copied_session_leaves_the_goal_behind() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([says("one"), Turn::Fails("offline")]);
    session.run().await;

    let mut copy = session.reopened();
    copy.goal.leave_behind();
    assert_eq!(copy.goal.status(), None);
    copy.agent.settle_notices(|_| {});
    assert_eq!(copy.reopened().goal.status(), None);
    copy.then([says("Hello.")]);
    copy.say("hi").await;
    assert!(session.goal.status().is_some());
}

#[tokio::test]
async fn subagents_are_counted_too() {
    let mut session = Session::new();
    let reply = ReplyUsage {
        provider: None,
        model: None,
        usage: Usage {
            total_tokens: 20_000,
            ..Usage::default()
        },
    };
    session.goal.spend(&reply);
    session.goal.set("tests pass");
    let goal = session.goal.clone();
    session.then([says("one"), not_yet("x")]);
    session.then([Turn::Hangs(Box::new(move || {
        goal.spend(&reply);
        goal.set("tests still pass");
    }))]);
    session.then([says("two"), met("ok")]);
    let turn = session.agent.run_queued(CancellationToken::new(), |_| {});
    // 主会话的请求不会因为换了目标而放下，这里只看数字。
    let turn = tokio::time::timeout(Duration::from_millis(50), turn).await;
    assert!(turn.is_err());
    let spent = session.goal.status().unwrap().spent;
    assert_eq!(spent.tokens, 22_000, "设下目标之前花的不算");
}

/// 会话里的目标消息在对话流里显示成什么：标题、后面的话，以及展开后的各行。
fn looks(session: &Session) -> Vec<(String, String, Vec<String>)> {
    let entries = session.agent.entries().iter();
    let messages = entries.filter_map(|entry| match &entry.payload {
        EntryPayload::Message(Message::Custom(message)) => Some(message),
        _ => None,
    });
    let texts = |record: &Record| -> Vec<String> {
        let rows = record.rows.iter();
        rows.map(|row| row.text.iter().map(|part| part.text.as_str()).collect())
            .collect()
    };
    messages
        .filter_map(|message| {
            let closed = shown(message, false)?;
            assert_eq!(closed.rows.len(), 1, "平时只有标题");
            let open = texts(&shown(message, true)?);
            let result = closed.result.as_ref()?.text.clone();
            Some((open[0].clone(), result, open[1..].to_vec()))
        })
        .collect()
}

#[tokio::test]
async fn each_check_is_one_line_with_the_rest_underneath() {
    let mut session = Session::new();
    session.goal.set("tests pass\nand lint is clean");
    session.then([
        says("Done."),
        not_yet("two things:\n- tests\n- lint"),
        Turn::Works,
        says("Done."),
        met("all green"),
    ]);
    session.run().await;
    let looks = looks(&session);
    let expected = [
        (
            "Not yet",
            "two things: - tests - lint",
            vec!["two things:", "- tests", "- lint"],
        ),
        (
            "Goal met",
            "all green",
            vec![
                "all green",
                "",
                "tests pass",
                "and lint is clean",
                "2 turns · 0s · 5.0k tokens · $0.05",
                "not double-checked: subagents are not available here",
            ],
        ),
    ];
    let expected = expected.map(|(name, result, rows)| {
        let rows = rows.into_iter().map(String::from).collect();
        (name.to_owned(), result.to_owned(), rows)
    });
    // 设下目标那条是用户说的话，不在这里显示。
    assert_eq!(looks, expected);

    let set = session
        .agent
        .entries()
        .iter()
        .find_map(|entry| match &entry.payload {
            EntryPayload::Message(Message::Custom(message)) => Some(message.clone()),
            _ => None,
        });
    let set = set.unwrap();
    let said = "/goal tests pass\nand lint is clean";
    assert_eq!(ahx_goal::said_by_user(&set), Some(said));
    assert!(ahx_goal::asked(&set).is_empty());
}

#[tokio::test]
async fn the_check_is_shown_while_it_runs() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    session.then([says("Done."), met("ok")]);
    session.run().await;
    let checking: Vec<_> = session
        .events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Checking(doing) => Some(doing.clone()),
            _ => None,
        })
        .collect();
    let [Some(checking), Some(auditing), None] = checking.as_slice() else {
        panic!("{checking:?}");
    };
    for (doing, words) in [
        (checking, "checking"),
        (auditing, "double-checking in a subagent"),
    ] {
        let record = shown(doing, false).unwrap();
        assert_eq!(record.rows[0].text[0].text, "Goal");
        assert_eq!(record.result.unwrap().text, words);
    }
}

/// 复核只拿到条件、主会话最后的话和评估的依据，不能改文件。
#[tokio::test]
async fn a_subagent_looks_at_the_workspace_before_the_goal_is_met() {
    let (mut session, bench) =
        Session::reviewed([Turn::Works, says("Every step has a commit.\nVERDICT: met")]);
    session.goal.set("steps 17-40 are committed");
    session.then([says("All steps are done."), met("24 commits listed")]);
    session.run().await;
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));

    let order = bench.orders.lock().unwrap()[0].clone();
    assert_eq!(
        (order.role.as_str(), order.label.as_str()),
        ("explore", "Verify the goal")
    );
    assert_eq!(
        order.tools,
        Tools::Except(vec!["edit".into(), "write".into()])
    );
    assert!(order.instructions.contains("Only look"));
    for known in [
        "steps 17-40 are committed",
        "> All steps are done.",
        "24 commits listed",
    ] {
        assert!(order.task.contains(known), "{known}: {}", order.task);
    }

    let met = &looks(&session)[0];
    assert_eq!(
        (met.0.as_str(), met.1.as_str()),
        ("Goal met", "24 commits listed")
    );
    assert_eq!(met.2.last().unwrap(), "double-checked by a subagent");
    let entry = session.agent.entries().last().unwrap();
    let EntryPayload::Message(Message::Custom(message)) = &entry.payload else {
        panic!("{entry:?}");
    };
    let record = shown(message, true).unwrap();
    assert!(
        record.rows.last().unwrap().subagent.is_some(),
        "点它能进去看"
    );
}

#[tokio::test]
async fn what_the_subagent_finds_goes_back_to_the_agent() {
    let (mut session, bench) = Session::reviewed([
        says("第 28 步没有报告。\n\nVERDICT: not met"),
        says("现在有了。\n\nVERDICT: met"),
    ]);
    session.goal.set("steps 17-40 are committed");
    session.then([
        says("Done."),
        met("24 commits listed"),
        Turn::Works,
        says("Added the report."),
        met("24 commits and the report"),
    ]);
    session.run().await;
    assert_eq!(session.note_events(), ["set", "not_yet", "met"]);
    assert_eq!(bench.orders.lock().unwrap().len(), 2);

    let told = &session.notes()[1].1;
    assert!(
        told.contains(
            "Another agent looked at the workspace and reported:\n\n第 28 步没有报告。\n"
        ),
        "{told}"
    );
    assert!(!told.contains("VERDICT"), "{told}");
    let not_yet = &looks(&session)[0];
    assert_eq!(not_yet.1, "第 28 步没有报告。");
    assert_eq!(
        not_yet.2,
        ["A subagent checked the workspace:", "第 28 步没有报告。"]
    );
}

/// 复核自己没做成，不能算主会话没做完。
#[tokio::test]
async fn a_review_that_does_not_work_out_does_not_count_against_the_goal() {
    for (turn, why) in [
        (Turn::Fails("overloaded"), "overloaded"),
        (says("Looks fine."), "it gave no verdict"),
    ] {
        let (mut session, _bench) = Session::reviewed([turn]);
        session.goal.set("tests pass");
        session.then([says("Done."), met("ok")]);
        session.run().await;
        assert_eq!(session.goal.outcome(), Some(Outcome::Met));
        let last = looks(&session)[0].2.last().unwrap().clone();
        assert!(
            last.starts_with("not double-checked: ") && last.contains(why),
            "{last}"
        );
    }
}

/// 用户在名单里停掉复核的：不必查了，照评估说的算。
#[tokio::test]
async fn a_review_the_user_stops_is_skipped() {
    let (mut session, bench) = Session::reviewed([]);
    let crew = session.crew.clone();
    let stop = move || {
        let id = crew.list()[0].id.clone();
        assert!(crew.stop(&id, Stopper::User));
    };
    let turns = [Turn::Hangs(Box::new(stop))];
    bench.script.lock().unwrap().turns.extend(turns);
    session.goal.set("tests pass");
    session.then([says("Done."), met("ok")]);
    session.run().await;
    assert_eq!(session.goal.outcome(), Some(Outcome::Met));
    let last = looks(&session)[0].2.last().unwrap().clone();
    assert_eq!(last, "not double-checked: stopped by the user");
}

/// 连着没有动手，最后一次是复核查出来的：谁查的只写一遍。
#[test]
fn a_paused_goal_says_who_found_what_is_missing_once() {
    let details = json!({
        "event": "paused", "condition": "tests pass", "missing": "no report",
        "reason": "8 checks in a row without any work", "audit": {"outcome": "failed"},
    });
    let message = CustomMessage {
        custom_type: KIND.into(),
        content: String::new(),
        display: true,
        details: Some(details),
    };
    let rows = shown(&message, true).unwrap().rows;
    let rows: Vec<&str> = rows
        .iter()
        .map(|row| row.text.first().map_or("", |part| part.text.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            "Goal paused",
            "A subagent checked the workspace:",
            "8 checks in a row without any work",
            "Still missing: no report",
            "",
            "tests pass",
            "0 turns · 0s · 0 tokens",
        ]
    );
}

/// 复核到一半用户说了话：不等它了，把它停下，先回答用户，之后重新评估。
#[tokio::test]
async fn a_review_in_progress_is_dropped_when_the_user_speaks() {
    let session = Session::reviewed([]);
    let (mut session, bench) = session;
    let queue = session.queue.clone();
    let speak = move || {
        queue.steer("wait");
    };
    bench
        .script
        .lock()
        .unwrap()
        .turns
        .extend([Turn::Hangs(Box::new(speak)), says("Fine.\nVERDICT: met")]);
    session.goal.set("tests pass");
    session.then([says("Done."), met("ok"), says("Waiting."), met("ok")]);
    session.run().await;
    assert_eq!(session.note_events(), ["set", "met"]);
    while !session.crew.list().is_empty() {
        tokio::task::yield_now().await;
    }

    // 放下的那次评估花了多少，记在下一条里。
    let last = session.agent.entries().last().unwrap();
    let EntryPayload::Message(Message::Custom(met)) = &last.payload else {
        panic!("{last:?}");
    };
    assert_eq!(ahx_goal::asked(met).len(), 2);
    assert_eq!(met.details.as_ref().unwrap()["tokens"], 4_000);
}

/// 评估中途打断后换了会话：那次花的不归新会话里的目标。
#[tokio::test]
async fn an_unfinished_check_is_not_counted_in_another_session() {
    let mut session = Session::new();
    session.goal.set("tests pass");
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    session.then([
        says("Done."),
        says("Looks met."),
        Turn::Hangs(Box::new(move || token.cancel())),
    ]);
    session.agent.run_queued(cancellation, |_| {}).await;

    session.agent.clear_history();
    session.goal.set("lint is clean");
    session.then([says("Done."), met("no warnings")]);
    session.run().await;
    let last = session.agent.entries().last().unwrap();
    let EntryPayload::Message(Message::Custom(met)) = &last.payload else {
        panic!("{last:?}");
    };
    assert_eq!(ahx_goal::asked(met).len(), 1);
    assert_eq!(met.details.as_ref().unwrap()["tokens"], 2_000);
}

/// 到了上限和不可能的，没有什么可以复核。
#[tokio::test]
async fn only_a_met_goal_is_reviewed() {
    let (mut session, bench) = Session::reviewed([]);
    for fields in [
        json!({"ok": true, "unfinished": true, "reason": "3 turns are up"}),
        json!({"ok": false, "impossible": true, "reason": "no such directory"}),
    ] {
        session.goal.set("tests pass");
        session.then([says("Done."), verdict(fields)]);
        session.run().await;
        assert!(matches!(session.goal.outcome(), Some(Outcome::Unmet(_))));
    }
    assert!(bench.orders.lock().unwrap().is_empty());
}
