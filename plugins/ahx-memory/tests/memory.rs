//! 索引怎么送进对话，读写记忆文件时照哪些规矩办。行为依据是 Claude Code 2.1.358 实际发出的请求。

use ahx_core::{
    Boundary, CompactionEntry, CustomMessage, Entry, EntryPayload, History, Message, Plugin,
    SessionId,
};
use ahx_memory::Memory;
use ahx_tools::FileRules;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tempfile::TempDir;

const DAY: u64 = 24 * 60 * 60;

/// 一个项目，和它的记忆目录。
struct Project {
    _root: TempDir,
    memory: Memory,
}

fn project() -> Project {
    let root = tempfile::tempdir().unwrap();
    let memory = Memory::new(&root.path().join("notes"), &root.path().join("work"));
    fs::create_dir_all(memory.directory()).unwrap();
    Project {
        _root: root,
        memory,
    }
}

impl Project {
    fn page(&self, name: &str) -> PathBuf {
        self.memory.directory().join(name)
    }

    fn put(&self, name: &str, text: &str) {
        fs::write(self.page(name), text).unwrap();
    }

    fn index(&self, text: &str) {
        self.put("MEMORY.md", text);
    }

    /// 模型用工具写：规矩放行了才写。返回接在结果后面的话。
    fn write(
        &self,
        session: SessionId,
        name: &str,
        text: &str,
        whole: bool,
    ) -> Result<Option<String>, String> {
        let revision = self
            .memory
            .on_write(session, &self.page(name), text, whole)?;
        let revision = revision.expect("归它管");
        self.put(name, &revision.text);
        Ok(revision.remark)
    }

    /// 模型把整个文件读了一遍。
    fn read(&self, session: SessionId, name: &str) -> Option<String> {
        let text = fs::read_to_string(self.page(name)).unwrap();
        self.memory.on_read(session, &self.page(name), Some(&text))
    }
}

/// 一段对话。
struct Conversation<P> {
    plugin: P,
    session: SessionId,
}

fn conversation<P: Plugin>(plugin: P) -> Conversation<P> {
    let session = SessionId::now_v7();
    let conversation = Conversation { plugin, session };
    conversation.open(&[]);
    conversation
}

impl<P: Plugin> Conversation<P> {
    /// 从这些条目恢复。
    fn open(&self, context: &[Entry]) {
        self.plugin.load_branch(History {
            session: self.session,
            context,
            ..History::default()
        });
    }

    fn ask(&self, round: usize, compacted: bool) -> Option<CustomMessage> {
        let mut messages = self.plugin.on_boundary(&Boundary::Request {
            round,
            output_tokens: 0,
            compacted,
        });
        assert!(messages.len() <= 1);
        let message = messages.pop()?;
        assert_eq!(message.custom_type, "memory");
        assert!(!message.display);
        assert!(message.content.starts_with("[memory]\n"));
        Some(message)
    }

    /// 用户说了一句话，之前送了什么。
    fn turn(&self) -> Option<String> {
        self.ask(1, false).map(|message| message.content)
    }
}

fn entry(payload: EntryPayload) -> Entry {
    Entry {
        id: String::new(),
        parent_id: None,
        timestamp: String::new(),
        timestamp_ms: 0,
        payload,
    }
}

fn said(message: CustomMessage) -> Entry {
    entry(EntryPayload::Message(Message::Custom(message)))
}

fn compaction() -> Entry {
    entry(EntryPayload::Compaction(CompactionEntry {
        summary: String::new(),
        first_kept_entry_id: String::new(),
        tokens_before: 0,
        asked: Vec::new(),
        details: None,
        from_hook: None,
        system_message: None,
    }))
}

/// 索引变了，系统提示词也不变：它一变，整段对话的缓存就作废。
#[test]
fn how_to_keep_notes_is_fixed_and_only_the_main_conversation_has_it() {
    let project = project();
    let main = project.memory.plugin();
    let guide = main.system_prompt().unwrap();
    let directory = project.memory.directory().display().to_string();
    assert!(guide.contains(&directory), "{guide}");
    project.index("- [一](one.md)\n");
    assert_eq!(main.system_prompt().unwrap(), guide);
    assert_eq!(project.memory.for_subagent().system_prompt(), None);
}

#[test]
fn the_index_is_sent_once_and_then_only_what_changed() {
    let project = project();
    let main = conversation(project.memory.plugin());
    assert_eq!(main.turn(), None, "还没有记过");

    project.index("- [一](one.md) — 一\n- [二](two.md) — 二\n");
    let whole = main.turn().unwrap();
    assert!(
        whole.ends_with("\n\n- [一](one.md) — 一\n- [二](two.md) — 二"),
        "{whole}"
    );
    let index = project.page("MEMORY.md").display().to_string();
    assert!(whole.contains(&index), "{whole}");
    assert_eq!(main.turn(), None, "没有变");

    // 一轮当中不看，等下一句话。
    project.index("- [三](three.md) — 三\n- [一](one.md) — 一\n");
    assert_eq!(main.ask(2, false), None);
    let changed = main.turn().unwrap();
    let expected = "\n\nNo longer in it:\n- [二](two.md) — 二\n\nNew in it:\n- [三](three.md) — 三";
    assert!(changed.ends_with(expected), "{changed}");
    assert!(changed.contains(&index), "{changed}");
    project.index("- [一](one.md) — 一\n\n- [三](three.md) — 三\n");
    assert_eq!(main.turn(), None, "只换了次序");
    project.index("- [一](one.md) — 一\n");
    let changed = main.turn().unwrap();
    assert!(changed.ends_with("\n\nNo longer in it:\n- [三](three.md) — 三"));

    // 差得比整份还多时送整份。
    let rows = |mark: &str| -> String {
        let rows = (0..40).map(|row| format!("- [{mark}{row}]({mark}{row}.md) — {mark}\n"));
        rows.collect()
    };
    project.index(&rows("旧"));
    main.turn().unwrap();
    project.index(&rows("新"));
    let replaced = main.turn().unwrap();
    assert!(
        replaced.ends_with(rows("新").trim_end()) && !replaced.contains('旧'),
        "{replaced}"
    );

    fs::remove_file(project.page("MEMORY.md")).unwrap();
    let gone = main.turn().unwrap();
    assert!(gone.contains("empty or was deleted"), "{gone}");
    assert_eq!(main.turn(), None);
    project.index("- [一](one.md)\n");
    assert!(main.turn().unwrap().ends_with("\n\n- [一](one.md)"));
}

/// 压缩之后重读一份，哪怕没有变、哪怕正在一轮当中。
#[test]
fn compaction_sends_it_again() {
    let project = project();
    project.index("- [一](one.md)\n");
    let main = conversation(project.memory.plugin());
    let first = main.turn();
    let again = main.ask(3, true).map(|message| message.content);
    assert!(first.is_some() && first == again);
    assert_eq!(main.turn(), None);
}

/// 续接时，看过的那一版记在消息里：没变就不再送，变了只说差别。
#[test]
fn a_resumed_conversation_knows_what_it_saw() {
    let project = project();
    project.index("- [一](one.md)\n- [二](two.md)\n");
    let main = conversation(project.memory.plugin());
    let first = said(main.ask(1, false).unwrap());
    project.index("- [一](one.md)\n- [三](three.md)\n");
    let second = said(main.ask(1, false).unwrap());

    main.open(&[first.clone(), second.clone()]);
    assert_eq!(main.turn(), None, "以最后一条为准");
    main.open(std::slice::from_ref(&first));
    let changed = main.turn().unwrap();
    assert!(
        changed.contains("two.md") && changed.contains("three.md"),
        "{changed}"
    );

    // 压缩保留的那一段里可能还有以前的，不算。
    main.open(&[first, second, compaction()]);
    assert!(
        main.turn()
            .unwrap()
            .ends_with("\n\n- [一](one.md)\n- [三](three.md)")
    );
}

/// 自己改的不用再告诉它；别的对话改的，和改之前就没看到的，要说。
#[test]
fn own_changes_are_not_told_back() {
    let project = project();
    let main = conversation(project.memory.plugin());
    let helper = conversation(project.memory.for_subagent());
    assert_eq!((main.turn(), helper.turn()), (None, None));
    let edit = |session, text| project.write(session, "MEMORY.md", text, false).unwrap();

    project
        .write(main.session, "MEMORY.md", "- [一](one.md)\n", true)
        .unwrap();
    assert_eq!(main.turn(), None);
    assert!(helper.turn().unwrap().ends_with("\n\n- [一](one.md)"));
    edit(helper.session, "- [一](one.md)\n- [二](two.md)\n");
    assert_eq!(helper.turn(), None);
    assert!(main.turn().unwrap().ends_with("New in it:\n- [二](two.md)"));

    // 它改的那一刻，还有它没看到的一行。
    project.index("- [一](one.md)\n- [二](two.md)\n- [三](three.md)\n");
    edit(
        main.session,
        "- [一](one.md)\n- [二](two.md)\n- [三](three.md)\n- [四](four.md)\n",
    );
    let missed = main.turn().unwrap();
    assert!(missed.contains("three.md"), "{missed}");

    // 自己读到了，也算看过。
    project.index("- [五](five.md)\n");
    project.read(main.session, "MEMORY.md");
    assert_eq!(main.turn(), None);
}

/// 整个覆盖之前要读过现在这一版；只换几处的不用，对得上原文就说明看过。
#[test]
fn a_page_is_read_before_it_is_replaced() {
    let project = project();
    let main = conversation(project.memory.plugin());
    let replace = |name: &str| project.write(main.session, name, "新的", true);
    for name in ["note.md", "MEMORY.md"] {
        project.put(name, "旧的");
        let refused = replace(name).unwrap_err();
        assert!(
            refused.contains(name) && refused.contains("Read it first"),
            "{refused}"
        );
        // 只读了一部分的，和别的对话读的，都不算。
        project
            .memory
            .on_read(main.session, &project.page(name), None);
        project.read(SessionId::now_v7(), name);
        assert!(replace(name).is_err());

        project.read(main.session, name);
        assert_eq!(replace(name), Ok(None));
        assert_eq!(replace(name), Ok(None), "自己写的不用再读");
        project.put(name, "又被别处改了");
        assert!(replace(name).is_err());
        // 不知道全文时只换几处，换完还是不知道全文。
        assert_eq!(
            project.write(main.session, name, "换了几处", false),
            Ok(None)
        );
        assert!(replace(name).is_err());

        project.read(main.session, name);
        main.ask(5, true);
        assert!(replace(name).is_err(), "压缩之后就不记得了");
    }
    assert_eq!(replace("brand-new.md"), Ok(None));
}

#[test]
fn written_notes_say_where_they_came_from() {
    let project = project();
    let main = conversation(project.memory.plugin());
    let text = "---\nname: x\nmetadata:\n  type: user\n---\n正文";
    let before = ahx_core::now_iso8601();
    for name in ["x.md", "MEMORY.md"] {
        project.write(main.session, name, text, true).unwrap();
    }
    let written = fs::read_to_string(project.page("x.md")).unwrap();
    let origin = format!("  originSessionId: {}\n", main.session);
    assert!(
        written.contains("  node_type: memory\n") && written.contains(&origin),
        "{written}"
    );
    let modified = written.split_once("  modified: ").unwrap().1;
    let modified = modified.lines().next().unwrap();
    assert!(
        (before.as_str()..=ahx_core::now_iso8601().as_str()).contains(&modified),
        "{modified}"
    );
    // 索引没有这些字段。
    assert_eq!(fs::read_to_string(project.page("MEMORY.md")).unwrap(), text);
}

#[test]
fn an_old_note_says_how_old_it_is() {
    let project = project();
    let read_after = |name: &str, age: u64| {
        project.put(name, "正文");
        let file = File::options()
            .write(true)
            .open(project.page(name))
            .unwrap();
        let then = SystemTime::now() - Duration::from_secs(age);
        file.set_modified(then).unwrap();
        project.read(SessionId::nil(), name)
    };
    assert_eq!(read_after("note.md", 2 * DAY - 60), None);
    let remark = read_after("note.md", 2 * DAY + 60).unwrap();
    assert!(remark.contains(" 2 days ago"), "{remark}");
    let remark = read_after("note.md", 84 * DAY + 60).unwrap();
    assert!(remark.contains(" 84 days ago"), "{remark}");
    assert_eq!(read_after("MEMORY.md", 84 * DAY), None);
}

/// 索引到了上限的八成就提醒；超过时，放不下的部分不送，并且说明。
#[test]
fn a_long_index_is_cut_and_the_writer_is_told() {
    let project = project();
    let main = conversation(project.memory.plugin());
    let write = |rows: usize| {
        let rows: String = (0..rows)
            .map(|row| format!("- [{row}]({row}.md)\n"))
            .collect();
        project
            .write(main.session, "MEMORY.md", &rows, true)
            .unwrap()
    };
    assert_eq!(write(159), None);
    let near = write(160).unwrap();
    assert!(
        near.contains("now has 160 lines") && near.contains("to 140 lines"),
        "{near}"
    );
    assert!(!near.contains("not seen"), "{near}");
    let over = write(214).unwrap();
    assert!(over.contains("the end of it is not seen"), "{over}");

    let shown = main.ask(1, true).unwrap().content;
    assert!(shown.contains("\n- [199](199.md)\n\n[Cut off after line 200 of 214:"));
    assert!(!shown.contains("[200]"));
    let problem = project.memory.problem().unwrap();
    assert!(problem.contains("214 行里只有前 200 行"), "{problem}");
    project.index(&"- 一\n".repeat(200));
    assert_eq!(project.memory.problem(), None);
}

#[cfg(unix)]
#[test]
fn only_pages_of_this_project_are_its_business() {
    let project = project();
    let session = SessionId::nil();
    let elsewhere = project._root.path().join("work/note.md");
    fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    fs::write(&elsewhere, "旧的").unwrap();
    for path in [
        elsewhere,
        project.page("data.json"),
        project.page("deeper/note.md"),
    ] {
        assert_eq!(project.memory.on_read(session, &path, Some("旧的")), None);
        let writing = project.memory.on_write(session, &path, "新的", true);
        assert!(writing.unwrap().is_none(), "{}", path.display());
    }

    // 经过符号链接来的也认得。
    let link = project._root.path().join("link");
    std::os::unix::fs::symlink(project.memory.directory(), &link).unwrap();
    project.put("note.md", "旧的");
    let writing = project
        .memory
        .on_write(session, &link.join("note.md"), "新的", true);
    assert!(writing.is_err());
}

/// 同一个仓库的子目录和 worktree 共用一套；嵌套的仓库和子模块各算各的。
#[test]
fn a_project_is_the_main_checkout() {
    let root = tempfile::tempdir().unwrap();
    // 仓库里记的是解析过的路径。
    let root = root.path().canonicalize().unwrap();
    let of = |path: &str| {
        let path = root.join(path);
        fs::create_dir_all(&path).unwrap();
        let memory = Memory::new(Path::new("/notes"), &path);
        let directory = memory.directory().to_str().unwrap().to_owned();
        let own = path.to_str().unwrap().encode_utf16();
        let own: String = own
            .map(|unit| match u8::try_from(unit) {
                Ok(c) if c.is_ascii_alphanumeric() => char::from(c),
                _ => '-',
            })
            .collect();
        (directory == format!("/notes/{own}/memory"), directory)
    };
    let link = |path: &str, target: &str| {
        fs::create_dir_all(root.join(path)).unwrap();
        fs::write(root.join(path).join(".git"), format!("gitdir: {target}\n")).unwrap();
    };
    let inside = |path: &str| fs::create_dir_all(root.join(path)).unwrap();

    assert!(of("没有仓库🙂 a.b").0);
    inside("repo/.git/worktrees/side");
    let repo = of("repo");
    assert!(repo.0);
    assert_eq!(of("repo/src/deep").1, repo.1);
    link(
        "side",
        root.join("repo/.git/worktrees/side").to_str().unwrap(),
    );
    assert_eq!(of("side/src").1, repo.1);
    link("near", "../repo/.git/worktrees/side");
    assert_eq!(of("near").1, repo.1);

    inside("repo/inner/.git");
    assert!(of("repo/inner").0);
    inside("repo/.git/modules/lib");
    link("repo/lib", "../.git/modules/lib");
    assert!(of("repo/lib").0);
    // 主仓库已经不在了。
    link("lost", "/nowhere/.git/worktrees/lost");
    assert!(of("lost").0);

    inside("bare.git/worktrees/one");
    link("one", "../bare.git/worktrees/one");
    assert_eq!(of("one").1, of("bare.git").1);
}

fn note(description: &str, body: &str) -> String {
    format!("---\nname: x\ndescription: {description}\nmetadata:\n  type: project\n---\n{body}\n")
}

#[test]
fn notes_are_listed_and_searched() {
    let project = project();
    let memory = &project.memory;
    assert!(memory.list("").unwrap().is_empty(), "还没有记过");
    assert_eq!((memory.index().unwrap(), memory.problem()), (None, None));

    project.index("- [部署](deploy.md)\n");
    project.put(
        "deploy.md",
        &note("\"部署到 cbt1\"", "先 make clean，再 make Deploy。"),
    );
    project.put("lint_all.md", &note("检查", "提交前 make lint"));
    project.put("plain.md", "随手写的");
    project.put("ignored.txt", "别的文件");
    let found = |words: &str| -> Vec<String> {
        let entries = memory.list(words).unwrap();
        entries.into_iter().map(|entry| entry.slug).collect()
    };
    assert_eq!(found(""), ["deploy", "lint_all", "plain"]);
    assert_eq!(
        found("  MAKE  lint "),
        ["lint_all", "deploy"],
        "有得多的在前"
    );
    assert_eq!(found("检查"), ["lint_all"]);
    assert!(found("没有").is_empty());

    let entries = memory.list("").unwrap();
    let shown = |at: usize| {
        let entry = &entries[at];
        (
            entry.kind.as_str(),
            entry.description.as_str(),
            entry.indexed,
        )
    };
    assert_eq!(shown(0), ("project", "部署到 cbt1", true));
    assert_eq!(shown(1), ("project", "检查", false));
    assert_eq!(shown(2), ("", "", false));
}

#[test]
fn an_unreadable_directory_is_reported() {
    let project = project();
    let directory = project.memory.directory();
    fs::remove_dir(directory).unwrap();
    fs::write(directory, "不是目录").unwrap();
    assert!(project.memory.problem().unwrap().starts_with("读不了"));
    assert_eq!(conversation(project.memory.plugin()).turn(), None);
}
