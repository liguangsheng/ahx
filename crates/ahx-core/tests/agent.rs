use ahx_core::{
    Agent, AgentConfig, AgentEvent, ChatMessage, CompletionRequest, CompletionResponse, Model,
    ModelError, Plugin, PluginManifest, RegistryError, TextSink, Tool, ToolCall, ToolContext,
    ToolDefinition, ToolError, ToolOutput, ToolRegistry, async_trait,
};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct Script {
    replies: VecDeque<Result<CompletionResponse, ModelError>>,
    requests: Vec<Vec<ChatMessage>>,
    /// 每次请求发给模型的工具名。
    offered: Vec<Vec<String>>,
}

struct MockModel {
    script: Arc<Mutex<Script>>,
}

#[async_trait]
impl Model for MockModel {
    fn name(&self) -> &str {
        "mock"
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<CompletionResponse, ModelError> {
        let mut script = self.script.lock().unwrap();
        script.requests.push(request.messages.to_vec());
        script
            .offered
            .push(request.tools.iter().map(|tool| tool.name.clone()).collect());
        let response = script.replies.pop_front().unwrap()?;
        if !response.message.content.is_empty() {
            on_text(&response.message.content);
        }
        Ok(response)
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
            details: Some(json!({"echo": content})),
        })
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

fn response(content: &str, calls: Vec<ToolCall>) -> CompletionResponse {
    CompletionResponse {
        message: ChatMessage::assistant_with_tools(content, calls),
        usage: None,
        finish_reason: Some("stop".into()),
    }
}

fn scripted(replies: Vec<Result<CompletionResponse, ModelError>>) -> Arc<Mutex<Script>> {
    Arc::new(Mutex::new(Script {
        replies: replies.into(),
        requests: Vec::new(),
        offered: Vec::new(),
    }))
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

#[tokio::test]
async fn unselected_tool_is_not_offered_and_calls_fail_as_unknown() {
    let script = scripted(vec![
        Ok(response(
            "",
            vec![ToolCall {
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
    agent
        .run_turn("write something", |event| events.push(event))
        .await
        .unwrap();

    assert_eq!(script.lock().unwrap().offered[0], ["read"]);
    let failure = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolCallFinished {
                success: false,
                content,
                details,
                ..
            } => {
                assert!(details.is_none());
                Some(content.clone())
            }
            _ => None,
        })
        .unwrap();
    assert!(failure.contains("unknown tool 'write'"));
    assert!(!failure.starts_with('{'));
    assert!(!failure.contains("\"error\""));
    let script = script.lock().unwrap();
    assert_eq!(script.requests[1].last().unwrap().content, failure);
}

#[tokio::test]
async fn tool_round_is_committed_in_order() {
    const INPUT: &str = "line 1\n\"quoted\"\\path";
    let script = scripted(vec![
        Ok(response(
            "",
            vec![ToolCall {
                id: "call-1".into(),
                name: "echo".into(),
                arguments: json!({"value":INPUT}),
            }],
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
        .run_turn("use echo", |event| events.push(event))
        .await
        .unwrap();

    assert_eq!(result.response, "finished");
    assert_eq!(result.rounds, 2);
    assert_eq!(agent.history().len(), 4);
    let success = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolCallFinished {
                success: true,
                content,
                details,
                ..
            } => Some((content.clone(), details.clone())),
            _ => None,
        })
        .unwrap();
    assert_eq!(success.0, format!("echo: {INPUT}"));
    assert_eq!(success.1, Some(json!({"echo":INPUT})));
    let script = script.lock().unwrap();
    assert_eq!(script.requests[1].last().unwrap().content, success.0);
    assert_eq!(
        script.requests[1].last().unwrap().role,
        ahx_core::Role::Tool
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
    agent.run_turn("hi", |_| {}).await.unwrap();

    let system = &script.lock().unwrap().requests[0][0];
    assert_eq!(system.role, ahx_core::Role::System);
    assert_eq!(system.content, "BASE\n\nPLUGIN-GUIDANCE\n\nAPPEND");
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
    agent.run_turn("one", |_| {}).await.unwrap();
    agent.set_model(
        MockModel {
            script: Arc::clone(&second),
        },
        Some(0.2),
        3,
    );
    let result = agent.run_turn("two", |_| {}).await.unwrap();

    assert_eq!(result.response, "second answer");
    assert_eq!(first.lock().unwrap().requests.len(), 1);
    let seen: Vec<_> = second.lock().unwrap().requests[0]
        .iter()
        .map(|message| message.content.clone())
        .collect();
    assert_eq!(seen[1..], ["one", "first answer", "two"]);
}

#[tokio::test]
async fn failed_turn_does_not_commit_partial_history() {
    let script = scripted(vec![Err(ModelError::Request("offline".into()))]);
    let mut agent = Agent::new(
        MockModel { script },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    assert!(agent.run_turn("hello", |_| {}).await.is_err());
    assert!(agent.history().is_empty());
}
