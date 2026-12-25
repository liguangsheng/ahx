use ahx_core::{
    Agent, AgentConfig, AgentEvent, AssistantMessage, Branch, CancellationToken, ChosenModel,
    CompactionReason, CompactionSettings, CompletionRequest, ContentBlock, EntryPayload, Message,
    Model, ModelError, Plugin, PluginManifest, RegistryError, ReplyUsage, RetryConfig,
    RetryStrategy, StopReason, TextSink, ThinkingFormat, ThinkingLevel, ThinkingSettings, Tool,
    ToolCall, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolRegistry, TurnEndReason,
    Usage, async_trait, project_entries,
};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::{Barrier, Notify};

struct Script {
    replies: VecDeque<Result<AssistantMessage, ModelError>>,
    requests: Vec<Vec<Message>>,
    request_bytes: Vec<Vec<u8>>,
    system_prompts: Vec<String>,
    /// 每次请求发给模型的工具名。
    offered: Vec<Vec<String>>,
    thinking_levels: Vec<ThinkingLevel>,
    session_ids: Vec<Option<String>>,
    context_window: u64,
    stream_before_error: Option<String>,
    pending_after_text: Option<(String, Arc<Notify>)>,
}

struct MockModel {
    script: Arc<Mutex<Script>>,
}

#[async_trait]
impl Model for MockModel {
    fn name(&self) -> &str {
        "mock"
    }

    fn thinking_settings(&self) -> ThinkingSettings {
        ThinkingSettings {
            reasoning: true,
            format: ThinkingFormat::OpenAi,
            level_map: std::collections::BTreeMap::from([
                (ThinkingLevel::Minimal, None),
                (ThinkingLevel::XHigh, Some("xhigh-provider".into())),
            ]),
            ..ThinkingSettings::default()
        }
    }

    fn context_window(&self) -> u64 {
        self.script.lock().unwrap().context_window
    }

    fn supports_images(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let (response, stream_before_error, pending_after_text) = {
            let mut script = self.script.lock().unwrap();
            script.requests.push(request.messages.to_vec());
            script.request_bytes.push(request_bytes(&request));
            script.thinking_levels.push(request.thinking_level);
            script.session_ids.push(request.session_id.clone());
            script.system_prompts.push(request.system_prompt.to_owned());
            script
                .offered
                .push(request.tools.iter().map(|tool| tool.name.clone()).collect());
            (
                script.replies.pop_front().unwrap(),
                script.stream_before_error.take(),
                script.pending_after_text.take(),
            )
        };
        if let Some(text) = stream_before_error {
            on_text(&text);
        }
        if let Some((text, started)) = pending_after_text {
            on_text(&text);
            started.notify_one();
            std::future::pending::<()>().await;
        }
        let response = response?;
        let text = response.text();
        if !text.is_empty() {
            on_text(&text);
        }
        Ok(response)
    }
}

fn request_bytes(request: &CompletionRequest<'_>) -> Vec<u8> {
    let messages: Vec<Value> = request.messages.iter().map(request_message).collect();
    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters
            })
        })
        .collect();
    serde_json::to_vec(&json!({
        "systemPrompt": request.system_prompt,
        "messages": messages,
        "tools": tools,
        "temperature": request.temperature,
        "thinkingLevel": request.thinking_level.as_str()
    }))
    .unwrap()
}

fn request_message(message: &Message) -> Value {
    match message {
        Message::User(user) => json!({"role":"user", "content":user.content}),
        Message::UserWithImages { content, images } => json!({
            "role":"user", "content":content,
            "images":images.iter().map(|image| json!({"mimeType":image.mime_type, "data":image.data})).collect::<Vec<_>>()
        }),
        Message::Assistant(assistant) => json!({
            "role":"assistant",
            "content": assistant.content.iter().map(|block| match block {
                ContentBlock::Text { text, .. } => json!({"type":"text", "text":text}),
                ContentBlock::Thinking { thinking, .. } => json!({"type":"thinking", "thinking":thinking}),
                ContentBlock::ToolCall(call) => json!({
                    "type":"toolCall", "id":call.id, "name":call.name, "arguments":call.arguments
                }),
            }).collect::<Vec<_>>()
        }),
        Message::System(system) => json!({"role":"system", "content":system.content}),
        Message::BashExecution(bash) => json!({
            "role":"bashExecution", "command":bash.command, "output":bash.output,
            "excludeFromContext":bash.exclude_from_context,
        }),
        Message::CompactionSummary {
            summary,
            tokens_before,
        } => json!({
            "role":"compactionSummary", "summary":summary, "tokensBefore":tokens_before
        }),
        Message::Custom(custom) => json!({"role":"custom", "content":custom.content}),
        Message::ToolResult(result) => json!({
            "role":"toolResult", "toolCallId":result.tool_call_id, "toolName":result.tool_name,
            "content":result.content, "details":result.details, "isError":result.is_error
        }),
        Message::ToolResultWithImages { result, images } => json!({
            "role":"toolResult", "toolCallId":result.tool_call_id, "toolName":result.tool_name,
            "content":result.content,
            "images":images.iter().map(|image| json!({"mimeType":image.mime_type, "data":image.data})).collect::<Vec<_>>(),
            "details":result.details, "isError":result.is_error
        }),
    }
}

struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "echo".into(),
            description: "Return the input.".into(),
            parameters: json!({"type":"object","properties":{"value":{"type":"string"}},"required":["value"]}),
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        let content = input["value"].as_str().unwrap_or_default().to_owned();
        Ok(ToolOutput {
            content: format!("echo: {content}"),
            images: Vec::new(),
            details: Some(json!({"echo": content})),
        })
    }
}

struct TextOnlyModel;

#[async_trait]
impl Model for TextOnlyModel {
    fn name(&self) -> &str {
        "text-only"
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        unreachable!("image input must be rejected before making a request")
    }
}

#[tokio::test]
async fn unsupported_image_input_is_reported_without_sending_a_request() {
    let mut agent = Agent::new(TextOnlyModel, ToolRegistry::new(), AgentConfig::default());
    let result = agent
        .run_turn_with_images(
            "inspect this",
            vec![ahx_core::ImageContent {
                mime_type: "image/png".into(),
                data: "aGVsbG8=".into(),
            }],
            CancellationToken::new(),
            |_| {},
        )
        .await;
    assert!(
        matches!(result.end_reason, TurnEndReason::Error { ref message } if message.contains("text-only") && message.contains("not configured to accept images"))
    );
    assert!(matches!(
        &agent.history()[0],
        Message::UserWithImages { .. }
    ));
    assert!(
        matches!(&agent.history()[1], Message::Assistant(message) if message.stop_reason == StopReason::Error)
    );
}

struct ImageReadTool;

#[async_trait]
impl Tool for ImageReadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "image_read".into(),
            description: "Return a fixture image.".into(),
            parameters: json!({"type":"object"}),
        }
    }

    async fn execute(&self, _: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput {
            content: "Read image file [image/png]".into(),
            images: vec![ahx_core::ImageContent {
                mime_type: "image/png".into(),
                data: "aGVsbG8=".into(),
            }],
            details: None,
        })
    }
}

struct ImageReadPlugin;

impl Plugin for ImageReadPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "image-read-test".into(),
            version: "1".into(),
            description: "Return an image fixture.".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(ImageReadTool)]
    }
}

struct TextOnlyToolImageModel {
    requests: Arc<AtomicUsize>,
}

#[async_trait]
impl Model for TextOnlyToolImageModel {
    fn name(&self) -> &str {
        "text-only"
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        assert_eq!(
            self.requests.fetch_add(1, Ordering::SeqCst),
            0,
            "an image result must be rejected before the follow-up request"
        );
        Ok(response(
            "",
            vec![ToolCall {
                id: "image-call".into(),
                name: "image_read".into(),
                arguments: json!({}),
                thought_signature: None,
            }],
        ))
    }
}

#[tokio::test]
async fn tool_image_result_is_forwarded_to_vision_models() {
    let script = scripted(vec![
        Ok(response(
            "",
            vec![ToolCall {
                id: "image-call".into(),
                name: "image_read".into(),
                arguments: json!({}),
                thought_signature: None,
            }],
        )),
        Ok(response("image described", vec![])),
    ]);
    let mut tools = ToolRegistry::new();
    tools.register_plugin(ImageReadPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        tools,
        AgentConfig::default(),
    );

    let result = agent
        .run_turn("inspect the image", CancellationToken::new(), |_| {})
        .await;

    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "image described");
    let script = script.lock().unwrap();
    assert_eq!(script.requests.len(), 2);
    assert!(script.requests[1].iter().any(|message| matches!(
        message,
        Message::ToolResultWithImages { result, images }
            if result.tool_call_id == "image-call" && images.len() == 1
    )));
}

#[tokio::test]
async fn text_only_model_can_resume_after_an_old_image_was_compacted() {
    let make_entry = |id: &str, parent_id: Option<&str>, payload| ahx_core::Entry {
        id: id.into(),
        parent_id: parent_id.map(str::to_owned),
        timestamp: "2026-12-18T08:58:47.009Z".into(),
        timestamp_ms: 0,
        payload,
    };
    let image = ahx_core::ImageContent {
        mime_type: "image/png".into(),
        data: "aGVsbG8=".into(),
    };
    let entries = vec![
        make_entry(
            "image001",
            None,
            ahx_core::EntryPayload::Message(Message::UserWithImages {
                content: "Inspect this image".into(),
                images: vec![image],
            }),
        ),
        make_entry(
            "answer01",
            Some("image001"),
            ahx_core::EntryPayload::Message(Message::Assistant(response("It is a chart", vec![]))),
        ),
        make_entry(
            "kept001",
            Some("answer01"),
            ahx_core::EntryPayload::Message(Message::User(ahx_core::UserMessage {
                content: "Continue with text".into(),
            })),
        ),
        make_entry(
            "answer02",
            Some("kept001"),
            ahx_core::EntryPayload::Message(Message::Assistant(response(
                "Previous answer",
                vec![],
            ))),
        ),
        make_entry(
            "compact1",
            Some("answer02"),
            ahx_core::EntryPayload::Compaction(ahx_core::CompactionEntry {
                summary: "Earlier image showed a chart.".into(),
                first_kept_entry_id: "kept001".into(),
                tokens_before: 30_000,
                asked: Vec::new(),
                details: None,
                from_hook: Some(false),
                system_message: None,
            }),
        ),
    ];
    let requests = Arc::new(AtomicUsize::new(0));
    let mut agent = Agent::restore(
        TextOnlyAnswerModel {
            requests: Arc::clone(&requests),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
        entries,
    );

    let result = agent
        .run_turn("Answer a follow-up", CancellationToken::new(), |_| {})
        .await;

    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "text answer");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

struct TextOnlyAnswerModel {
    requests: Arc<AtomicUsize>,
}

#[async_trait]
impl Model for TextOnlyAnswerModel {
    fn name(&self) -> &str {
        "text-only"
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        assert!(request.messages.iter().all(|message| !matches!(
            message,
            Message::UserWithImages { .. } | Message::ToolResultWithImages { .. }
        )));
        on_text("text answer");
        Ok(response("text answer", vec![]))
    }
}

#[tokio::test]
async fn text_only_model_rejects_tool_image_before_follow_up_request() {
    let requests = Arc::new(AtomicUsize::new(0));
    let mut tools = ToolRegistry::new();
    tools.register_plugin(ImageReadPlugin).unwrap();
    let mut agent = Agent::new(
        TextOnlyToolImageModel {
            requests: Arc::clone(&requests),
        },
        tools,
        AgentConfig::default(),
    );

    let result = agent
        .run_turn("read the image file", CancellationToken::new(), |_| {})
        .await;

    assert!(matches!(
        result.end_reason,
        TurnEndReason::Error { ref message }
            if message.contains("text-only") && message.contains("not configured to accept images")
    ));
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(agent.history().iter().any(|message| matches!(
        message,
        Message::ToolResultWithImages { result, .. } if result.tool_call_id == "image-call"
    )));
}

struct BarrierTool {
    barrier: Arc<Barrier>,
    /// `second` 先结束，`first` 等它。
    second_done: Arc<Notify>,
}

#[async_trait]
impl Tool for BarrierTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "barrier".into(),
            description: "Wait until both concurrent tool calls start.".into(),
            parameters: json!({"type":"object", "properties":{"value":{"type":"string"}}, "required":["value"]}),
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        self.barrier.wait().await;
        let value = input["value"].as_str().unwrap_or_default();
        if value.starts_with("first") {
            self.second_done.notified().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        } else {
            self.second_done.notify_one();
        }
        Ok(ToolOutput {
            content: value.into(),
            images: Vec::new(),
            details: None,
        })
    }
}

struct BarrierPlugin {
    barrier: Arc<Barrier>,
}

impl Plugin for BarrierPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "barrier-plugin".into(),
            version: "1".into(),
            description: "Test concurrent tool calls.".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(BarrierTool {
            barrier: Arc::clone(&self.barrier),
            second_done: Arc::new(Notify::new()),
        })]
    }
}

#[tokio::test]
async fn image_turn_is_recorded_and_sent_as_a_user_attachment() {
    let script = scripted(vec![Ok(response("image inspected", vec![]))]);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    let image = ahx_core::ImageContent {
        mime_type: "image/png".into(),
        data: "aGVsbG8=".into(),
    };
    let result = agent
        .run_turn_with_images(
            "describe image",
            vec![image.clone()],
            CancellationToken::new(),
            |_| {},
        )
        .await;
    assert_eq!(result.response, "image inspected");
    assert!(matches!(
        &agent.history()[0],
        Message::UserWithImages { content, images }
            if content == "describe image" && images == &[image]
    ));
    assert_eq!(script.lock().unwrap().requests[0][0], agent.history()[0]);
}

#[tokio::test]
async fn independent_tool_calls_run_concurrently_and_commit_results_in_call_order() {
    let script = scripted(vec![
        Ok(response(
            "",
            vec![
                ToolCall {
                    thought_signature: None,
                    id: "first-call".into(),
                    name: "barrier".into(),
                    arguments: json!({"value":"first result"}),
                },
                ToolCall {
                    thought_signature: None,
                    id: "second-call".into(),
                    name: "barrier".into(),
                    arguments: json!({"value":"second result"}),
                },
            ],
        )),
        Ok(response("finished", vec![])),
    ]);
    let mut tools = ToolRegistry::new();
    tools
        .register_plugin(BarrierPlugin {
            barrier: Arc::new(Barrier::new(2)),
        })
        .unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        tools,
        AgentConfig::default(),
    );
    let mut events = Vec::new();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        agent.run_turn("run both tools", CancellationToken::new(), |event| {
            events.push(event);
        }),
    )
    .await
    .expect("the first tool must not block the second from starting");
    assert_eq!(result.end_reason, TurnEndReason::Completed);

    let results: Vec<_> = agent
        .history()
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => {
                Some((result.tool_call_id.clone(), result.content.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [
            ("first-call".into(), "first result".into()),
            ("second-call".into(), "second result".into()),
        ]
    );

    let last_start = events
        .iter()
        .rposition(|event| matches!(event, AgentEvent::ToolCallStarted { .. }))
        .unwrap();
    let first_result = events
        .iter()
        .position(|event| {
            matches!(
                event,
                AgentEvent::MessageAdded {
                    message: Message::ToolResult(_)
                }
            )
        })
        .unwrap();
    assert!(
        last_start < first_result,
        "all calls start before results are committed"
    );
    let finished: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolCallFinished { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(finished, ["second-call", "first-call"], "谁先结束先报谁");
}

struct ProgressTool {
    enabled: bool,
}

#[async_trait]
impl Tool for ProgressTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "progress".into(),
            description: "Report progress.".into(),
            parameters: json!({"type":"object", "properties":{}}),
        }
    }

    async fn execute(&self, _: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        if self.enabled {
            context.report_progress(ToolOutput {
                content: "partial one".into(),
                images: Vec::new(),
                details: Some(json!({"part": 1})),
            });
            context.report_progress(ToolOutput {
                content: "partial two".into(),
                images: Vec::new(),
                details: None,
            });
        }
        Ok(ToolOutput {
            content: "final output".into(),
            images: Vec::new(),
            details: Some(json!({"complete": true})),
        })
    }
}

struct ProgressPlugin {
    enabled: bool,
}

impl Plugin for ProgressPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "progress".into(),
            version: "0.1.0".into(),
            description: "progress test tool".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(ProgressTool {
            enabled: self.enabled,
        })]
    }
}

struct CooperativeTool {
    started: Arc<Notify>,
}

#[async_trait]
impl Tool for CooperativeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "cooperative".into(),
            description: "wait for cancellation".into(),
            parameters: json!({"type":"object", "properties":{}}),
        }
    }

    async fn execute(&self, _: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        context.report_progress(ToolOutput {
            content: "waiting".into(),
            images: Vec::new(),
            details: None,
        });
        self.started.notify_one();
        context.cancellation_token().cancelled().await;
        Ok(ToolOutput {
            content: "tool returned".into(),
            images: Vec::new(),
            details: None,
        })
    }
}

struct CooperativePlugin {
    started: Arc<Notify>,
}

impl Plugin for CooperativePlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "cooperative".into(),
            version: "0.1.0".into(),
            description: "cooperative test tool".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(CooperativeTool {
            started: Arc::clone(&self.started),
        })]
    }
}

struct SlowTool {
    started: Arc<Notify>,
    dropped: Arc<AtomicBool>,
}

struct DropSignal(Arc<AtomicBool>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl Tool for SlowTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "slow".into(),
            description: "wait until cancelled".into(),
            parameters: json!({"type":"object","properties":{}}),
        }
    }

    async fn execute(&self, _: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        let _drop_signal = DropSignal(Arc::clone(&self.dropped));
        self.started.notify_one();
        std::future::pending::<()>().await;
        unreachable!()
    }
}

struct SlowPlugin {
    started: Arc<Notify>,
    dropped: Arc<AtomicBool>,
}

impl Plugin for SlowPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "slow".into(),
            version: "0.1.0".into(),
            description: "slow test tool".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(SlowTool {
            started: Arc::clone(&self.started),
            dropped: Arc::clone(&self.dropped),
        })]
    }
}

struct TestPlugin;

impl Plugin for TestPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "test".into(),
            version: "0.1.0".into(),
            description: "test".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(EchoTool)]
    }

    fn system_prompt(&self) -> Option<String> {
        Some("PLUGIN-GUIDANCE".into())
    }
}

fn response(content: &str, calls: Vec<ToolCall>) -> AssistantMessage {
    let stop_reason = if calls.is_empty() {
        StopReason::Stop
    } else {
        StopReason::ToolUse
    };
    let mut blocks = Vec::new();
    if !content.is_empty() {
        blocks.push(ContentBlock::Text {
            text: content.into(),
            text_signature: None,
        });
    }
    blocks.extend(calls.into_iter().map(ContentBlock::ToolCall));
    AssistantMessage {
        api: None,
        provider: None,
        model: None,

        content: blocks,
        usage: Usage::default(),
        stop_reason,
        error_message: None,
    }
}
fn recorded_messages(events: &[AgentEvent]) -> Vec<Message> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::MessageAdded { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn scripted(replies: Vec<Result<AssistantMessage, ModelError>>) -> Arc<Mutex<Script>> {
    Arc::new(Mutex::new(Script {
        replies: replies.into(),
        requests: Vec::new(),
        request_bytes: Vec::new(),
        system_prompts: Vec::new(),
        offered: Vec::new(),
        thinking_levels: Vec::new(),
        session_ids: Vec::new(),
        context_window: ahx_core::DEFAULT_CONTEXT_WINDOW,
        stream_before_error: None,
        pending_after_text: None,
    }))
}

fn response_with_usage(
    content: &str,
    calls: Vec<ToolCall>,
    input: u64,
    output: u64,
) -> AssistantMessage {
    let mut message = response(content, calls);
    message.usage = Usage {
        cache_read: 0,
        cache_write: 0,

        input,
        output,
        total_tokens: input.saturating_add(output),
    };
    message
}

fn scripted_with_context(
    replies: Vec<Result<AssistantMessage, ModelError>>,
    context_window: u64,
) -> Arc<Mutex<Script>> {
    let script = scripted(replies);
    script.lock().unwrap().context_window = context_window;
    script
}

/// 只有名字的工具，用来构造任意工具集。
struct Named(&'static str);

#[async_trait]
impl Tool for Named {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.0.into(),
            description: "named".into(),
            parameters: json!({"type":"object","properties":{}}),
        }
    }

    async fn execute(&self, _: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput {
            content: self.0.into(),
            images: Vec::new(),
            details: Some(json!({"tool": self.0})),
        })
    }
}

struct Pack(&'static str, &'static [&'static str]);

impl Plugin for Pack {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.0.into(),
            version: "0.1.0".into(),
            description: "pack".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        self.1
            .iter()
            .map(|name| Box::new(Named(name)) as Box<dyn Tool>)
            .collect()
    }
}

#[tokio::test]
async fn model_requests_include_the_current_session_id_for_cache_keys() {
    let script = scripted(vec![Ok(response("answer", vec![]))]);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    let expected_session_id = agent.session_id().to_string();
    agent
        .run_turn("hello", CancellationToken::new(), |_| {})
        .await;
    assert_eq!(
        script.lock().unwrap().session_ids,
        [Some(expected_session_id)]
    );
}

#[test]
fn retain_hides_unselected_tools_but_names_keep_everything() {
    let mut registry = ToolRegistry::new();
    registry
        .register_plugin(Pack("files", &["ls", "read", "write"]))
        .unwrap();
    registry.retain(|name| name != "write");

    let offered: Vec<_> = registry
        .definitions()
        .iter()
        .map(|def| def.name.as_str())
        .collect();
    assert_eq!(offered, ["ls", "read"]);
    assert!(registry.get("write").is_none());
    assert!(registry.get("read").is_some());
    assert_eq!(registry.len(), 2);
    assert_eq!(registry.names(), ["ls", "read", "write"]);

    // 未选中的名字仍然被占用，另一个插件不能拿它替换。
    let duplicate = registry.register_plugin(Pack("other", &["write"]));
    assert!(matches!(duplicate, Err(RegistryError::DuplicateTool(name)) if name == "write"));
    assert!(registry.get("write").is_none());
}

#[test]
fn plain_tools_are_not_plugins_and_register_all_or_nothing() {
    let mut registry = ToolRegistry::new();
    registry
        .register_tools(Pack("", &["read", "write"]).tools())
        .unwrap();
    registry.register_plugin(Pack("extra", &["plan"])).unwrap();
    let plugins: Vec<_> = registry
        .manifests()
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    assert_eq!(plugins, ["extra"]);

    let duplicate = registry.register_tools(Pack("", &["bash", "plan"]).tools());
    assert!(matches!(duplicate, Err(RegistryError::DuplicateTool(name)) if name == "plan"));
    assert!(registry.get("bash").is_none());
    assert_eq!(registry.names(), ["read", "write", "plan"]);
}

#[tokio::test]
async fn unselected_tool_is_not_offered_and_calls_fail_as_unknown() {
    let script = scripted(vec![
        Ok(response(
            "",
            vec![ToolCall {
                thought_signature: None,
                id: "call-1".into(),
                name: "write".into(),
                arguments: json!({}),
            }],
        )),
        Ok(response("done", vec![])),
    ]);
    let mut registry = ToolRegistry::new();
    registry
        .register_plugin(Pack("files", &["read", "write"]))
        .unwrap();
    registry.retain(|name| name == "read");
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig::default(),
    );
    let mut events = Vec::new();
    let result = agent
        .run_turn("write something", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;

    assert_eq!(result.end_reason, TurnEndReason::Completed);
    let failure = match &agent.history()[2] {
        Message::ToolResult(result) => result.content.clone(),
        _ => panic!("expected tool result"),
    };
    assert!(failure.contains("unknown tool 'write'"));
    assert!(!failure.starts_with('{'));
    assert!(!failure.contains("\"error\""));
    assert_eq!(recorded_messages(&events), agent.history());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
            .count(),
        1
    );
    let script = script.lock().unwrap();
    assert_eq!(script.offered[0], ["read"]);
    assert_eq!(
        script.requests[1].last().unwrap(),
        &Message::ToolResult(ahx_core::ToolResultMessage {
            tool_call_id: "call-1".into(),
            tool_name: "write".into(),
            content: failure.clone(),
            details: None,
            is_error: true,
            asked: Vec::new(),
        })
    );
}

#[tokio::test]
async fn tool_round_is_committed_in_order() {
    const INPUT: &str = "line 1\n\"quoted\"\\path";
    let script = scripted(vec![
        Ok(response(
            "",
            vec![
                ToolCall {
                    thought_signature: None,
                    id: "call-1".into(),
                    name: "echo".into(),
                    arguments: json!({"value":INPUT}),
                },
                ToolCall {
                    thought_signature: None,
                    id: "call-2".into(),
                    name: "echo".into(),
                    arguments: json!({"value":"second"}),
                },
            ],
        )),
        Ok(response("finished", vec![])),
    ]);
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig::default(),
    );
    let mut events = Vec::new();
    let result = agent
        .run_turn("use echo", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;

    assert_eq!(result.response, "finished");
    assert_eq!(result.rounds, 2);
    assert_eq!(agent.history().len(), 5);
    assert_eq!(recorded_messages(&events), agent.history());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
            .count(),
        1
    );
    assert_eq!(result.usage, Usage::default());
    let script = script.lock().unwrap();
    assert_eq!(
        script.requests[1][2..4]
            .iter()
            .map(|message| match message {
                Message::ToolResult(result) => result.tool_call_id.as_str(),
                _ => panic!("expected tool result"),
            })
            .collect::<Vec<_>>(),
        ["call-1", "call-2"]
    );
    assert_eq!(
        script.requests[1].last().unwrap(),
        &Message::ToolResult(ahx_core::ToolResultMessage {
            tool_call_id: "call-2".into(),
            tool_name: "echo".into(),
            content: "echo: second".into(),
            details: Some(json!({"echo":"second"})),
            is_error: false,
            asked: Vec::new(),
        })
    );
}

#[tokio::test]
async fn tool_progress_events_keep_order_without_changing_model_requests() {
    let replies = || {
        vec![
            Ok(response(
                "",
                vec![ToolCall {
                    thought_signature: None,
                    id: "progress-call".into(),
                    name: "progress".into(),
                    arguments: json!({}),
                }],
            )),
            Ok(response("done", vec![])),
        ]
    };
    let progress_script = scripted(replies());
    let mut progress_registry = ToolRegistry::new();
    progress_registry
        .register_plugin(ProgressPlugin { enabled: true })
        .unwrap();
    let mut progress_agent = Agent::new(
        MockModel {
            script: Arc::clone(&progress_script),
        },
        progress_registry,
        AgentConfig::default(),
    );
    let mut events = Vec::new();
    let result = progress_agent
        .run_turn("run progress tool", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);

    let lifecycle: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolCallStarted { .. } => Some("start"),
            AgentEvent::ToolCallUpdated { .. } => Some("update"),
            AgentEvent::MessageAdded {
                message: Message::ToolResult(_),
            } => Some("result"),
            AgentEvent::ToolCallFinished { .. } => Some("finish"),
            _ => None,
        })
        .collect();
    assert_eq!(lifecycle, ["start", "update", "update", "finish", "result"]);
    let updates: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolCallUpdated { partial_result, .. } => Some(partial_result),
            _ => None,
        })
        .collect();
    assert_eq!(updates[0].content, "partial one");
    assert_eq!(updates[0].details, Some(json!({"part": 1})));
    assert_eq!(updates[1].content, "partial two");
    assert_eq!(updates[1].details, None);

    let plain_script = scripted(replies());
    let mut plain_registry = ToolRegistry::new();
    plain_registry
        .register_plugin(ProgressPlugin { enabled: false })
        .unwrap();
    let mut plain_agent = Agent::new(
        MockModel {
            script: Arc::clone(&plain_script),
        },
        plain_registry,
        AgentConfig::default(),
    );
    assert_eq!(
        plain_agent
            .run_turn("run progress tool", CancellationToken::new(), |_| {})
            .await
            .end_reason,
        TurnEndReason::Completed
    );
    assert_eq!(
        progress_script.lock().unwrap().request_bytes,
        plain_script.lock().unwrap().request_bytes
    );
}

#[tokio::test]
async fn manual_compaction_uses_pi_summary_request_and_resumes_projection() {
    let script = scripted(vec![
        Ok(response("old answer", vec![])),
        Err(ModelError::RetryableApi {
            message: "503 temporarily unavailable".into(),
            status: Some(503),
            retry_after_ms: None,
        }),
        Ok(response("checkpoint", vec![])),
        Ok(response("continued", vec![])),
    ]);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            retry: RetryConfig {
                strategy: ahx_core::RetryStrategy::Partial,
                max_retries: 1,
                base_delay_ms: 0,
                max_delay_ms: 0,
                exponential_backoff: true,
            },
            compaction: CompactionSettings {
                keep_recent_tokens: 0,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        },
    );
    agent.begin_session();
    agent
        .run_turn("old request", CancellationToken::new(), |_| {})
        .await;
    let mut events = Vec::new();
    let result = agent
        .compact(
            Some("focus on exact paths"),
            CancellationToken::new(),
            |event| events.push(event),
        )
        .await
        .unwrap();
    assert!(result.summary.contains("**Turn Context (split turn):**"));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::CompactionStarted {
            reason: CompactionReason::Manual
        }
    )));
    assert!(events.iter().any(|event| matches!(event,
        AgentEvent::SummarizationRetryScheduled {
            attempt: 1, max_attempts: 1, error_message, ..
        } if error_message.contains("503 temporarily unavailable")
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::SummarizationRetryStarted {
            reason: CompactionReason::Manual
        }
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentEvent::SummarizationRetryFinished))
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::CompactionFinished {
            reason: CompactionReason::Manual,
            result: Some(_),
            ..
        }
    )));
    assert!(agent.context_usage().unknown);

    {
        let compaction_script = script.lock().unwrap();
        assert_eq!(
            compaction_script.system_prompts[1],
            ahx_core::compaction::SUMMARIZATION_SYSTEM_PROMPT
        );
        assert!(compaction_script.offered[1].is_empty());
        let actual_summary_request = match &compaction_script.requests[1][0] {
            Message::User(user) => user.content.as_str(),
            other => panic!("unexpected compaction message: {other:?}"),
        };
        assert!(
            actual_summary_request
                .starts_with("# Conversation\n[User]: old request\n\n# Instructions\n")
        );
        assert!(actual_summary_request.ends_with("Additional focus: focus on exact paths"));
    }

    let entries = agent.entries().to_vec();
    let expected = project_entries(&entries);
    let restored_script = scripted(vec![Ok(response_with_usage("continued", vec![], 10, 2))]);
    let mut restored = Agent::restore_with_session(
        agent.session_id(),
        MockModel {
            script: Arc::clone(&restored_script),
        },
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "changed system prompt".into(),
            ..AgentConfig::default()
        },
        entries,
    );
    restored
        .run_turn("continue", CancellationToken::new(), |_| {})
        .await;
    assert!(!restored.context_usage().unknown);
    let requests = restored_script.lock().unwrap();
    assert_eq!(
        requests.system_prompts[0],
        "You are a concise, reliable coding assistant. Use tools when they are useful."
    );
    assert_eq!(&requests.requests[0][..expected.len()], expected.as_slice());
    assert!(requests.requests[0].iter().any(|message| matches!(message, Message::User(user) if user.content.contains("conversation history before this point was compacted"))));
}

#[tokio::test]
async fn threshold_compaction_emits_unknown_usage_after_large_reply() {
    let script = scripted_with_context(
        vec![
            Ok(response_with_usage("answer", vec![], 4, 1)),
            Ok(response("checkpoint", vec![])),
        ],
        8,
    );
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            compaction: CompactionSettings {
                reserve_tokens: 4,
                keep_recent_tokens: 0,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        },
    );
    agent.begin_session();
    let mut events = Vec::new();
    let result = agent
        .run_turn("request", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::CompactionStarted {
            reason: CompactionReason::Threshold
        }
    )));
    assert!(agent.context_usage().unknown);
}

#[tokio::test]
async fn threshold_after_tools_compacts_before_the_next_assistant_request() {
    let calls = vec![ToolCall {
        thought_signature: None,
        id: "long-output".into(),
        name: "echo".into(),
        arguments: json!({"value":"x".repeat(800)}),
    }];
    let script = scripted_with_context(
        vec![
            Ok(response_with_usage("", calls, 10, 1)),
            Ok(response("checkpoint", vec![])),
            Ok(response_with_usage("finished", vec![], 20, 1)),
        ],
        256,
    );
    let mut tools = ToolRegistry::new();
    tools.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        tools,
        AgentConfig {
            compaction: CompactionSettings {
                enabled: true,
                reserve_tokens: 100,
                keep_recent_tokens: 1,
            },
            ..AgentConfig::default()
        },
    );
    let mut events = Vec::new();
    let result = agent
        .run_turn("large tool result", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert!(!agent.context_usage().unknown);
    let requests = script.lock().unwrap();
    assert_eq!(requests.requests.len(), 3);
    assert_eq!(
        requests.system_prompts[1],
        ahx_core::compaction::SUMMARIZATION_SYSTEM_PROMPT
    );
    assert!(requests.requests[2].iter().any(|message| matches!(message, Message::ToolResult(result) if result.content == format!("echo: {}", "x".repeat(800)))));
    assert!(requests.requests[2].iter().any(
        |message| matches!(message, Message::User(user) if user.content.contains("checkpoint"))
    ));
    let result_added = events
        .iter()
        .position(|event| {
            matches!(
                event,
                AgentEvent::MessageAdded {
                    message: Message::ToolResult(_)
                }
            )
        })
        .unwrap();
    let compact_started = events
        .iter()
        .position(|event| matches!(event, AgentEvent::CompactionStarted { .. }))
        .unwrap();
    assert!(result_added < compact_started);
}

#[tokio::test]
async fn cancelled_compaction_preserves_entries_and_does_not_retry_the_turn() {
    let script = scripted(vec![
        Ok(response("old reply", vec![])),
        Ok(response("checkpoint", vec![])),
    ]);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            compaction: CompactionSettings {
                keep_recent_tokens: 0,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        },
    );
    agent
        .run_turn("old request", CancellationToken::new(), |_| {})
        .await;
    let before = agent.entries().to_vec();
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let mut events = Vec::new();
    assert!(
        agent
            .compact(None, cancellation, |event| events.push(event))
            .await
            .is_err()
    );
    assert_eq!(agent.entries(), before);
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::CompactionFinished {
            aborted: true,
            result: None,
            will_retry: false,
            ..
        }
    )));
    assert_eq!(script.lock().unwrap().requests.len(), 1);
}

#[tokio::test]
async fn overflow_compacts_and_retries_only_once() {
    let mut overflow = response("failed", vec![]);
    overflow.stop_reason = StopReason::Error;
    overflow.error_message = Some("Your input exceeds the context window of this model".into());
    let script = scripted_with_context(
        vec![
            Ok(overflow),
            Ok(response("checkpoint", vec![])),
            Ok(response("recovered", vec![])),
        ],
        64,
    );
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            compaction: CompactionSettings {
                keep_recent_tokens: 0,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        },
    );
    agent.begin_session();
    let mut events = Vec::new();
    let result = agent
        .run_turn("overflowing request", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    let requests = script.lock().unwrap();
    assert_eq!(requests.requests.len(), 3);
    assert!(requests.requests[2].iter().any(|message| matches!(message, Message::User(user) if user.content.contains("conversation history before this point was compacted"))));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::CompactionStarted {
            reason: CompactionReason::Overflow
        }
    )));
    let failed_assistant = events
        .iter()
        .position(|event| matches!(event, AgentEvent::MessageAdded { message: Message::Assistant(assistant) } if assistant.stop_reason == StopReason::Error))
        .unwrap();
    let failed_run_end = events
        .iter()
        .position(|event| {
            matches!(
                event,
                AgentEvent::RunFinished {
                    reason: TurnEndReason::Error { .. }
                }
            )
        })
        .unwrap();
    let omission = events
        .iter()
        .position(|event| matches!(event, AgentEvent::EntryAppended { .. }))
        .unwrap();
    let compact_start = events
        .iter()
        .position(|event| {
            matches!(
                event,
                AgentEvent::CompactionStarted {
                    reason: CompactionReason::Overflow
                }
            )
        })
        .unwrap();
    let retry_start = events
        .iter()
        .rposition(|event| matches!(event, AgentEvent::RunStarted))
        .unwrap();
    assert!(
        failed_assistant < failed_run_end
            && failed_run_end < omission
            && omission < compact_start
            && compact_start < retry_start
    );
}

#[tokio::test]
async fn overflow_recovery_is_bounded_to_one_retry() {
    let overflow_message = || {
        let mut message = response("failed", vec![]);
        message.stop_reason = StopReason::Error;
        message.error_message = Some("Your input exceeds the context window of this model".into());
        message
    };
    let script = scripted_with_context(
        vec![
            Ok(overflow_message()),
            Ok(response("checkpoint", vec![])),
            Ok(overflow_message()),
        ],
        64,
    );
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            compaction: CompactionSettings {
                keep_recent_tokens: 0,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        },
    );
    agent.begin_session();
    let result = agent
        .run_turn("overflowing request", CancellationToken::new(), |_| {})
        .await;
    assert!(matches!(result.end_reason, TurnEndReason::Error { .. }));
    assert_eq!(script.lock().unwrap().requests.len(), 3);
}

/// 每次压缩都会发摘要请求的 Agent；失败后最多立即重试 3 次。
fn compacting_agent(
    script: &Arc<Mutex<Script>>,
    strategy: RetryStrategy,
    compaction: CompactionSettings,
) -> Agent {
    let mut registry = ToolRegistry::new();
    registry
        .register_plugin(Pack("probe-pack", &["probe"]))
        .unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(script),
        },
        registry,
        AgentConfig {
            retry: RetryConfig {
                strategy,
                max_retries: 3,
                base_delay_ms: 0,
                max_delay_ms: 0,
                exponential_backoff: false,
            },
            compaction: CompactionSettings {
                keep_recent_tokens: 0,
                ..compaction
            },
            ..AgentConfig::default()
        },
    );
    agent.begin_session();
    agent
}

fn overflow_error() -> Result<AssistantMessage, ModelError> {
    Err(ModelError::Api(
        "HTTP 400: Your input exceeds the context window of this model".into(),
    ))
}

#[tokio::test]
async fn successful_summary_is_not_requested_again_when_all_errors_are_retried() {
    let script = scripted(vec![
        Ok(response("old reply", vec![])),
        Ok(response("checkpoint", vec![])),
    ]);
    let mut agent = compacting_agent(&script, RetryStrategy::All, Default::default());
    agent
        .run_turn("old request", CancellationToken::new(), |_| {})
        .await;

    let mut events = Vec::new();
    let result = agent
        .compact(None, CancellationToken::new(), |event| events.push(event))
        .await
        .unwrap();

    assert!(result.summary.contains("checkpoint"));
    assert_eq!(script.lock().unwrap().requests.len(), 2);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::SummarizationRetryScheduled { .. }))
    );
}

#[tokio::test]
async fn failed_summary_follows_the_retry_strategy() {
    for (strategy, requests, succeeds) in [
        (RetryStrategy::All, 3, true),
        (RetryStrategy::Partial, 2, false),
    ] {
        let script = scripted(vec![
            Ok(response("old reply", vec![])),
            Err(ModelError::Api("HTTP 400: rejected".into())),
            Ok(response("checkpoint", vec![])),
        ]);
        let mut agent = compacting_agent(&script, strategy, Default::default());
        agent
            .run_turn("old request", CancellationToken::new(), |_| {})
            .await;

        let result = agent.compact(None, CancellationToken::new(), |_| {}).await;

        assert_eq!(result.is_ok(), succeeds, "{strategy:?}");
        assert_eq!(script.lock().unwrap().requests.len(), requests);
    }
}

#[tokio::test]
async fn overflow_is_not_resent_unchanged_when_all_errors_are_retried() {
    // 启用压缩：压缩后仍然溢出，直接报错。
    let script = scripted(vec![
        overflow_error(),
        Ok(response("checkpoint", vec![])),
        overflow_error(),
    ]);
    let mut agent = compacting_agent(&script, RetryStrategy::All, Default::default());
    let result = agent
        .run_turn("overflowing request", CancellationToken::new(), |_| {})
        .await;
    assert!(matches!(result.end_reason, TurnEndReason::Error { .. }));
    assert_eq!(script.lock().unwrap().requests.len(), 3);

    // 关闭压缩：没有恢复手段，也不重发。
    let script = scripted(vec![overflow_error()]);
    let mut agent = compacting_agent(
        &script,
        RetryStrategy::All,
        CompactionSettings {
            enabled: false,
            ..CompactionSettings::default()
        },
    );
    let result = agent
        .run_turn("overflowing request", CancellationToken::new(), |_| {})
        .await;
    assert!(matches!(result.end_reason, TurnEndReason::Error { .. }));
    assert_eq!(script.lock().unwrap().requests.len(), 1);
}

#[tokio::test]
async fn overflow_recovery_is_available_again_after_a_successful_reply() {
    let probe = |id: &str| {
        let call = ToolCall {
            thought_signature: None,
            id: id.into(),
            name: "probe".into(),
            arguments: json!({}),
        };
        Ok(response_with_usage("", vec![call], 10, 2))
    };
    let script = scripted(vec![
        overflow_error(),
        Ok(response("first checkpoint", vec![])),
        probe("call-1"),
        probe("call-2"),
        overflow_error(),
        Ok(response("second checkpoint", vec![])),
        Ok(response_with_usage("done", vec![], 10, 2)),
    ]);
    let mut agent = compacting_agent(&script, RetryStrategy::Partial, Default::default());

    let result = agent
        .run_turn("long task", CancellationToken::new(), |_| {})
        .await;

    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "done");
    // 压缩之前的也算；被拒绝的请求没有回复，不算。
    assert_eq!((result.rounds, result.usage.total_tokens), (3, 36));
    assert_eq!(script.lock().unwrap().requests.len(), 7);
}

#[tokio::test]
async fn reply_cut_off_by_a_full_window_is_recovered_by_compaction() {
    // 空回复按失败处理，不算一次请求，但同样计费。
    for (content, total) in [("", (1, 1_000)), ("cut", (2, 1_000))] {
        let mut cut = response_with_usage(content, vec![], 1_000, 0);
        cut.stop_reason = StopReason::Length;
        let script = scripted_with_context(
            vec![
                Ok(cut),
                Ok(response("checkpoint", vec![])),
                Ok(response("recovered", vec![])),
            ],
            1_000,
        );
        let mut agent = compacting_agent(
            &script,
            RetryStrategy::Partial,
            CompactionSettings {
                reserve_tokens: 0,
                ..CompactionSettings::default()
            },
        );

        let result = agent
            .run_turn("large request", CancellationToken::new(), |_| {})
            .await;

        assert_eq!(result.end_reason, TurnEndReason::Completed);
        assert_eq!(result.response, "recovered");
        assert_eq!((result.rounds, result.usage.total_tokens), total);
    }
}

#[tokio::test]
async fn failed_compaction_is_recorded_outside_the_model_context() {
    let script = scripted(vec![
        Ok(response("old reply", vec![])),
        Err(ModelError::Api("HTTP 400: rejected".into())),
    ]);
    let mut agent = compacting_agent(&script, RetryStrategy::Partial, Default::default());

    // 没有可压缩的内容，不算失败，不留记录。
    let empty = agent.entries().to_vec();
    assert!(
        agent
            .compact(None, CancellationToken::new(), |_| {})
            .await
            .is_err()
    );
    assert_eq!(agent.entries(), empty);

    agent
        .run_turn("old request", CancellationToken::new(), |_| {})
        .await;
    let context = project_entries(agent.entries());
    let usage = agent.context_usage();
    assert!(
        agent
            .compact(None, CancellationToken::new(), |_| {})
            .await
            .is_err()
    );
    assert_eq!(
        agent.entries().last().unwrap().payload,
        EntryPayload::CompactionFailure {
            reason: CompactionReason::Manual,
            error_message: "Compaction failed: model API error: HTTP 400: rejected".into(),
            asked: Vec::new(),
        }
    );
    assert_eq!(project_entries(agent.entries()), context);
    assert_eq!(agent.context_usage(), usage);
}

/// 网关偶尔给一条空回复，或者只有思考。照它压缩的话，之前的历史就全没了。
#[tokio::test]
async fn an_empty_summary_never_replaces_the_history() {
    let silent = || response_with_usage("", vec![], 90, 1);
    let mut thinking = response_with_usage("", vec![], 80, 2);
    thinking.content.push(ContentBlock::Thinking {
        thinking: "hm".into(),
        thinking_signature: None,
        redacted: false,
    });
    let used = |asked: &[ReplyUsage]| -> Vec<u64> {
        asked.iter().map(|reply| reply.usage.total_tokens).collect()
    };

    let script = scripted(vec![
        Ok(response("old reply", vec![])),
        Ok(silent()),
        Ok(thinking),
        // 没有用量的不用记。
        Ok(response("", vec![])),
        Ok(response_with_usage("checkpoint", vec![], 90, 10)),
    ]);
    let mut agent = compacting_agent(&script, RetryStrategy::All, Default::default());
    agent
        .run_turn("old request", CancellationToken::new(), |_| {})
        .await;
    let mut finished = Vec::new();
    let result = agent.compact(None, CancellationToken::new(), |event| {
        if matches!(event, AgentEvent::CompactionFinished { .. }) {
            finished = event.replies();
        }
    });
    let result = result.await.unwrap();
    assert!(result.summary.contains("checkpoint"));
    let EntryPayload::Compaction(compaction) = &agent.entries().last().unwrap().payload else {
        panic!("compacted");
    };
    // 没用上的也计费，各记各的。
    assert_eq!(used(&compaction.asked), [91, 82, 100]);
    assert_eq!(finished, compaction.asked);

    // 不重试时算压缩失败，历史原样留着。
    let script = scripted(vec![Ok(response("old reply", vec![])), Ok(silent())]);
    let mut agent = compacting_agent(&script, RetryStrategy::Partial, Default::default());
    agent
        .run_turn("old request", CancellationToken::new(), |_| {})
        .await;
    let context = project_entries(agent.entries());
    let result = agent.compact(None, CancellationToken::new(), |_| {}).await;
    assert!(result.unwrap_err().contains("empty summary"));
    assert_eq!(project_entries(agent.entries()), context);
    let EntryPayload::CompactionFailure { asked, .. } = &agent.entries().last().unwrap().payload
    else {
        panic!("recorded");
    };
    assert_eq!(used(asked), [91]);
}

#[tokio::test]
async fn cooperative_tool_cancellation_returns_within_one_second() {
    let started = Arc::new(Notify::new());
    let script = scripted(vec![Ok(response(
        "",
        vec![ToolCall {
            thought_signature: None,
            id: "cooperative-call".into(),
            name: "cooperative".into(),
            arguments: json!({}),
        }],
    ))]);
    let mut registry = ToolRegistry::new();
    registry
        .register_plugin(CooperativePlugin {
            started: Arc::clone(&started),
        })
        .unwrap();
    let mut agent = Agent::new(MockModel { script }, registry, AgentConfig::default());
    let cancellation = CancellationToken::new();
    let cancel = cancellation.clone();
    let task = tokio::spawn(async move {
        let mut events = Vec::new();
        let result = agent
            .run_turn("cancel cooperative tool", cancellation, |event| {
                events.push(event)
            })
            .await;
        (result, agent.history().to_vec(), events)
    });
    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("cooperative tool started");
    let cancelled_at = tokio::time::Instant::now();
    cancel.cancel();
    let (result, history, events) = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("cooperative tool returned")
        .unwrap();
    assert!(cancelled_at.elapsed() < Duration::from_secs(1));
    assert_eq!(result.end_reason, TurnEndReason::Interrupted);
    assert!(matches!(history.last(), Some(Message::ToolResult(result))
        if result.content == "Tool execution cancelled." && result.is_error));
    assert!(
        events.iter().any(|event| matches!(event,
        AgentEvent::ToolCallUpdated { partial_result, .. } if partial_result.content == "waiting"))
    );
}

#[tokio::test]
async fn system_prompt_is_base_then_plugin_then_append() {
    let script = scripted(vec![Ok(response("done", vec![]))]);
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let config = AgentConfig {
        system_prompt: "BASE".into(),
        append_system_prompt: Some("APPEND".into()),
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        config,
    );
    let mut events = Vec::new();
    let result = agent
        .run_turn("hi", CancellationToken::new(), |event| events.push(event))
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(recorded_messages(&events), agent.history());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
            .count(),
        1
    );

    let script = script.lock().unwrap();
    assert_eq!(
        script.system_prompts[0],
        "BASE\n\nPLUGIN-GUIDANCE\n\nAPPEND"
    );
    assert_eq!(agent.history().len(), 2);
    assert!(matches!(&agent.history()[0], Message::User(user) if user.content == "hi"));
    assert!(matches!(&agent.history()[1], Message::Assistant(_)));
}

#[tokio::test]
async fn dynamic_system_prompt_survives_model_switch_restore_and_navigation() {
    let script = scripted((0..4).map(|_| Ok(response("done", vec![]))).collect());
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig {
            system_prompt: "ORIGINAL".into(),
            append_system_prompt: Some("APPEND".into()),
            ..AgentConfig::default()
        },
    );
    agent.begin_session();
    let original_entries = agent.entries().to_vec();
    agent.set_system_prompt_renderer(|model| format!("CURRENT {}", model.name()));
    agent
        .run_turn("first", CancellationToken::new(), |_| {})
        .await;
    agent.set_model(
        MockModel {
            script: Arc::clone(&script),
        },
        None,
        None,
    );
    agent
        .run_turn("switched", CancellationToken::new(), |_| {})
        .await;
    agent.replace_session(agent.session_id(), original_entries);
    agent
        .run_turn("restored", CancellationToken::new(), |_| {})
        .await;
    let entries = agent.entries().to_vec();
    agent.open_branch(Branch::of(&entries, Some(&entries[0].id)));
    agent
        .run_turn("navigated", CancellationToken::new(), |_| {})
        .await;
    assert_eq!(
        script.lock().unwrap().system_prompts,
        vec!["CURRENT mock\n\nPLUGIN-GUIDANCE\n\nAPPEND"; 4]
    );
}

#[tokio::test]
async fn thinking_level_is_clamped_and_passed_to_the_next_model_request() {
    let script = scripted(vec![Ok(response("done", vec![]))]);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            thinking_level: ThinkingLevel::Max,
            ..AgentConfig::default()
        },
    );
    assert_eq!(agent.thinking_level(), ThinkingLevel::XHigh);
    assert_eq!(
        agent.set_thinking_level(ThinkingLevel::Minimal),
        ThinkingLevel::Off
    );
    assert_eq!(
        agent.set_thinking_level(ThinkingLevel::High),
        ThinkingLevel::High
    );
    agent
        .run_turn("thinking", CancellationToken::new(), |_| {})
        .await;
    assert_eq!(
        script.lock().unwrap().thinking_levels,
        [ThinkingLevel::High]
    );
}

#[tokio::test]
async fn switching_model_keeps_committed_history() {
    let first = scripted(vec![Ok(response("first answer", vec![]))]);
    let second = scripted(vec![Ok(response("second answer", vec![]))]);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&first),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    agent
        .run_turn("one", CancellationToken::new(), |_| {})
        .await;
    agent.set_model(
        MockModel {
            script: Arc::clone(&second),
        },
        Some(0.2),
        Some(3),
    );
    let result = agent
        .run_turn("two", CancellationToken::new(), |_| {})
        .await;

    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(first.lock().unwrap().requests.len(), 1);
    let seen = &second.lock().unwrap().requests[0];
    assert_eq!(seen.len(), 3);
    assert!(matches!(&seen[0], Message::User(user) if user.content == "one"));
    assert!(matches!(&seen[1], Message::Assistant(message) if message.text() == "first answer"));
    assert!(matches!(&seen[2], Message::User(user) if user.content == "two"));
}

fn chosen(script: &Arc<Mutex<Script>>, model_id: &str) -> ChosenModel {
    ChosenModel {
        model: Box::new(MockModel {
            script: Arc::clone(script),
        }),
        temperature: None,
        max_tool_rounds: None,
        provider: "p".into(),
        model_id: model_id.into(),
        alias: Some(format!("my-{model_id}")),
    }
}

/// 换了什么模型和档位，在哪条消息前面。
fn changes(agent: &Agent) -> Vec<String> {
    let entries = agent.entries().iter();
    entries
        .map(|entry| match &entry.payload {
            EntryPayload::ModelChange {
                provider,
                model_id,
                alias,
            } => format!("{provider}/{model_id} {}", alias.as_deref().unwrap_or("-")),
            EntryPayload::ThinkingLevelChange { level } => level.to_string(),
            EntryPayload::Message(Message::User(user)) => user.content.clone(),
            _ => "…".into(),
        })
        .collect()
}

/// 请求进行中选的，这一轮照旧，下一轮开始才换上、记进会话。连着选了几次的只算最后一次。
#[tokio::test]
async fn a_model_chosen_during_a_turn_takes_over_at_the_next_one() {
    let call = ToolCall {
        thought_signature: None,
        id: "call-1".into(),
        name: "echo".into(),
        arguments: json!({"value": "ok"}),
    };
    let first = scripted(vec![
        Ok(response("", vec![call])),
        Ok(response("first answer", vec![])),
    ]);
    let passed_over = scripted(vec![]);
    let second = scripted_with_context(vec![Ok(response("second answer", vec![]))], 64_000);
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&first),
        },
        registry,
        AgentConfig {
            thinking_level: ThinkingLevel::High,
            ..AgentConfig::default()
        },
    );
    let queue = agent.queue_handle();
    agent
        .run_turn("one", CancellationToken::new(), |event| {
            if matches!(event, AgentEvent::ToolCallStarted { .. }) {
                queue.choose_model(chosen(&passed_over, "passed-over"));
                queue.choose_model(chosen(&second, "second"));
                queue.choose_thinking_level(ThinkingLevel::Low);
            }
        })
        .await;
    assert_eq!(
        first.lock().unwrap().thinking_levels,
        [ThinkingLevel::High; 2]
    );
    assert_eq!(changes(&agent), ["one", "…", "…", "…"]);

    let mut windows = Vec::new();
    agent
        .run_turn("two", CancellationToken::new(), |event| {
            if let AgentEvent::ContextUsageChanged { context_usage } = event {
                windows.push(context_usage.context_window);
            }
        })
        .await;
    assert!(passed_over.lock().unwrap().requests.is_empty());
    assert_eq!(first.lock().unwrap().requests.len(), 2);
    let second = second.lock().unwrap();
    assert_eq!(second.requests[0].len(), 5);
    assert_eq!(second.thinking_levels, [ThinkingLevel::Low]);
    assert_eq!(windows, [64_000; 3]);
    let expected = [
        "one",
        "…",
        "…",
        "…",
        "p/second my-second",
        "low",
        "two",
        "…",
    ];
    assert_eq!(changes(&agent), expected);
}

/// 空闲时宿主可以叫它马上换。换到别的会话之后，先前选的不算了。
#[test]
fn choices_can_be_settled_at_once_and_do_not_outlive_the_session() {
    let model = || MockModel {
        script: scripted(vec![]),
    };
    let mut agent = Agent::new(model(), ToolRegistry::new(), AgentConfig::default());
    let queue = agent.queue_handle();
    queue.choose_model(chosen(&scripted_with_context(vec![], 64_000), "second"));
    agent.settle_choices(|_| {});
    assert_eq!(agent.context_usage().context_window, 64_000);
    assert_eq!(changes(&agent), ["p/second my-second"]);
    agent.settle_choices(|event| panic!("没有要换的：{event:?}"));

    queue.choose_model(chosen(&scripted(vec![]), "third"));
    queue.choose_thinking_level(ThinkingLevel::High);
    agent.replace_session(agent.session_id(), Vec::new());
    agent.settle_choices(|event| panic!("不该还记着：{event:?}"));
    assert_eq!(agent.context_usage().context_window, 64_000);
    assert!(changes(&agent).is_empty());
}

#[tokio::test]
async fn context_usage_tracks_the_latest_successful_reply() {
    use ahx_core::ContextUsage;

    let script = scripted(vec![
        Ok(response_with_usage(
            "",
            vec![ToolCall {
                thought_signature: None,
                id: "call-usage".into(),
                name: "echo".into(),
                arguments: json!({"value":"ok"}),
            }],
            40,
            5,
        )),
        Ok(response_with_usage("done", vec![], 20, 3)),
        Err(ModelError::Request("offline".into())),
        Ok(response_with_usage("never returned", vec![], 80, 10)),
    ]);
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig::default(),
    );
    assert_eq!(agent.context_usage().used_tokens, 0);

    let mut events = Vec::new();
    let completed = agent
        .run_turn("tool then answer", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;
    assert_eq!(completed.end_reason, TurnEndReason::Completed);
    assert_eq!(
        agent.context_usage(),
        ContextUsage {
            used_tokens: 23,
            context_window: ahx_core::DEFAULT_CONTEXT_WINDOW,
            unknown: false,
        }
    );
    let update_values: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ContextUsageChanged { context_usage } => Some(context_usage.used_tokens),
            _ => None,
        })
        .collect();
    assert_eq!(update_values.last(), Some(&23));

    let failed = agent
        .run_turn("fail", CancellationToken::new(), |_| {})
        .await;
    assert!(matches!(failed.end_reason, TurnEndReason::Error { .. }));
    assert_eq!(agent.context_usage().used_tokens, 24);

    let started = Arc::new(Notify::new());
    script.lock().unwrap().pending_after_text = Some(("partial".into(), Arc::clone(&started)));
    let cancellation = CancellationToken::new();
    let to_cancel = cancellation.clone();
    let task = tokio::spawn(async move {
        let result = agent.run_turn("interrupt", cancellation, |_| {}).await;
        (agent, result)
    });
    started.notified().await;
    to_cancel.cancel();
    let (mut agent, interrupted) = task.await.unwrap();
    assert_eq!(interrupted.end_reason, TurnEndReason::Interrupted);
    assert_eq!(agent.context_usage().used_tokens, 29);

    let next_model = scripted_with_context(vec![Ok(response("next model", vec![]))], 64_000);
    agent.set_model(
        MockModel {
            script: Arc::clone(&next_model),
        },
        None,
        Some(8),
    );
    assert_eq!(
        agent.context_usage(),
        ContextUsage {
            used_tokens: 29,
            context_window: 64_000,
            unknown: false,
        }
    );
    agent.clear_history();
    assert_eq!(
        agent.context_usage(),
        ContextUsage {
            used_tokens: 0,
            context_window: 64_000,
            unknown: false,
        }
    );
}

#[tokio::test]
async fn retryable_model_errors_are_recorded_and_retried_in_place() {
    let script = scripted(vec![
        Err(ModelError::RetryableRequest {
            message: "overloaded".into(),
            retry_after_ms: None,
        }),
        Err(ModelError::RetryableRequest {
            message: "server busy".into(),
            retry_after_ms: None,
        }),
        Ok(response("recovered", vec![])),
    ]);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            retry: RetryConfig {
                base_delay_ms: 1,
                max_delay_ms: 10,
                ..RetryConfig::default()
            },
            ..AgentConfig::default()
        },
    );
    let mut events = Vec::new();
    let result = agent
        .run_turn("retry", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;

    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "recovered");
    assert_eq!(script.lock().unwrap().requests.len(), 3);
    assert_eq!(agent.history().len(), 4);
    assert!(matches!(&agent.history()[1], Message::Assistant(message)
        if message.stop_reason == StopReason::Error && message.error_message.as_deref() == Some("model request failed: overloaded")));
    assert!(matches!(&agent.history()[2], Message::Assistant(message)
        if message.error_message.as_deref() == Some("model request failed: server busy")));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::RetryStarted { .. }))
            .count(),
        2
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::RetryFinished {
            success: true,
            attempt: 2,
            ..
        }
    )));
}

#[tokio::test]
async fn retry_strategy_all_retries_non_transient_model_errors() {
    let script = scripted(vec![
        Err(ModelError::Api("HTTP 400: invalid request".into())),
        Ok(response("recovered", vec![])),
    ]);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            retry: RetryConfig {
                strategy: ahx_core::RetryStrategy::All,
                max_retries: 1,
                base_delay_ms: 0,
                max_delay_ms: 0,
                exponential_backoff: false,
            },
            ..AgentConfig::default()
        },
    );
    let result = agent
        .run_turn("retry all", CancellationToken::new(), |_| {})
        .await;

    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "recovered");
    assert_eq!(script.lock().unwrap().requests.len(), 2);
}

/// 拒绝回答的最多重发十次，设置里写得再多也一样；换一句话重新数。写摘要时也是。
#[tokio::test]
async fn refusals_stop_being_retried_after_ten_times() {
    let refused = || ModelError::Api("refusal (cyber): not allowed".into());
    let mut replies: Vec<_> = (0..11).map(|_| Err(refused())).collect();
    replies.extend([Err(refused()), Ok(response("fine", vec![]))]);
    replies.extend((0..12).map(|_| Err(refused())));
    let script = scripted(replies);
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            retry: RetryConfig {
                strategy: RetryStrategy::All,
                max_retries: 100,
                base_delay_ms: 0,
                max_delay_ms: 0,
                exponential_backoff: false,
            },
            compaction: CompactionSettings {
                keep_recent_tokens: 0,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        },
    );
    let mut shown = Vec::new();
    let mut watch = |event: AgentEvent| match event {
        AgentEvent::RetryStarted {
            attempt,
            max_attempts,
            ..
        } => shown.push((attempt, max_attempts)),
        AgentEvent::SummarizationRetryScheduled {
            attempt,
            max_attempts,
            ..
        } => shown.push((attempt, max_attempts)),
        _ => {}
    };
    let sent = || script.lock().unwrap().requests.len();
    let ten: Vec<_> = (1..=10).map(|attempt| (attempt, 10)).collect();

    let first = agent
        .run_turn("one", CancellationToken::new(), &mut watch)
        .await;
    assert!(matches!(first.end_reason, TurnEndReason::Error { .. }));
    assert_eq!(sent(), 11);
    let second = agent
        .run_turn("two", CancellationToken::new(), &mut watch)
        .await;
    assert_eq!(second.end_reason, TurnEndReason::Completed);
    assert_eq!(sent(), 13);
    let summary = agent
        .compact(None, CancellationToken::new(), &mut watch)
        .await;
    assert!(summary.is_err());
    assert_eq!(sent(), 24);
    assert_eq!(shown, [&ten[..], &[(1, 10)], &ten[..]].concat());
}

#[tokio::test]
async fn retry_wait_can_be_cancelled_without_an_extra_request() {
    let script = scripted(vec![Err(ModelError::RetryableRequest {
        message: "overloaded".into(),
        retry_after_ms: None,
    })]);
    let cancellation = CancellationToken::new();
    let to_cancel = cancellation.clone();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig {
            retry: RetryConfig {
                base_delay_ms: 60_000,
                ..RetryConfig::default()
            },
            ..AgentConfig::default()
        },
    );
    let result = agent
        .run_turn("cancel retry", cancellation, |event| {
            if matches!(event, AgentEvent::RetryStarted { .. }) {
                to_cancel.cancel();
            }
        })
        .await;

    assert_eq!(result.end_reason, TurnEndReason::Interrupted);
    assert_eq!(script.lock().unwrap().requests.len(), 1);
    assert!(agent.history().iter().any(|message| matches!(message,
        Message::Assistant(assistant) if assistant.stop_reason == StopReason::Aborted)));
}
#[tokio::test]
async fn failed_turn_records_user_and_error_with_streamed_text() {
    let script = scripted(vec![
        Err(ModelError::Request("offline".into())),
        Ok(response("continued", vec![])),
    ]);
    script.lock().unwrap().stream_before_error = Some("partial answer".into());
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );

    let mut events = Vec::new();
    let result = agent
        .run_turn("first prompt", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;
    assert_eq!(
        result.end_reason,
        TurnEndReason::Error {
            message: "model request failed: offline".into()
        }
    );
    assert_eq!(agent.history().len(), 2);
    assert_eq!(recorded_messages(&events), agent.history());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
            .count(),
        1
    );
    match &agent.history()[1] {
        Message::Assistant(message) => {
            assert_eq!(message.stop_reason, StopReason::Error);
            assert_eq!(message.text(), "partial answer");
            assert!(
                message
                    .error_message
                    .as_deref()
                    .unwrap()
                    .contains("offline")
            );
        }
        _ => panic!("expected the failed assistant message"),
    }

    assert_eq!(
        agent
            .run_turn("continue", CancellationToken::new(), |_| {})
            .await
            .response,
        "continued"
    );
    let script = script.lock().unwrap();
    let projected = &script.requests[1];
    assert_eq!(projected.len(), 2);
    assert!(matches!(&projected[0], Message::User(user) if user.content == "first prompt"));
    assert!(matches!(&projected[1], Message::User(user) if user.content == "continue"));
}

#[tokio::test]
async fn cancelling_a_stream_appends_aborted_and_next_context_skips_it() {
    let script = scripted(vec![
        Ok(response("never returned", vec![])),
        Ok(response("next turn", vec![])),
    ]);
    let started = Arc::new(Notify::new());
    script.lock().unwrap().pending_after_text = Some(("partial".into(), Arc::clone(&started)));
    let agent = Arc::new(tokio::sync::Mutex::new(Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    )));
    let cancellation = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_agent = Arc::clone(&agent);
    let task_cancellation = cancellation.clone();
    let task_events = Arc::clone(&events);
    let task = tokio::spawn(async move {
        task_agent
            .lock()
            .await
            .run_turn("cancel me", task_cancellation, |event| {
                task_events.lock().unwrap().push(event);
            })
            .await
    });

    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("model stream started");
    cancellation.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("cooperative cancellation returns promptly")
        .unwrap();
    assert_eq!(result.end_reason, TurnEndReason::Interrupted);

    let log = agent.lock().await.history().to_vec();
    {
        let events = events.lock().unwrap();
        assert_eq!(recorded_messages(&events), log);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
                .count(),
            1
        );
        assert!(matches!(&log[0], Message::User(user) if user.content == "cancel me"));
        assert!(matches!(&log[1], Message::Assistant(message)
            if message.stop_reason == StopReason::Aborted && message.text() == "partial"));
    }

    let next = agent
        .lock()
        .await
        .run_turn("next", CancellationToken::new(), |_| {})
        .await;
    assert_eq!(next.response, "next turn");
    let script = script.lock().unwrap();
    let context = &script.requests[1];
    assert_eq!(context.len(), 2);
    assert!(matches!(&context[0], Message::User(user) if user.content == "cancel me"));
    assert!(matches!(&context[1], Message::User(user) if user.content == "next"));
}

#[tokio::test]
async fn cancelling_a_tool_keeps_finished_results_and_records_remaining_calls() {
    let script = scripted(vec![
        Ok(response(
            "",
            vec![
                ToolCall {
                    thought_signature: None,
                    id: "fast-call".into(),
                    name: "echo".into(),
                    arguments: json!({"value":"completed"}),
                },
                ToolCall {
                    thought_signature: None,
                    id: "slow-call".into(),
                    name: "slow".into(),
                    arguments: json!({}),
                },
                ToolCall {
                    thought_signature: None,
                    id: "later-call".into(),
                    name: "echo".into(),
                    arguments: json!({"value":"not run"}),
                },
            ],
        )),
        Ok(response("resumed", vec![])),
    ]);
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    registry
        .register_plugin(SlowPlugin {
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
        })
        .unwrap();
    let agent = Arc::new(tokio::sync::Mutex::new(Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig::default(),
    )));
    let cancellation = CancellationToken::new();
    let events = Arc::new(Mutex::new(Vec::new()));
    let task_agent = Arc::clone(&agent);
    let task_cancellation = cancellation.clone();
    let task_events = Arc::clone(&events);
    let task = tokio::spawn(async move {
        task_agent
            .lock()
            .await
            .run_turn("use tools", task_cancellation, |event| {
                task_events.lock().unwrap().push(event);
            })
            .await
    });

    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("slow tool started");
    let cancelled_at = tokio::time::Instant::now();
    cancellation.cancel();
    let result = tokio::time::timeout(Duration::from_secs(6), task)
        .await
        .expect("unresponsive tool is discarded at the cancellation limit")
        .unwrap();
    assert!(cancelled_at.elapsed() >= Duration::from_millis(4_800));
    assert!(cancelled_at.elapsed() < Duration::from_secs(6));
    assert!(dropped.load(Ordering::SeqCst));
    assert_eq!(result.end_reason, TurnEndReason::Interrupted);

    let log = agent.lock().await.history().to_vec();
    {
        let events = events.lock().unwrap();
        assert_eq!(recorded_messages(&events), log);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
                .count(),
            1
        );
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolCallFinished {
                call_id,
                cancelled: true,
                ..
            } if call_id == "slow-call"
        )));
        for call_id in ["fast-call", "later-call"] {
            assert!(events.iter().any(|event| matches!(event,
                AgentEvent::ToolCallFinished { call_id: id, cancelled: false, .. } if id == call_id)));
        }
    }
    assert_eq!(log.len(), 5);
    assert!(matches!(&log[2], Message::ToolResult(result)
        if result.tool_call_id == "fast-call" && result.content == "echo: completed" && !result.is_error));
    assert!(matches!(&log[3], Message::ToolResult(result)
        if result.tool_call_id == "slow-call"
            && result.content == "Tool execution cancelled."
            && result.is_error));
    assert!(matches!(&log[4], Message::ToolResult(result)
        if result.tool_call_id == "later-call" && result.content == "echo: not run" && !result.is_error));
    drop(events);

    assert_eq!(
        agent
            .lock()
            .await
            .run_turn("resume", CancellationToken::new(), |_| {})
            .await
            .end_reason,
        TurnEndReason::Completed
    );
    let context = &script.lock().unwrap().requests[1];
    assert_eq!(context.len(), 6);
    assert!(matches!(&context[2], Message::ToolResult(result) if !result.is_error));
    assert_eq!(
        context
            .iter()
            .filter(|message| matches!(message, Message::ToolResult(result) if result.is_error))
            .count(),
        1
    );
}

#[tokio::test]
async fn tool_results_survive_a_later_model_failure() {
    let script = scripted(vec![
        Ok(response(
            "",
            vec![ToolCall {
                thought_signature: None,
                id: "call-1".into(),
                name: "echo".into(),
                arguments: json!({"value":"saved"}),
            }],
        )),
        Err(ModelError::Request("offline after tool".into())),
        Ok(response("continued", vec![])),
    ]);
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig::default(),
    );

    let mut events = Vec::new();
    assert_eq!(
        agent
            .run_turn("use echo", CancellationToken::new(), |event| events
                .push(event))
            .await
            .end_reason,
        TurnEndReason::Error {
            message: "model request failed: offline after tool".into()
        }
    );
    assert_eq!(agent.history().len(), 4);
    assert_eq!(recorded_messages(&events), agent.history());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
            .count(),
        1
    );
    assert!(matches!(&agent.history()[2], Message::ToolResult(result)
        if result.tool_call_id == "call-1" && result.content == "echo: saved" && !result.is_error));
    assert!(matches!(&agent.history()[3], Message::Assistant(message)
        if message.stop_reason == StopReason::Error));

    assert_eq!(
        agent
            .run_turn("continue", CancellationToken::new(), |_| {})
            .await
            .response,
        "continued"
    );
    let projected = &script.lock().unwrap().requests[2];
    assert_eq!(projected.len(), 4);
    assert!(matches!(&projected[0], Message::User(user) if user.content == "use echo"));
    assert!(
        matches!(&projected[1], Message::Assistant(message) if message.tool_calls().count() == 1)
    );
    assert!(
        matches!(&projected[2], Message::ToolResult(result) if result.content == "echo: saved")
    );
    assert!(matches!(&projected[3], Message::User(user) if user.content == "continue"));
}

#[tokio::test]
async fn max_tool_rounds_records_error_results_and_allows_a_followup_turn() {
    let script = scripted(vec![
        Ok(response(
            "",
            vec![ToolCall {
                thought_signature: None,
                id: "call-1".into(),
                name: "echo".into(),
                arguments: json!({"value":"first"}),
            }],
        )),
        Ok(response(
            "",
            vec![
                ToolCall {
                    thought_signature: None,
                    id: "call-2".into(),
                    name: "echo".into(),
                    arguments: json!({"value":"second"}),
                },
                ToolCall {
                    thought_signature: None,
                    id: "call-3".into(),
                    name: "echo".into(),
                    arguments: json!({"value":"third"}),
                },
            ],
        )),
        Ok(response("done", vec![])),
    ]);
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig {
            max_tool_rounds: Some(1),
            ..AgentConfig::default()
        },
    );

    let mut events = Vec::new();
    let result = agent
        .run_turn("work", CancellationToken::new(), |event| events.push(event))
        .await;
    assert_eq!(result.end_reason, TurnEndReason::ToolRoundLimit);
    assert_eq!(recorded_messages(&events), agent.history());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
            .count(),
        1
    );
    assert!(matches!(&agent.history()[2], Message::ToolResult(result)
        if result.tool_call_id == "call-1" && !result.is_error));
    for (index, id) in [(4, "call-2"), (5, "call-3")] {
        assert!(
            matches!(&agent.history()[index], Message::ToolResult(result)
            if result.tool_call_id == id && result.is_error
                && result.content.contains("Maximum tool rounds"))
        );
    }

    agent
        .run_turn("continue", CancellationToken::new(), |_| {})
        .await;
    let projected = &script.lock().unwrap().requests[2];
    assert_eq!(projected.len(), 7);
    assert!(
        projected
            .iter()
            .filter(|message| matches!(message, Message::ToolResult(_)))
            .count()
            == 3
    );
    assert!(projected.iter().all(|message| !matches!(message,
        Message::ToolResult(result) if result.content == "No result provided")));
}

#[tokio::test]
async fn default_tool_rounds_are_unlimited() {
    let mut replies: Vec<_> = (0..9)
        .map(|round| {
            Ok(response(
                "",
                vec![ToolCall {
                    thought_signature: None,
                    id: format!("call-{round}"),
                    name: "echo".into(),
                    arguments: json!({"value": format!("round-{round}")}),
                }],
            ))
        })
        .collect();
    replies.push(Ok(response("done", vec![])));
    let script = scripted(replies);

    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig::default(),
    );

    let result = agent
        .run_turn("work", CancellationToken::new(), |_| {})
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    assert_eq!(result.response, "done");
    assert_eq!(script.lock().unwrap().requests.len(), 10);
    assert_eq!(
        agent
            .history()
            .iter()
            .filter(|message| matches!(message, Message::ToolResult(_)))
            .count(),
        9
    );
}

#[tokio::test]
async fn length_truncation_is_logged_without_running_embedded_tools() {
    let script = scripted(vec![
        Ok(AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: vec![
                ContentBlock::Text {
                    text: "partial reply".into(),
                    text_signature: None,
                },
                ContentBlock::ToolCall(ToolCall {
                    thought_signature: None,
                    id: "call-1".into(),
                    name: "echo".into(),
                    arguments: json!({"value":"must not run"}),
                }),
            ],
            usage: Usage::default(),
            stop_reason: StopReason::Length,
            error_message: None,
        }),
        Ok(response("continued", vec![])),
    ]);
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig::default(),
    );
    let mut events = Vec::new();

    let result = agent
        .run_turn("first", CancellationToken::new(), |event| {
            events.push(event)
        })
        .await;
    assert_eq!(result.response, "partial reply");
    assert_eq!(result.end_reason, TurnEndReason::Length);
    assert_eq!(agent.history().len(), 2);
    assert_eq!(recorded_messages(&events), agent.history());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
            .count(),
        1
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AgentEvent::ToolCallStarted { .. }))
    );

    agent
        .run_turn("continue", CancellationToken::new(), |_| {})
        .await;
    let projected = &script.lock().unwrap().requests[1];
    assert_eq!(projected.len(), 4);
    assert!(matches!(&projected[0], Message::User(user) if user.content == "first"));
    assert!(matches!(&projected[1], Message::Assistant(message)
        if message.stop_reason == StopReason::Length && message.text() == "partial reply"));
    assert!(matches!(&projected[2], Message::ToolResult(result)
        if result.tool_call_id == "call-1" && result.content == "No result provided" && result.is_error));
    assert!(matches!(&projected[3], Message::User(user) if user.content == "continue"));
    assert_eq!(
        agent.history().len(),
        4,
        "projection must not append to the log"
    );
}

#[tokio::test]
async fn invalid_assistant_reply_is_recorded_as_an_error_message() {
    let duplicate = ToolCall {
        thought_signature: None,
        id: "same-id".into(),
        name: "echo".into(),
        arguments: json!({"value":"x"}),
    };
    let script = scripted(vec![Ok(response(
        "partial",
        vec![duplicate.clone(), duplicate],
    ))]);
    let mut registry = ToolRegistry::new();
    registry.register_plugin(TestPlugin).unwrap();
    let mut agent = Agent::new(
        MockModel {
            script: Arc::clone(&script),
        },
        registry,
        AgentConfig::default(),
    );
    let mut events = Vec::new();

    assert_eq!(
        agent
            .run_turn("invalid", CancellationToken::new(), |event| events
                .push(event))
            .await
            .end_reason,
        TurnEndReason::Error {
            message: "model returned an invalid response: invalid or duplicate tool call".into()
        }
    );
    assert_eq!(agent.history().len(), 2);
    assert_eq!(recorded_messages(&events), agent.history());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFinished { .. }))
            .count(),
        1
    );
    assert!(matches!(&agent.history()[1], Message::Assistant(message)
        if message.stop_reason == StopReason::Error
            && message.text() == "partial"
            && message.error_message.as_deref().unwrap().contains("duplicate")));
}
