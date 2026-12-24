//! 零碎的步骤并成一行：哪些并，哪些一直显示，什么时候并。

use super::*;
use ahx_host::{CANCELLED, DONE, FAILED};

/// 按发生的顺序搭一段对话。
#[derive(Default)]
struct Talk(Transcript);

impl Talk {
    fn user(self, text: &str) -> Self {
        self.puts(Item::User(text.into()))
    }

    /// 一条助手消息：`think:` 开头的是思考，其余是正文。
    fn says(mut self, parts: &[&str]) -> Self {
        for part in parts {
            match part.strip_prefix("think:") {
                Some(text) => self.0.think(text, false),
                None => self.0.reply(part),
            }
        }
        self.0.end_message();
        self
    }

    fn thinks_for(self, milliseconds: u64) -> Self {
        self.puts(Item::Thinking(Thought {
            text: "想一想".into(),
            took: Some(Duration::from_millis(milliseconds)),
            ..Thought::default()
        }))
    }

    /// 开始执行一条命令，还没有做完。
    fn starts(self, command: &str) -> Self {
        self.puts(step(ToolCall {
            id: command.into(),
            ..call("bash", json!({ "command": command }), None)
        }))
    }

    fn finishes(mut self, command: &str) -> Self {
        self.0.update_tool(command, |call| {
            call.status = ToolStatus::Done;
            call.output = Some(ToolOutput {
                text: "ok".into(),
                ..ToolOutput::default()
            });
        });
        self
    }

    fn runs(self, command: &str) -> Self {
        self.starts(command).finishes(command)
    }

    fn reads(self, path: &str) -> Self {
        self.puts(step(call("read", json!({ "path": path }), Some("x"))))
    }

    fn edits(self, path: &str, diff: &str) -> Self {
        let ok = call("edit", json!({ "path": path }), Some("ok"));
        self.puts(step(detailed(ok, json!({ "diff": diff }))))
    }

    fn puts(mut self, item: Item) -> Self {
        self.0.push(item);
        self
    }

    fn ends(self, outcome: &str) -> Self {
        self.puts(Item::Turn(TurnSummary {
            outcome: outcome.into(),
            ended_at: "18:10:38".into(),
            took: Some(Duration::from_millis(133_000)),
            total_tokens: 42_000,
            rounds: 4,
            ..TurnSummary::default()
        }))
    }

    fn done(self) -> Self {
        self.ends(DONE)
    }

    /// 点一下第 `index` 项的标题。
    fn click(&mut self, index: usize) {
        self.0.click(Target::Title(index), false, true);
    }

    /// 平时的样子，思考的内容不显示。
    fn view(&mut self) -> Vec<String> {
        self.look(false, true)
    }

    fn look(&mut self, expanded: bool, hide_thinking: bool) -> Vec<String> {
        let theme = Theme::markers();
        let env = Env {
            fold: all(expanded),
            hide_thinking,
            ..env(&theme, 80)
        };
        shown(&mut self.0, &env, 1000)
    }
}

/// 第一次出现 `text` 的那一项。
fn find(talk: &mut Talk, text: &str) -> usize {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let rows = talk.0.lay_out(&env, 1000);
    let row = |at: &&Position| talk.0.line(**at).unwrap().to_string().contains(text);
    rows.iter().find(row).unwrap().entry
}

#[test]
fn routine_steps_merge_and_everything_else_stays() {
    let mut talk = Talk::default()
        .user("修一下")
        .says(&["think:先看", "我先看看。"])
        .reads("a.rs")
        .reads("b.rs")
        .runs("ls")
        .says(&["改好了，编译一下。"])
        .edits("a.rs", "-1 a\n+1 b\n+2 c")
        .runs("make")
        .says(&["修好了。"])
        .done();
    let merged = [
        "▌  修一下",
        "我先看看。",
        "▸ Read 2 files, ran ls",
        "改好了，编译一下。",
        "│ Edit a.rs  +2 −1",
        "│   -1 a",
        "│   +1 b",
        "│   +2 c",
        "│ $ make  ok",
        "修好了。",
        "● Completed in 2m 13s · 1 file +2 −1 · 18:10:38 · 42k tokens · 4 rounds",
    ];
    assert_eq!(talk.view(), merged);

    // 点一下展开，再点一下收起。
    let line = find(&mut talk, "Read 2 files");
    talk.click(line);
    let mut open = merged.to_vec();
    let steps = [
        "▾ Read 2 files, ran ls",
        "│ Read a.rs",
        "│ Read b.rs",
        "│ $ ls  ok",
    ];
    open.splice(2..3, steps);
    assert_eq!(talk.view(), open);
    talk.click(line);
    assert_eq!(talk.view(), merged);
}

/// 做完的并进去，正在做的和刚做完的一步单独一行，所以执行时最多多出一两行。
#[test]
fn steps_merge_as_they_finish() {
    type Act = fn(Talk) -> Talk;
    let acts: [(Act, &[&str]); 9] = [
        (|talk| talk.starts("a"), &["│ $ a"]),
        (|talk| talk.finishes("a"), &["│ $ a  ok"]),
        (|talk| talk.starts("b"), &["│ $ a  ok", "│ $ b"]),
        (|talk| talk.finishes("b"), &["│ $ a  ok", "│ $ b  ok"]),
        (|talk| talk.starts("c"), &["▸ Ran 2 commands", "│ $ c"]),
        // 同时执行几条，后面的先做完也等前面的。
        (
            |talk| talk.starts("d"),
            &["▸ Ran 2 commands", "│ $ c", "│ $ d"],
        ),
        (
            |talk| talk.finishes("d"),
            &["▸ Ran 2 commands", "│ $ c", "│ $ d  ok"],
        ),
        (
            |talk| talk.finishes("c"),
            &["▸ Ran 3 commands", "│ $ d  ok"],
        ),
        (
            |talk| talk.says(&["好了。"]),
            &["▸ Ran 4 commands", "好了。"],
        ),
    ];
    let mut talk = Talk::default().user("做事");
    for (step, (act, expected)) in acts.into_iter().enumerate() {
        talk = act(talk);
        assert_eq!(talk.view()[1..], *expected, "第 {step} 步之后");
    }
}

/// 点标题收起改动，标题停在原处，再点一下恢复；点省略的说明看全部。
#[test]
fn a_change_folds_from_its_title() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let new_file = |lines: usize| {
        let content: String = (1..=lines).map(|n| format!("{n}\n")).collect();
        let arguments = json!({"path": "b.txt", "content": content});
        step(call("write", arguments, Some("ok")))
    };
    let mut talk = Talk::default().user("改").runs("ls");
    talk = talk.edits("a.rs", "-1 a\n+1 b").puts(new_file(30));
    let rows = |talk: &mut Talk| drawn(&mut talk.0, &env, 100);
    let usual = rows(&mut talk);
    let head = [" │ Edit a.rs  +1 −1", " │   -1 a", " │   +1 b", " │"];
    assert_eq!(usual[5..9], head);
    assert_eq!(usual[9], " │ Write b.txt  +30");
    assert_eq!(usual[20..], [" │   … 20 more lines"]);

    let edit = find(&mut talk, "Edit a.rs");
    talk.click(edit);
    let closed = rows(&mut talk);
    assert_eq!(closed[..6], usual[..6]);
    assert_eq!(closed[6..], usual[8..]);
    talk.click(edit);
    assert_eq!(rows(&mut talk), usual);

    // 看完全部再收起，然后回到只列开头。
    let more = usual.len() - 1;
    let at = talk.0.lay_out(&env, 100)[more];
    let (target, columns) = talk.0.target(at).unwrap();
    let write = at.entry;
    assert_eq!((target, columns), (Target::More(write), 4..21));
    talk.0.click(target, false, true);
    let whole = rows(&mut talk);
    assert_eq!(whole[..20], usual[..20]);
    assert_eq!((whole.len(), whole[39].as_str()), (40, " │   30"));
    assert_eq!(talk.0.target(Position { row: more, ..at }), None);
    talk.click(write);
    assert_eq!(rows(&mut talk), usual[..10]);
    talk.click(write);
    assert_eq!(rows(&mut talk), usual);

    // 空文件没有内容可列，标题点不得。
    let mut talk = Talk::default().puts(new_file(0));
    let title = talk.0.lay_out(&env, 100)[1];
    assert_eq!(talk.0.target(title), None);
}

/// 点开正在看的一步，后面接着做事时不会被并走；收起那一行时一起收起。
#[test]
fn an_opened_step_is_not_merged_away() {
    let mut talk = Talk::default().user("做事").runs("a").runs("b");
    let opened = find(&mut talk, "$ b");
    talk.click(opened);
    talk = talk.runs("c").runs("d").says(&["好了。"]);
    let merged = ["▸ Ran 4 commands", "好了。"];
    let rows = ["▸ Ran 4 commands", "│ $ b", "│   ok", "好了。"];
    assert_eq!(talk.view()[1..], rows);
    talk.click(opened);
    assert_eq!(talk.view()[1..], merged);

    let line = find(&mut talk, "Ran 4 commands");
    talk.click(line);
    talk.click(opened);
    assert_eq!(talk.view().len(), 1 + 1 + 4 + 1 + 1);
    talk.click(line);
    assert_eq!(talk.view()[1..], merged);
}

/// 改动把前后的步骤隔开；隔开时还没做完的，做完再并。
#[test]
fn an_edit_splits_the_steps_around_it() {
    let mut talk = Talk::default()
        .user("做事")
        .starts("a")
        .starts("b")
        .edits("a.rs", "+1 x")
        .runs("c")
        .runs("d")
        .says(&["好了。"]);
    let edit = ["│ Edit a.rs  +1", "│   +1 x"];
    let after = [&edit[..], &["▸ Ran 2 commands", "好了。"]].concat();
    assert_eq!(talk.view()[1..], [&["│ $ a", "│ $ b"], &after[..]].concat());
    talk = talk.finishes("b").finishes("a");
    assert_eq!(
        talk.view()[1..],
        [&["▸ Ran 2 commands"], &after[..]].concat()
    );
}

/// 只有一个时写出来，多了只写个数；失败了几步写在最后，窗口再窄也看得到。
#[test]
fn a_merged_line_says_what_was_done() {
    let read = |path: Value| step(call("read", json!({ "path": path }), Some("x")));
    let grep = |path: &str| {
        let arguments = json!({"pattern": "foo", "path": path});
        step(call("grep", arguments, Some("a:1: foo")))
    };
    let find = || step(call("find", json!({"pattern": "*.rs"}), Some("a.rs")));
    let list = |path: &str| step(call("ls", json!({ "path": path }), Some("a")));
    let run = |command: &str| step(call("bash", json!({ "command": command }), Some("ok")));
    let broken = |command: &str| step(failed("bash", json!({ "command": command }), "oops"));
    let other = |name: &str| step(call(name, json!({"url": "a"}), Some("ok")));
    let look = |query: &str| step(call("web_search", json!({ "query": query }), Some("ok")));
    let open = |url: &str| step(call("web_fetch", json!({ "url": url }), Some("ok")));
    for (items, expected) in [
        (
            vec![read("a.rs".into()), read("./a.rs".into())],
            "Read a.rs",
        ),
        (
            vec![read("/work/project/src/a.rs".into()), run("make")],
            "Read src/a.rs, ran make",
        ),
        (
            vec![read("a.rs".into()), read("b.rs".into())],
            "Read 2 files",
        ),
        (vec![read(json!(3)), read(json!(null))], "Read 1 file"),
        (vec![grep("a"), grep("b")], "Searched for /foo/"),
        (vec![find(), grep("a")], "Searched for 2 patterns"),
        (vec![list(""), run("make")], "Listed ., ran make"),
        (vec![list("/etc"), list("/tmp")], "Listed 2 folders"),
        (
            vec![run("cd a\nmake"), other("fetch")],
            "Used fetch, ran cd a …",
        ),
        (vec![other("fetch"), other("ping")], "Used 2 tools"),
        (
            vec![look("rust 1.95"), run("make"), read("a.rs".into())],
            "Read a.rs, searched the web for rust 1.95, ran make",
        ),
        (
            vec![open("https://docs.rs/serde/"), other("ping"), look("x")],
            "Fetched docs.rs/serde, searched the web for x, used ping",
        ),
        (
            vec![
                look("x"),
                look("y"),
                open("https://a.example/"),
                open("a.example"),
                open("https://b.example/"),
            ],
            "Searched the web for 2 topics, fetched 2 pages",
        ),
        (vec![run("make"), run("make")], "Ran 2 commands"),
        (
            vec![broken("make"), read("a.rs".into()), broken("make")],
            "Read a.rs, ran 2 commands · 2 failed",
        ),
        (
            vec![read("a.rs".into()), broken(&"很长的命令 ".repeat(20))],
            "Read a.rs, ran 很长的命令 很长的命令 很长的命令 很长的命令 很长… · 1 failed",
        ),
    ] {
        let mut talk = items.into_iter().fold(Talk::default(), Talk::puts);
        talk = talk.says(&["好了。"]);
        assert_eq!(talk.view()[0], format!("▸ {expected}"));
    }
}

/// 想了一会儿的写用时；一闪而过的、恢复会话时不知道多久的，内容又隐藏着，就不占一行。
#[test]
fn thinking_counts_when_it_took_a_while() {
    let mut talk = Talk::default()
        .user("一")
        .thinks_for(400)
        .says(&["想好了。"])
        .thinks_for(3_200)
        .says(&["再想想。"])
        .thinks_for(2_000)
        .thinks_for(500)
        .reads("a.rs")
        .thinks_for(1_500)
        .says(&["think:没有用时", "好了。"]);
    assert_eq!(
        talk.view()[1..],
        [
            "想好了。",
            "│ Thought for 3.2s",
            "再想想。",
            "▸ Thought for 3.5s, read a.rs",
            "好了。",
        ]
    );
    // 内容不隐藏时，单独的几条照常显示，并进去的仍然只有一行。
    assert_eq!(
        talk.look(false, false)[1..],
        [
            "│ Thought",
            "│   想一想",
            "想好了。",
            "│ Thought for 3.2s",
            "│   想一想",
            "再想想。",
            "▸ Thought for 3.5s, read a.rs",
            "好了。",
        ]
    );
    assert_eq!(talk.look(true, true)[1], "│ Thought");
    let open = talk.look(true, false);
    assert_eq!(open.iter().filter(|row| row.contains("想一想")).count(), 5);
}

#[test]
fn a_turn_without_steps_only_has_its_closing_line() {
    let mut talk = Talk::default().user("你好").says(&["你好！"]).done();
    let end = "● Completed in 2m 13s · 18:10:38 · 42k tokens · 4 rounds";
    assert_eq!(talk.view(), ["▌  你好", "你好！", end]);
}

/// 结尾只占一行，窗口窄时先去掉后面的。
#[test]
fn the_closing_line_gives_way_from_the_end() {
    let theme = Theme::markers();
    let mut talk = Talk::default().user("改").edits("a.rs", "+1 a").done();
    for (width, expected) in [
        (
            80,
            "● Completed in 2m 13s · 1 file +1 · 18:10:38 · 42k tokens · 4 rounds",
        ),
        (
            60,
            "● Completed in 2m 13s · 1 file +1 · 18:10:38 · 42k tokens",
        ),
        (50, "● Completed in 2m 13s · 1 file +1 · 18:10:38"),
        (20, "● Completed in 2m…"),
    ] {
        let rows = shown(&mut talk.0, &env(&theme, width), 100);
        assert_eq!(rows.last().unwrap(), expected, "{width} 列");
    }
}

/// 失败或中断时，停在哪一步看得见。
#[test]
fn an_unfinished_turn_shows_where_it_stopped() {
    let work = || {
        let talk = Talk::default().user("做事").says(&["先看。"]);
        talk.reads("a.rs").runs("ls").starts("make")
    };
    let steps = ["▌  做事", "先看。", "▸ Read a.rs, ran ls"];
    let mut stopped = work().finishes("make").puts(Item::error("HTTP 400"));
    stopped = stopped.ends(FAILED);
    let end = "● Failed · 2m 13s · 18:10:38 · 42k tokens · 4 rounds";
    let rest = ["│ $ make  ok", "× HTTP 400", end];
    assert_eq!(stopped.view(), [steps, rest].concat());

    let mut cancelled = work();
    cancelled.0.fail_running_tools(ABORTED);
    cancelled = cancelled.ends(CANCELLED);
    let end = "● Cancelled · 2m 13s · 18:10:38 · 42k tokens · 4 rounds";
    let rest = ["│ $ make  Operation aborted", end];
    assert_eq!(cancelled.view(), [&steps[..], &rest].concat());

    // “已中断”和结尾的 Cancelled 是一回事，只留一句。
    let mut cancelled = Talk::default().user("说说").says(&["说到一半"]);
    cancelled = cancelled.puts(Item::error(ABORTED)).ends(CANCELLED);
    assert_eq!(cancelled.view(), ["▌  说说", "说到一半", end]);
}

/// 用户自己做的事一直显示：插话、回答提问、`!` 命令；插件写给用户的消息也是。
#[test]
fn what_the_user_did_stays() {
    let asked = json!({"questions": [{"header": "格式", "question": "用哪种？"}]});
    let answered = json!({"answers": [{"questionIndex": 0, "kind": "option", "answer": "JSON"}]});
    let ask = || call("ask_user_question", asked.clone(), Some("User chose JSON"));
    let mut talk = Talk::default()
        .user("导出")
        .runs("a")
        .runs("b")
        .puts(step(detailed(ask(), answered)))
        .runs("c")
        .puts(Item::Plugin {
            label: "后台".into(),
            text: "编译完成".into(),
        })
        .user("快一点")
        .runs("d")
        .puts(Item::Shell(ShellRun {
            status: ShellStatus::Finished(Some(0)),
            ..ShellRun::new("git status".into(), false)
        }))
        .runs("e")
        .runs("f")
        .says(&["好了。"])
        .done();
    assert_eq!(
        talk.view()[1..12],
        [
            "▸ Ran 2 commands",
            "│ Ask 格式",
            "│   ✓ JSON",
            "│ $ c  ok",
            "│ 后台",
            "│   编译完成",
            "▌  快一点",
            "│ $ d  ok",
            "▌  ! git status",
            "▸ Ran 2 commands",
            "好了。",
        ]
    );
}

/// 出错重试的提示后面接着做事，就算一步；留在结尾的说的是结果，单独显示。
#[test]
fn a_notice_is_a_step_only_when_work_goes_on() {
    let mut talk = Talk::default()
        .user("做事")
        .puts(Item::error("HTTP 503"))
        .runs("make");
    assert_eq!(talk.view()[1..], ["│ HTTP 503", "│ $ make  ok"]);
    talk = talk
        .puts(Item::error("HTTP 504"))
        .says(&["重试后好了。"])
        .puts(Item::error("HTTP 505"))
        .says(&["接着说。"])
        .puts(Item::warning("达到上限"))
        .done();
    assert_eq!(
        talk.view()[1..6],
        [
            "▸ Ran make, retried the request",
            "重试后好了。",
            "│ HTTP 505",
            "接着说。",
            "! 达到上限",
        ]
    );
}

/// 续接会话时，压缩掉的旧轮次只剩结尾的记录，不显示。
#[test]
fn a_closing_line_without_its_turn_is_dropped() {
    let mut talk = Talk::default()
        .done()
        .done()
        .puts(Item::Compacted {
            tokens: 45_678,
            browsable: true,
        })
        .runs("ls")
        .says(&["好了。"])
        .done();
    assert_eq!(
        talk.view(),
        [
            "◇ Earlier messages compacted · 45,678 tokens · /tree shows the full history",
            "│ $ ls  ok",
            "好了。",
            "● Completed in 2m 13s · 18:10:38 · 42k tokens · 4 rounds",
        ]
    );
}

/// 上次没跑完就退出了，再发消息时不把旧的一轮算进来。
#[test]
fn a_new_turn_leaves_the_old_one_alone() {
    let mut talk = Talk::default()
        .user("旧的")
        .edits("a.rs", "+1 a")
        .runs("old");
    talk.0.begin_turn();
    let mut talk = talk.user("新的").runs("new").says(&["好了。"]).done();
    let end = "● Completed in 2m 13s · 18:10:38 · 42k tokens · 4 rounds";
    let rows = [
        "▌  旧的",
        "│ Edit a.rs  +1",
        "│   +1 a",
        "│ $ old  ok",
        "▌  新的",
        "│ $ new  ok",
        "好了。",
        end,
    ];
    assert_eq!(talk.view(), rows);
}

/// 正往上翻着看时，下面的步骤一步步并进去，眼前的内容不动。
#[test]
fn merging_does_not_move_what_is_being_read() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let earlier = (0..10).fold(Talk::default(), |talk, index| {
        talk.user(&format!("更早 {index}")).says(&["好。"]).done()
    });
    let mut talk = earlier.user("做事").runs("a").runs("b");
    talk.0.lay_out(&env, 12);
    talk.0.scroll_by(-4);
    let before = drawn(&mut talk.0, &env, 12);
    talk = (0..20).fold(talk, |talk, index| talk.runs(&format!("step {index}")));
    let after = drawn(&mut talk.0, &env, 12);
    assert!(!talk.0.following());
    assert_eq!(after[..10], before[..10]);
}

/// 结尾写一共改了几个文件，同一个文件不管路径怎么写都只算一个。
#[test]
fn files_are_counted_by_where_they_are() {
    let paths = [
        "src/a.rs",
        "./src/a.rs",
        "/work/project/src/a.rs",
        "~/b.rs",
        "/home/me/b.rs",
    ];
    let talk = Talk::default().user("改");
    let talk = paths
        .iter()
        .fold(talk, |talk, path| talk.edits(path, "+1 a"));
    let mut talk = talk.says(&["好了。"]).done();
    let end = talk.view().pop().unwrap();
    assert!(
        end.starts_with("● Completed in 2m 13s · 2 files +5 · "),
        "{end}"
    );
}

/// 点开时那一行停在原处，步骤接在下面。
#[test]
fn unfolding_keeps_the_clicked_line_in_place() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let talk = Talk::default().user("更早").says(&["很早的回答。"]).done();
    let talk = (0..30).fold(talk.user("做事"), |talk, index| {
        talk.runs(&format!("step {index}"))
    });
    let mut talk = talk.says(&["好了。"]).done();
    let row = |talk: &mut Talk| {
        let rows = drawn(&mut talk.0, &env, 12);
        let at = |row: &String| row.contains("30 commands");
        rows.iter().position(at).unwrap()
    };
    let before = row(&mut talk);
    let line = find(&mut talk, "30 commands");
    drawn(&mut talk.0, &env, 12);
    talk.click(line);
    assert_eq!(row(&mut talk), before);
    assert!(!talk.0.following());
    let rows = drawn(&mut talk.0, &env, 12);
    assert_eq!(rows[before + 1], " │ $ step 0  ok");

    talk.click(line);
    assert_eq!(row(&mut talk), before);
    assert!(talk.0.following(), "收起后又回到末尾");
}

/// 末尾有一处很长的改动，一屏放不下；视口 12 行，标题在第 2 行。
fn long_change_at_the_end(env: &Env<'_>) -> (Talk, usize) {
    let talk = (0..10).fold(Talk::default(), |talk, index| {
        talk.user(&format!("更早 {index}")).says(&["好。"]).done()
    });
    let diff: Vec<String> = (1..=30).map(|n| format!("+{n:>2} 新的")).collect();
    let mut talk = talk.user("改").edits("a.rs", &diff.join("\n"));
    talk = talk.says(&["改好了。"]).done();
    let edit = find(&mut talk, "Edit a.rs");
    drawn(&mut talk.0, env, 12);
    talk.0.scroll_by(-25);
    assert_eq!(drawn(&mut talk.0, env, 12)[2], " │ Edit a.rs  +30");
    (talk, edit)
}

/// 收起后下面不满一屏时先空着，标题停在原处；再点一下和原来一样。
#[test]
fn folding_near_the_end_keeps_the_title_in_place() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let (mut talk, edit) = long_change_at_the_end(&env);
    let open = drawn(&mut talk.0, &env, 12);
    talk.click(edit);
    let folded = drawn(&mut talk.0, &env, 12);
    let end = " ● Completed in 2m 13s · 1 file +30 · 18:10:38 · 42k tokens · 4 rounds";
    assert_eq!(folded[..3], open[..3]);
    assert_eq!(folded[3..], ["", "   改好了。", "", end]);
    assert!(talk.0.following(), "末尾看得到");
    assert_eq!(drawn(&mut talk.0, &env, 12), folded, "重画时也不动");
    talk.click(edit);
    assert_eq!(drawn(&mut talk.0, &env, 12), open);

    // 停在末尾时点也一样：展开后标题还在，收起后也是。
    let mut talk = Talk::default().user("做事");
    talk = (0..30).fold(talk, |talk, index| talk.runs(&format!("step {index}")));
    talk = talk.says(&["好了。"]).done();
    let closed = drawn(&mut talk.0, &env, 6);
    let line = find(&mut talk, "Ran 30 commands");
    drawn(&mut talk.0, &env, 6);
    talk.click(line);
    let open = drawn(&mut talk.0, &env, 6);
    talk.click(line);
    assert_eq!(drawn(&mut talk.0, &env, 6), closed);
    talk.click(line);
    assert_eq!(drawn(&mut talk.0, &env, 6), open);
}

/// 末尾空着时，新内容先写在空着的地方，画面不动；写满了再跟着末尾走。
#[test]
fn new_content_fills_the_blank_left_by_folding() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let (mut talk, edit) = long_change_at_the_end(&env);
    talk.click(edit);
    let folded = drawn(&mut talk.0, &env, 12);
    // 发消息时末尾已经看得到，不用滚。
    talk = talk.user("再来");
    talk.0.follow();
    let rows = drawn(&mut talk.0, &env, 12);
    assert_eq!(rows[..folded.len()], folded);
    assert_eq!(rows[folded.len()..], ["", "▌  再来"]);
    talk = talk.says(&["一。"]);
    let rows = drawn(&mut talk.0, &env, 12);
    assert_eq!((rows.len(), rows[10].as_str()), (11, "   一。"));
    talk = talk.says(&["二。"]).says(&["三。"]);
    let rows = drawn(&mut talk.0, &env, 12);
    assert_eq!((rows.len(), rows[11].as_str()), (12, "   三。"));
    assert!(talk.0.following());
}

/// 末尾空着时往上滚，空着的跟着变少；往下滚不会再空出来，`Ctrl-End` 贴回末尾。
#[test]
fn scrolling_takes_up_the_blank_left_by_folding() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let (mut talk, edit) = long_change_at_the_end(&env);
    let settled = {
        let mut other = long_change_at_the_end(&env).0;
        other.0.scroll_to_end();
        other.click(edit);
        other.0.scroll_to_end();
        drawn(&mut other.0, &env, 12)
    };
    talk.click(edit);
    let folded = drawn(&mut talk.0, &env, 12);
    let mut scrolled = |rows: isize| {
        talk.0.scroll_by(rows);
        drawn(&mut talk.0, &env, 12)
    };
    assert_eq!(scrolled(5), folded, "已经到底");
    let up = scrolled(-2);
    assert_eq!((up.len(), &up[2..]), (folded.len() + 2, &folded[..]));
    assert_eq!(scrolled(2), up);
    assert_eq!(scrolled(-3), settled);
    assert_eq!(scrolled(1), settled);
    scrolled(-1);
    assert!(!talk.0.following());

    let (mut talk, edit) = long_change_at_the_end(&env);
    talk.click(edit);
    drawn(&mut talk.0, &env, 12);
    // 滑块在最下面，拖上去也对得上。
    let thumb = talk.0.thumb(80).unwrap();
    assert_eq!(thumb.end, 12);
    talk.0.drag_thumb(0, 80);
    assert_eq!(drawn(&mut talk.0, &env, 12)[1], "▌  更早 0");
    talk.0.scroll_to_end();
    assert_eq!(drawn(&mut talk.0, &env, 12), settled);
}

/// 步骤、改动和并成的一行连成一串，说的话前后空一行；改动也和前后隔开，但竖线不断。
#[test]
fn steps_are_joined_and_replies_get_air() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let mut talk = Talk::default()
        .user("做事")
        .runs("a")
        .runs("b")
        .edits("a.rs", "+1 x")
        .runs("c")
        .says(&["中间说一句。"])
        .runs("d")
        .says(&["好了。"])
        .done();
    assert_eq!(
        drawn(&mut talk.0, &env, 100),
        [
            "",
            "▌  做事",
            "",
            " ▸ Ran 2 commands",
            " │",
            " │ Edit a.rs  +1",
            " │   +1 x",
            " │",
            " │ $ c  ok",
            "",
            "   中间说一句。",
            "",
            " │ $ d  ok",
            "",
            "   好了。",
            "",
            " ● Completed in 2m 13s · 1 file +1 · 18:10:38 · 42k tokens · 4 rounds",
        ]
    );
}
