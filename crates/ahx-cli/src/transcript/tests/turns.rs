//! 一轮的过程收成一行：哪些收进去，哪些留在外面，什么时候不收。

use super::*;

/// 按发生的顺序搭一段对话。
#[derive(Default)]
struct Talk(Transcript);

impl Talk {
    fn user(mut self, text: &str) -> Self {
        self.0.push(Item::User(text.into()));
        self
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

    fn runs(mut self, command: &str) -> Self {
        let call = call("bash", json!({ "command": command }), Some("ok"));
        self.0.push(step(call));
        self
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
        }))
    }

    fn done(self) -> Self {
        self.ends(DONE)
    }

    fn view(&mut self) -> Vec<String> {
        self.look(false)
    }

    fn look(&mut self, expanded: bool) -> Vec<String> {
        let theme = Theme::markers();
        let env = Env {
            expanded,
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
fn a_finished_turn_folds_into_one_line_above_the_answer() {
    let mut talk = Talk::default()
        .user("修一下")
        .says(&["think:先看", "我先看看。"])
        .runs("ls")
        .says(&["改好了，编译一下。"])
        .puts(step(detailed(
            call("edit", json!({"path": "a.rs"}), Some("ok")),
            json!({"diff": "-1 a\n+1 b\n+2 c"}),
        )))
        .puts(step(detailed(
            call("edit", json!({"path": "a.rs"}), Some("ok")),
            json!({"diff": "+9 d"}),
        )))
        .says(&["think:收尾", "修好了。"]);
    let steps = [
        "▌  修一下",
        "│ Thought",
        "│ 我先看看。",
        "│ $ ls  ok",
        "│ 改好了，编译一下。",
        "│ Edit a.rs  +2 −1",
        "│ Edit a.rs  +1",
        "│ Thought",
        "修好了。",
    ];
    let hide = |talk: &mut Talk| {
        let theme = Theme::markers();
        let env = Env {
            hide_thinking: true,
            ..env(&theme, 80)
        };
        shown(&mut talk.0, &env, 1000)
    };
    assert_eq!(hide(&mut talk), steps);

    talk = talk.done();
    let folded = [
        "▌  修一下",
        "▸ Completed in 2m 13s · 3 tools · 1 file +3 −1",
        "修好了。",
        "● Done · 18:10:38 · 42k tokens · 4 rounds",
    ];
    assert_eq!(hide(&mut talk), folded);

    // 点一下展开，再点一下收起。
    let work = find(&mut talk, "Completed in");
    talk.0.toggle(work, false, true);
    let mut open = steps.to_vec();
    open.insert(1, "▾ Completed in 2m 13s · 3 tools · 1 file +3 −1");
    open.push("● Done · 18:10:38 · 42k tokens · 4 rounds");
    assert_eq!(hide(&mut talk), open);
    talk.0.toggle(work, false, true);
    assert_eq!(hide(&mut talk), folded);
}

#[test]
fn a_turn_without_steps_only_has_its_closing_line() {
    let mut talk = Talk::default().user("你好").says(&["你好！"]).done();
    assert_eq!(
        talk.view(),
        [
            "▌  你好",
            "你好！",
            "● Done · 2m 13s · 18:10:38 · 42k tokens · 4 rounds",
        ]
    );
}

#[test]
fn failed_and_cancelled_turns_stay_open() {
    let work = || Talk::default().user("做事").says(&["先看。"]).runs("ls");
    let steps = ["▌  做事", "│ 先看。", "│ $ ls  ok"];
    let mut failed = work().puts(Item::error("HTTP 400")).ends(FAILED);
    assert_eq!(failed.view()[..3], steps);
    assert_eq!(
        failed.view()[3..],
        [
            "×  HTTP 400",
            "● Failed · 2m 13s · 18:10:38 · 42k tokens · 4 rounds"
        ]
        .map(|row| row.replace("×  ", "× "))
    );
    // “已中断”和结尾的 Cancelled 是一回事，只留一句。
    let mut cancelled = work()
        .says(&["说到一半"])
        .puts(Item::error(ABORTED))
        .ends(CANCELLED);
    assert_eq!(cancelled.view()[..3], steps);
    assert_eq!(
        cancelled.view()[3..],
        [
            "说到一半",
            "● Cancelled · 2m 13s · 18:10:38 · 42k tokens · 4 rounds"
        ]
    );
}

/// 用户自己做的事不算过程：插话、回答提问、`!` 命令。结尾的提醒说的是结果，也留着。
#[test]
fn what_the_user_did_and_the_final_warning_stay_outside() {
    let asked = json!({"questions": [{"header": "格式", "question": "用哪种？"}]});
    let answered = json!({"answers": [{"questionIndex": 0, "kind": "option", "answer": "JSON"}]});
    let ask = || call("ask_user_question", asked.clone(), Some("User chose JSON"));
    let mut talk = Talk::default()
        .user("导出")
        .says(&["先问一下。"])
        .puts(step(detailed(ask(), answered)))
        .puts(step(failed("ask_user_question", asked.clone(), "Invalid")))
        .puts(Item::warning("HTTP 503"))
        .runs("make")
        .user("快一点")
        .puts(Item::Shell(ShellRun {
            status: ShellStatus::Finished(Some(0)),
            ..ShellRun::new("git status".into(), false)
        }))
        .runs("make test")
        .says(&["好了。"])
        .puts(Item::warning("达到上限"))
        .done();
    let folded = [
        "▌  导出",
        "▸ Completed in 2m 13s · 4 tools",
        "Ask 格式",
        "✓ JSON",
        "▌  快一点",
        "▌  ! git status",
        "好了。",
        "! 达到上限",
        "● Done · 18:10:38 · 42k tokens · 4 rounds",
    ];
    assert_eq!(talk.view(), folded);
    let open = talk.look(true);
    assert_eq!(
        open[1..8],
        [
            "▾ Completed in 2m 13s · 4 tools",
            "│ 先问一下。",
            "│ Ask 格式",
            "│   ✓ JSON",
            "│     用哪种？",
            "│ Ask 格式",
            "│   ✗ Invalid",
        ]
    );
    assert_eq!(open[8], "│ HTTP 503");
}

/// 回答完之后的消息另起一段，前一段的回答不能收进去；用时是几段合计的，写在结尾。
#[test]
fn a_message_after_an_answer_starts_its_own_part() {
    let mut talk = Talk::default()
        .user("第一件")
        .runs("one")
        .says(&["第一件好了。"])
        .user("第二件")
        .runs("two")
        .runs("three")
        .says(&["第二件好了。"])
        .done();
    assert_eq!(
        talk.view(),
        [
            "▌  第一件",
            "▸ Completed · 1 tool",
            "第一件好了。",
            "▌  第二件",
            "▸ Completed · 2 tools",
            "第二件好了。",
            "● Done · 2m 13s · 18:10:38 · 42k tokens · 4 rounds",
        ]
    );
}

#[test]
fn only_the_last_message_is_the_answer() {
    // 重试前写到一半的不算；同一条消息里夹着思考的两段都算。
    let mut talk = Talk::default()
        .user("说说")
        .says(&["写到一"])
        .puts(Item::error("HTTP 503"))
        .says(&["think:重来", "第一段。", "think:再想想", "第二段。"])
        .done();
    assert_eq!(
        talk.view()[1..4],
        ["▸ Completed in 2m 13s", "第一段。", "第二段。"]
    );
    // 最后一步是工具时没有回答，全部收起。
    let mut talk = Talk::default()
        .user("跑")
        .says(&["跑一下。"])
        .runs("ls")
        .done();
    assert_eq!(talk.view().len(), 3);
}

/// 续接会话时，压缩掉的旧轮次只剩结尾的记录，不显示。
#[test]
fn a_closing_line_without_its_turn_is_dropped() {
    let mut talk = Talk::default()
        .done()
        .done()
        .puts(Item::Compacted { tokens: 45_678 })
        .runs("ls")
        .says(&["好了。"])
        .done();
    assert_eq!(
        talk.view(),
        [
            "◇ Earlier messages compacted · 45,678 tokens · /tree shows the full history",
            "▸ Completed in 2m 13s · 1 tool",
            "好了。",
            "● Done · 18:10:38 · 42k tokens · 4 rounds",
        ]
    );
}

/// 上次没跑完就退出了，再发消息时不把旧的一轮算进来。
#[test]
fn an_unfinished_turn_is_left_alone() {
    let mut talk = Talk::default().user("旧的").runs("old");
    talk.0.begin_turn();
    let mut talk = talk.user("新的").runs("new").says(&["好了。"]).done();
    assert_eq!(
        talk.view()[..4],
        [
            "▌  旧的",
            "│ $ old  ok",
            "▌  新的",
            "▸ Completed in 2m 13s · 1 tool",
        ]
    );
}

#[test]
fn a_turn_being_read_is_not_folded_under_the_reader() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let long = |talk: Talk| (0..30).fold(talk, |talk, index| talk.runs(&format!("step {index}")));
    // 前面有 8 行，视口 12 行；停在第 `top` 行时结束这一轮。
    let read = |top: Option<usize>| {
        let before = Talk::default().user("上一轮").says(&["好。"]).done();
        let mut talk = long(before.user("做事"));
        talk.0.lay_out(&env, 12);
        if let Some(top) = top {
            talk.0.scroll = Scroll::Row(top);
            talk.0.lay_out(&env, 12);
        }
        let mut talk = talk.says(&["好了。"]).done();
        shown(&mut talk.0, &env, 12)
    };
    let folded = "▸ Completed in 2m 13s · 30 tools".to_owned();
    // 正看着步骤，哪怕只露出下面几行：内容不动。
    for top in [15, 0] {
        let rows = read(Some(top));
        assert!(rows.last().unwrap().starts_with("│ $ step"), "{rows:?}");
    }
    // 就在末尾：照常收起。
    assert!(read(None).contains(&folded));

    // 看的全是更早的内容：照常收起，眼前的几行不变。
    let earlier = (0..10).fold(Talk::default(), |talk, index| {
        talk.user(&format!("更早 {index}")).says(&["好。"]).done()
    });
    let mut talk = long(earlier.user("做事"));
    talk.0.lay_out(&env, 12);
    talk.0.scroll_to_start();
    let before = shown(&mut talk.0, &env, 12);
    let mut talk = talk.says(&["好了。"]).done();
    assert_eq!(shown(&mut talk.0, &env, 12), before);
    talk.0.scroll_to_end();
    assert!(shown(&mut talk.0, &env, 12).contains(&folded));
}

/// 同一个文件不管路径怎么写都只算一个。
#[test]
fn files_are_counted_by_where_they_are() {
    let edited = |path: &str| {
        let ok = call("edit", json!({ "path": path }), Some("ok"));
        step(detailed(ok, json!({"diff": "+1 a"})))
    };
    let mut talk = Talk::default()
        .user("改")
        .puts(edited("src/a.rs"))
        .puts(edited("./src/a.rs"))
        .puts(edited("/work/project/src/a.rs"))
        .puts(edited("~/b.rs"))
        .puts(edited("/home/me/b.rs"))
        .says(&["好了。"])
        .done();
    assert_eq!(
        talk.view()[1],
        "▸ Completed in 2m 13s · 5 tools · 2 files +5"
    );
}

/// 点开时那一行停在原处，过程接在下面。
#[test]
fn unfolding_keeps_the_clicked_line_in_place() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let talk = Talk::default()
        .user("更早")
        .says(&["很早的回答。"])
        .done()
        .user("做事");
    let mut talk = (0..30)
        .fold(talk, |talk, index| talk.runs(&format!("step {index}")))
        .says(&["好了。"])
        .done();
    let row = |talk: &mut Talk| {
        let rows = drawn(&mut talk.0, &env, 12);
        rows.iter()
            .position(|row| row.contains("30 tools"))
            .unwrap()
    };
    let before = row(&mut talk);
    let work = find(&mut talk, "30 tools");
    drawn(&mut talk.0, &env, 12);
    talk.0.toggle(work, false, false);
    assert_eq!(row(&mut talk), before);
    assert!(!talk.0.following());
    let rows = drawn(&mut talk.0, &env, 12);
    assert_eq!(rows[before + 1], " │ $ step 0  ok");

    talk.0.toggle(work, false, false);
    assert_eq!(row(&mut talk), before);
    assert!(talk.0.following(), "收起后又回到末尾");
}

/// 步骤之间不空行，中间说的话前后空一行，竖线一直连着。
#[test]
fn steps_are_joined_by_a_line_and_replies_get_air() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let mut talk = Talk::default()
        .user("做事")
        .runs("one")
        .runs("two")
        .says(&["中间说一句。"])
        .runs("three")
        .says(&["好了。"]);
    let running = [
        "",
        "▌  做事",
        "",
        " │ $ one  ok",
        " │ $ two  ok",
        " │",
        " │ 中间说一句。",
        " │",
        " │ $ three  ok",
        "",
        "   好了。",
    ];
    assert_eq!(drawn(&mut talk.0, &env, 100), running);
    let mut talk = talk.done();
    let work = find(&mut talk, "Completed in");
    talk.0.toggle(work, false, false);
    let mut open = running.to_vec();
    open.splice(3..3, [" ▾ Completed in 2m 13s · 3 tools"]);
    open.extend(["", " ● Done · 18:10:38 · 42k tokens · 4 rounds"]);
    assert_eq!(drawn(&mut talk.0, &env, 100), open);
}
