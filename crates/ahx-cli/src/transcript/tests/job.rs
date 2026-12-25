//! 进到一条后台命令里：命令钉在最上面，输出一段接一段，最后写怎么结束的。

use super::*;
use crate::test_support::ended_job;
use ahx_host::jobs::{Ending, Past, Stopper};

fn command(text: &str) -> Command {
    Command {
        text: text.into(),
        started: Some("18:08:28".into()),
        limit: Some("15m".into()),
        file: Some("/tmp/ahx-bash-1.log".into()),
    }
}

fn page(output: &str) -> Transcript {
    let mut page = Transcript::of_command(command("make test"));
    page.print(output);
    page
}

fn numbered(lines: std::ops::RangeInclusive<usize>) -> String {
    lines.map(|line| format!("line {line}\n")).collect()
}

fn exit(ending: Ending, size: usize) -> Exit {
    let past = Past::from(&ended_job(ending, size));
    Exit::new(&past, Some("18:10:38".into()))
}

/// 输出里的各行，不含钉住的命令和窄栏。
fn output(page: &mut Transcript, width: usize) -> Vec<String> {
    let theme = Theme::markers();
    let rows = drawn(page, &env(&theme, width), 100_000);
    let rows = rows[page.head()..].iter();
    rows.map(|row| row.strip_prefix("   ").unwrap_or(row).to_owned())
        .collect()
}

#[test]
fn the_command_comes_first_and_its_end_last() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let mut page = page("");
    let facts = "▌    started 18:08:28 · stops after 15m · /tmp/ahx-bash-1.log";
    let head = ["▌  $ make test", facts, ""];
    assert_eq!(
        drawn(&mut page, &env, 40),
        [&head[..], &["   No output yet"]].concat()
    );

    page.print("one\n\n  two");
    let printed = ["   one", "", "     two"];
    assert_eq!(
        drawn(&mut page, &env, 40),
        [&head[..], &printed[..]].concat()
    );

    // 结束之后没有时限可言。
    page.conclude(exit(Ending::Exited(101), 3_500));
    let facts = "▌    started 18:08:28 · /tmp/ahx-bash-1.log";
    let end = ["", " ● Exit 101 after 2m 10s · 18:10:38 · 3.4KB"];
    let head = ["▌  $ make test", facts, ""];
    assert_eq!(
        drawn(&mut page, &env, 40),
        [&head[..], &printed[..], &end[..]].concat()
    );
    let bar = |at: usize| {
        let row = page.line(Position {
            entry: page.entries.len() - 1,
            row: at,
        });
        describe(row.unwrap())
    };
    assert_eq!(bar(1)[1], ("●".into(), "error".into()));
}

#[test]
fn every_ending_has_its_own_line() {
    let theme = Theme::markers();
    let line = |ending, size, width| {
        let mut page = page("");
        page.conclude(exit(ending, size));
        let rows = drawn(&mut page, &env(&theme, width), 40);
        // 没有输出时，命令下面直接是这一行。
        assert_eq!(rows.len(), page.head() + 1, "{rows:?}");
        rows.last().unwrap().clone()
    };
    for (ending, expected) in [
        (Ending::Exited(0), "Completed in 2m 10s · 18:10:38 · 2B"),
        (Ending::Exited(2), "Exit 2 after 2m 10s · 18:10:38 · 2B"),
        (
            Ending::TimedOut(130.0),
            "Timed out after 2m 10s · 18:10:38 · 2B",
        ),
        (
            Ending::Stopped(Stopper::Model),
            "Stopped after 2m 10s · 18:10:38 · 2B",
        ),
        (
            Ending::Flooded,
            "Stopped after 2m 10s · too much output · 18:10:38 · 2B",
        ),
        (
            Ending::Failed("no such\nprocess".into()),
            "Failed after 2m 10s: no such process · 18:10:38 · 2B",
        ),
    ] {
        assert_eq!(line(ending, 2, 80), format!(" ● {expected}"));
    }
    // 没有等到结果的，什么时候停的、有多少输出都不知道。
    let mut lost = page("");
    let past = Past {
        took: None,
        size: None,
        ..Past::from(&ended_job(Ending::Stopped(Stopper::Leaving), 0))
    };
    lost.conclude(Exit::new(&past, None));
    let rows = drawn(&mut lost, &env(&theme, 80), 40);
    assert_eq!(rows.last().unwrap(), " ● Stopped with ahx");

    let quiet = line(Ending::Exited(0), 0, 80);
    assert!(quiet.ends_with(" · 18:10:38 · no output"), "{quiet}");
    // 放不下时从后往前去掉。
    let narrow = line(Ending::Exited(0), 2, 36);
    assert_eq!(narrow, " ● Completed in 2m 10s · 18:10:38");
}

/// 早先的会话里没有记几点启动的，也可能不知道文件在哪里。
#[test]
fn unknown_facts_are_left_out() {
    let theme = Theme::markers();
    for (file, facts) in [(Some("/tmp/a.log"), &["▌    /tmp/a.log"][..]), (None, &[])] {
        let mut page = Transcript::of_command(Command {
            started: None,
            limit: None,
            file: file.map(str::to_owned),
            ..command("make test")
        });
        page.print("ok");
        let expected = [&["▌  $ make test"], facts, &["", "   ok"]].concat();
        assert_eq!(drawn(&mut page, &env(&theme, 80), 40), expected);
    }
}

/// 窄的时候从整件事的开头换行，路径不断开。
#[test]
fn facts_break_between_one_another() {
    let theme = Theme::markers();
    let rows = drawn(&mut page("ok\n"), &env(&theme, 44), 40);
    assert_eq!(
        rows,
        [
            "▌  $ make test",
            "▌    started 18:08:28 · stops after 15m",
            "▌    /tmp/ahx-bash-1.log",
            "",
            "   ok"
        ]
    );
}

#[test]
fn output_reads_as_a_terminal_would_leave_it() {
    let show = |pieces: &[&str]| {
        let mut page = page("");
        pieces.iter().for_each(|piece| page.print(piece));
        output(&mut page, 80)
    };
    for (pieces, expected) in [
        // 一行分几次写完。
        (&["a", "b\nc", "\n"][..], &["ab", "c"][..]),
        // 进度条只留最后写的，`\r\n` 只是换行。
        (&["10%\r20%\r", "30%"], &["30%"]),
        (&["one\n10%\r", "20%\ntwo"], &["one", "20%", "two"]),
        (&["10%\r20%\r", "\ndone\r\n"], &["20%", "done"]),
        (&["left\r", "\n\r\nright"], &["left", "", "right"]),
        (&["\r\r\n"], &[""]),
        // 颜色和制表符。
        (&["\u{1b}[3", "1mred\u{1b}[0m\ta"], &["red   a"]),
        (&["\n\n x \n"], &["", "", " x"]),
    ] {
        assert_eq!(show(pieces), expected, "{pieces:?}");
    }
}

/// 和终端一样写满一行就折，词从中间断开，空格一个不少。
#[test]
fn long_lines_break_where_the_window_ends() {
    let mut page = page("test a::very_long_name ... ok\n50% [###       ]\n汉字汉字汉字汉字汉字\n");
    assert_eq!(
        output(&mut page, 20),
        [
            "test a::very_lon",
            "g_name ... ok",
            "50% [###       ]",
            "汉字汉字汉字汉字",
            "汉字"
        ]
    );
}

/// 折开的各行接回去就是原来的一行，从哪里断开、断开处有几个空格都一样。
#[test]
fn folded_rows_join_back_into_the_line() {
    let theme = Theme::markers();
    let long = "x".repeat(50);
    for text in [
        "cargo test --workspace   --locked -- --nocapture",
        "   leading and     wide          gaps",
        "汉字　汉字 　abc 汉字abc　 end",
        "👩‍👩‍👧 family e\u{301}e\u{301}e\u{301} ends",
        &long,
    ] {
        for width in 10..60 {
            let mut page = Transcript::of_command(command(text));
            page.print(text);
            page.click(Target::More(0), false, false);
            page.lay_out(&env(&theme, width), 1000);
            let joined = |entry: usize| {
                let mut line = String::new();
                for row in 0.. {
                    let at = Position { entry, row };
                    let gap = match page.continues(at) {
                        Some(gap) => gap,
                        None if row == 0 => "",
                        None => break,
                    };
                    let shown = page.line(at).unwrap().to_string();
                    let shown = shown.chars().skip(page.text_start(at)).collect::<String>();
                    line = format!("{}{gap}{shown}", line.trim_end());
                }
                line.trim_end().to_owned()
            };
            assert_eq!([joined(0), joined(1)], [text, text], "{width}");
        }
    }
}

/// 分段放看不出来；新的输出只重排最后一段。
#[test]
fn long_output_is_seamless_and_only_its_end_is_laid_out_again() {
    let mut page = page("");
    for start in (1..=2_000).step_by(37) {
        page.print(&numbered(start..=(start + 36).min(2_000)));
    }
    let lines: Vec<String> = numbered(1..=2_000).lines().map(str::to_owned).collect();
    assert_eq!(output(&mut page, 80), lines);
    assert!(page.entries.len() > 10, "{}", page.entries.len());

    let laid_out = |page: &Transcript| {
        let entries = page.entries.iter().skip(1);
        let ready = entries.map(|entry| entry.rendered.is_some());
        ready.collect::<Vec<_>>()
    };
    page.print("one more\n");
    let ready = laid_out(&page);
    let before_last = ready.len() - 2;
    assert!(ready[..before_last].iter().all(|ready| *ready), "{ready:?}");
    assert_eq!(output(&mut page, 80).len(), 2_001);

    // 从头打开时只排看得到的。
    let mut fresh = self::page(&numbered(1..=2_000));
    let theme = Theme::markers();
    assert_eq!(
        shown(&mut fresh, &env(&theme, 80), 8)[2..],
        lines[lines.len() - 5..]
    );
    let ready = laid_out(&fresh);
    assert!(ready.iter().filter(|ready| **ready).count() <= 2);
    // 没排过的按估计的行数算，滑块拖到一半看到的就是中间。
    let height = 23;
    drawn(&mut fresh, &env(&theme, 80), height);
    let thumb = fresh.thumb(80).unwrap();
    assert_eq!(thumb, 18..20);
    fresh.drag_thumb(9, 80);
    let rows = drawn(&mut fresh, &env(&theme, 80), height);
    assert!(rows.contains(&"   line 1000".into()), "{rows:?}");
}

/// 一直不换行的输出也要分段，不然每来一点都要重排整行；一个字不会被断开。
#[test]
fn a_line_without_an_end_is_split() {
    let text = "汉字no-space".repeat(9_000);
    let mut page = page("start\n");
    let words: Vec<char> = text.chars().collect();
    for piece in words.chunks(4_099) {
        page.print(&String::from_iter(piece));
    }
    page.print("\nend\n");
    // 命令一项，十二万多字节的输出至少分成四段。
    assert!(page.entries.len() >= 5, "{}", page.entries.len());
    let rows = output(&mut page, 80);
    assert_eq!((&*rows[0], &*rows[rows.len() - 1]), ("start", "end"));
    assert!(rows[1..rows.len() - 1].concat() == text, "少了或者乱了");
}

/// 去掉前面的，写明一共省略了多少；末尾的一行不少。
#[test]
fn what_is_dropped_is_counted() {
    let text = numbered(1..=20_000);
    let mut page = page(&text);
    assert_eq!(page.output_size(), text.len());
    page.trim_output(50_000);
    let kept = page.output_size();
    assert!((50_000..70_000).contains(&kept), "{kept}");
    let rows = output(&mut page, 80);
    let earlier = |bytes: usize| format!("… {} of earlier output", ahx_host::format_size(bytes));
    assert_eq!(rows[0], earlier(text.len() - kept));
    let expected: Vec<&str> = text[text.len() - kept..].lines().collect();
    assert_eq!(rows[1..], expected);

    // 又去掉一次，加在一起算。
    page.trim_output(1);
    let rest = page.output_size();
    assert_eq!(output(&mut page, 80)[0], earlier(text.len() - rest));

    // 中间有一截没有读过，前面的都去掉。
    page.skip_output(1_000_000);
    page.print("after\n");
    let rows = output(&mut page, 80);
    assert_eq!(rows, [earlier(text.len() + 1_000_000), "after".into()]);

    // 一打开就跳过了前面的。
    let mut late = self::page("");
    late.skip_output(2_048);
    assert_eq!(output(&mut late, 80), ["… 2.0KB of earlier output"]);
    late.print("x\n");
    assert_eq!(output(&mut late, 80), ["… 2.0KB of earlier output", "x"]);
}

// ---- 钉住的命令 ----

#[test]
fn the_command_stays_while_its_output_scrolls() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let mut page = page(&numbered(1..=50));
    let head = ["$ make test", "started"];
    let view = |page: &mut Transcript| {
        let rows = drawn(page, &env, 10);
        assert_eq!(rows.len(), 10);
        assert!(rows[0].ends_with(head[0]) && rows[1].contains(head[1]));
        assert_eq!((rows[2].as_str(), page.head()), ("", 3));
        let line = |row: &String| row.trim().to_owned();
        (line(&rows[3]), line(&rows[9]))
    };
    let pair = |first: usize, last: usize| (format!("line {first}"), format!("line {last}"));
    assert_eq!(view(&mut page), pair(44, 50));
    // 滑块按下面滚动的七行算。
    assert_eq!(page.thumb(80), Some(5..7));

    page.scroll_by(-4);
    assert_eq!(view(&mut page), pair(40, 46));
    page.print("line 51\n");
    assert_eq!(view(&mut page), pair(40, 46));
    assert!(!page.following());
    page.scroll_page(-1);
    assert_eq!(view(&mut page), pair(35, 41));
    page.scroll_to_start();
    assert_eq!(view(&mut page), pair(1, 7));
    assert_eq!(page.thumb(80).unwrap().start, 0);
    page.drag_thumb(5, 80);
    assert_eq!(view(&mut page), pair(45, 51));
    assert!(page.following());
}

/// 命令最多占一半，窗口再小也看得到输出。
#[test]
fn a_small_window_leaves_room_for_the_output() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    for height in 1..12 {
        let mut page = page(&numbered(1..=50));
        let rows = drawn(&mut page, &env, height);
        assert_eq!((rows.len(), page.head()), (height, 3.min(height / 2)));
        assert_eq!(rows.last().unwrap(), "   line 50");
        page.scroll_to_start();
        let first = drawn(&mut page, &env, height)[page.head()].clone();
        // 一行都钉不住时，它和输出一起滚动。
        let expected = if height > 1 {
            "   line 1"
        } else {
            "▌  $ make test"
        };
        assert_eq!(first, expected);
    }
}

/// 太长的命令先列出三行；点开之后从头看，再点一下回到原来看的地方。
#[test]
fn a_long_command_opens_in_place() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let script: String = (1..=9).map(|line| format!("step {line}\n")).collect();
    let mut page = Transcript::of_command(command(&script));
    page.print(&numbered(1..=50));
    let folded = drawn(&mut page, &env, 16);
    let expected = [
        "▌  $ step 1",
        "▌    step 2",
        "▌    step 3",
        "▌    … 6 more lines",
        "▌    started 18:08:28 · stops after 15m · /tmp/ahx-bash-1.log",
        "",
        "   line 41",
    ];
    assert_eq!(folded[..7], expected);

    let at = |row| Position { entry: 0, row };
    assert_eq!(page.target(at(0)), Some((Target::Title(0), 1..12)));
    assert_eq!(page.target(at(1)), None);
    assert_eq!(page.target(at(3)), Some((Target::More(0), 4..20)));
    // 选字从命令算起，不带 `$`。
    assert_eq!((page.text_start(at(0)), page.text_start(at(4))), (5, 5));

    for (scrolled, target) in [(0, Target::More(0)), (-7, Target::Title(0))] {
        page.scroll_by(scrolled);
        let before = drawn(&mut page, &env, 16);
        page.click(target, false, false);
        let open = drawn(&mut page, &env, 16);
        assert_eq!((open[0].as_str(), page.head()), ("▌  $ step 1", 0));
        assert_eq!(
            open[8..12],
            ["▌    step 9", open[9].as_str(), "", "   line 1"]
        );
        assert_eq!(page.target(at(1)), None, "展开的内容点了没有反应");
        page.click(Target::Title(0), false, false);
        assert_eq!(drawn(&mut page, &env, 16), before);
    }
    assert!(!page.following());
}

/// 只多出一行时直接写出来，不必点。
#[test]
fn a_command_that_almost_fits_is_written_out() {
    let theme = Theme::markers();
    let env = env(&theme, 80);
    let mut page = Transcript::of_command(command("\na\nb\nc\nd\n"));
    let rows = drawn(&mut page, &env, 40);
    assert_eq!(rows[..4], ["▌  $ a", "▌    b", "▌    c", "▌    d"]);
    assert_eq!(page.target(Position { entry: 0, row: 0 }), None);
    // 窄的时候点开过，拉宽之后放得下了，又钉回去。
    let mut page = Transcript::of_command(command(&"word ".repeat(40)));
    let narrow = Env { width: 30, ..env };
    assert!(drawn(&mut page, &narrow, 40)[3].ends_with("… 5 more lines"));
    page.click(Target::More(0), false, false);
    drawn(&mut page, &narrow, 40);
    assert_eq!(page.head(), 0);
    let wide = Env { width: 120, ..env };
    drawn(&mut page, &wide, 40);
    assert_eq!(page.head(), 4);
}
