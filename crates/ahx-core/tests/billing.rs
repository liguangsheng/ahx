//! 每次请求用了多少都要记得下来，做没做完都一样：断在半路的、被中断的、问到一半放下的同样计费。

use ahx_core::{
    Agent, AgentConfig, AgentEvent, AssistantMessage, CancellationToken, CompactionSettings,
    CompletionRequest, ContentBlock, DeltaSink, EntryPayload, Message, Model, ModelError, Plugin,
    PluginManifest, ReplyUsage, RetryConfig, Stop, StopReason, Stopping, StreamDelta, TextSink,
    Tool, ToolRegistry, Usage, UserMessage, async_trait,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

/// 一次请求。先在流里报用量，再照着结束。
struct Turn {
    used: u64,
    end: End,
}

enum End {
    Says(&'static str),
    Breaks,
    /// 做一件事，然后一直没有下文。
    Hangs(Box<dyn FnOnce() + Send>),
}

struct Scripted(Arc<Mutex<VecDeque<Turn>>>);

#[async_trait]
impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn provider(&self) -> Option<&str> {
        Some("here")
    }

    fn model_id(&self) -> Option<&str> {
        Some("one")
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        panic!("只按流的方式请求");
    }

    async fn complete_with_deltas(
        &self,
        _: CompletionRequest<'_>,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let turn = self.0.lock().unwrap().pop_front().expect("scripted turn");
        let usage = used(turn.used);
        on_delta(StreamDelta::Usage(usage.clone()));
        let text = match turn.end {
            End::Says(text) => text.to_owned(),
            End::Breaks => {
                return Err(ModelError::RetryableResponse {
                    message: "stream ended".into(),
                    retry_after_ms: None,
                });
            }
            End::Hangs(hook) => {
                hook();
                return std::future::pending().await;
            }
        };
        Ok(AssistantMessage {
            api: None,
            provider: None,
            model: None,
            content: vec![ContentBlock::Text {
                text,
                text_signature: None,
            }],
            usage,
            stop_reason: StopReason::Stop,
            error_message: None,
        })
    }
}

fn used(tokens: u64) -> Usage {
    Usage {
        input: tokens,
        total_tokens: tokens,
        ..Usage::default()
    }
}

/// 每次要停时另问模型，记下各次请求用了多少。
#[derive(Clone, Default)]
struct Asker(Arc<Mutex<Vec<ReplyUsage>>>);

#[async_trait]
impl Plugin for Asker {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "asker".into(),
            version: "0".into(),
            description: String::new(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }

    async fn before_stop(&self, stop: &Stop<'_>) -> Stopping {
        let question = Message::User(UserMessage {
            content: "well?".into(),
        });
        let count = |reply| self.0.lock().unwrap().push(reply);
        let _ = stop.ask(&[question], count).await;
        Stopping::Allow(None)
    }
}

struct Rig {
    agent: Agent,
    script: Arc<Mutex<VecDeque<Turn>>>,
    events: Vec<AgentEvent>,
}

fn rig(tools: ToolRegistry) -> Rig {
    let script = Arc::default();
    let config = AgentConfig {
        retry: RetryConfig {
            max_retries: 1,
            base_delay_ms: 1,
            ..RetryConfig::default()
        },
        compaction: CompactionSettings {
            keep_recent_tokens: 0,
            ..CompactionSettings::default()
        },
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(Scripted(Arc::clone(&script)), tools, config);
    agent.begin_session();
    Rig {
        agent,
        script,
        events: Vec::new(),
    }
}

impl Rig {
    fn then(&self, used: u64, end: End) -> &Self {
        self.script.lock().unwrap().push_back(Turn { used, end });
        self
    }

    /// 跑一轮，返回这一轮一共用了多少。
    async fn turn(&mut self, cancellation: CancellationToken) -> u64 {
        let events = &mut self.events;
        let turn = self
            .agent
            .run_turn("go", cancellation, |event| events.push(event));
        turn.await.usage.total_tokens
    }

    async fn compact(&mut self, cancellation: CancellationToken) {
        let events = &mut self.events;
        let compaction = self
            .agent
            .compact(None, cancellation, |event| events.push(event));
        let _ = compaction.await;
    }

    /// 事件里报出来的，界面照着它们合计。
    fn reported(&self) -> Vec<u64> {
        let replies = self.events.iter().flat_map(AgentEvent::replies);
        tokens(&replies.collect::<Vec<_>>())
    }

    /// 会话里各条回复记着的，续接之后照着它们合计。
    fn recorded(&self) -> Vec<u64> {
        let entries = self.agent.entries().iter();
        entries
            .filter_map(|entry| match &entry.payload {
                EntryPayload::Message(Message::Assistant(reply)) => Some(reply.usage.total_tokens),
                _ => None,
            })
            .collect()
    }
}

/// 顺便核对都写明了是哪个模型。
fn tokens(replies: &[ReplyUsage]) -> Vec<u64> {
    let named = |reply: &ReplyUsage| {
        let from = (reply.provider.as_deref(), reply.model.as_deref());
        assert_eq!(from, (Some("here"), Some("one")));
        reply.usage.total_tokens
    };
    replies.iter().map(named).collect()
}

#[tokio::test]
async fn a_reply_that_breaks_off_is_billed() {
    let mut rig = rig(ToolRegistry::new());
    rig.then(100, End::Breaks).then(101, End::Says("done"));
    assert_eq!(rig.turn(CancellationToken::new()).await, 201);
    assert_eq!(rig.reported(), [100, 101]);
    assert_eq!(rig.recorded(), [100, 101]);
}

#[tokio::test]
async fn an_interrupted_reply_is_billed() {
    let mut rig = rig(ToolRegistry::new());
    let cancellation = CancellationToken::new();
    let cancel = cancellation.clone();
    rig.then(100, End::Hangs(Box::new(move || cancel.cancel())));
    assert_eq!(rig.turn(cancellation).await, 100);
    assert_eq!(rig.reported(), [100]);
    assert_eq!(rig.recorded(), [100]);
}

/// 用户说了话，问到一半放下。
#[tokio::test]
async fn a_question_put_down_halfway_is_billed() {
    let asker = Asker::default();
    let mut tools = ToolRegistry::new();
    tools.register_plugin(asker.clone()).unwrap();
    let mut rig = rig(tools);
    let queue = rig.agent.queue_handle();
    let speak = move || {
        queue.steer("wait");
    };
    rig.then(1, End::Says("one"))
        .then(100, End::Hangs(Box::new(speak)))
        .then(2, End::Says("two"))
        .then(200, End::Breaks)
        .then(300, End::Says("yes"));
    assert_eq!(rig.turn(CancellationToken::new()).await, 603);
    // 断掉的那次也在，重试的另记一笔。
    assert_eq!(tokens(&asker.0.lock().unwrap()), [100, 200, 300]);
}

#[tokio::test]
async fn a_summary_that_breaks_off_is_billed() {
    let mut rig = rig(ToolRegistry::new());
    rig.then(1, End::Says("one"));
    rig.turn(CancellationToken::new()).await;
    rig.events.clear();

    rig.then(100, End::Breaks).then(101, End::Says("summary"));
    rig.compact(CancellationToken::new()).await;
    let last = &rig.agent.entries().last().unwrap().payload;
    let EntryPayload::Compaction(compaction) = last else {
        panic!("{last:?}");
    };
    assert_eq!(tokens(&compaction.asked), [100, 101]);
    assert_eq!(rig.reported(), [100, 101]);

    // 用户中断的不留记录，界面上照样算。
    rig.then(2, End::Says("two"));
    rig.turn(CancellationToken::new()).await;
    rig.events.clear();
    let cancellation = CancellationToken::new();
    let cancel = cancellation.clone();
    rig.then(300, End::Hangs(Box::new(move || cancel.cancel())));
    rig.compact(cancellation).await;
    assert_eq!(rig.reported(), [300]);
}
