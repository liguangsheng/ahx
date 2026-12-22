//! 鼠标：选择复制、折叠、滚动条、输入框和菜单。坐标来自上一帧画出的位置。

use super::*;
use crate::test_support::{self, Screen, press, type_text};
use crate::transcript::Thought;
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

const SIZE: (u16, u16) = (60, 24);

fn draw(app: &mut App) -> Screen {
    Screen::of(app, SIZE.0, SIZE.1)
}

async fn send(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) -> bool {
    let event = Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_event(event).await
}

async fn down(app: &mut App, at: (u16, u16)) {
    send(app, MouseEventKind::Down(MouseButton::Left), at).await;
}

async fn drag(app: &mut App, at: (u16, u16)) {
    send(app, MouseEventKind::Drag(MouseButton::Left), at).await;
}

async fn up(app: &mut App, at: (u16, u16)) {
    send(app, MouseEventKind::Up(MouseButton::Left), at).await;
}

async fn click(app: &mut App, at: (u16, u16)) {
    down(app, at).await;
    up(app, at).await;
}

fn app_with(items: impl IntoIterator<Item = Item>) -> App {
    let mut app = test_support::app();
    for item in items {
        app.transcript.push(item);
    }
    app
}

fn long_reply(rows: usize) -> Item {
    let rows: Vec<String> = (0..rows).map(|row| format!("第 {row} 行  ")).collect();
    Item::Reply(rows.join("\n"))
}

#[tokio::test]
async fn dragging_selects_text_and_copies_it() {
    let mut app = app_with([Item::Reply("第一行文字\n\n第二行文字".into())]);
    let screen = draw(&mut app);
    let (x, y) = screen.find("行文字");
    down(&mut app, (x, y)).await;
    // 指针落在汉字的后半格也算选中这个字。
    drag(&mut app, (x + 1, y + 2)).await;
    let screen = draw(&mut app);
    let reversed = |needle: &str| {
        let style = screen.cell(needle).style();
        style
            .add_modifier
            .contains(ratatui::style::Modifier::REVERSED)
    };
    assert!(reversed("行文字"));
    up(&mut app, (x + 1, y + 2)).await;
    assert_eq!(crate::clipboard::copied(), "行文字\n\n第二行");
    assert!(draw(&mut app).contains("Copied!"));

    // 再按任意键就取消选择。
    press(&mut app, KeyCode::Left).await;
    assert!(app.selection.is_none());
}

#[tokio::test]
async fn double_click_takes_a_word_and_triple_click_a_line() {
    let mut app = app_with([Item::Reply("see src/main.rs:12 now".into())]);
    let at = draw(&mut app).find("main");
    click(&mut app, at).await;
    assert!(app.selection.is_none());
    click(&mut app, at).await;
    assert_eq!(crate::clipboard::copied(), "src/main.rs");
    click(&mut app, at).await;
    assert_eq!(crate::clipboard::copied(), "see src/main.rs:12 now");
}

#[tokio::test]
async fn clicking_an_item_folds_only_that_item() {
    let thought = |text: &str| {
        Item::Thinking(Thought {
            text: text.into(),
            ..Thought::default()
        })
    };
    let mut app = app_with([
        thought("first idea"),
        Item::User("hi".into()),
        thought("second idea"),
    ]);
    let at = draw(&mut app).find("first idea");
    click(&mut app, at).await;
    let screen = draw(&mut app);
    assert!(!screen.contains("first idea") && screen.contains("Thought"));
    assert!(screen.contains("second idea"));
    // 全局开关重新接管所有项。
    app.toggle_thinking();
    assert!(!draw(&mut app).contains("second idea"));
}

fn finished_turn(command: &str, output: &str) -> [Item; 4] {
    use crate::transcript::{DONE, ToolCall, ToolOutput, ToolStatus, TurnSummary};

    let call = ToolCall {
        id: "id".into(),
        name: "bash".into(),
        arguments: serde_json::json!({ "command": command }),
        status: ToolStatus::Done,
        output: Some(ToolOutput {
            text: output.into(),
            ..ToolOutput::default()
        }),
        started: None,
        took: None,
    };
    [
        Item::User("做事".into()),
        Item::Tool(Box::new(call)),
        Item::Reply("好了".into()),
        Item::Turn(TurnSummary {
            outcome: DONE.into(),
            ended_at: "18:10:38".into(),
            took: Some(Duration::from_secs(5)),
            total_tokens: 0,
            rounds: 1,
        }),
    ]
}

/// 点开过程，再点开其中一步，复制出来的只有内容。
#[tokio::test]
async fn copying_leaves_out_the_marks_and_the_indentation() {
    let mut app = app_with(finished_turn("ls", "one\n  two"));
    let work = draw(&mut app).find("Completed in");
    click(&mut app, work).await;
    let step = draw(&mut app).find("$ ls");
    click(&mut app, step).await;
    let screen = draw(&mut app);
    let (_, top) = screen.find("$ ls");
    let (_, bottom) = screen.find("two");
    down(&mut app, (0, top)).await;
    drag(&mut app, (40, bottom)).await;
    // 左边的窄栏不标成选中。
    let reversed = |screen: &Screen, column| {
        let style = screen.at(column, top).style();
        style
            .add_modifier
            .contains(ratatui::style::Modifier::REVERSED)
    };
    let screen = draw(&mut app);
    assert!(!reversed(&screen, 1) && reversed(&screen, 3));
    up(&mut app, (40, bottom)).await;
    assert_eq!(crate::clipboard::copied(), "$ ls\none\n  two");
}

/// 能点的行在指针移上去时提亮，不用写说明。
#[tokio::test]
async fn hovering_lights_up_what_can_be_clicked() {
    let mut app = app_with(finished_turn("ls", "one"));
    app.theme = crate::theme::Theme::markers();
    let selected = app.theme.color(crate::theme::Token::SelectedBg);
    let lit = |app: &mut App, needle: &str| draw(app).cell(needle).bg == selected;
    let work = draw(&mut app).find("Completed in");
    let answer = draw(&mut app).find("好了");
    assert!(send(&mut app, MouseEventKind::Moved, work).await);
    assert!(lit(&mut app, "Completed in"));
    assert!(
        !send(&mut app, MouseEventKind::Moved, (work.0 + 3, work.1)).await,
        "还在同一行，不必重画"
    );
    assert!(send(&mut app, MouseEventKind::Moved, answer).await);
    assert!(!lit(&mut app, "Completed in") && !lit(&mut app, "好了"));

    // 开始打字后不再提亮。
    send(&mut app, MouseEventKind::Moved, work).await;
    press(&mut app, KeyCode::Char('a')).await;
    assert!(!lit(&mut app, "Completed in"));
}

#[tokio::test]
async fn the_wheel_scrolls_and_the_jump_button_returns() {
    let mut app = app_with([long_reply(100)]);
    assert!(draw(&mut app).contains("第 99 行"));
    send(&mut app, MouseEventKind::ScrollUp, (5, 5)).await;
    let screen = draw(&mut app);
    assert!(!screen.contains("第 99 行") && screen.contains("第 98 行"));
    let jump = screen.find("Jump to latest");
    click(&mut app, jump).await;
    let screen = draw(&mut app);
    assert!(screen.contains("第 99 行") && !screen.contains("Jump to latest"));
}

#[test]
fn a_fast_wheel_scrolls_more_rows() {
    let start = Instant::now();
    let turn = |gap: u64, notches: u64| -> Vec<isize> {
        let mut wheel = mouse::Wheel::default();
        (0..notches)
            .map(|notch| wheel.rows(1, start + Duration::from_millis(gap * notch)))
            .collect()
    };
    assert_eq!(turn(300, 3), [1, 1, 1]);
    assert_eq!(turn(100, 3), [1, 1, 1]);
    assert_eq!(turn(1, 3), [1, 1, 1], "同一格拆成几个事件");
    if !cfg!(target_os = "macos") {
        assert_eq!(turn(40, 5), [1, 2, 3, 2, 3]);
        assert_eq!(turn(10, 3), [1, 6, 6]);
    }
}

#[tokio::test]
async fn text_below_the_conversation_can_be_selected_too() {
    let mut app = app_with([Item::Reply("对话".into())]);
    type_text(&mut app, "草稿文字").await;
    let (x, y) = draw(&mut app).find("稿");
    down(&mut app, (x, y)).await;
    drag(&mut app, (x + 3, y)).await;
    assert!(app.selection.is_some());
    up(&mut app, (x + 3, y)).await;
    assert_eq!(crate::clipboard::copied(), "稿文");
    let (x, y) = draw(&mut app).find("test-model");
    click(&mut app, (x, y)).await;
    click(&mut app, (x, y)).await;
    assert_eq!(crate::clipboard::copied(), "test-model");
}

#[tokio::test]
async fn the_scrollbar_shows_on_hover_and_can_be_dragged() {
    let mut app = app_with([long_reply(200)]);
    draw(&mut app);
    let edge = SIZE.0 - 1;
    assert_eq!(app.regions.scrollbar, Rect::ZERO);
    assert!(
        !send(&mut app, MouseEventKind::Moved, (5, 5)).await,
        "不必重画"
    );
    assert!(send(&mut app, MouseEventKind::Moved, (edge, 5)).await);
    draw(&mut app);
    assert_ne!(app.regions.scrollbar, Rect::ZERO);

    // 按住滑块拖到顶。
    let bottom = app.regions.chat.bottom() - 1;
    down(&mut app, (edge, bottom)).await;
    drag(&mut app, (edge, 0)).await;
    assert!(draw(&mut app).contains("第 0 行"));
    drag(&mut app, (edge, SIZE.1)).await;
    assert!(draw(&mut app).contains("第 199 行"));
    up(&mut app, (edge, SIZE.1)).await;
    assert!(app.drag.is_none() && app.selection.is_none());
}

#[tokio::test]
async fn dragging_past_the_edge_keeps_scrolling() {
    let mut app = app_with([long_reply(100)]);
    draw(&mut app);
    down(&mut app, (5, 10)).await;
    drag(&mut app, (5, 0)).await;
    for _ in 0..30 {
        draw(&mut app);
    }
    let rows = app.selected_text().lines().count();
    assert!((35..50).contains(&rows), "选中了 {rows} 行");
    assert!(app.animating(), "指针不动也要接着滚");
}

#[tokio::test]
async fn clicks_place_the_cursor_and_choose_suggestions() {
    let mut app = test_support::app();
    type_text(&mut app, "你好世界").await;
    let (x, y) = draw(&mut app).find("世");
    click(&mut app, (x, y)).await;
    type_text(&mut app, "，").await;
    assert_eq!(app.editor.text(), "你好，世界");

    app.editor.set_text("");
    type_text(&mut app, "/mo").await;
    let motion = draw(&mut app).find("motion");
    send(&mut app, MouseEventKind::ScrollDown, motion).await;
    assert_eq!(app.completion.as_ref().unwrap().selected, 1);
    click(&mut app, motion).await;
    assert_eq!(app.editor.text(), "/motion ");
    assert!(app.completion.is_none());
}
