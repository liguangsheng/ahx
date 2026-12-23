//! 随机操作：任意按键、鼠标、粘贴、内容和窗口尺寸都不应让界面崩溃。
//! 平时只跑几组，改动大时可以多跑：`AHX_RANDOM_SEEDS=200 cargo test random_input`。

use super::draw;
use crate::{
    app::{App, AskDialog, Dialog},
    test_support::{self, assistant, reply, thought, tool_result, user},
    transcript::{Item, Target},
};
use ahx_host::{AgentEvent, CustomMessage, Message, Question, QuestionOption, StopReason};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

/// 线性同余，种子相同则序列相同，失败可以重现。
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % limit
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

const PIECES: [&str; 26] = [
    "a",
    "word ",
    "汉字",
    "，",
    "\n",
    "\n\n",
    "\t",
    "👩‍👩‍👧",
    "e\u{301}",
    "\u{1b}[31m",
    "\u{7}",
    "`code`",
    "**粗**",
    "```rust\nfn f() {}\n```\n",
    "| a | 表 |\n| - | - |\n| 1 | 长长长长 |\n",
    "- 项\n  1. 子\n",
    "> 引用\n",
    "# 标题\n",
    "https://a.b/c?d=e",
    "[链](u)",
    "/model ",
    "@src/",
    "!ls ",
    "[paste #1 +3 lines]",
    "x\u{200b}y",
    "ﬁ",
];

fn text(random: &mut Random, most: usize) -> String {
    (0..random.below(most + 1))
        .map(|_| random.pick(&PIECES))
        .collect()
}

fn key(random: &mut Random) -> Event {
    use KeyCode::{
        BackTab, Backspace, Char, Delete, Down, End, Enter, Esc, Home, Left, PageDown, PageUp,
        Right, Tab, Up,
    };
    let plain = [
        Backspace,
        Delete,
        Down,
        End,
        Enter,
        Esc,
        Home,
        Left,
        PageDown,
        PageUp,
        Right,
        Tab,
        Up,
        BackTab,
        Char('字'),
        Char('/'),
        Char('@'),
        Char('!'),
        Char('a'),
        Char(' '),
        Char('👍'),
        Char('n'),
        Char('1'),
        Char('3'),
    ];
    let control = [
        Char('a'),
        Char('e'),
        Char('w'),
        Char('u'),
        Char('k'),
        Char('y'),
        Char('-'),
        Char('o'),
        Char('t'),
        Char('l'),
        Char('p'),
        Char('n'),
        Char('j'),
        Char('v'),
        Char('x'),
        Char('g'),
        Char(']'),
        Left,
        Right,
        Up,
        Down,
        Home,
        End,
    ];
    let (code, modifiers) = match random.below(6) {
        0 => (random.pick(&control), KeyModifiers::CONTROL),
        1 => (random.pick(&plain), KeyModifiers::ALT),
        2 => (random.pick(&plain), KeyModifiers::SHIFT),
        _ => (random.pick(&plain), KeyModifiers::NONE),
    };
    Event::Key(KeyEvent::new(code, modifiers))
}

fn mouse(random: &mut Random, width: u16, height: u16) -> Event {
    let kind = random.pick(&[
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::ScrollUp,
        MouseEventKind::ScrollDown,
        MouseEventKind::Moved,
    ]);
    Event::Mouse(MouseEvent {
        kind,
        // 有时落在窗口外，例如刚缩小过。
        column: random.below(usize::from(width) + 3) as u16,
        row: random.below(usize::from(height) + 3) as u16,
        modifiers: KeyModifiers::NONE,
    })
}

/// 在同一处按下再松开，展开或收起点到的那一项，画面停在原处；点之前没有亮着的，点了行数不能变。
async fn click(random: &mut Random, app: &mut App, width: u16, height: u16) {
    // 上次画完之后可能按过 Esc。
    paint(app, width, height);
    // 随便点很难点中标题，一半的时候直接挑一处能点的。
    let places = app.visible.iter().enumerate().filter_map(|(row, at)| {
        let (_, mut columns) = app.transcript.target(*at)?;
        Some((columns.next()?, row))
    });
    let places: Vec<(usize, usize)> = places.collect();
    let (column, row) = if places.is_empty() || random.below(2) == 0 {
        (random.below(width.into()), random.below(height.into()))
    } else {
        let (column, row) = random.pick(&places);
        let chat = app.regions.chat;
        (column + usize::from(chat.x), row + usize::from(chat.y))
    };
    let before = app.visible.clone();
    let mut lit = None;
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column: column as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        }))
        .await;
        if kind == MouseEventKind::Moved {
            lit = app.hovered();
        }
    }
    let point = (column as u16, row as u16).into();
    let regions = &app.regions;
    let elsewhere = [regions.jump, regions.scrollbar, regions.menu];
    if !regions.chat.contains(point) || elsewhere.iter().any(|area| area.contains(point)) {
        return;
    }
    paint(app, width, height);
    match lit {
        None => assert_eq!(app.visible, before, "没亮的地方点了有反应：{point}"),
        // 最上面一行就在点的那一项里时，它自己可能变短。
        Some(Target::Title(entry) | Target::More(entry)) if before[0].entry == entry => {}
        Some(target) => assert_eq!(app.visible[0], before[0], "点了 {target:?} 之后画面动了"),
    }
}

fn paint(app: &mut App, width: u16, height: u16) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
}

/// 收到模型或工具的下一段内容。
fn arrive(random: &mut Random, app: &mut App, serial: usize) {
    let id = format!("call-{}", serial / 3);
    let event = match random.below(11) {
        0 => AgentEvent::TextDelta(text(random, 6)),
        1 => AgentEvent::ThinkingDelta(text(random, 6)),
        2 => added(user(&text(random, 20))),
        3 => added(reply(&text(random, 30))),
        4 => call(random, id),
        5 => {
            let failed = random.below(3) == 0;
            let mut message = tool_result(&id, "read", &text(random, 40), failed);
            if let Message::ToolResult(result) = &mut message
                && random.below(2) == 0
            {
                result.details = Some(match random.below(2) {
                    0 => json!({ "diff": diff(random) }),
                    _ => delegated(random),
                });
            }
            AgentEvent::ToolCallFinished {
                message,
                call_id: id,
                duration_ms: 1,
                cancelled: false,
            }
        }
        6 => {
            let content = vec![thought(&text(random, 9))];
            added(Message::Assistant(assistant(content, StopReason::Aborted)))
        }
        7 => {
            app.transcript.push(Item::warning(text(random, 9)));
            return;
        }
        8 => AgentEvent::EntryAppended {
            entry: test_support::entry("end", None, turn_end(random)),
        },
        9 => added(Message::Custom(CustomMessage {
            custom_type: random.pick(&["agent", "job"]).into(),
            content: text(random, 30),
            display: random.below(4) > 0,
            details: (random.below(5) > 0).then(|| delegated(random)),
        })),
        _ => {
            if app.dialog.is_none() {
                let asked = questions(random);
                app.dialog = Some(Dialog::Ask(Box::new(AskDialog::new(0, &asked))));
            }
            return;
        }
    };
    app.apply_event(event);
}

/// 子代理的情况。
fn delegated(random: &mut Random) -> serde_json::Value {
    let states = [
        "queued",
        "running",
        "background",
        "finished",
        "partial",
        "failed",
        "stopped",
        "?",
    ];
    json!({
        "agent": "3fa9c1d2",
        "role": text(random, 1),
        "label": text(random, 5),
        "model": random.pick(&[None, Some("opus")]),
        "state": random.pick(&states),
        "tools": random.below(30),
        "tokens": random.below(300_000),
        "tookMs": random.below(200_000),
        "doing": text(random, 5),
    })
}

/// 改动的内容；有时不成样子。
fn diff(random: &mut Random) -> String {
    let line = |random: &mut Random| match random.below(5) {
        0 => "   ...".to_owned(),
        1 => text(random, 6),
        _ => format!("{}12 {}", random.pick(&["+", "-", " "]), text(random, 9)),
    };
    let lines: Vec<String> = (0..random.below(20)).map(|_| line(random)).collect();
    lines.join("\n")
}

/// 一轮结束，最后几步可能并成一行。
fn turn_end(random: &mut Random) -> ahx_core::EntryPayload {
    ahx_core::EntryPayload::TurnStatus {
        outcome: random.pick(&["Done", "Done", "Cancelled", "Failed"]).into(),
        ended_at: random.pick(&["2026-06-01 12:00:00 +00:00", "", "?"]).into(),
        duration_ms: random.below(100_000) as u64,
        total_tokens: random.below(9_000) as u64,
        rounds: random.below(5),
    }
}

fn questions(random: &mut Random) -> Vec<Question> {
    (0..=random.below(4))
        .map(|_| {
            let previewed = random.below(2) == 0;
            let options = (0..random.below(6))
                .map(|_| QuestionOption {
                    label: text(random, 4),
                    description: text(random, 12),
                    preview: (previewed && random.below(3) > 0).then(|| text(random, 40)),
                })
                .collect();
            Question {
                header: text(random, 3),
                text: text(random, 20),
                options,
                multiple: random.below(3) == 0,
            }
        })
        .collect()
}

fn added(message: Message) -> AgentEvent {
    AgentEvent::MessageAdded { message }
}

fn call(random: &mut Random, call_id: String) -> AgentEvent {
    let tools = [
        "read",
        "bash",
        "edit",
        "write",
        "grep",
        "todo",
        "ask_user_question",
        "agent",
        "agent_send",
        "agent_stop",
        "other",
    ];
    AgentEvent::ToolCallStarted {
        call_id,
        name: random.pick(&tools).into(),
        arguments: json!({
            "path": text(random, 3),
            "command": text(random, 4),
            "content": text(random, 20),
            "pattern": text(random, 2),
            "edits": [{"oldText": text(random, 4), "newText": text(random, 4)}],
            "action": "set",
            "description": text(random, 5),
            "prompt": text(random, 12),
            "message": text(random, 9),
            "agent": "3fa9c1d2",
            "questions": [{"header": text(random, 2), "question": text(random, 9)}, text(random, 2)],
        }),
    }
}

async fn play(seed: u64, steps: usize) {
    let mut random = Random(seed);
    let mut app = test_support::app();
    app.catalog = test_support::catalog().await;
    let (mut width, mut height) = (80, 24);
    for step in 0..steps {
        match random.below(10) {
            0 => (width, height) = (1 + random.below(130) as u16, 1 + random.below(50) as u16),
            1..=3 => arrive(&mut random, &mut app, step),
            4 => {
                let event = mouse(&mut random, width, height);
                app.handle_event(event).await;
            }
            5 => click(&mut random, &mut app, width, height).await,
            6 => {
                let pasted = text(&mut random, 15);
                app.handle_event(Event::Paste(pasted)).await;
            }
            _ => {
                let event = key(&mut random);
                app.handle_event(event).await;
            }
        }
        app.detour = None;
        app.tick();
        paint(&mut app, width, height);
        assert!(app.visible.is_sorted_by(|a, b| a < b), "行的顺序乱了");
        assert!(app.visible.len() <= usize::from(app.regions.chat.height));
        // 真的发出去的请求永远不会有回复，中断掉再继续。
        if app.busy && random.below(4) == 0 {
            app.handle_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)))
                .await;
        }
    }
    app.shutdown().await;
}

#[tokio::test]
async fn random_input_never_panics() {
    let seeds: u64 = std::env::var("AHX_RANDOM_SEEDS").map_or(3, |value| value.parse().unwrap());
    let from: u64 = std::env::var("AHX_RANDOM_FROM").map_or(0, |value| value.parse().unwrap());
    for seed in from..from + seeds {
        println!("种子 {seed}");
        play(seed, 400).await;
    }
}
