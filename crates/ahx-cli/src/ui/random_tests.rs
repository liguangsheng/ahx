//! 随机操作：任意按键、鼠标、粘贴、内容和窗口尺寸都不应让界面崩溃。
//! 平时只跑几组，改动大时可以多跑：`AHX_RANDOM_SEEDS=200 cargo test random_input`。

use super::draw;
use crate::{
    app::{App, AskDialog, Dialog},
    test_support::{self, assistant, reply, thought, tool_result, user},
    transcript::Item,
};
use ahx_host::{AgentEvent, Message, Question, QuestionOption, StopReason};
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

/// 收到模型或工具的下一段内容。
fn arrive(random: &mut Random, app: &mut App, serial: usize) {
    let id = format!("call-{}", serial / 3);
    let event = match random.below(9) {
        0 => AgentEvent::TextDelta(text(random, 6)),
        1 => AgentEvent::ThinkingDelta(text(random, 6)),
        2 => added(user(&text(random, 20))),
        3 => added(reply(&text(random, 30))),
        4 => call(random, id),
        5 => {
            let failed = random.below(3) == 0;
            AgentEvent::ToolCallFinished {
                message: tool_result(&id, "read", &text(random, 40), failed),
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
            4..=5 => {
                let event = mouse(&mut random, width, height);
                app.handle_event(event).await;
            }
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
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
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
