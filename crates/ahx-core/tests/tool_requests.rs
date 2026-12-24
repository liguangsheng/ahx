//! 工具自己另发的模型请求：谁在用它，花了多少记在哪里。

use ahx_core::{
    Agent, AgentConfig, AgentEvent, AssistantMessage, CancellationToken, CompletionRequest,
    ContentBlock, Message, Model, ModelError, ReplyUsage, StopReason, TextSink, Tool, ToolCall,
    ToolContext, ToolDefinition, ToolError, ToolOutput, ToolRegistry, ToolResultMessage,
    TurnEndReason, TurnResult, Usage, async_trait,
};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Mutex, time::Duration};

/// 先调用工具，做完就停；每条回复用 100。
struct Script(Mutex<VecDeque<Vec<ToolCall>>>);

#[async_trait]
impl Model for Script {
    fn name(&self) -> &str {
        "main"
    }

    fn api(&self) -> Option<&str> {
        Some("some-api")
    }

    fn provider(&self) -> Option<&str> {
        Some("gateway")
    }

    fn model_id(&self) -> Option<&str> {
        Some("main-1")
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let calls = self.0.lock().unwrap().pop_front();
        let (stop_reason, content) = match calls {
            Some(calls) => (
                StopReason::ToolUse,
                calls.into_iter().map(ContentBlock::ToolCall).collect(),
            ),
            None => (
                StopReason::Stop,
                vec![ContentBlock::Text {
                    text: "done".into(),
                    text_signature: None,
                }],
            ),
        };
        Ok(AssistantMessage {
            api: None,
            provider: None,
            model: None,
            content,
            usage: used(100).usage,
            stop_reason,
            error_message: None,
        })
    }
}

fn used(tokens: u64) -> ReplyUsage {
    ReplyUsage {
        provider: Some("gateway".into()),
        model: Some("helper-1".into()),
        usage: Usage {
            input: tokens,
            total_tokens: tokens,
            ..Usage::default()
        },
    }
}

/// 丢掉时才报账，像一次等到一半放下的请求。
struct Unfinished(ToolContext, u64);

impl Drop for Unfinished {
    fn drop(&mut self) {
        self.0.count(used(self.1));
    }
}

struct Asks;

#[async_trait]
impl Tool for Asks {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "asks".into(),
            description: "Ask another model.".into(),
            parameters: json!({"type": "object"}),
        }
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let cancelled = context.cancellation_token().clone();
        match input["how"].as_str().unwrap() {
            "well" => {
                context.count(used(1));
                context.count(used(2));
                let model = context.model;
                Ok(ToolOutput {
                    content: format!("{:?} {:?} {:?}", model.api, model.provider, model.model),
                    images: Vec::new(),
                    details: None,
                })
            }
            "badly" => {
                context.count(used(4));
                Err(ToolError::Direct("no answer".into()))
            }
            "until stopped" => {
                let _asking = Unfinished(context, 8);
                cancelled.cancelled().await;
                Err(ToolError::Direct("stopped".into()))
            }
            // 不理会中断，等到最后被丢掉。
            _ => {
                let _asking = Unfinished(context, 16);
                std::future::pending().await
            }
        }
    }
}

/// 一轮里各调用一次；`stop` 时等工具都开始了就中断。
async fn turn(how: &[&str], stop: bool) -> (TurnResult, Vec<AgentEvent>, Vec<ToolResultMessage>) {
    let calls = how.iter().map(|how| ToolCall {
        id: format!("call {how}"),
        name: "asks".into(),
        arguments: json!({"how": how}),
        thought_signature: None,
    });
    let model = Script(Mutex::new([calls.collect()].into()));
    let mut tools = ToolRegistry::new();
    tools.register_tools(vec![Box::new(Asks)]).unwrap();
    let mut agent = Agent::new(model, tools, AgentConfig::default());
    let cancellation = CancellationToken::new();
    if stop {
        let cancellation = cancellation.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            cancellation.cancel();
        });
    }
    let mut events = Vec::new();
    let result = agent
        .run_turn("go", cancellation, |event| events.push(event))
        .await;
    let history = agent.history();
    let results = history.iter().filter_map(|message| match message {
        Message::ToolResult(result) => Some(result.clone()),
        _ => None,
    });
    (result, events, results.collect())
}

fn billed(events: &[AgentEvent]) -> Vec<ReplyUsage> {
    events.iter().flat_map(AgentEvent::replies).collect()
}

#[tokio::test]
async fn what_a_tool_asks_for_is_billed_to_its_call() {
    let (result, events, results) = turn(&["well", "badly"], false).await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);

    let [well, badly] = results.as_slice() else {
        panic!("{results:?}");
    };
    let identity = r#"Some("some-api") Some("gateway") Some("main-1")"#;
    assert_eq!(well.content, identity);
    assert_eq!(well.asked, [used(1), used(2)]);
    // 没做成的也花了钱。
    assert!(badly.is_error);
    assert_eq!(badly.asked, [used(4)]);

    assert_eq!(result.usage.total_tokens, 100 + 1 + 2 + 4 + 100);
    let tokens = billed(&events);
    let tokens = tokens.iter().map(|reply| reply.usage.total_tokens);
    assert_eq!(tokens.collect::<Vec<_>>(), [100, 1, 2, 4, 100]);
}

#[tokio::test(start_paused = true)]
async fn a_call_that_was_stopped_still_says_what_it_used() {
    let (result, events, results) = turn(&["until stopped", "forever"], true).await;
    assert_eq!(result.end_reason, TurnEndReason::Interrupted);

    let asked = |result: &ToolResultMessage| result.asked.clone();
    let asked: Vec<_> = results.iter().map(asked).collect();
    assert_eq!(asked, [[used(8)], [used(16)]]);
    assert_eq!(result.usage.total_tokens, 100 + 8 + 16);
    assert_eq!(billed(&events).len(), 3);
}
