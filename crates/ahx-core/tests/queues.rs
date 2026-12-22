use ahx_core::{
    Agent, AgentConfig, AgentEvent, AssistantMessage, CancellationToken, CompactionSettings,
    CompletionRequest, ContentBlock, Message, Model, ModelError, Plugin, PluginManifest,
    StopReason, TextSink, Tool, ToolCall, ToolContext, ToolDefinition, ToolError, ToolOutput,
    ToolRegistry, TurnEndReason, Usage, async_trait,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

struct Script {
    requests: Vec<Vec<Message>>,
    replies: VecDeque<AssistantMessage>,
}
struct ModelFixture(Arc<Mutex<Script>>);
#[async_trait]
impl Model for ModelFixture {
    fn name(&self) -> &str {
        "queue-fixture"
    }
    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let mut state = self.0.lock().unwrap();
        state.requests.push(request.messages.to_vec());
        Ok(state.replies.pop_front().expect("reply"))
    }
}
struct QueueTool {
    started: Arc<Notify>,
    release: Arc<Notify>,
}
#[async_trait]
impl Tool for QueueTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "queue_gate".into(),
            description: "Wait for queue test".into(),
            parameters: json!({"type":"object","properties":{"wait":{"type":"boolean"}}}),
        }
    }
    async fn execute(&self, args: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        if args["wait"] == true {
            self.started.notify_one();
            self.release.notified().await;
        }
        Ok(ToolOutput {
            content: "gate released".into(),
            images: Vec::new(),
            details: None,
        })
    }
}
struct QueuePlugin {
    started: Arc<Notify>,
    release: Arc<Notify>,
}
impl Plugin for QueuePlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "queue-plugin".into(),
            version: "0".into(),
            description: "queue fixture".into(),
        }
    }
    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(QueueTool {
            started: Arc::clone(&self.started),
            release: Arc::clone(&self.release),
        })]
    }
}
fn call(id: &str, wait: bool) -> ContentBlock {
    ContentBlock::ToolCall(ToolCall {
        thought_signature: None,
        id: id.into(),
        name: "queue_gate".into(),
        arguments: json!({"wait":wait}),
    })
}
fn answer(content: Vec<ContentBlock>) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,

        stop_reason: if content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolCall(_)))
        {
            StopReason::ToolUse
        } else {
            StopReason::Stop
        },
        content,
        usage: Usage::default(),
        error_message: None,
    }
}
fn done(text: &str) -> AssistantMessage {
    answer(vec![ContentBlock::Text {
        text: text.into(),
        text_signature: None,
    }])
}
fn users(messages: &[Message]) -> Vec<&str> {
    messages
        .iter()
        .filter_map(|message| {
            if let Message::User(user) = message {
                Some(user.content.as_str())
            } else {
                None
            }
        })
        .collect()
}

#[tokio::test]
async fn steering_delivers_after_full_tool_batch_and_follow_up_after_current_run() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let script = Arc::new(Mutex::new(Script {
        requests: Vec::new(),
        replies: VecDeque::from([
            answer(vec![call("first", true), call("second", false)]),
            answer(vec![call("third", false)]),
            done("steering response"),
            done("follow-up response"),
        ]),
    }));
    let mut registry = ToolRegistry::new();
    registry
        .register_plugin(QueuePlugin {
            started: Arc::clone(&started),
            release: Arc::clone(&release),
        })
        .unwrap();
    let mut agent = Agent::new(
        ModelFixture(Arc::clone(&script)),
        registry,
        AgentConfig {
            // 上限从最近一条用户消息数起，插话后又能执行一轮工具。
            max_tool_rounds: Some(1),
            compaction: CompactionSettings {
                enabled: false,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        },
    );
    let queue = agent.queue_handle();
    let (updates_tx, mut updates_rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        let mut events = Vec::new();
        let result = agent
            .run_turn("initial", CancellationToken::new(), |event| {
                let _ = updates_tx.send(event.clone());
                events.push(event);
            })
            .await;
        (agent, result, events)
    });
    tokio::time::timeout(Duration::from_secs(3), started.notified())
        .await
        .unwrap();
    queue.steer("steer-one");
    queue.steer("steer-two");
    queue.follow_up("follow-up");
    assert_eq!(script.lock().unwrap().requests.len(), 1);
    tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(event) = updates_rx.recv().await {
            if matches!(event, AgentEvent::QueueUpdated { ref steering, ref follow_up }
                if steering == &["steer-one", "steer-two"] && follow_up == &["follow-up"])
            {
                return;
            }
        }
        panic!("queue updates closed before enqueue was reported");
    })
    .await
    .unwrap();
    release.notify_one();
    let (mut agent, result, events) = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.rounds, 3, "插话之前的也算");
    assert_eq!(queue.snapshot().follow_up, ["follow-up"]);
    agent
        .run_queued(CancellationToken::new(), |_| {})
        .await
        .unwrap();
    let state = script.lock().unwrap();
    assert_eq!(state.requests.len(), 4);
    assert_eq!(users(&state.requests[0]), ["initial"]);
    assert_eq!(users(&state.requests[1]), ["initial", "steer-one"]);
    assert_eq!(
        state.requests[1]
            .iter()
            .filter(|message| matches!(message, Message::ToolResult(_)))
            .count(),
        2
    );
    assert_eq!(
        users(&state.requests[2]),
        ["initial", "steer-one", "steer-two"]
    );
    assert_eq!(
        users(&state.requests[3]),
        ["initial", "steer-one", "steer-two", "follow-up"]
    );
    assert!(state.requests[3].iter().any(|message| matches!(message, Message::Assistant(assistant) if assistant.text() == "steering response")));
    let second_result=events.iter().position(|event|matches!(event,AgentEvent::MessageAdded{message:Message::ToolResult(result)} if result.tool_call_id=="second")).unwrap();
    let guided=events.iter().position(|event|matches!(event,AgentEvent::MessageAdded{message:Message::User(user)} if user.content=="steer-one")).unwrap();
    assert!(second_result < guided);
    assert!(events.iter().any(|event|matches!(event,AgentEvent::QueueUpdated{steering,follow_up} if steering==&["steer-one","steer-two"] && follow_up==&["follow-up"])));
}

#[tokio::test]
async fn run_queued_drains_one_message_then_reports_snapshot() {
    let script = Arc::new(Mutex::new(Script {
        requests: Vec::new(),
        replies: VecDeque::from([done("one"), done("two"), done("three")]),
    }));
    let mut agent = Agent::new(
        ModelFixture(Arc::clone(&script)),
        ToolRegistry::new(),
        AgentConfig {
            compaction: CompactionSettings {
                enabled: false,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        },
    );
    let queue = agent.queue_handle();
    queue.steer("queued");
    queue.steer("queued-two");
    queue.follow_up("after");
    let mut events = Vec::new();
    let result = agent
        .run_queued(CancellationToken::new(), |event| events.push(event))
        .await
        .unwrap();
    assert_eq!(result.rounds, 2, "插话之前的也算");
    {
        let state = script.lock().unwrap();
        assert_eq!(users(&state.requests[0]), ["queued"]);
        assert_eq!(users(&state.requests[1]), ["queued", "queued-two"]);
        assert_eq!(queue.snapshot().follow_up, ["after"]);
    }
    agent
        .run_queued(CancellationToken::new(), |_| {})
        .await
        .unwrap();
    {
        let state = script.lock().unwrap();
        assert_eq!(users(&state.requests[2]), ["queued", "queued-two", "after"]);
    }
    assert!(queue.snapshot().is_empty());
}
