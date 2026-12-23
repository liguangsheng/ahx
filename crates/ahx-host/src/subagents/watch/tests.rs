//! 不论什么时候进来看，最后看到的都一样。

use super::*;
use crate::SessionStore;
use ahx_core::{
    Agent, AgentConfig, AssistantMessage, CancellationToken, CompactionSettings, CompletionRequest,
    ContentBlock, DeltaSink, EntryPayload, Model, ModelError, RetryConfig, RetryStrategy,
    StreamDelta, TextSink, Tool, ToolCall, ToolContext, ToolDefinition, ToolError, ToolOutput,
    ToolRegistry, Usage, async_trait,
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

/// 依次：想一想再调用两个工具、出错一次、再调用两个工具、又调用一个、最后回答。
struct Scripted {
    step: AtomicUsize,
    /// 最后一次调用工具时，上下文占了多少。
    peak: u64,
}

#[async_trait]
impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn context_window(&self) -> u64 {
        1_000
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        // 压缩时要的摘要不走流式接口。
        Ok(reply(vec![text("the gist")], StopReason::Stop, 10))
    }

    async fn complete_with_deltas(
        &self,
        _: CompletionRequest<'_>,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let step = self.step.fetch_add(1, Ordering::Relaxed);
        let mut content = Vec::new();
        if step == 0 {
            for piece in ["hm", "m, ", "let me look"] {
                on_delta(StreamDelta::Thinking(piece.into()));
            }
            content.push(ContentBlock::Thinking {
                thinking: "hmm, let me look".into(),
                thinking_signature: None,
                redacted: false,
            });
        }
        for piece in ["step ", &step.to_string(), "."] {
            on_delta(StreamDelta::Text(piece.into()));
        }
        content.push(text(&format!("step {step}.")));
        match step {
            0 | 2 => {
                content.extend(["a", "b"].map(|id| call(&format!("{id}{step}"))));
                Ok(reply(content, StopReason::ToolUse, 100))
            }
            1 => Err(ModelError::Response("overloaded".into())),
            3 => {
                content.push(call("c"));
                Ok(reply(content, StopReason::ToolUse, self.peak))
            }
            _ => Ok(reply(content, StopReason::Stop, 200)),
        }
    }
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.into(),
        text_signature: None,
    }
}

fn call(id: &str) -> ContentBlock {
    ContentBlock::ToolCall(ToolCall {
        id: id.into(),
        name: "look".into(),
        arguments: json!({}),
        thought_signature: None,
    })
}

fn reply(content: Vec<ContentBlock>, stop_reason: StopReason, tokens: u64) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,
        content,
        usage: Usage {
            input: tokens,
            total_tokens: tokens,
            ..Usage::default()
        },
        stop_reason,
        error_message: None,
    }
}

/// 边做边报两次进度。
struct Look;

#[async_trait]
impl Tool for Look {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "look".into(),
            description: "Look.".into(),
            parameters: json!({"type": "object"}),
        }
    }

    async fn execute(&self, _: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let output = |content: &str| ToolOutput {
            content: content.into(),
            images: Vec::new(),
            details: None,
        };
        context.report_progress(output("half"));
        tokio::task::yield_now().await;
        context.report_progress(output("almost"));
        tokio::task::yield_now().await;
        Ok(output("seen"))
    }
}

/// 一个人看到的：先是记录里的，再按事件往后加；压缩之后从头来过。
fn seen(entries: &[Entry], events: &[AgentEvent]) -> Vec<String> {
    let lines = |entries: &[Entry]| -> Vec<String> {
        let shown = entries.iter().filter_map(|entry| match &entry.payload {
            EntryPayload::Message(Message::System(_)) => None,
            EntryPayload::Message(message) => Some(format!("{message:?}")),
            EntryPayload::Compaction(compaction) => Some(compaction.summary.clone()),
            EntryPayload::TurnStatus { outcome, .. } => Some(outcome.clone()),
            _ => None,
        });
        shown.collect()
    };
    let mut seen = lines(entries);
    for event in events {
        match event {
            AgentEvent::MessageAdded { message } => seen.push(format!("{message:?}")),
            AgentEvent::CompactionFinished { entries, .. } if !entries.is_empty() => {
                seen = lines(entries);
            }
            AgentEvent::EntryAppended { entry } => seen.extend(lines(std::slice::from_ref(entry))),
            _ => {}
        }
    }
    seen
}

struct Watcher {
    entries: Vec<Entry>,
    /// 进来时就补上的，和之后的。
    events: UnboundedReceiver<Moment>,
}

fn enter(live: &mut Live) -> Watcher {
    let (saved, events) = live.watch().unwrap();
    Watcher {
        entries: saved.entries.context,
        events,
    }
}

impl Watcher {
    fn events(&mut self) -> Vec<AgentEvent> {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .map(|(_, event)| event)
            .collect()
    }
}

fn agent(log: &SessionLog, peak: u64) -> Agent {
    let mut tools = ToolRegistry::new();
    tools.register_tools(vec![Box::new(Look)]).unwrap();
    let config = AgentConfig {
        retry: RetryConfig {
            strategy: RetryStrategy::All,
            max_retries: 3,
            base_delay_ms: 1,
            ..RetryConfig::default()
        },
        compaction: CompactionSettings {
            enabled: true,
            reserve_tokens: 100,
            keep_recent_tokens: 1,
        },
        ..AgentConfig::default()
    };
    let step = AtomicUsize::new(0);
    let mut agent = Agent::new(Scripted { step, peak }, tools, config);
    agent.set_log(log.clone());
    agent.begin_session();
    agent
}

fn log() -> SessionLog {
    let store = SessionStore::new("/home", "/work", None).read_only(true);
    store.create(uuid::Uuid::now_v7()).1
}

/// 压缩之后从头来过，前面看到的有没有差错就看不出来了，所以有压缩和没有压缩各跑一遍。
#[tokio::test]
async fn whenever_you_enter_you_end_up_seeing_the_same() {
    enter_at_every_moment(300).await;
    enter_at_every_moment(950).await;
}

async fn enter_at_every_moment(peak: u64) {
    let log = log();
    let mut agent = agent(&log, peak);
    let mut live = Live::new(log.clone(), log.last())
        .announce("go")
        .begin(None);
    let mut watchers = vec![enter(&mut live)];
    let mut heard = Vec::new();
    let result = agent
        .run_turn("go", CancellationToken::new(), |event| {
            live.heard(&event);
            heard.push(event);
            // 每件事之后都有人进来。
            watchers.push(enter(&mut live));
        })
        .await;
    let entry = crate::record_ending(&mut agent, &result, std::time::Duration::ZERO);
    live.heard(&AgentEvent::EntryAppended { entry });
    live.end();
    watchers.push(enter(&mut live));

    // 剧本里的几种情况都碰到了。
    let happened = |wanted: fn(&AgentEvent) -> bool| heard.iter().any(wanted);
    assert!(happened(|event| matches!(
        event,
        AgentEvent::RetryStarted { .. }
    )));
    let compacted = happened(|event| matches!(event, AgentEvent::CompactionFinished { .. }));
    assert_eq!(compacted, peak > 900);
    assert!(happened(|event| matches!(
        event,
        AgentEvent::ToolCallUpdated { .. }
    )));

    let last = watchers.last_mut().unwrap();
    assert!(last.events().is_empty(), "做完之后都在记录里");
    let expected = seen(&last.entries, &[]);
    assert!(expected.len() >= 3, "{expected:#?}");
    assert!(watchers.len() > 60, "{}", watchers.len());
    for (moment, watcher) in watchers.iter_mut().enumerate() {
        // 先给的那一段里，每次调用都有结果。
        let messages = watcher
            .entries
            .iter()
            .filter_map(|entry| match &entry.payload {
                EntryPayload::Message(message) => Some(message),
                _ => None,
            });
        let mut unanswered = 0_isize;
        for message in messages {
            match message {
                Message::Assistant(reply) => unanswered += reply.tool_calls().count() as isize,
                Message::ToolResult(_) => unanswered -= 1,
                _ => {}
            }
        }
        assert_eq!(unanswered, 0, "第 {moment} 次进来");
        let events = watcher.events();
        assert_eq!(
            seen(&watcher.entries, &events),
            expected,
            "第 {moment} 次进来"
        );
    }
}

/// 说到一半进来，已经说出的字一次给全；同一个工具的进度只给最新的。
#[test]
fn what_was_said_so_far_comes_in_one_piece() {
    let mut live = Live::new(log(), None).begin(None);
    let update = |id: &str, content: &str| AgentEvent::ToolCallUpdated {
        call_id: id.into(),
        partial_result: ToolOutput {
            content: content.into(),
            images: Vec::new(),
            details: None,
        },
    };
    for event in [
        AgentEvent::ThinkingDelta("hm".into()),
        AgentEvent::ThinkingDelta("m".into()),
        AgentEvent::TextDelta("so".into()),
        AgentEvent::TextDelta(" far".into()),
        update("a", "1"),
        update("b", "1"),
        update("a", "2"),
    ] {
        live.heard(&event);
    }
    let mut watcher = enter(&mut live);
    let shown = |events: Vec<AgentEvent>| -> Vec<String> {
        let events = events.into_iter();
        events
            .map(|event| match event {
                AgentEvent::ThinkingDelta(text) => format!("thinking {text}"),
                AgentEvent::TextDelta(text) => format!("text {text}"),
                AgentEvent::ToolCallUpdated {
                    call_id,
                    partial_result,
                } => format!("{call_id} {}", partial_result.content),
                other => panic!("{other:?}"),
            })
            .collect()
    };
    let expected = ["thinking hmm", "text so far", "b 1", "a 2"];
    assert_eq!(shown(watcher.events()), expected);
    live.heard(&AgentEvent::TextDelta("!".into()));
    assert_eq!(shown(watcher.events()), ["text !"]);
}

/// 上一次结束时还在看的，接着看下一次；走了的不再占着。
#[test]
fn those_still_watching_see_what_comes_next() {
    let mut past = Live::new(log(), None);
    let mut watcher = enter(&mut past);
    assert!(past.wanted());
    let mut live = Live::new(log(), None).begin(Some(past));
    live.heard(&AgentEvent::RunStarted);
    assert_eq!(watcher.events().len(), 1);
    live.end();
    assert!(live.wanted());
    drop(watcher);
    assert!(!live.wanted());
}
