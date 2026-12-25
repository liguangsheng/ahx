//! 一轮要结束时插件怎么拦下来、怎么借当前的对话另问模型。

mod common;

use ahx_core::{
    Agent, AgentConfig, AgentEvent, AgentQueue, AssistantMessage, CancellationToken, ChosenModel,
    CompactionSettings, CompletionRequest, ContentBlock, CustomMessage, Entry, EntryPayload,
    History, Message, Model, ModelError, Plugin, PluginManifest, ReplyUsage, RetryConfig,
    SessionId, Stop, StopReason, Stopping, TextSink, ThinkingLevel, Tool, ToolCall, ToolContext,
    ToolDefinition, ToolError, ToolOutput, ToolRegistry, TurnEndReason, TurnResult, Usage,
    UserMessage, async_trait,
};
use common::Log;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

type Hook = Box<dyn FnOnce() + Send>;

enum Reply {
    Says(AssistantMessage),
    Fails(ModelError),
    /// 一直不回答。
    Hangs,
}

#[derive(Default)]
struct Script {
    replies: VecDeque<(Reply, Option<Hook>)>,
    requests: Vec<Seen>,
    /// 没有写时是 1000。
    window: Option<u64>,
}

/// 一次请求里会影响缓存的全部内容。
#[derive(Clone, Debug, PartialEq)]
struct Seen {
    fixed: String,
    messages: Vec<String>,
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
        self.0.lock().unwrap().window.unwrap_or(1_000)
    }

    fn thinking_settings(&self) -> ahx_core::ThinkingSettings {
        ahx_core::ThinkingSettings {
            reasoning: true,
            ..Default::default()
        }
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let CompletionRequest {
            system_prompt,
            messages,
            tools,
            temperature,
            thinking_level,
            max_output_tokens,
            session_id,
        } = request;
        let tools: Vec<_> = tools.iter().map(|tool| &tool.name).collect();
        let seen = Seen {
            fixed: format!(
                "{system_prompt} {tools:?} {temperature:?} {thinking_level} {max_output_tokens:?} {session_id:?}"
            ),
            messages: messages
                .iter()
                .map(|message| match message {
                    Message::User(user) => format!("user:{}", user.content),
                    Message::Assistant(reply) => format!("assistant:{}", reply.text()),
                    Message::ToolResult(result) => format!("tool:{}", result.content),
                    other => panic!("unexpected projected message {other:?}"),
                })
                .collect(),
        };
        let (reply, hook) = {
            let mut script = self.0.lock().unwrap();
            script.requests.push(seen);
            script.replies.pop_front().expect("scripted reply")
        };
        if let Some(hook) = hook {
            hook();
        }
        match reply {
            Reply::Says(reply) => Ok(reply),
            Reply::Fails(error) => Err(error),
            Reply::Hangs => std::future::pending().await,
        }
    }
}

fn reply(content: Vec<ContentBlock>, stop_reason: StopReason) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,
        content,
        usage: Usage {
            input: 10,
            output: 5,
            total_tokens: 15,
            ..Usage::default()
        },
        stop_reason,
        error_message: None,
    }
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.into(),
        text_signature: None,
    }
}

fn say(words: &str) -> AssistantMessage {
    reply(vec![text(words)], StopReason::Stop)
}

fn work() -> AssistantMessage {
    let call = ContentBlock::ToolCall(ToolCall {
        thought_signature: None,
        id: ahx_core::new_entry_id(|_| false),
        name: "work".into(),
        arguments: json!({}),
    });
    reply(vec![call], StopReason::ToolUse)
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

/// 一轮要结束时照单子答复。
enum Answer {
    Stops,
    /// 可以停，留下一条。
    Leaves(&'static str),
    GoesOn(&'static str),
    /// 先问模型，把回答写进留下的那条；问不成时写原因。
    Asks,
    /// 另问模型，写下每条回复各用了多少 token。
    Counts,
    /// 一直不答复；放下时加一。
    Waits(Arc<AtomicUsize>),
}

#[derive(Clone, Default)]
struct Judge {
    answers: Arc<Mutex<VecDeque<Answer>>>,
    /// 看到的条目：先是整条分支，然后是新写的。
    entries: Arc<Mutex<Vec<String>>>,
}

fn note(content: impl Into<String>) -> CustomMessage {
    CustomMessage {
        custom_type: "judge".into(),
        content: content.into(),
        display: true,
        details: None,
    }
}

fn question() -> Message {
    Message::User(UserMessage {
        content: "DONE?".into(),
    })
}

struct Dropped(Arc<AtomicUsize>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[async_trait]
impl Plugin for Judge {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "judge".into(),
            version: "0".into(),
            description: String::new(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }

    fn kinds(&self) -> Vec<String> {
        vec!["judge".into()]
    }

    fn load_branch(&self, history: History<'_>) {
        *self.entries.lock().unwrap() = history.iter().filter_map(brief).collect();
    }

    fn on_entry(&self, entry: &Entry) {
        self.entries.lock().unwrap().extend(brief(entry));
    }

    async fn before_stop(&self, stop: &Stop<'_>) -> Stopping {
        let answer = self.answers.lock().unwrap().pop_front();
        match answer.unwrap_or(Answer::Stops) {
            Answer::Stops => Stopping::Allow(None),
            Answer::Leaves(text) => Stopping::Allow(Some(note(text))),
            Answer::GoesOn(text) => Stopping::Continue(note(text)),
            Answer::Asks => {
                stop.show(note("asking"));
                let answered = match stop.ask(&[question()], |_| {}).await {
                    Ok(reply) => format!(
                        "{} from {}",
                        reply.text(),
                        reply.model.as_deref().unwrap_or("nobody")
                    ),
                    Err(error) => format!("failed: {}", error.message),
                };
                Stopping::Allow(Some(note(answered)))
            }
            Answer::Counts => {
                let used = Mutex::new(Vec::new());
                let count = |reply: ReplyUsage| {
                    let from = reply.model.unwrap_or_default();
                    let mut used = used.lock().unwrap();
                    used.push(format!("{from}: {}", reply.usage.total_tokens));
                };
                let _ = stop.ask(&[question()], count).await;
                let used = used.into_inner().unwrap();
                Stopping::Allow(Some(note(used.join(", "))))
            }
            Answer::Waits(dropped) => {
                let _dropped = Dropped(dropped);
                stop.show(note("waiting"));
                std::future::pending().await
            }
        }
    }
}

fn brief(entry: &Entry) -> Option<String> {
    match &entry.payload {
        EntryPayload::Message(Message::User(user)) => Some(user.content.clone()),
        EntryPayload::Message(Message::Custom(message)) => Some(message.content.clone()),
        EntryPayload::Compaction(_) => Some("[compaction]".into()),
        _ => None,
    }
}

struct Rig {
    agent: Agent,
    log: Log,
    script: Arc<Mutex<Script>>,
    judge: Judge,
    events: Vec<AgentEvent>,
}

fn rig(answers: impl IntoIterator<Item = Answer>) -> Rig {
    let (script, judge, log) = (Arc::default(), Judge::default(), Log::default());
    judge.answers.lock().unwrap().extend(answers);
    let mut tools = ToolRegistry::new();
    tools.register_tools(vec![Box::new(Work)]).unwrap();
    tools.register_plugin(judge.clone()).unwrap();
    let config = AgentConfig {
        system_prompt: "SYSTEM".into(),
        temperature: Some(0.5),
        thinking_level: ThinkingLevel::High,
        retry: RetryConfig {
            max_retries: 1,
            base_delay_ms: 1,
            ..RetryConfig::default()
        },
        compaction: CompactionSettings {
            keep_recent_tokens: 0,
            reserve_tokens: 100,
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
        judge,
        events: Vec::new(),
    }
}

impl Rig {
    fn then(&self, reply: AssistantMessage) -> &Self {
        self.push(Reply::Says(reply), None)
    }

    fn push(&self, reply: Reply, hook: Option<Hook>) -> &Self {
        self.script.lock().unwrap().replies.push_back((reply, hook));
        self
    }

    async fn turn(&mut self, prompt: &str) -> TurnResult {
        self.turn_with(prompt, CancellationToken::new()).await
    }

    async fn turn_with(&mut self, prompt: &str, cancellation: CancellationToken) -> TurnResult {
        let events = &mut self.events;
        let result = self
            .agent
            .run_turn(prompt, cancellation, |event| events.push(event))
            .await;
        assert!(self.script.lock().unwrap().replies.is_empty());
        result
    }

    fn requests(&self) -> Vec<Seen> {
        self.script.lock().unwrap().requests.clone()
    }

    fn queue(&self) -> AgentQueue {
        self.agent.queue_handle()
    }

    fn happened(&self) -> Vec<String> {
        let events = self.events.iter();
        events
            .filter_map(|event| match event {
                AgentEvent::RunStarted => Some("run".into()),
                AgentEvent::RunFinished { .. } => Some("end".into()),
                AgentEvent::Checking(Some(doing)) => Some(format!("doing {}", doing.content)),
                AgentEvent::Checking(None) => Some("done".into()),
                AgentEvent::RetryStarted { attempt, .. } => Some(format!("retry {attempt}")),
                AgentEvent::RetryFinished { success, .. } => Some(format!("retried {success}")),
                AgentEvent::CompactionStarted { reason } => Some(reason.as_str().into()),
                AgentEvent::MessageAdded {
                    message: Message::Custom(message),
                } => Some(message.content.clone()),
                _ => None,
            })
            .collect()
    }
}

#[tokio::test]
async fn a_plugin_can_keep_the_turn_going() {
    let mut rig = rig([Answer::GoesOn("NOT YET"), Answer::Leaves("MET")]);
    rig.then(say("one")).then(work()).then(say("two"));
    let result = rig.turn("go").await;
    // 还是同一轮：只开始和结束一次，用量和次数都接着算。
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!((result.response.as_str(), result.rounds), ("two", 3));
    assert_eq!(result.usage.total_tokens, 45);
    assert_eq!(rig.happened(), ["run", "NOT YET", "MET", "end"]);
    let last = rig.requests().pop().unwrap().messages;
    assert_eq!(
        last,
        [
            "user:go",
            "assistant:one",
            "user:NOT YET",
            "assistant:",
            "tool:worked"
        ]
    );
}

#[tokio::test]
async fn asking_repeats_the_request_and_leaves_no_trace() {
    let mut rig = rig([Answer::Asks]);
    rig.then(work()).then(say("one")).then(say("YES"));
    let result = rig.turn("go").await;
    let requests = rig.requests();
    let [_, before, asked] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(asked.fixed, before.fixed);
    let tail = &asked.messages[before.messages.len()..];
    assert_eq!(asked.messages[..before.messages.len()], before.messages);
    assert_eq!(tail, ["assistant:one", "user:DONE?"]);

    // 问和答都不在历史里，用量算在这一轮里，不算一次请求。
    let history = format!("{:?}", rig.agent.history());
    assert!(!history.contains("DONE?") && history.contains("YES from mock-1"));
    assert_eq!((result.rounds, result.usage.total_tokens), (2, 45));
    assert_eq!(
        rig.happened(),
        ["run", "doing asking", "done", "YES from mock-1", "end"]
    );
}

/// 用户说了话，或者后台有了结果，都不等插件答复。
#[tokio::test]
async fn something_to_deliver_sets_the_plugin_aside() {
    for user in [true, false] {
        let dropped = Arc::new(AtomicUsize::new(0));
        let mut rig = rig([Answer::Waits(Arc::clone(&dropped)), Answer::Leaves("MET")]);
        let queue = rig.queue();
        let later = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            // 不急的通知不打断。
            queue.leave(note("LEFT"));
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if user {
                queue.steer("NEWS");
            } else {
                queue.post(note("NEWS"));
            }
        });
        rig.then(say("one")).then(say("two"));
        let result = rig.turn("go").await;
        later.await.unwrap();
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
        assert_eq!((result.response.as_str(), result.rounds), ("two", 2));
        let last = rig.requests().pop().unwrap().messages;
        assert_eq!(last[2..], ["user:LEFT", "user:NEWS"]);
        assert_eq!(rig.happened()[..3], ["run", "doing waiting", "done"]);
    }
}

/// 正问着模型时也一样，那次请求不再等。
#[tokio::test]
async fn a_question_is_cut_short_when_the_user_speaks() {
    let mut rig = rig([Answer::Asks]);
    let queue = rig.queue();
    let speak: Hook = Box::new(move || drop(queue.steer("NEWS")));
    rig.then(say("one")).push(Reply::Hangs, Some(speak));
    rig.then(say("two"));
    let result = rig.turn("go").await;
    assert_eq!((result.response.as_str(), result.rounds), ("two", 2));
    assert_eq!(rig.happened(), ["run", "doing asking", "done", "end"]);
    let last = rig.requests().pop().unwrap().messages;
    assert_eq!(last, ["user:go", "assistant:one", "user:NEWS"]);
}

#[tokio::test]
async fn cancelling_while_the_plugin_decides_interrupts_the_turn() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let mut rig = rig([Answer::Waits(Arc::clone(&dropped))]);
    let cancellation = CancellationToken::new();
    let cancel = cancellation.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        cancel.cancel();
    });
    rig.then(say("one"));
    let result = rig.turn_with("go", cancellation).await;
    assert_eq!(result.end_reason, TurnEndReason::Interrupted);
    assert_eq!(result.response, "one");
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    assert_eq!(rig.happened(), ["run", "doing waiting", "done", "end"]);
}

#[tokio::test]
async fn a_question_that_fails_is_retried_like_any_request() {
    let busy = || {
        Reply::Fails(ModelError::RetryableApi {
            message: "HTTP 503: busy".into(),
            status: Some(503),
            retry_after_ms: None,
        })
    };
    let mut first = rig([Answer::Asks]);
    first.then(say("one")).push(busy(), None).then(say("YES"));
    first.turn("go").await;
    assert_eq!(
        first.happened(),
        [
            "run",
            "doing asking",
            "retry 1",
            "retried true",
            "done",
            "YES from mock-1",
            "end"
        ]
    );
    let requests = first.requests();
    assert_eq!(requests[1], requests[2]);

    let mut second = rig([Answer::Asks]);
    second
        .then(say("one"))
        .push(busy(), None)
        .push(busy(), None);
    let result = second.turn("go").await;
    // 问不成不算这一轮失败。
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(second.happened()[3], "retried false");
    assert!(second.happened()[5].contains("HTTP 503: busy"));
}

/// 没用上的回复也计费，各记各的；没有用量的不记。
#[tokio::test]
async fn an_answer_that_cannot_be_used_is_counted_too() {
    let broken = || AssistantMessage {
        error_message: Some("HTTP 503: busy".into()),
        ..reply(Vec::new(), StopReason::Error)
    };
    let mut first = rig([Answer::Counts]);
    first.then(say("one")).then(broken()).then(say("YES"));
    let result = first.turn("go").await;
    let counted = "mock-1: 15, mock-1: 15".to_owned();
    assert!(
        first.happened().contains(&counted),
        "{:?}",
        first.happened()
    );
    assert_eq!(result.usage.total_tokens, 45);

    // 一直没用上的也算。
    let mut second = rig([Answer::Counts]);
    second.then(say("one")).then(broken()).then(broken());
    let result = second.turn("go").await;
    assert!(second.happened().contains(&counted));
    assert_eq!(result.usage.total_tokens, 45);

    let mut third = rig([Answer::Counts]);
    let free = AssistantMessage {
        usage: Usage::default(),
        ..broken()
    };
    third.then(say("one")).then(free).then(say("YES"));
    let result = third.turn("go").await;
    assert!(third.happened().contains(&"mock-1: 15".to_owned()));
    assert_eq!(result.usage.total_tokens, 30);
}

#[tokio::test]
async fn a_question_that_does_not_fit_is_asked_again_after_compaction() {
    let too_long = || Reply::Fails(ModelError::Api("prompt is too long: 9 tokens > 1".into()));
    let mut rig = rig([Answer::Asks, Answer::Asks]);
    rig.then(work()).then(say("one"));
    rig.push(too_long(), None).then(say("SUMMARY"));
    rig.then(say("YES"));
    rig.turn("go").await;
    // 没问成的那次不留记录。
    assert_eq!(
        rig.happened(),
        [
            "run",
            "doing asking",
            "done",
            "overflow",
            "doing asking",
            "done",
            "YES from mock-1",
            "end"
        ]
    );
}

/// 话没说完就到了长度上限，插件也可以让它接着说。
#[tokio::test]
async fn a_truncated_reply_is_put_to_the_plugin_too() {
    let cut = || reply(vec![text("hal")], StopReason::Length);
    let mut first = rig([Answer::GoesOn("GO ON")]);
    first.then(cut()).then(say("half"));
    let result = first.turn("go").await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "half");

    let mut second = rig([]);
    second.then(cut());
    assert_eq!(second.turn("go").await.end_reason, TurnEndReason::Length);
}

/// `max_tool_rounds` 限的是一口气做多少，不是整个目标做多少。
#[tokio::test]
async fn rounds_restart_after_a_plugin_message() {
    let mut rig = rig([Answer::GoesOn("MORE")]);
    rig.agent
        .set_model(Mock(Arc::clone(&rig.script)), None, Some(1));
    rig.then(work())
        .then(say("one"))
        .then(work())
        .then(say("two"));
    let result = rig.turn("go").await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "two");
}

/// 目标可以跑一整夜，一直是同一次 `run_turn`。用户中途选的模型和档位，从插件让它接着跑的地方换上。
/// 换成窗口小的，装不下时先压缩。
#[tokio::test]
async fn going_on_is_left_to_the_model_chosen_meanwhile() {
    let mut rig = rig([Answer::GoesOn("NOT YET")]);
    let answers = ["SUMMARY", "two"].map(|words| (Reply::Says(say(words)), None));
    let next = Arc::new(Mutex::new(Script {
        replies: answers.into(),
        window: Some(400),
        ..Script::default()
    }));
    let (queue, model) = (rig.queue(), Mock(Arc::clone(&next)));
    let choose: Hook = Box::new(move || {
        queue.choose_model(ChosenModel {
            model: Box::new(model),
            temperature: None,
            max_tool_rounds: None,
            provider: "there".into(),
            model_id: "mock-2".into(),
            alias: None,
        });
        queue.choose_thinking_level(ThinkingLevel::Low);
    });
    let mut half_full = say("one");
    half_full.usage.total_tokens = 500;
    rig.push(Reply::Says(work()), Some(choose)).then(half_full);
    let result = rig.turn("go").await;
    assert_eq!((result.response.as_str(), result.rounds), ("two", 3));

    assert_eq!(rig.requests().len(), 2);
    let next = &next.lock().unwrap().requests;
    let last = next.last().unwrap();
    assert_eq!(next.len(), 2);
    assert!(last.fixed.contains(" low "), "{}", last.fixed);
    assert_eq!(last.messages.last().unwrap(), "user:NOT YET");
    let entries = rig.log.entries();
    let kinds = entries[4..].iter().map(|entry| match &entry.payload {
        EntryPayload::ModelChange { model_id, .. } => model_id.clone(),
        EntryPayload::ThinkingLevelChange { level } => level.to_string(),
        EntryPayload::Message(Message::Assistant(reply)) => reply.text(),
        _ => brief(entry).unwrap(),
    });
    let expected = ["one", "mock-2", "low", "[compaction]", "NOT YET", "two"];
    assert_eq!(kinds.collect::<Vec<_>>(), expected);
}

#[tokio::test]
async fn compaction_comes_before_the_message_that_goes_on() {
    let mut rig = rig([Answer::GoesOn("NOT YET")]);
    // 占用超过窗口减去预留，接着跑之前要压缩。
    let mut full = say("one");
    full.usage.input = 950;
    full.usage.total_tokens = 955;
    rig.then(work()).then(full);
    rig.then(say("SUMMARY")).then(say("two"));
    rig.turn("go").await;
    assert_eq!(rig.happened(), ["run", "threshold", "NOT YET", "end"]);
    let last = rig.requests().pop().unwrap().messages;
    assert_eq!(last.last().unwrap(), "user:NOT YET");
}

#[tokio::test]
async fn plugins_see_each_new_entry_and_their_own_messages_from_before_a_compaction() {
    let mut rig = rig([Answer::Leaves("NOTED")]);
    let queue = rig.queue();
    queue.post(CustomMessage {
        custom_type: "someone-else".into(),
        ..note("OTHER")
    });
    rig.then(say("one"));
    rig.turn("go").await;
    let seen = || rig.judge.entries.lock().unwrap().clone();
    assert_eq!(seen(), ["OTHER", "go", "NOTED"]);

    rig.then(say("SUMMARY")).then(say("SUMMARY"));
    let cancellation = CancellationToken::new();
    rig.agent.compact(None, cancellation, |_| {}).await.unwrap();
    let entries = rig.log.entries();
    assert_eq!(rig.agent.tools().plugin_marks(), ["judge"]);
    rig.agent.replace_session(SessionId::now_v7(), entries);
    let seen = rig.judge.entries.lock().unwrap().clone();
    assert!(seen.contains(&"NOTED".to_owned()) && !seen.contains(&"go".to_owned()));
    assert_eq!(seen.last().unwrap(), "[compaction]");
}
