//! 会话条目：分支树、投影、占用与恢复。

use ahx_core::{
    Agent, AgentConfig, AssistantMessage, CompletionRequest, ContentBlock, Entry, EntryPayload,
    Message, Model, ModelError, StopReason, TextSink, ThinkingLevel, ToolRegistry, Usage,
    UserMessage, estimate_context_tokens, estimate_entries_tokens, project_entries,
};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct Script {
    replies: VecDeque<AssistantMessage>,
    requests: Vec<Vec<Message>>,
}

struct MockModel(Arc<Mutex<Script>>);

#[async_trait::async_trait]
impl Model for MockModel {
    fn name(&self) -> &str {
        "mock"
    }

    fn thinking_settings(&self) -> ahx_core::ThinkingSettings {
        ahx_core::ThinkingSettings {
            reasoning: true,
            ..ahx_core::ThinkingSettings::default()
        }
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let mut script = self.0.lock().unwrap();
        script.requests.push(request.messages.to_vec());
        Ok(script.replies.pop_front().expect("reply"))
    }
}

struct IdentifiedModel(MockModel);

#[async_trait::async_trait]
impl Model for IdentifiedModel {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn api(&self) -> Option<&str> {
        Some("fixture-api")
    }

    fn provider(&self) -> Option<&str> {
        Some("fixture-provider")
    }

    fn model_id(&self) -> Option<&str> {
        Some("fixture-model")
    }

    fn thinking_settings(&self) -> ahx_core::ThinkingSettings {
        self.0.thinking_settings()
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        sink: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        self.0.complete(request, sink).await
    }
}

fn reply(text: &str) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,

        content: vec![ContentBlock::Text {
            text: text.into(),
            text_signature: None,
        }],
        usage: Usage {
            cache_read: 0,
            cache_write: 0,

            input: 10,
            output: 2,
            total_tokens: 12,
        },
        stop_reason: StopReason::Stop,
        error_message: None,
    }
}

fn agent(replies: Vec<AssistantMessage>) -> Agent {
    let script = Arc::new(Mutex::new(Script {
        replies: replies.into(),
        requests: Vec::new(),
    }));
    Agent::new(
        MockModel(script),
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "system".into(),
            ..AgentConfig::default()
        },
    )
}

#[tokio::test]
async fn entries_form_a_linear_chain_with_ids_and_timestamps() {
    let model = MockModel(Arc::new(Mutex::new(Script {
        replies: VecDeque::new(),
        requests: Vec::new(),
    })));
    let script = model.0.clone();
    script.lock().unwrap().replies.push_back(reply("hi"));
    let mut agent = Agent::new(
        model,
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "system".into(),
            ..AgentConfig::default()
        },
    );
    agent
        .run_turn("hello", ahx_core::CancellationToken::new(), |_| {})
        .await;

    let entries = agent.entries();
    assert!(entries.len() >= 2, "{entries:#?}");
    assert_eq!(entries[0].parent_id, None);
    for (index, entry) in entries.iter().enumerate() {
        assert_eq!(entry.id.len(), 8, "{}", entry.id);
        assert!(
            entry
                .id
                .chars()
                .all(|character| character.is_ascii_hexdigit()),
            "{}",
            entry.id
        );
        assert_eq!(entry.timestamp.len(), 24, "{}", entry.timestamp);
        assert!(entry.timestamp.ends_with('Z'), "{}", entry.timestamp);
        assert_eq!(
            entry.parent_id.as_deref(),
            (index > 0).then(|| entries[index - 1].id.as_str())
        );
    }
    assert_eq!(agent.history().len(), 2);
    assert_eq!(
        project_entries(agent.entries()),
        ahx_core::project_context(&agent.history())
    );
    assert!(
        entries
            .iter()
            .any(|entry| matches!(entry.payload, EntryPayload::Message(Message::Assistant(_))))
    );
}

#[tokio::test]
async fn model_and_thinking_entries_are_not_projected() {
    let mut agent = agent(Vec::new());
    agent.set_thinking_level(ThinkingLevel::High);
    agent.record_model_change("mock", "model-2");
    agent.record_message(Message::User(UserMessage {
        content: "hello".into(),
    }));

    let entries = agent.entries();
    assert!(entries.len() >= 3);
    assert!(matches!(
        entries[entries.len() - 2].payload,
        EntryPayload::ModelChange { .. }
    ));
    let projected = project_entries(entries);
    assert_eq!(projected.len(), 1);
    assert_eq!(projected, agent.history());
    assert_eq!(
        estimate_entries_tokens(entries),
        estimate_context_tokens(&projected)
    );
}

#[tokio::test]
async fn assistant_entries_record_adapter_identity_without_changing_requests() {
    let script = Arc::new(Mutex::new(Script {
        replies: VecDeque::from([reply("identified")]),
        requests: Vec::new(),
    }));
    let mut agent = Agent::new(
        IdentifiedModel(MockModel(script.clone())),
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "system".into(),
            ..AgentConfig::default()
        },
    );
    agent
        .run_turn("hello", ahx_core::CancellationToken::new(), |_| {})
        .await;

    let assistant = agent
        .entries()
        .iter()
        .find_map(|entry| match &entry.payload {
            EntryPayload::Message(Message::Assistant(message)) => Some(message),
            _ => None,
        })
        .unwrap();
    assert_eq!(assistant.api.as_deref(), Some("fixture-api"));
    assert_eq!(assistant.provider.as_deref(), Some("fixture-provider"));
    assert_eq!(assistant.model.as_deref(), Some("fixture-model"));
    assert_eq!(script.lock().unwrap().requests.len(), 1);
}

#[tokio::test]
async fn navigating_to_earlier_entry_keeps_abandoned_branch_and_forks_parent_chain() {
    let model = MockModel(Arc::new(Mutex::new(Script {
        replies: VecDeque::from([
            reply("root reply"),
            reply("old branch"),
            reply("new branch"),
        ]),
        requests: Vec::new(),
    })));
    let script = model.0.clone();
    let mut agent = Agent::new(
        model,
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "system".into(),
            ..AgentConfig::default()
        },
    );
    agent
        .run_turn("root", ahx_core::CancellationToken::new(), |_| {})
        .await;
    let root_reply_id = agent.entries().last().unwrap().id.clone();
    agent
        .run_turn(
            "old branch prompt",
            ahx_core::CancellationToken::new(),
            |_| {},
        )
        .await;
    let old_branch_ids: Vec<_> = agent.entries()[2..]
        .iter()
        .map(|entry| entry.id.clone())
        .collect();

    agent.navigate_to(Some(&root_reply_id)).unwrap();
    agent
        .run_turn(
            "new branch prompt",
            ahx_core::CancellationToken::new(),
            |_| {},
        )
        .await;

    let entries = agent.entries();
    assert!(
        old_branch_ids
            .iter()
            .all(|id| entries.iter().any(|entry| &entry.id == id))
    );
    let new_user = entries
        .iter()
        .find(|entry| {
            matches!(&entry.payload,
                EntryPayload::Message(Message::User(user)) if user.content == "new branch prompt"
            )
        })
        .unwrap();
    assert_eq!(new_user.parent_id.as_deref(), Some(root_reply_id.as_str()));
    let history: Vec<_> = agent
        .history()
        .into_iter()
        .filter_map(|message| match message {
            Message::User(user) => Some(user.content),
            _ => None,
        })
        .collect();
    assert_eq!(history, ["root", "new branch prompt"]);
    assert_eq!(
        agent.active_leaf_id(),
        entries.last().map(|entry| entry.id.as_str())
    );

    let requests = &script.lock().unwrap().requests;
    assert!(requests[2].iter().any(|message| matches!(message,
        Message::User(user) if user.content == "new branch prompt"
    )));
    assert!(!requests[2].iter().any(|message| matches!(message,
        Message::User(user) if user.content == "old branch prompt"
    )));

    let restored = Agent::restore(
        MockModel(Arc::new(Mutex::new(Script {
            replies: VecDeque::new(),
            requests: Vec::new(),
        }))),
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "system".into(),
            ..AgentConfig::default()
        },
        entries.to_vec(),
    );
    assert_eq!(restored.history(), agent.history());
}

#[tokio::test]
async fn restore_replays_entries_and_keeps_requests_identical() {
    let first = MockModel(Arc::new(Mutex::new(Script {
        replies: VecDeque::from([reply("first")]),
        requests: Vec::new(),
    })));
    let first_script = first.0.clone();
    let mut agent = Agent::new(
        first,
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "system".into(),
            ..AgentConfig::default()
        },
    );
    agent.set_thinking_level(ThinkingLevel::High);
    agent
        .run_turn("hello", ahx_core::CancellationToken::new(), |_| {})
        .await;

    let entries: Vec<Entry> = agent.entries().to_vec();
    let thinking = agent.thinking_level();
    let usage = agent.context_usage().used_tokens;
    let projected = project_entries(&entries);
    assert!(!projected.is_empty());
    drop(first_script);

    let second = MockModel(Arc::new(Mutex::new(Script {
        replies: VecDeque::from([reply("second")]),
        requests: Vec::new(),
    })));
    let second_script = second.0.clone();
    let mut restored = Agent::restore(
        second,
        ToolRegistry::new(),
        AgentConfig {
            system_prompt: "system".into(),
            ..AgentConfig::default()
        },
        entries.clone(),
    );
    assert_eq!(restored.entries(), entries.as_slice());
    assert_eq!(restored.thinking_level(), thinking);
    assert_eq!(restored.context_usage().used_tokens, usage);

    restored
        .run_turn("again", ahx_core::CancellationToken::new(), |_| {})
        .await;
    let request = &second_script.lock().unwrap().requests[0];
    assert_eq!(&request[..projected.len()], projected.as_slice());
}

#[test]
fn turn_status_entries_are_persisted_but_excluded_from_model_history() {
    let mut agent = agent(Vec::new());
    agent.record_message(Message::User(UserMessage {
        content: "keep this prompt".into(),
    }));
    let history = agent.history();
    let projected = project_entries(agent.entries());
    let token_estimate = estimate_entries_tokens(agent.entries());

    agent.record_turn_status(
        "Done".into(),
        "2026-06-01 12:00:00 +00:00".into(),
        1500,
        42,
        2,
    );

    assert!(matches!(
        agent.entries().last().unwrap().payload,
        EntryPayload::TurnStatus { .. }
    ));
    assert_eq!(agent.history(), history);
    assert_eq!(project_entries(agent.entries()), projected);
    assert_eq!(estimate_entries_tokens(agent.entries()), token_estimate);
}
