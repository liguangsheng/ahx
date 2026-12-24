//! Pi 1.9.0 dist 由 Node 运行后生成的期望值。
use ahx_core::{
    AssistantMessage, CompactionEntry, CompactionPreparation, CompactionSettings, ContentBlock,
    CustomMessage, Entry, EntryPayload, Message, StopReason, SystemMessage, ToolCall,
    ToolResultMessage, Usage, UserMessage, prepare_compaction, project_entries,
    serialize_conversation, summary_prompt,
};
use serde_json::{Value, json};

fn user(text: &str) -> EntryPayload {
    EntryPayload::Message(Message::User(UserMessage {
        content: text.into(),
    }))
}

fn assistant(content: Vec<ContentBlock>) -> EntryPayload {
    EntryPayload::Message(Message::Assistant(AssistantMessage {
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
        usage: Usage {
            cache_read: 0,
            cache_write: 0,

            input: 30,
            output: 3,
            total_tokens: 33,
        },
        error_message: None,
    }))
}

fn text(value: &str) -> ContentBlock {
    ContentBlock::Text {
        text: value.into(),
        text_signature: None,
    }
}
fn call(name: &str, arguments: Value) -> ContentBlock {
    ContentBlock::ToolCall(ToolCall {
        thought_signature: None,
        id: "call".into(),
        name: name.into(),
        arguments,
    })
}
fn tool(output: &str) -> EntryPayload {
    EntryPayload::Message(Message::ToolResult(ToolResultMessage {
        tool_call_id: "call".into(),
        tool_name: "read".into(),
        content: output.into(),
        details: None,
        is_error: false,
        asked: Vec::new(),
    }))
}
fn chain(payloads: Vec<EntryPayload>) -> Vec<Entry> {
    payloads
        .into_iter()
        .enumerate()
        .map(|(index, payload)| Entry {
            id: format!("{:08x}", index + 1),
            parent_id: (index > 0).then(|| format!("{index:08x}")),
            timestamp: "2026-12-16T00:00:00.000Z".into(),
            timestamp_ms: 1,
            payload,
        })
        .collect()
}
fn cases() -> Vec<(&'static str, Vec<EntryPayload>, u64)> {
    let system = || {
        EntryPayload::Message(Message::System(SystemMessage {
            content: "system prompt".into(),
        }))
    };
    vec![
        (
            "history",
            vec![
                system(),
                user("old request"),
                assistant(vec![text("old answer")]),
                user("keep this request"),
                assistant(vec![text("latest answer")]),
            ],
            6,
        ),
        (
            "split",
            vec![
                system(),
                user("old request"),
                assistant(vec![text("old answer")]),
                user("active request"),
                assistant(vec![text("working"), call("read", json!({"path":"b"}))]),
                tool("long result"),
                assistant(vec![text("newest answer")]),
            ],
            1,
        ),
        (
            "tool-boundary",
            vec![
                system(),
                user("old request"),
                assistant(vec![text("old answer")]),
                user("active request"),
                EntryPayload::ModelChange {
                    provider: "fixture".into(),
                    model_id: "fixture".into(),
                    alias: None,
                },
                assistant(vec![call("read", json!({"path":"a"}))]),
                tool(&"z".repeat(400)),
            ],
            2,
        ),
        (
            "unicode",
            vec![
                system(),
                user("路径 🦀 中文"),
                assistant(vec![
                    ContentBlock::Thinking {
                        thinking_signature: None,
                        redacted: false,

                        thinking: "hidden".into(),
                    },
                    text("one"),
                    text("two"),
                    call(
                        "edit",
                        json!({"path":"中文.rs","edits":[{"oldText":"a","newText":"b"}]}),
                    ),
                ]),
                tool(&"😀".repeat(1002)),
                user("keep"),
            ],
            0,
        ),
        (
            "too-small",
            vec![system(), user("first"), assistant(vec![text("reply")])],
            20_000,
        ),
        (
            "excluded-bash",
            vec![
                system(),
                user("old"),
                assistant(vec![text("answer")]),
                EntryPayload::Message(Message::BashExecution(ahx_core::BashExecutionMessage {
                    command: "echo marker".into(),
                    output: "marker".into(),
                    exit_code: Some(0),
                    exclude_from_context: true,
                    cancelled: false,
                    truncated: false,
                    full_output_path: None,
                    full_output_error: None,
                })),
                user("tail"),
                assistant(vec![text("reply")]),
            ],
            2,
        ),
        (
            "omission",
            vec![
                system(),
                user("big input"),
                EntryPayload::Message(Message::Assistant(AssistantMessage {
                    api: None,
                    provider: None,
                    model: None,

                    content: vec![text("failed")],
                    usage: Usage {
                        cache_read: 0,
                        cache_write: 0,

                        input: 30,
                        output: 3,
                        total_tokens: 33,
                    },
                    stop_reason: StopReason::Error,
                    error_message: Some("too many tokens".into()),
                })),
                EntryPayload::ContextOmission {
                    target_id: "00000003".into(),
                },
            ],
            0,
        ),
    ]
}
fn comparable(message: &Message) -> Value {
    match message {
        Message::User(user) => json!({"role":"user","text":user.content}),
        Message::Assistant(assistant) => {
            json!({"role":"assistant","text":assistant.text(),"calls":assistant.tool_calls().map(|call| json!({"name":call.name,"arguments":call.arguments})).collect::<Vec<_>>()})
        }
        Message::ToolResult(result) => {
            json!({"role":"toolResult","text":result.content,"toolCallId":result.tool_call_id})
        }
        Message::BashExecution(_) => json!({"role":"bashExecution","text":""}),
        _ => panic!("unexpected message: {message:?}"),
    }
}
fn comparable_preparation(prepared: &CompactionPreparation) -> Value {
    json!({
        "firstKeptEntryId":prepared.first_kept_entry_id,"isSplitTurn":prepared.is_split_turn,
        "messagesToSummarize":prepared.messages_to_summarize.iter().map(comparable).collect::<Vec<_>>(),
        "turnPrefixMessages":prepared.turn_prefix_messages.iter().map(comparable).collect::<Vec<_>>(),
        "readFiles":prepared.read_files,"modifiedFiles":prepared.modified_files,
    })
}

#[test]
fn preparation_and_prompts_match_pi_node_fixtures() {
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/pi_compaction_golden.json")).unwrap();
    let prompts: Value =
        serde_json::from_str(include_str!("fixtures/pi_compaction_prompts.json")).unwrap();
    assert_eq!(
        ahx_core::compaction::SUMMARIZATION_SYSTEM_PROMPT,
        prompts["system"]
    );
    for (name, payloads, budget) in cases() {
        let entries = chain(payloads);
        let settings = CompactionSettings {
            keep_recent_tokens: budget,
            ..CompactionSettings::default()
        };
        let prepared = prepare_compaction(&entries, settings);
        let mut expected = golden["cases"][name].clone();
        if let Some(fields) = expected.as_object_mut() {
            fields.remove("projectedContext");
        }
        assert_eq!(
            prepared
                .as_ref()
                .map(comparable_preparation)
                .unwrap_or(Value::Null),
            expected,
            "{name}"
        );
        if name == "split" {
            let prepared = prepared.unwrap();
            assert_eq!(
                summary_prompt(
                    &prepared.messages_to_summarize,
                    None,
                    Some("retain exact paths"),
                    false
                ),
                prompts["initial"]
            );
            assert_eq!(
                summary_prompt(
                    &prepared.messages_to_summarize,
                    Some("previous checkpoint"),
                    Some("retain exact paths"),
                    false
                ),
                prompts["update"]
            );
            assert_eq!(
                summary_prompt(
                    &prepared.turn_prefix_messages,
                    None,
                    Some("retain exact paths"),
                    true
                ),
                prompts["prefix"]
            );
        }
    }
}

#[test]
fn repeated_compaction_includes_the_previous_kept_messages_and_file_lists() {
    let (_, payloads, budget) = cases().into_iter().find(|case| case.0 == "split").unwrap();
    let mut entries = chain(payloads);
    let before = prepare_compaction(
        &entries,
        CompactionSettings {
            keep_recent_tokens: budget,
            ..CompactionSettings::default()
        },
    )
    .unwrap();
    let mut checkpoint = chain(vec![EntryPayload::Compaction(CompactionEntry {
        summary: "previous checkpoint".into(),
        first_kept_entry_id: before.first_kept_entry_id,
        tokens_before: 33,
        asked: Vec::new(),
        details: Some(json!({"readFiles":["b"],"modifiedFiles":[]})),
        from_hook: None,
        system_message: Some(SystemMessage {
            content: "system prompt".into(),
        }),
    })])
    .pop()
    .unwrap();
    checkpoint.id = "cccccccc".into();
    checkpoint.parent_id = entries.last().map(|entry| entry.id.clone());
    entries.push(checkpoint);
    let mut next = chain(vec![
        user("next user"),
        assistant(vec![text("next answer")]),
    ]);
    next[0].id = "dddddddd".into();
    next[0].parent_id = Some("cccccccc".into());
    next[1].id = "eeeeeeee".into();
    next[1].parent_id = Some("dddddddd".into());
    entries.extend(next);
    let repeated = prepare_compaction(
        &entries,
        CompactionSettings {
            keep_recent_tokens: 0,
            ..CompactionSettings::default()
        },
    )
    .unwrap();
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/pi_compaction_golden.json")).unwrap();
    assert_eq!(comparable_preparation(&repeated), golden["repeated"]);
    assert_eq!(
        serialize_conversation(&repeated.messages_to_summarize),
        "[Assistant]: newest answer"
    );
    assert_eq!(
        repeated.previous_summary.as_deref(),
        Some("previous checkpoint")
    );
    assert_eq!(repeated.read_files, ["b"]);
}

#[test]
fn compacted_projection_matches_pi_node_fixture() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/pi_compaction_golden.json")).unwrap();
    let (_, payloads, _) = cases()
        .into_iter()
        .find(|case| case.0 == "history")
        .unwrap();
    let mut entries = chain(payloads);
    entries.push(Entry {
        id: "cccccccc".into(),
        parent_id: Some("00000005".into()),
        timestamp: "2026-12-16T00:00:01.000Z".into(),
        timestamp_ms: 2,
        payload: EntryPayload::Compaction(CompactionEntry {
            summary: "summary-1".into(),
            first_kept_entry_id: "00000004".into(),
            tokens_before: 33,
            asked: Vec::new(),
            details: None,
            from_hook: None,
            system_message: Some(SystemMessage {
                content: "system prompt".into(),
            }),
        }),
    });
    entries.push(Entry {
        id: "dddddddd".into(),
        parent_id: Some("cccccccc".into()),
        timestamp: "2026-12-16T00:00:02.000Z".into(),
        timestamp_ms: 3,
        payload: user("next user"),
    });
    entries.push(Entry {
        id: "eeeeeeee".into(),
        parent_id: Some("dddddddd".into()),
        timestamp: "2026-12-16T00:00:03.000Z".into(),
        timestamp_ms: 4,
        payload: assistant(vec![text("next answer")]),
    });
    let mut actual: Vec<_> = project_entries(&entries)
        .iter()
        .map(|message| match message {
            Message::System(system) => json!({"role":"system","content":system.content}),
            Message::User(user) => json!({"role":"user","content":user.content}),
            Message::Assistant(message) => json!({"role":"assistant","content":message.text()}),
            _ => json!({"role":"other"}),
        })
        .collect();
    actual.insert(0, json!({"role":"system","content":"system prompt"}));
    let expected: Vec<_> = fixture["cases"]["history"]["projectedContext"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| json!({"role":message["role"],"content":message["content"]}))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn hidden_plugin_messages_do_not_change_what_is_summarized() {
    let run = |reminder: Option<bool>| {
        let mut payloads = vec![
            user("the original request"),
            assistant(vec![call("read", json!({"path":"a"}))]),
            tool("first result"),
        ];
        payloads.extend(reminder.map(|display| {
            EntryPayload::Message(Message::Custom(CustomMessage {
                custom_type: "todo".into(),
                content: "reminder".into(),
                display,
                details: None,
            }))
        }));
        payloads.push(assistant(vec![call("read", json!({"path":"b"}))]));
        payloads.push(tool("second result"));
        payloads.push(assistant(vec![text("latest")]));
        let settings = CompactionSettings {
            keep_recent_tokens: 1,
            ..CompactionSettings::default()
        };
        let prepared = prepare_compaction(&chain(payloads), settings).unwrap();
        (
            prepared.is_split_turn,
            serialize_conversation(&prepared.messages_to_summarize),
            serialize_conversation(&prepared.turn_prefix_messages),
        )
    };

    let plain = run(None);
    assert!(plain.0 && plain.2.contains("the original request"));
    assert_eq!(run(Some(false)), plain);

    // 显示出来的插件消息（例如后台任务的通知）同 Pi，按一轮的开头处理并进入摘要。
    let (is_split_turn, history, prefix) = run(Some(true));
    assert!(is_split_turn && history.contains("the original request"));
    assert!(prefix.starts_with("[User]: reminder"));
}

#[test]
fn overflow_patterns_match_pi_node_fixture() {
    let cases: Value = serde_json::from_str(include_str!("fixtures/pi_overflow.json")).unwrap();
    for case in cases.as_array().unwrap() {
        let message = AssistantMessage {
            api: None,
            provider: None,
            model: None,

            content: Vec::new(),
            usage: Usage::default(),
            stop_reason: StopReason::Error,
            error_message: case["errorMessage"].as_str().map(str::to_owned),
        };
        assert_eq!(
            ahx_core::is_context_overflow(&message, 128_000),
            case["expected"].as_bool().unwrap(),
            "{case}"
        );
    }
}
