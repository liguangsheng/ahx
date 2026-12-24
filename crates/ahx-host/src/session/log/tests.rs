use super::*;
use crate::session::{SavedModel, SessionStore};
use ahx_core::{
    AssistantMessage, Branch, CompactionEntry, ImageContent, StopReason, SystemMessage,
    ThinkingLevel, ToolResultMessage, Usage, UserMessage,
};
use serde_json::json;
use tempfile::TempDir;

fn entry(id: &str, parent: Option<&str>, payload: EntryPayload) -> Entry {
    Entry {
        id: id.into(),
        parent_id: parent.map(str::to_owned),
        timestamp: "2026-12-23T00:00:00.000Z".into(),
        timestamp_ms: match payload {
            EntryPayload::Message(Message::Custom(_)) => 0,
            EntryPayload::Message(_) | EntryPayload::Compaction(_) => 7,
            _ => 0,
        },
        payload,
    }
}

fn user(text: &str) -> EntryPayload {
    EntryPayload::Message(Message::User(UserMessage {
        content: text.into(),
    }))
}

fn reply(text: &str, model: Option<&str>) -> EntryPayload {
    EntryPayload::Message(Message::Assistant(AssistantMessage {
        api: None,
        provider: model.map(|_| "gateway".into()),
        model: model.map(str::to_owned),
        content: vec![ahx_core::ContentBlock::Text {
            text: text.into(),
            text_signature: None,
        }],
        usage: Usage {
            output: text.len() as u64,
            ..Usage::default()
        },
        stop_reason: StopReason::Stop,
        error_message: None,
    }))
}

fn result(tool: &str) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: "call".into(),
        tool_name: tool.into(),
        content: format!("{tool} output"),
        details: Some(json!({"tool": tool})),
        is_error: false,
        asked: Vec::new(),
    }
}

fn compaction(first_kept: &str) -> EntryPayload {
    EntryPayload::Compaction(CompactionEntry {
        summary: "checkpoint".into(),
        first_kept_entry_id: first_kept.into(),
        tokens_before: 1000,
        asked: Vec::new(),
        details: None,
        from_hook: Some(false),
        system_message: Some(SystemMessage {
            content: "system".into(),
        }),
    })
}

fn all(log: &SessionLog) -> Vec<Entry> {
    let mut entries = Vec::new();
    log.each(|entry| entries.push(entry)).unwrap();
    entries
}

fn ids(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.id.as_str()).collect()
}

fn store() -> (TempDir, SessionStore) {
    let root = tempfile::tempdir().unwrap();
    let store = SessionStore::new(root.path(), root.path(), None);
    (root, store)
}

/// 编号依次是 `a`、`b`、`c`……，一条接一条。
fn chain(log: &SessionLog, payloads: impl IntoIterator<Item = EntryPayload>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    for (id, payload) in ('a'..='z').zip(payloads) {
        let parent = entries.last().map(|entry| entry.id.as_str());
        entries.push(entry(&id.to_string(), parent, payload));
        log.append(&entries[entries.len() - 1]);
    }
    entries
}

/// 固定种子的随机数，失败时能重现。
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % limit
    }

    fn payload(&mut self, known: &[Entry]) -> EntryPayload {
        let some = |random: &mut Self| known.get(random.below(known.len() + 1));
        let id = |entry: Option<&Entry>| entry.map_or("missing", |entry| &entry.id).to_owned();
        let image = ImageContent {
            mime_type: "image/png".into(),
            data: "aGk=".into(),
        };
        match self.below(16) {
            0..=2 => user("问题 \"\\ \u{1f600}"),
            3 => EntryPayload::Message(Message::UserWithImages {
                content: "look".into(),
                images: vec![image],
            }),
            4..=6 => reply(
                "answer",
                [None, Some("first"), Some("second")][self.below(3)],
            ),
            7..=9 => {
                let tool = ["read", "todo", "ask"][self.below(3)];
                EntryPayload::Message(Message::ToolResult(result(tool)))
            }
            10 => EntryPayload::Message(Message::ToolResultWithImages {
                result: result("todo"),
                images: vec![image],
            }),
            11 => compaction(&id(some(self))),
            12 => EntryPayload::ThinkingLevelChange {
                level: [ThinkingLevel::Low, ThinkingLevel::High][self.below(2)],
            },
            13 => EntryPayload::ModelChange {
                provider: "gateway".into(),
                model_id: ["third", "fourth"][self.below(2)].into(),
                alias: None,
            },
            14 => EntryPayload::ContextOmission {
                target_id: id(some(self)),
            },
            _ => EntryPayload::SessionInfo {
                name: None,
                asked: Vec::new(),
            },
        }
    }
}

/// 从头到 `leaf` 的一条分支。
fn path<'a>(entries: &'a [Entry], leaf: &'a str) -> Vec<&'a Entry> {
    let mut path: Vec<&Entry> = Vec::new();
    let mut current = Some(leaf);
    while let Some(id) = current
        && let Some(entry) = entries.iter().rfind(|entry| entry.id == id)
        && path.iter().all(|seen| seen.id != id)
    {
        path.push(entry);
        current = entry.parent_id.as_deref();
    }
    path.reverse();
    path
}

/// 随机拼出带分叉、压缩、重复编号、断链和坏行的会话，从每一条往回取，都和整份读进来再取一样。
#[test]
fn branches_match_the_ones_taken_from_the_whole_session() {
    let tools = ["todo".to_owned(), "ask".to_owned()];
    for seed in 0..50 {
        let (_root, store) = store();
        let (_, log) = store.create(uuid::Uuid::now_v7());
        let mut random = Random(seed);
        let mut known: Vec<Entry> = Vec::new();
        let mut last: Option<String> = None;
        for index in 0..80 {
            let parent = match random.below(12) {
                0 => None,
                1 => Some("missing".to_owned()),
                2 if !known.is_empty() => Some(known[random.below(known.len())].id.clone()),
                _ => last.clone(),
            };
            let id = match random.below(40) {
                0 if !known.is_empty() => known[random.below(known.len())].id.clone(),
                _ => format!("{index:08}"),
            };
            match random.below(12) {
                // 由更新的版本写入，或者缺了字段。
                0 | 1 => {
                    let kind = ["future", "message", "compaction"][random.below(3)];
                    let raw = json!({
                        "type": kind, "id": format!("unknown{index}"), "parentId": parent,
                        "message": {"role": "future"}
                    });
                    log.append_line(line(&raw), false);
                    last = Some(format!("unknown{index}"));
                }
                2 => log.append_line(b"{\"type\":\"message\",\"id\":\"cut\n".to_vec(), false),
                _ => {
                    let payload = random.payload(&known);
                    known.push(entry(&id, parent.as_deref(), payload));
                    log.append(&known[known.len() - 1]);
                    last = Some(id);
                }
            }
        }

        let entries = all(&log);
        assert_eq!(ids(&entries), ids(&known), "seed {seed}");
        let reopened = store.open(log.path().unwrap()).unwrap();
        assert_eq!(all(&reopened.log), entries, "seed {seed}");
        let directories = [&log, &reopened.log].map(|log| Directory::read(log).unwrap());
        for (index, leaf) in entries.iter().enumerate() {
            let context = format!("seed {seed}, entry {index} {}", leaf.id);
            let mut expected = Branch::of(&entries, Some(&leaf.id));
            expected.earlier.retain(|entry| {
                matches!(&entry.payload, EntryPayload::Message(
                    Message::ToolResult(result) | Message::ToolResultWithImages { result, .. }
                ) if tools.contains(&result.tool_name))
            });
            let path = path(&entries, &leaf.id);
            // 断链处的父编号指向不存在的条目，留着没有用。
            if expected.context.first() == path.first().copied() {
                expected.context[0].parent_id = None;
            }
            for directory in &directories {
                let saved = directory.branch(Some(&leaf.id), &tools).unwrap();
                assert_eq!(saved.entries.context, expected.context, "{context}");
                assert_eq!(
                    ids(&saved.entries.earlier),
                    ids(&expected.earlier),
                    "{context}"
                );
                assert_eq!(saved.entries.thinking_level, expected.thinking_level);
                let model = path.iter().rev().find_map(|entry| match &entry.payload {
                    EntryPayload::ModelChange { model_id, .. } => Some(model_id),
                    EntryPayload::Message(Message::Assistant(reply)) => reply.model.as_ref(),
                    _ => None,
                });
                assert_eq!(saved.model.map(|model| model.id).as_ref(), model);
            }
            assert!(reopened.log.contains(&leaf.id));
        }
        let last = reopened.branch(&tools).unwrap();
        let leaf = entries.last().map(|entry| entry.id.as_str());
        assert_eq!(last, log.branch(leaf, &tools).unwrap());
    }
}

#[test]
fn an_unfinished_last_line_does_not_swallow_the_next_entry() {
    let (_root, store) = store();
    let (_, log) = store.create(uuid::Uuid::now_v7());
    chain(&log, [user("one"), reply("two", None), user("three")]);
    let path = log.path().unwrap();
    // 写到一半断电：最后一行只剩半截。
    let text = fs::read_to_string(path).unwrap();
    fs::write(path, &text[..text.len() - 20]).unwrap();

    let loaded = store.open(path).unwrap();
    assert_eq!(
        ids(&loaded.branch(&[]).unwrap().entries.context),
        ["a", "b"]
    );
    for (id, parent) in [("d", "b"), ("e", "d")] {
        loaded.log.append(&entry(id, Some(parent), user(id)));
    }
    assert_eq!(ids(&all(&loaded.log)), ["a", "b", "d", "e"]);
    assert_eq!(
        ids(&all(&store.open(path).unwrap().log)),
        ["a", "b", "d", "e"]
    );
    let text = fs::read_to_string(path).unwrap();
    assert!(!text.contains("\n\n"), "只补一次换行：{text}");
}

#[test]
fn entries_that_cannot_be_written_stay_readable() {
    let (_root, store) = store();
    let (_, log) = store.create(uuid::Uuid::now_v7());
    let written = chain(&log, [user("one"), reply("two", None)]);
    let path = log.path().unwrap();
    // 换成只读的句柄，再写就会失败，和磁盘写满时一样。
    log.state().file = Some(File::open(path).unwrap());
    let kept = [
        entry("c", Some("b"), user("three")),
        entry("d", Some("c"), reply("four", None)),
    ];
    for entry in &kept {
        log.append(entry);
    }
    assert_eq!(all(&log), [written.as_slice(), &kept].concat());
    let saved = log.branch(Some("d"), &[]).unwrap();
    assert_eq!(ids(&saved.entries.context), ["a", "b", "c", "d"]);
    assert_eq!(all(&store.open(path).unwrap().log), written);

    // 文件建不出来时，从头到尾都留在内存里。
    let occupied = tempfile::NamedTempFile::new().unwrap();
    let store = SessionStore::new(occupied.path(), "/work", None);
    let (_, log) = store.create(uuid::Uuid::now_v7());
    let entries = chain(&log, [user("one"), reply("two", None), user("three")]);
    assert_eq!(all(&log), entries);
}

#[cfg(unix)]
#[test]
fn a_session_stays_readable_after_its_file_is_deleted() {
    let (_root, store) = store();
    let (_, log) = store.create(uuid::Uuid::now_v7());
    let mut entries = chain(&log, [user("one"), reply("two", None)]);
    fs::remove_file(log.path().unwrap()).unwrap();
    entries.push(entry("c", Some("b"), user("three")));
    log.append(&entries[2]);
    assert_eq!(all(&log), entries);
}

#[test]
fn read_only_sessions_keep_new_entries_in_memory() {
    let (_root, store) = store();
    let (_, log) = store.create(uuid::Uuid::now_v7());
    chain(&log, [user("one"), reply("two", None)]);
    let path = log.path().unwrap();
    let before = fs::read(path).unwrap();

    let store = store.read_only(true);
    let loaded = store.open(path).unwrap();
    assert_eq!(loaded.log.path(), None);
    loaded.log.append(&entry("c", Some("b"), user("three")));
    let saved = loaded.log.branch(Some("c"), &[]).unwrap();
    assert_eq!(ids(&saved.entries.context), ["a", "b", "c"]);
    assert_eq!(fs::read(path).unwrap(), before);

    // 新会话和分叉也不写文件。
    let (_, created) = store.create(uuid::Uuid::now_v7());
    let entries = chain(&created, [user("one"), reply("two", None)]);
    assert_eq!(all(&created), entries);
    let forked = store.fork_branch(&created, Some("a")).unwrap();
    assert_eq!(all(&forked.log), entries[..1]);
    for log in [&created, &forked.log] {
        assert_eq!(log.path(), None);
    }
    assert_eq!(fs::read_dir(store.current_dir()).unwrap().count(), 1);
}

#[test]
fn forking_a_file_copies_every_line_and_reads_the_active_branch() {
    let (root, store) = store();
    let (_, log) = store.create(uuid::Uuid::now_v7());
    chain(&log, [user("one"), reply("two", None)]);
    let future = json!({"type":"future", "id":"x", "parentId":"b", "payload":[1, {"a":null}]});
    log.append_line(line(&future), false);
    log.append(&entry("c", Some("x"), user("three")));
    let source = log.path().unwrap();

    let elsewhere = SessionStore::new(root.path(), "/elsewhere", None);
    let forked = elsewhere.fork(source).unwrap();
    assert_eq!(forked.cwd, Path::new("/elsewhere"));
    assert_eq!(elsewhere.cwd_of(source).unwrap(), root.path());
    assert_eq!(forked.header["parentSession"], source.display().to_string());
    let copied = fs::read_to_string(forked.log.path().unwrap()).unwrap();
    let original = fs::read_to_string(source).unwrap();
    assert_eq!(
        copied.split_once('\n').unwrap().1,
        original.split_once('\n').unwrap().1
    );
    let context = forked.branch(&[]).unwrap().entries.context;
    assert_eq!(ids(&context), ["a", "b", "c"]);
    assert_eq!(context[2].parent_id.as_deref(), Some("b"));
}

#[test]
fn sessions_without_a_header_are_rejected() {
    let (root, store) = store();
    for text in ["", "not json\n", "{\"type\":\"message\"}\n"] {
        let path = root.path().join("broken.jsonl");
        fs::write(&path, text).unwrap();
        let error = store.open(&path).err().unwrap();
        assert_eq!(error.to_string(), "Invalid session data", "{text:?}");
        assert!(store.cwd_of(&path).is_err());
    }
}

/// 别名跟着切换走，协议看最后一条回复；换了模型却没有记切换的，别名不算数。
#[test]
fn the_saved_model_carries_its_alias_and_protocol() {
    let change = |alias: Option<&str>| EntryPayload::ModelChange {
        provider: "gateway".into(),
        model_id: "gpt".into(),
        alias: alias.map(str::to_owned),
    };
    let answered = |model: &str, api: &str| {
        EntryPayload::Message(Message::Assistant(AssistantMessage {
            api: Some(api.into()),
            provider: Some("gateway".into()),
            model: Some(model.into()),
            content: Vec::new(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        }))
    };
    let (_root, store) = store();
    let (_, log) = store.create(uuid::Uuid::now_v7());
    chain(
        &log,
        [
            change(Some("sol-chat")),
            user("hi"),
            answered("gpt", "openai-completions"),
            answered("other", "openai-responses"),
            change(None),
        ],
    );

    let reopened = store.open(log.path().unwrap()).unwrap().log;
    for (leaf, id, alias, api) in [
        ("b", "gpt", Some("sol-chat"), None),
        ("c", "gpt", Some("sol-chat"), Some("openai-completions")),
        ("d", "other", None, Some("openai-responses")),
        ("e", "gpt", None, None),
    ] {
        for log in [&log, &reopened] {
            let saved = log.branch(Some(leaf), &[]).unwrap().model;
            let expected = SavedModel {
                provider: "gateway".into(),
                id: id.into(),
                alias: alias.map(str::to_owned),
                api: api.map(str::to_owned),
            };
            assert_eq!(saved, Some(expected), "{leaf}");
        }
    }
}
