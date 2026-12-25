mod job;
mod turns;

use super::*;
use crate::test_support::describe;
use serde_json::{Value, json};
use std::time::Duration;

fn env<'a>(theme: &'a Theme, width: usize) -> Env<'a> {
    Env {
        theme,
        width,
        fold: Fold::Usual,
        hide_thinking: false,
        workspace: Path::new("/work/project"),
        home: Some(Path::new("/home/me")),
    }
}

/// 全局开关打开时全部展开。
fn all(expanded: bool) -> Fold {
    if expanded { Fold::Open } else { Fold::Usual }
}

/// 视口里的文字，去掉两端的空格、空行和只有竖线的行。
fn shown(transcript: &mut Transcript, env: &Env<'_>, height: usize) -> Vec<String> {
    let rows = drawn(transcript, env, height).into_iter();
    rows.map(|row| row.trim().to_owned())
        .filter(|row| !row.is_empty() && row != "│")
        .collect()
}

/// 视口里的每一行，去掉行尾空格。
fn drawn(transcript: &mut Transcript, env: &Env<'_>, height: usize) -> Vec<String> {
    let rows = transcript.lay_out(env, height);
    rows.into_iter()
        .map(|at| transcript.line(at).unwrap().to_string())
        .map(|line| line.trim_end().to_owned())
        .collect()
}

fn of(items: impl IntoIterator<Item = Item>) -> Transcript {
    let mut transcript = Transcript::default();
    for item in items {
        transcript.push(item);
    }
    transcript
}

/// 一次已经结束的调用；`output` 为 None 时还在执行。
fn call(name: &str, arguments: Value, output: Option<&str>) -> ToolCall {
    ToolCall {
        id: "id".into(),
        name: name.into(),
        arguments,
        status: match output {
            Some(_) => ToolStatus::Done,
            None => ToolStatus::Running,
        },
        output: output.map(|text| ToolOutput {
            text: text.into(),
            details: Value::Null,
        }),
        started: None,
        took: None,
    }
}

fn failed(name: &str, arguments: Value, output: &str) -> ToolCall {
    ToolCall {
        status: ToolStatus::Failed,
        ..call(name, arguments, Some(output))
    }
}

fn detailed(mut call: ToolCall, details: Value) -> ToolCall {
    call.output.as_mut().unwrap().details = details;
    call
}

fn step(call: ToolCall) -> Item {
    Item::Tool(Box::new(call))
}

// ---- 步骤 ----

/// 一次调用画出来的各行，不含左边的窄栏。
fn rows_of(call: ToolCall, env: &Env<'_>) -> Vec<String> {
    let rows = shown(&mut of([step(call)]), env, 1000);
    let inside = |row: String| row.strip_prefix("│ ").map_or(row.clone(), str::to_owned);
    rows.into_iter().map(inside).collect()
}

#[test]
fn a_step_takes_one_row() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let path = |path: &str| json!({ "path": path });
    let command = |command: &str| json!({ "command": command });
    for (call, expected) in [
        (
            call("read", path("src/main.rs"), Some("fn main() {}")),
            "Read src/main.rs",
        ),
        (
            call(
                "read",
                json!({"path": "/work/project/a.rs", "offset": 5, "limit": 10}),
                Some("x"),
            ),
            "Read a.rs:5-14",
        ),
        (
            call(
                "read",
                json!({"path": "/home/me/b", "offset": 9}),
                Some("x"),
            ),
            "Read ~/b:9",
        ),
        (
            call("read", path("skills/review/SKILL.md"), Some("x")),
            "Skill review",
        ),
        (
            call(
                "read",
                path("a.png"),
                Some("Read image file [image/png]\n[Image: [image/png]]"),
            ),
            "Read a.png  image/png",
        ),
        (
            failed("read", path("no.rs"), "ENOENT: no such file"),
            "Read no.rs  ENOENT: no such file",
        ),
        (call("read", json!({}), None), "Read ..."),
        (call("read", json!({"path": 3}), None), "Read [invalid arg]"),
        (
            call("write", json!({"path": "a", "content": "1\n2\n"}), None),
            "Write a",
        ),
        (
            failed(
                "write",
                json!({"path": "/root/x", "content": "a"}),
                "EACCES",
            ),
            "Write /root/x  EACCES",
        ),
        (call("edit", path("a.rs"), Some("ok")), "Edit a.rs"),
        (
            call(
                "grep",
                json!({"pattern": "foo", "path": "src", "glob": "*.rs"}),
                Some("src/a.rs-1- foo: 3\nsrc/a.rs:2: foo\nsrc/b.rs:7: foo"),
            ),
            "Grep /foo/ in src (*.rs)  2 matches",
        ),
        (
            call("grep", json!({"pattern": "foo"}), Some("No matches found")),
            "Grep /foo/  no matches",
        ),
        (call("grep", json!({"pattern": "a\nb"}), None), "Grep /a b/"),
        (
            detailed(
                call(
                    "find",
                    json!({"pattern": "*.rs"}),
                    Some("a.rs\n\n[1 results limit reached]"),
                ),
                json!({"resultLimitReached": 1}),
            ),
            "Find *.rs  1+ files",
        ),
        (
            call(
                "find",
                json!({"pattern": "*.x"}),
                Some("No files found matching pattern"),
            ),
            "Find *.x  no files",
        ),
        (call("ls", json!({}), Some("a\nb/")), "List .  2 entries"),
        (
            call("ls", path("/etc"), Some("(empty directory)")),
            "List /etc  no entries",
        ),
        (
            call(
                "bash",
                command("cargo test"),
                Some("line 1\nok. 12 passed\n\n"),
            ),
            "$ cargo test  ok. 12 passed",
        ),
        (
            call("bash", command("cd a\nmake"), Some("(no output)")),
            "$ cd a …",
        ),
        (call("bash", command("make"), None), "$ make"),
        (
            failed(
                "bash",
                command("make"),
                "oops\n\nCommand exited with code 2",
            ),
            "$ make  exit 2 · oops",
        ),
        (
            failed("bash", command("make"), "Command aborted"),
            "$ make  aborted",
        ),
        (
            failed("bash", command("make"), "no such shell"),
            "$ make  no such shell",
        ),
        (
            call(
                "fetch",
                json!({"depth": 2, "url": "https://a.b"}),
                Some("\ntitle\nbody"),
            ),
            "fetch depth=2 url=\"https://a.b\"  title",
        ),
        (call("ping", json!({}), Some("pong")), "ping  pong"),
    ] {
        let what = format!("{} {}", call.name, call.arguments);
        assert_eq!(rows_of(call, &env), [expected], "{what}");
    }
}

/// 改动不用点就列出来：edit 和覆盖写列 diff，新建的文件太长时只列开头。
#[test]
fn a_change_lists_what_was_written() {
    let theme = Theme::markers();
    let numbered = |count: usize| -> String { (1..=count).map(|n| format!("{n}\n")).collect() };
    let write = |content: &str| {
        let arguments = json!({"path": "a", "content": content});
        call("write", arguments, Some("ok"))
    };
    let edit = |diff: &str| {
        let done = call("edit", json!({"path": "a"}), Some("ok"));
        detailed(done, json!({ "diff": diff }))
    };
    let rows = |call: &ToolCall, fold: Fold| {
        let env = Env {
            fold,
            ..env(&theme, 24)
        };
        rows_of(call.clone(), &env)
    };
    let listed = |title: &str, body: &[&str]| -> Vec<String> {
        let body = body.iter().map(|row| format!("  {row}"));
        std::iter::once(title.to_owned()).chain(body).collect()
    };
    let overwritten = detailed(write("1\n3\n"), json!({"diff": " 1 1\n-2 2\n+2 3"}));
    let ten: Vec<String> = (1..=10).map(|n| n.to_string()).collect();
    let ten: Vec<&str> = ten.iter().map(String::as_str).collect();
    let head = |more| [&ten[..], &[more]].concat();
    for (call, title, usual) in [
        // 头尾的省略号不画，中间的留着。
        (
            edit("   ...\n 4 a\n-5 b\n+5 c\n   ...\n 9 d\n+10 e\n   ..."),
            "Edit a  +2 −1",
            vec![" 4 a", "-5 b", "+5 c", "   ...", " 9 d", "+10 e"],
        ),
        (overwritten, "Write a  +1 −1", vec![" 1 1", "-2 2", "+2 3"]),
        (write("1\n2\n\n"), "Write a  +2", vec!["1", "2"]),
        (write(&numbered(11)), "Write a  +11", head("11")),
        (write(&numbered(12)), "Write a  +12", head("… 2 more lines")),
        // 一行很长时也只占这么高。
        (
            write(&"x".repeat(1000)),
            "Write a  +1",
            [&["xxxxxxxxxxxxxxxxxx"; 10][..], &["… 1 more line"]].concat(),
        ),
        (write(""), "Write a", vec![]),
        // 写进去的和原来一样。
        (
            detailed(write("1\n"), json!({"diff": ""})),
            "Write a",
            vec![],
        ),
    ] {
        assert_eq!(rows(&call, Fold::Usual), listed(title, &usual));
        assert_eq!(rows(&call, Fold::Closed), [title]);
        let whole = rows(&call, Fold::Open);
        assert_eq!(whole.len() == 1, usual.is_empty(), "{title}");
    }
    let whole = rows(&write(&numbered(12)), Fold::Open);
    assert_eq!(
        whole,
        listed("Write a  +12", &[&ten[..], &["11", "12"]].concat())
    );
}

#[test]
fn a_long_step_keeps_the_file_name_and_the_result() {
    let theme = Theme::markers();
    let path = json!({"path": "crates/ahx-cli/src/transcript/item.rs", "offset": 5, "limit": 3});
    let read = || call("read", path.clone(), Some("x"));
    let missing = || failed("read", path.clone(), "ENOENT: no such file or directory");
    let command = json!({"command": "cargo test --workspace --all-features --locked"});
    let test = || call("bash", command.clone(), Some("test result: ok. 12 passed"));
    for (width, call, expected) in [
        (60, read(), "Read crates/ahx-cli/src/transcript/item.rs:5-7"),
        (40, read(), "Read …/src/transcript/item.rs:5-7"),
        (24, read(), "Read …/item.rs:5-7"),
        (16, read(), "Read item.r…"),
        (
            60,
            missing(),
            "Read …/src/transcript/item.rs:5-7  ENOENT: no such f…",
        ),
        (
            60,
            test(),
            "$ cargo test --workspace --all-fea…  test result: ok. 1…",
        ),
        (24, test(), "$ cargo test --work…"),
        (6, test(), "$"),
    ] {
        let ours = rows_of(call, &env(&theme, width));
        assert_eq!(ours, [expected], "{width} 列");
        assert!(ours[0].chars().count() <= width.saturating_sub(GUTTER + 1).max(1));
    }
}

#[test]
fn an_expanded_step_shows_everything_below_its_title() {
    let theme = Theme::markers();
    let env = Env {
        fold: Fold::Open,
        ..env(&theme, 40)
    };
    let truncated = json!({
        "truncation": {"truncated": true, "truncatedBy": "lines", "outputLines": 2, "totalLines": 9},
        "fullOutputPath": "/tmp/full.log",
    });
    for (call, expected) in [
        (
            call(
                "bash",
                json!({"command": "cd a\nmake", "timeout": 30}),
                Some("  one\n\ntwo\n"),
            ),
            vec!["$ cd a", "  make (timeout 30s)", "    one", "", "  two"],
        ),
        (
            failed(
                "bash",
                json!({"command": "make"}),
                "oops\n\nCommand exited with code 2",
            ),
            vec!["$ make", "  oops", "  exit 2"],
        ),
        (
            detailed(
                call(
                    "bash",
                    json!({"command": "yes"}),
                    Some("y\ny\n\n[Showing lines 8-9 of 9. Full output: /tmp/full.log]"),
                ),
                truncated,
            ),
            vec![
                "$ yes",
                "  y",
                "  y",
                "  Truncated: showing 2 of 9 lines",
                "  Full output: /tmp/full.log",
            ],
        ),
        (
            detailed(
                call("edit", json!({"path": "a.rs"}), Some("ok")),
                json!({"diff": "-2 b\n+2 c"}),
            ),
            vec!["Edit a.rs  +1 −1", "  -2 b", "  +2 c"],
        ),
        (
            call(
                "write",
                json!({"path": "a.txt", "content": "1\n2\n"}),
                Some("ok"),
            ),
            vec!["Write a.txt  +2", "  1", "  2"],
        ),
        (
            detailed(
                call("grep", json!({"pattern": "x", "limit": 1}), Some("a:1: x")),
                json!({"matchLimitReached": 1, "linesTruncated": true}),
            ),
            vec![
                "Grep /x/ limit 1",
                "  a:1: x",
                "  Truncated: 1 matches limit, some",
                "  lines truncated",
            ],
        ),
        (
            call(
                "fetch",
                json!({"body": "one\ntwo", "deep": {"a": 1}}),
                Some("done"),
            ),
            vec![
                "fetch",
                "  body: one",
                "    two",
                "  deep: {",
                "      \"a\": 1",
                "    }",
                "  done",
            ],
        ),
        (
            failed("read", json!({"path": "skills/review/SKILL.md"}), "ENOENT"),
            vec!["Read skills/review/SKILL.md", "  ENOENT"],
        ),
    ] {
        let what = format!("{} {}", call.name, call.arguments);
        let rows = drawn(&mut of([step(call)]), &env, 1000);
        let rows: Vec<&str> = rows[1..]
            .iter()
            .map(|row| row.strip_prefix(" │").unwrap())
            .collect();
        let rows: Vec<&str> = rows
            .iter()
            .map(|row| row.strip_prefix(' ').unwrap_or(""))
            .collect();
        assert_eq!(rows, expected, "{what}");
    }
}

/// 失败看颜色就能认出来：竖线和原因是红的，成功的整行都暗；下面列着内容的标题亮一些。
#[test]
fn a_failed_step_is_red_and_a_finished_one_is_dim() {
    let theme = Theme::markers();
    let row = |call: ToolCall, fold: Fold| {
        let env = Env {
            fold,
            ..env(&theme, 60)
        };
        let mut transcript = of([step(call)]);
        let at = transcript.lay_out(&env, 10)[1];
        describe(transcript.line(at).unwrap())
    };
    let run = |text: &str, style: &str| (text.to_owned(), style.to_owned());
    for (fold, name, path) in [
        (Fold::Usual, "text|b", "text"),
        (Fold::Closed, "muted|b", "muted"),
    ] {
        let done = detailed(
            call("edit", json!({"path": "a.rs"}), Some("ok")),
            json!({"diff": "-2 b\n+2 c"}),
        );
        assert_eq!(
            row(done, fold),
            [
                run(" ", ""),
                run("│", "scrollbarTrack"),
                run(" ", ""),
                run("Edit", name),
                run(" ", ""),
                run("a.rs", path),
                run("  ", ""),
                run("+1", "success"),
                run(" ", ""),
                run("−1", "error"),
            ]
        );
    }
    let done = call("bash", json!({"command": "make"}), Some("ok"));
    assert_eq!(row(done, Fold::Usual)[3], run("$", "muted"));
    let broken = failed("bash", json!({"command": "make"}), "Command aborted");
    let row = row(broken, Fold::Usual);
    assert_eq!(row[1], run("│", "error"));
    assert_eq!(row.last().unwrap(), &run("aborted", "error"));
}

#[test]
fn slow_steps_say_how_long_they_took() {
    let theme = Theme::markers();
    let env = env(&theme, 30);
    let took = |milliseconds: u64| {
        let mut call = call(
            "bash",
            json!({"command": "make all"}),
            Some("built everything there is"),
        );
        call.took = Some(Duration::from_millis(milliseconds));
        rows_of(call, &env).remove(0)
    };
    assert_eq!(took(900), "$ make all  built everyth…");
    assert_eq!(took(8_240), "$ make all  built e…  8.2s");
    assert_eq!(took(90_500), "$ make all          1m 30s");

    // 正在执行的写到整秒，每秒重排一次。
    let mut running = call("bash", json!({"command": "make"}), None);
    running.started = Instant::now().checked_sub(Duration::from_millis(12_300));
    assert_eq!(rows_of(running, &env), ["$ make                 12s"]);
}

// ---- 插件的记录 ----

/// 措辞同原扩展，样本由 `scripts/pi_ask_fixtures.mjs` 驱动它生成；排版不同，所以去掉空白再比。
#[test]
fn questions_and_answers_read_like_the_extension() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/pi_ask.json")).unwrap();
    let theme = Theme::markers();
    let squeezed = |text: String| text.split_whitespace().collect::<String>();
    let mut compared = 0;
    for case in fixture["receipts"].as_array().unwrap() {
        let theirs = crate::test_support::fixture_lines(&case["lines"]);
        let theirs = theirs.into_iter().flatten().map(|(text, _)| text);
        let theirs = squeezed(theirs.collect());
        // 原扩展在窄窗口里会截断标题。
        if theirs.contains('…') {
            continue;
        }
        let call = ToolCall {
            output: case["text"].as_str().map(|text| ToolOutput {
                text: text.to_owned(),
                details: case["details"].clone(),
            }),
            ..call(
                "ask_user_question",
                case["args"].clone(),
                case["text"].as_str(),
            )
        };
        let env = Env {
            fold: all(case["expanded"] == true),
            ..env(&theme, 1000)
        };
        let ours = squeezed(rows_of(call, &env).concat());
        assert_eq!(ours, theirs, "{}", case["args"]);
        compared += 1;
    }
    assert!(compared > 40, "只比了 {compared} 个");
}

/// 计划显示在输入框上方，对话流里只留下制定计划和出错。
#[test]
fn a_plan_is_recorded_when_set_or_failed() {
    let theme = Theme::markers();
    let record = |action: &str, failure: Option<&str>, expanded: bool| {
        let tasks = json!([{ "name": "Write state" }, { "name": "Write tool" }]);
        let arguments =
            json!({ "action": action, "phases": [{ "name": "Build", "tasks": tasks }] });
        let call = match failure {
            Some(reason) => failed("todo", arguments, reason),
            None => call("todo", arguments, Some("ok")),
        };
        let env = Env {
            fold: all(expanded),
            ..env(&theme, 60)
        };
        rows_of(call, &env)
    };
    assert_eq!(record("set", None, false), ["Todo set 1 phase · 2 tasks"]);
    assert_eq!(
        record("set", None, true),
        [
            "Todo set 1 phase · 2 tasks",
            "  1. Build",
            "     ○ Write state",
            "     ○ Write tool"
        ]
    );
    assert_eq!(
        record("transition", Some("Unknown task"), false),
        ["Todo transition Unknown task"]
    );
    assert!(record("transition", None, false).is_empty());
}

// ---- 其余内容 ----

#[test]
fn other_items_are_marked_in_the_gutter() {
    let theme = Theme::markers();
    let view = |item: Item, expanded: bool| {
        let env = Env {
            fold: all(expanded),
            ..env(&theme, 40)
        };
        drawn(&mut of([item]), &env, 100)
    };
    let compaction = || Item::Compaction {
        summary: "## 目标\n\n做完。".into(),
        tokens: 1_234_567,
    };
    let plugin = || Item::Plugin {
        label: "后台".into(),
        text: "**编译**完成".into(),
    };
    for (item, expanded, expected) in [
        (
            compaction(),
            false,
            vec!["", " ▸ Compacted from 1,234,567 tokens"],
        ),
        (
            compaction(),
            true,
            vec![
                "",
                " ▾ Compacted from 1,234,567 tokens",
                "",
                "   目标",
                "",
                "   做完。",
            ],
        ),
        (plugin(), false, vec!["", " │ 后台", " │   编译完成"]),
        (Item::error("HTTP 429"), false, vec!["", " × HTTP 429"]),
        (Item::warning("小心"), false, vec!["", " ! 小心"]),
        (
            Item::User("一\n\n二".into()),
            false,
            vec!["", "▌  一", "▌", "▌  二"],
        ),
    ] {
        assert_eq!(view(item, expanded), expected);
    }
}

#[test]
fn a_command_of_the_user_shows_the_end_of_its_output() {
    let theme = Theme::markers();
    let run = |output: &str, status: ShellStatus, excluded: bool| ShellRun {
        output: output.into(),
        status,
        ..ShellRun::new("make\nmake test".into(), excluded)
    };
    let view = |run: ShellRun, expanded: bool| {
        let env = Env {
            fold: all(expanded),
            ..env(&theme, 40)
        };
        drawn(&mut of([Item::Shell(run)]), &env, 100)
    };
    let finished = |code| ShellStatus::Finished(Some(code));
    assert_eq!(
        view(run("a\n  b\n", finished(2), false), false),
        [
            "",
            "▌  ! make",
            "▌    make test",
            "   a",
            "     b",
            "   exit 2"
        ]
    );
    assert_eq!(
        view(run("", ShellStatus::Cancelled, true), false),
        ["", "▌  !! make", "▌     make test", "   cancelled"]
    );
    let long: String = (1..=30).map(|line| format!("line {line}\n")).collect();
    let folded = view(run(&long, finished(0), false), false);
    assert_eq!(folded[3..5], ["   … 10 earlier lines", "   line 11"]);
    assert_eq!(folded.len(), 3 + 1 + 20);
    assert_eq!(view(run(&long, finished(0), false), true).len(), 3 + 30);
}

// ---- 视口 ----

fn notes(count: usize) -> Transcript {
    let mut transcript = Transcript::default();
    for index in 0..count {
        transcript.push(Item::Reply(format!("reply {index}")));
    }
    transcript
}

#[test]
fn follows_the_end_and_only_lays_out_what_is_visible() {
    let theme = Theme::markers();
    let env = env(&theme, 40);
    let mut transcript = notes(100);
    assert_eq!(shown(&mut transcript, &env, 4), ["reply 98", "reply 99"]);
    let laid_out = transcript.entries.iter().filter(|e| e.rendered.is_some());
    assert_eq!(laid_out.count(), 2);

    transcript.push(Item::Reply("new".into()));
    assert_eq!(shown(&mut transcript, &env, 4), ["reply 99", "new"]);
    assert!(transcript.following());
}

#[test]
fn a_scrolled_view_stays_put_while_content_arrives() {
    let theme = Theme::markers();
    let env = env(&theme, 40);
    let mut transcript = notes(10);
    shown(&mut transcript, &env, 4);
    transcript.scroll_by(-4);
    assert_eq!(shown(&mut transcript, &env, 4), ["reply 6", "reply 7"]);
    transcript.reply("streaming");
    transcript.reply(" more\n\nand more");
    assert_eq!(shown(&mut transcript, &env, 4), ["reply 6", "reply 7"]);
    assert!(!transcript.following());

    transcript.scroll_by(100);
    assert_eq!(
        shown(&mut transcript, &env, 4),
        ["streaming more", "and more"]
    );
    assert!(transcript.following());
}

#[test]
fn scrolling_stops_at_both_ends() {
    let theme = Theme::markers();
    let env = env(&theme, 40);
    let mut transcript = notes(10);
    shown(&mut transcript, &env, 4);
    transcript.scroll_by(-1000);
    assert_eq!(shown(&mut transcript, &env, 4), ["reply 0", "reply 1"]);
    transcript.scroll_by(-1);
    transcript.scroll_by(2);
    assert_eq!(
        shown(&mut transcript, &env, 4),
        ["reply 0", "reply 1", "reply 2"][..2]
    );
    transcript.scroll_to_end();
    assert_eq!(shown(&mut transcript, &env, 4), ["reply 8", "reply 9"]);
    transcript.scroll_to_start();
    assert_eq!(shown(&mut transcript, &env, 4), ["reply 0", "reply 1"]);
    transcript.scroll_page(1);
    assert_eq!(
        shown(&mut transcript, &env, 6),
        ["reply 2", "reply 3", "reply 4"]
    );
}

#[test]
fn short_content_starts_at_the_top_and_cannot_scroll() {
    let theme = Theme::markers();
    let env = env(&theme, 40);
    let mut transcript = notes(2);
    transcript.scroll_by(-3);
    let rows = ["", "   reply 0", "", "   reply 1"];
    assert_eq!(drawn(&mut transcript, &env, 20), rows);
    assert!(transcript.following());
    assert_eq!(drawn(&mut transcript, &env, 20), rows);
    assert!(Transcript::default().lay_out(&env, 5).is_empty());
}

#[test]
fn the_position_survives_content_that_shrinks() {
    let theme = Theme::markers();
    let wide = env(&theme, 200);
    let narrow = env(&theme, 20);
    let mut transcript = Transcript::default();
    transcript.push(Item::Reply("word ".repeat(200)));
    transcript.push(Item::Reply("word ".repeat(200)));
    transcript.lay_out(&narrow, 10);
    transcript.scroll_by(-60);
    let before = transcript.lay_out(&narrow, 10)[0];
    assert_eq!(before.entry, 0);
    let after = transcript.lay_out(&wide, 5);
    assert_eq!(after.len(), 5);
    assert!(after[0] <= before);
}

#[test]
fn streaming_appends_to_the_same_item_until_the_kind_changes() {
    let mut transcript = Transcript::default();
    transcript.think("a", false);
    transcript.think("b", false);
    transcript.reply("c");
    transcript.reply("d");
    transcript.end_message();
    transcript.reply("e");
    transcript.status("one");
    transcript.status("two");
    let texts: Vec<_> = transcript
        .items()
        .map(|item| match item {
            Item::Thinking(thought) => format!("think {}", thought.text),
            Item::Reply(text) => format!("reply {text}"),
            Item::Notice { text, .. } => text.clone(),
            Item::Work(_) => "work".into(),
            _ => unreachable!(),
        })
        .collect();
    let expected = ["work", "think ab", "reply cd", "reply e", "work", "two"];
    assert_eq!(texts, expected);
}

#[test]
fn a_running_command_keeps_only_recent_output() {
    let mut run = ShellRun::new("yes".into(), false);
    for _ in 0..40 {
        run.append(&"y\n".repeat(5_000));
    }
    assert!(run.output.len() <= 100 * 1024, "{}", run.output.len());
    assert!(run.output.starts_with("y\n"));
}
