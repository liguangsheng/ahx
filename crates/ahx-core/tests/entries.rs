//! 会话条目：分支树、投影、占用与恢复。

mod common;

use ahx_core::{
    Agent, AgentConfig, AssistantMessage, Branch, CancellationToken, CompactionSettings,
    CompletionRequest, ContentBlock, Entry, EntryLog, EntryPayload, Message, Model, ModelError,
    StopReason, TextSink, ThinkingLevel, ToolRegistry, Usage, UserMessage, estimate_context_tokens,
    estimate_entries_tokens, project_entries,
};
use common::Log;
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
    agent.record_model_change("mock", "model-2", None);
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
    let log = Log::default();
    agent.set_log(log.clone());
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

    agent.open_branch(Branch::of(&log.entries(), Some(&root_reply_id)));
    agent
        .run_turn(
            "new branch prompt",
            ahx_core::CancellationToken::new(),
            |_| {},
        )
        .await;

    // 放弃的一支还在记录里，Agent 手上只有当前这一支。
    let entries = log.entries();
    let known = |entries: &[Entry], id: &String| entries.iter().any(|entry| &entry.id == id);
    assert!(old_branch_ids.iter().all(|id| known(&entries, id)));
    assert!(!old_branch_ids.iter().any(|id| known(agent.entries(), id)));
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
        entries,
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

#[tokio::test]
async fn compaction_keeps_only_what_the_context_uses() {
    let start = |replies: &[&str]| {
        let script = Arc::new(Mutex::new(Script {
            replies: replies.iter().map(|text| reply(text)).collect(),
            requests: Vec::new(),
        }));
        let config = AgentConfig {
            system_prompt: "system".into(),
            compaction: CompactionSettings {
                keep_recent_tokens: 0,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        };
        let model = MockModel(Arc::clone(&script));
        (Agent::new(model, ToolRegistry::new(), config), script)
    };
    let log = Log::default();
    let (mut live, live_script) = start(&["one", "two", "summary", "again", "three"]);
    live.set_log(log.clone());
    live.begin_session();
    live.set_thinking_level(ThinkingLevel::High);
    live.record_thinking_level();
    for prompt in ["first", "second"] {
        live.run_turn(prompt, CancellationToken::new(), |_| {})
            .await;
    }
    let before = log.entries();
    let result = live
        .compact(None, CancellationToken::new(), |_| {})
        .await
        .unwrap();

    // 记录里一条不少；内存里从保留的第一条开始。
    let logged = log.entries();
    assert_eq!(logged[..before.len()], before);
    assert_eq!(logged.len(), before.len() + 1);
    assert_eq!(live.entries()[0].id, result.first_kept_entry_id);
    assert!(live.entries().len() < logged.len());
    assert!(logged.ends_with(live.entries()));

    // 从记录恢复出来的和一直开着的一样，接着发的请求也一样。
    let (mut restored, restored_script) = start(&["again", "three"]);
    restored.replace_session(live.session_id(), logged);
    assert_eq!(restored.entries(), live.entries());
    assert_eq!(restored.context_usage(), live.context_usage());
    assert_eq!(restored.thinking_level(), ThinkingLevel::High);
    live_script.lock().unwrap().requests.clear();
    live_script.lock().unwrap().replies = [reply("again"), reply("three")].into();
    for agent in [&mut live, &mut restored] {
        for prompt in ["third", "fourth"] {
            agent
                .run_turn(prompt, CancellationToken::new(), |_| {})
                .await;
        }
    }
    let requests = &live_script.lock().unwrap().requests;
    assert_eq!(*requests, restored_script.lock().unwrap().requests);
    assert_eq!(requests.len(), 2);

    // 新条目接在压缩那条后面。
    let logged = log.entries();
    assert_eq!(logged.len(), before.len() + 5);
    for pair in logged.windows(2) {
        assert_eq!(pair[1].parent_id.as_ref(), Some(&pair[0].id));
    }
}

#[test]
fn ids_used_anywhere_in_the_session_are_not_taken_again() {
    /// 头几个编号都说用过了。
    #[derive(Clone, Default)]
    struct Taken(Arc<Mutex<Vec<String>>>);

    impl EntryLog for Taken {
        fn append(&self, entry: &Entry) {
            let asked = self.0.lock().unwrap();
            assert_eq!(asked.len(), 4);
            assert_eq!(asked.last(), Some(&entry.id));
        }

        fn contains(&self, id: &str) -> bool {
            let mut asked = self.0.lock().unwrap();
            asked.push(id.to_owned());
            asked.len() < 4
        }
    }

    let mut agent = agent(Vec::new());
    agent.set_log(Taken::default());
    agent.begin_session();
    assert_eq!(agent.entries().len(), 1);
}
