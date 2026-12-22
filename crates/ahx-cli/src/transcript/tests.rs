use super::*;
use crate::test_support::{Run, describe, fixture_lines};
use serde_json::Value;
use std::time::Duration;

fn blocks() -> Value {
    serde_json::from_str(include_str!("../../tests/fixtures/pi_blocks.json")).unwrap()
}

fn env<'a>(theme: &'a Theme, width: usize) -> Env<'a> {
    Env {
        theme,
        width,
        expanded: false,
        hide_thinking: false,
        workspace: Path::new("/work/project"),
        home: Some(Path::new("/home/me")),
        spinner: "⠋",
        frame: 0,
    }
}

/// 把几项排好，写成对照样本的形式。
fn draw(items: Vec<Item>, env: &Env<'_>) -> Vec<Vec<Run>> {
    let mut transcript = Transcript::default();
    for item in items {
        transcript.push(item);
    }
    transcript
        .lay_out(env, 1000)
        .into_iter()
        .map(|at| describe(&filled(transcript.line(at).unwrap(), env.width)))
        .collect()
}

/// 屏幕上底色会铺满整行，这里补成空格才能和 Pi 的输出比。
fn filled(line: &Line<'static>, width: usize) -> Line<'static> {
    let mut line = line.clone();
    if line.style.bg.is_some() {
        let missing = width - crate::text::line_width(&line);
        line.push_span(" ".repeat(missing));
    }
    line
}

#[track_caller]
fn assert_same(ours: &[Vec<Run>], theirs: &Value, what: &str) {
    let theirs = fixture_lines(theirs);
    for row in 0..ours.len().max(theirs.len()) {
        assert_eq!(ours.get(row), theirs.get(row), "{what}, row {row}");
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

#[test]
fn tool_blocks_match_pi() {
    let fixture = blocks();
    let theme = Theme::markers();
    let width = usize::try_from(fixture["width"].as_u64().unwrap()).unwrap();
    for case in fixture["tools"].as_array().unwrap() {
        let call = ToolCall {
            id: "id".into(),
            name: text(&case["name"]),
            arguments: case["args"].clone(),
            status: match (&case["text"], &case["isError"]) {
                (Value::Null, _) => ToolStatus::Running,
                (_, Value::Bool(true)) => ToolStatus::Failed,
                _ => ToolStatus::Done,
            },
            output: case["text"].as_str().map(|text| ToolOutput {
                text: text.to_owned(),
                details: case["details"].clone(),
            }),
            started: None,
            took: case["durationMs"].as_u64().map(Duration::from_millis),
        };
        let env = Env {
            expanded: case["expanded"] == true,
            ..env(&theme, width)
        };
        let ours = draw(vec![Item::Tool(Box::new(call))], &env);
        let what = format!("{} {}", case["name"], case["args"]);
        assert_same(&ours, &case["lines"], &what);
    }
}

/// 样本由 `scripts/pi_ask_fixtures.mjs` 驱动参考扩展生成。
#[test]
fn questions_and_answers_match_the_extension() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/fixtures/pi_ask.json")).unwrap();
    let theme = Theme::markers();
    for case in fixture["receipts"].as_array().unwrap() {
        let output = case["text"].as_str().map(|text| ToolOutput {
            text: text.to_owned(),
            details: case["details"].clone(),
        });
        let call = ToolCall {
            id: "id".into(),
            name: "ask_user_question".into(),
            arguments: case["args"].clone(),
            status: if output.is_some() {
                ToolStatus::Done
            } else {
                ToolStatus::Running
            },
            output,
            started: None,
            took: None,
        };
        let width = usize::try_from(case["width"].as_u64().unwrap()).unwrap();
        let env = Env {
            expanded: case["expanded"] == true,
            ..env(&theme, width)
        };
        let ours = draw(vec![Item::Tool(Box::new(call))], &env);
        let what = format!("{width} 列 {}", case["args"]);
        assert_same(&ours, &case["lines"], &what);
    }
}

/// 计划显示在输入框上方，对话流里只留下制定计划和出错。
#[test]
fn plan_is_recorded_when_set_or_failed() {
    let theme = Theme::markers();
    let record = |action: &str, failed: bool, expanded: bool| {
        let tasks = serde_json::json!([{ "name": "Write state" }, { "name": "Write tool" }]);
        let mut call = ToolCall {
            id: "id".into(),
            name: "todo".into(),
            arguments: serde_json::json!({
                "action": action,
                "phases": [{ "name": "Build", "tasks": tasks }]
            }),
            status: ToolStatus::Done,
            output: Some(ToolOutput::default()),
            started: None,
            took: None,
        };
        if failed {
            call.fail("Unknown task");
        }
        let env = Env {
            expanded,
            ..env(&theme, 40)
        };
        let mut transcript = Transcript::default();
        transcript.push(Item::Tool(Box::new(call)));
        shown(&mut transcript, &env, 40)
    };
    assert_eq!(
        record("set", false, false),
        ["todo set", "1 phase · 2 tasks"]
    );
    assert_eq!(
        record("set", false, true),
        ["todo set", "1. Build", "○ Write state", "○ Write tool"]
    );
    assert_eq!(
        record("transition", true, false),
        ["todo transition", "Unknown task"]
    );
    assert!(record("transition", false, false).is_empty());
}

#[test]
fn shell_blocks_match_pi() {
    let fixture = blocks();
    let theme = Theme::markers();
    for case in fixture["shells"].as_array().unwrap() {
        let run = ShellRun {
            output: text(&case["output"]),
            status: if case["cancelled"] == true {
                ShellStatus::Cancelled
            } else {
                let code = case["code"].as_i64().unwrap_or(0);
                ShellStatus::Finished(i32::try_from(code).ok())
            },
            truncated: (case["truncated"] == true)
                .then(|| format!("Output truncated. Full output: {}", text(&case["path"]))),
            ..ShellRun::new(text(&case["command"]), case["excluded"] == true)
        };
        let env = Env {
            expanded: case["expanded"] == true,
            ..env(&theme, 64)
        };
        let ours = draw(vec![Item::Shell(run)], &env);
        assert_same(&ours, &case["lines"], &text(&case["command"]));
    }
}

#[test]
fn messages_match_pi() {
    let fixture = blocks();
    let theme = Theme::markers();
    let plain = env(&theme, 64);
    let expanded = Env {
        expanded: true,
        ..plain
    };
    let check = |name: &str, items: Vec<Item>, env: &Env<'_>| {
        let mut ours = draw(items, env);
        // 这几种块在 Pi 里由调用方加前面的空行。
        if !fixture_lines(&fixture["messages"][name])[0].is_empty() {
            ours.remove(0);
        }
        assert_same(&ours, &fixture["messages"][name], name);
    };
    let reply = |text: &str| Item::Reply(text.into());
    let think = |text: &str| Item::Thinking(text.into());
    let compaction = |tokens| Item::Compaction {
        summary: "## 目标\n\n做完。".into(),
        tokens,
    };

    let user = "改一下 `config.rs`\n\n- 第一条\n3) 第三条 \\*原样\\*";
    check("user", vec![Item::User(user.into())], &plain);
    check(
        "reply",
        vec![
            think("先看 `config.rs`。\n\n再改。"),
            reply("\n改好了。\n\n```sh\nmake\n```\n"),
        ],
        &plain,
    );
    let hidden = Env {
        hide_thinking: true,
        ..plain
    };
    check(
        "hidden_thinking",
        vec![think("先看。\n\n再改。"), reply("好")],
        &hidden,
    );
    let aborted = Item::failure("Operation aborted");
    check("aborted", vec![reply("说到一半"), aborted], &plain);
    check("failed", vec![Item::error("429 Too Many Requests")], &plain);
    let truncated = Item::failure("Response was truncated before completion.");
    check("truncated", vec![reply("很长"), truncated], &plain);
    let plugin = Item::Plugin {
        label: "todo".into(),
        text: "**提醒** 一件事".into(),
    };
    check("custom", vec![plugin], &plain);
    check("compaction", vec![compaction(1_234_567)], &plain);
    check("compaction_expanded", vec![compaction(950)], &expanded);
    check(
        "compacted",
        vec![Item::Compacted { tokens: 45_678 }],
        &plain,
    );
}

// ---- 视口 ----

fn notes(count: usize) -> Transcript {
    let mut transcript = Transcript::default();
    for index in 0..count {
        transcript.push(Item::Reply(format!("reply {index}")));
    }
    transcript
}

/// 视口里的文字，空行去掉。
fn shown(transcript: &mut Transcript, env: &Env<'_>, height: usize) -> Vec<String> {
    let rows = transcript.lay_out(env, height);
    rows.into_iter()
        .map(|at| transcript.line(at).unwrap().to_string().trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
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
    assert_eq!(transcript.lay_out(&env, 20).len(), 4);
    assert!(transcript.following());
    assert_eq!(transcript.lay_out(&env, 20)[0], Position::default());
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
    transcript.think("a");
    transcript.think("b");
    transcript.reply("c");
    transcript.reply("d");
    transcript.end_message();
    transcript.reply("e");
    transcript.status("one");
    transcript.status("two");
    let texts: Vec<_> = transcript
        .items()
        .map(|item| match item {
            Item::Thinking(text) => format!("think {text}"),
            Item::Reply(text) => format!("reply {text}"),
            Item::Notice { text, .. } => text.clone(),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(texts, ["think ab", "reply cd", "reply e", "two"]);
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
