//! 随机操作：任意按键、鼠标、粘贴、内容和窗口尺寸都不应让界面崩溃，进进出出子代理和命令时也一样。
//! 平时只跑几组，改动大时可以多跑：`AHX_RANDOM_SEEDS=200 cargo test random_input`。

use super::draw;
use crate::{
    app::{App, AskDialog, Dialog, GoalLine, JobView, Member, MemberKind, MemberState, Spot},
    test_support::{self, assistant, ended_job, reply, thought, tool_result, user},
    transcript::{Command, Exit, Item, Target, Transcript},
};
use ahx_host::{
    AgentEvent, ContextUsage, CustomMessage, Message, Moment, StopReason, ThinkingLevel, Watch,
    jobs::{Ending, Past, Stopper},
    view::question::{Question, QuestionOption},
};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use std::time::Instant;
use tokio::sync::mpsc::UnboundedSender;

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
    // 先在窗口外点一下：和上次点的是同一处时，不会算成连点。
    for kind in [MouseEventKind::Down, MouseEventKind::Up] {
        press(app, kind(MouseButton::Left), width, height).await;
    }
    // 上次画完之后可能按过 Esc。
    paint(app, width, height);
    // 随便点很难点中标题，一半的时候直接挑一处能点的。
    let chat = app.regions.chat;
    let places = app.visible.iter().enumerate().filter_map(|(row, at)| {
        let (_, mut columns) = app.page().target(*at)?;
        Some((
            columns.next()? + usize::from(chat.x),
            row + usize::from(chat.y),
        ))
    });
    let spots = app.spots.iter();
    let spots = spots.map(|(place, _)| (usize::from(place.x), usize::from(place.y)));
    let places: Vec<(usize, usize)> = places.chain(spots).collect();
    let (column, row) = if places.is_empty() || random.below(2) == 0 {
        (random.below(width.into()), random.below(height.into()))
    } else {
        random.pick(&places)
    };
    let visited = |app: &App| app.inside().map(str::to_owned);
    let inside = visited(app);
    let before = app.visible.clone();
    let mut lit = None;
    let mut spot = None;
    // 按下之前各部分的位置。
    let mut regions = app.regions;
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        press(app, kind, column as u16, row as u16).await;
        if kind == MouseEventKind::Moved {
            lit = app.hovered();
            paint(app, width, height);
            regions = app.regions;
            let mut spots = app.spots.iter();
            let point = (column as u16, row as u16).into();
            spot = spots.find(|(place, _)| place.contains(point)).cloned();
        }
        if random.below(2) == 0 {
            paint(app, width, height);
        }
    }
    // 这里没有真的子代理和命令，点名字进不去；点主会话那一行回得去，点别处不会进出。
    // 对话流里的命令照会话里的记录打开，不用真的有。
    match (spot, lit) {
        (Some((_, Spot::Enter(None))), _) => assert_eq!(visited(app), None),
        (_, Some(Target::Inside(_))) if app.viewed.is_some() => {}
        _ => assert_eq!(visited(app), inside),
    }
    if visited(app) != inside {
        return;
    }
    let point = (column as u16, row as u16).into();
    let elsewhere = [regions.jump, regions.scrollbar, regions.menu];
    if !regions.chat.contains(point) || elsewhere.iter().any(|area| area.contains(point)) {
        return;
    }
    paint(app, width, height);
    match lit {
        None => assert_eq!(app.visible, before, "没亮的地方点了有反应：{point}"),
        // 最上面一行就在点的那一项里时，它自己可能变短。
        Some(Target::Title(entry) | Target::More(entry)) if before[0].entry == entry => {}
        Some(Target::Inside(_)) => assert_eq!(app.visible, before),
        Some(target) => assert_eq!(app.visible[0], before[0], "点了 {target:?} 之后画面动了"),
    }
}

async fn press(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    app.handle_event(Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }))
    .await;
}

fn paint(app: &mut App, width: u16, height: u16) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| draw(frame, app)).unwrap();
}

/// 收到模型或工具的下一段内容；在子代理或者命令里时，一半是给它的。
fn arrive(random: &mut Random, app: &mut App, serial: usize, inside: Option<&Sender>) {
    if app.viewed.is_some() && random.below(2) == 0 {
        print(random, app);
        return;
    }
    let to_visit = inside.filter(|_| app.visit.is_some() && random.below(2) == 0);
    if let Some(sender) = to_visit {
        if let Some(event) = event(random, serial) {
            let _ = sender.send((Instant::now(), event));
        }
        app.poll_visit();
        return;
    }
    match random.below(12) {
        0 => app.main.transcript.push(Item::warning(text(random, 9))),
        1 if app.main.dialog.is_none() => {
            let asked = questions(random);
            app.main.dialog = Some(Dialog::Ask(Box::new(AskDialog::new(0, &asked))));
        }
        _ => {
            if let Some(event) = event(random, serial) {
                app.apply_event(event);
            }
        }
    }
}

type Sender = UnboundedSender<Moment>;

fn event(random: &mut Random, serial: usize) -> Option<AgentEvent> {
    let id = format!("call-{}", serial / 3);
    Some(match random.below(12) {
        10 => added(Message::Custom(goal(random))),
        11 => AgentEvent::Checking((random.below(2) == 0).then(|| goal(random))),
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
        7 => AgentEvent::RunStarted,
        8 => AgentEvent::EntryAppended {
            entry: test_support::entry("end", None, turn_end(random)),
        },
        _ => added(Message::Custom(CustomMessage {
            custom_type: random
                .pick(&["agent", "bash_background", "job", "user"])
                .into(),
            content: text(random, 30),
            display: random.below(4) > 0,
            details: (random.below(5) > 0).then(|| {
                let mut details = delegated(random);
                details["text"] = text(random, 9).into();
                details
            }),
        })),
    })
}

/// 目标的一条记录。
fn goal(random: &mut Random) -> CustomMessage {
    let events = [
        "set",
        "checking",
        "auditing",
        "status",
        "not_yet",
        "waiting",
        "met",
        "limit",
        "impossible",
        "paused",
        "check_in",
        "cleared",
        "?",
    ];
    let outcome = random.pick(&["passed", "failed", "?"]);
    CustomMessage {
        custom_type: "goal".into(),
        content: text(random, 9),
        display: random.below(6) > 0,
        details: Some(json!({
            "event": random.pick(&events),
            "condition": text(random, 20),
            "reason": text(random, 20),
            "missing": text(random, 4),
            "turns": random.below(3),
            "timeMs": random.below(9_000_000),
            "audit": (random.below(2) == 0).then(|| json!({"outcome": outcome, "agent": "3fa9c1d2"})),
            "text": (random.below(4) == 0).then(|| text(random, 9)),
        })),
    }
}

fn goal_line(random: &mut Random) -> Option<GoalLine> {
    (random.below(4) > 0).then(|| GoalLine {
        condition: text(random, 30),
        progress: vec!["2h 14m".into(), format!("{} turns", random.below(99))],
        paused: random.below(2) == 0,
    })
}

/// 名单上随便有几个。
fn roster(random: &mut Random) -> Vec<Member> {
    let states = [
        MemberState::Waiting,
        MemberState::Running(75),
        MemberState::Stopping,
        MemberState::Ended("finished"),
    ];
    let count = random.below(12);
    let ids = (0..count).map(|index| format!("{index:08x}"));
    ids.map(|id| Member {
        kind: random.pick(&[MemberKind::Subagent, MemberKind::Command]),
        id,
        role: text(random, 1),
        label: text(random, 5),
        model: random.pick(&[None, Some("opus")]).map(str::to_owned),
        state: random.pick(&states),
        tools: random.below(3),
        tokens: random.below(300_000) as u64,
        doing: (random.below(2) == 0).then(|| text(random, 9)),
        call: None,
    })
    .collect()
}

/// 进到名单里的一个。
fn enter(random: &mut Random, app: &mut App) -> Option<Sender> {
    let id = match app.roster.len() {
        0 => "gone".to_owned(),
        count => app.roster[random.below(count)].id.clone(),
    };
    let (sender, events) = tokio::sync::mpsc::unbounded_channel();
    for serial in 0..random.below(6) {
        let _ = sender.send((Instant::now(), event(random, serial)?));
    }
    let messages = (0..random.below(6)).map(|_| match random.below(3) {
        0 => user(&text(random, 20)),
        _ => reply(&text(random, 30)),
    });
    let entries = test_support::chain(messages.collect::<Vec<_>>());
    let watch = Watch {
        model: "Mock".into(),
        thinking_level: random.pick(&[ThinkingLevel::Off, ThinkingLevel::High]),
        context_usage: ContextUsage::new(random.below(3) as u64 * 1_000),
        entries,
        events,
    };
    app.open_visit(&id, watch);
    Some(sender)
}

/// 看名单里的一条命令。
fn look(random: &mut Random, app: &mut App) {
    let id = match app.roster.len() {
        0 => "gone".to_owned(),
        count => app.roster[random.below(count)].id.clone(),
    };
    let page = Transcript::of_command(Command {
        text: text(random, 40),
        started: (random.below(4) > 0).then(|| "18:08:28".into()),
        limit: (random.below(2) == 0).then(|| "15m".into()),
        file: (random.below(4) > 0).then(|| text(random, 9)),
    });
    app.open_view(JobView::of(&id, page));
}

/// 正在看的命令有了新的输出，或者结束了。
fn print(random: &mut Random, app: &mut App) {
    let still = app.selection.is_none();
    let page = app.page_mut();
    match random.below(12) {
        0 => {
            let endings = [
                Ending::Exited(random.below(3) as i32),
                Ending::Flooded,
                Ending::Stopped(Stopper::User),
                Ending::Failed(text(random, 9)),
            ];
            let ending = endings[random.below(4)].clone();
            let report = ended_job(ending, random.below(9_000));
            let at = (random.below(4) > 0).then(|| "18:10:38".into());
            page.conclude(Exit::new(&Past::from(&report), at));
        }
        1 => page.push(Item::error(text(random, 9))),
        // 选着字，或者往上翻着看的时候不会动前面的。
        2 if still && page.following() => page.trim_output(1 + random.below(300)),
        3 if still && page.following() => page.skip_output(random.below(9_000) as u64),
        4 => page.print(&"0123456789 long ".repeat(random.below(9_000))),
        _ => page.print(&(text(random, 30) + random.pick(&["\n", "\r", "\r\n", ""]))),
    }
}

/// 子代理或者后台命令的情况。
fn delegated(random: &mut Random) -> serde_json::Value {
    let states = [
        "queued",
        "running",
        "background",
        "finished",
        "partial",
        "failed",
        "stopped",
        "exited",
        "timed_out",
        "lost",
        "?",
    ];
    json!({
        "agent": "3fa9c1d2",
        "job": "3fa9c1d2",
        "code": random.pick(&[None, Some(0), Some(101)]),
        "file": text(random, 3),
        "cut": random.below(2) == 0,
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
        "bash_background",
        "bash_stop",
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
            "id": "3fa9c1d2",
            "questions": [{"header": text(random, 2), "question": text(random, 9)}, text(random, 2)],
        }),
    }
}

async fn play(seed: u64, steps: usize) {
    let mut random = Random(seed);
    let mut app = test_support::app();
    app.catalog = test_support::catalog().await;
    let (mut width, mut height) = (80, 24);
    let mut inside = None;
    for step in 0..steps {
        match random.below(11) {
            0 => (width, height) = (1 + random.below(130) as u16, 1 + random.below(50) as u16),
            1..=3 => arrive(&mut random, &mut app, step, inside.as_ref()),
            10 => match random.below(6) {
                0 => app.roster = roster(&mut random),
                1 => app.goal_line = goal_line(&mut random),
                2 | 3 => look(&mut random, &mut app),
                _ => inside = enter(&mut random, &mut app),
            },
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
        if app.main.busy && random.below(4) == 0 {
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
