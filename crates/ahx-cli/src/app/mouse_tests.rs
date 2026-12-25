//! 鼠标：选择复制、折叠、滚动条、输入框和菜单。坐标来自上一帧画出的位置。

use super::*;
use crate::test_support::{self, Screen, press, type_text};
use crate::transcript::{Command, Thought};
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::json;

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
        app.main.transcript.push(item);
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
    let at = draw(&mut app).find("Thought");
    click(&mut app, at).await;
    let screen = draw(&mut app);
    assert!(!screen.contains("first idea") && screen.contains("Thought"));
    assert!(screen.contains("second idea"));
    // 全局开关重新接管所有项。
    app.toggle_thinking();
    assert!(!draw(&mut app).contains("second idea"));
}

fn done(name: &str, arguments: serde_json::Value, output: &str) -> Item {
    use crate::transcript::{ToolCall, ToolOutput, ToolStatus};

    Item::Tool(Box::new(ToolCall {
        id: "id".into(),
        name: name.into(),
        arguments,
        status: ToolStatus::Done,
        output: Some(ToolOutput {
            text: output.into(),
            ..ToolOutput::default()
        }),
        started: None,
        took: None,
    }))
}

/// 一轮里执行了两条命令，并成一行 `Ran 2 commands`；`command` 是第一条。
fn finished_turn(command: &str, output: &str) -> [Item; 5] {
    use crate::transcript::TurnSummary;
    use ahx_host::DONE;

    let run = |command: &str, output: &str| done("bash", json!({ "command": command }), output);
    [
        Item::User("做事".into()),
        run(command, output),
        run("make", "ok"),
        Item::Reply("好了".into()),
        Item::Turn(TurnSummary {
            outcome: DONE.into(),
            ended_at: "18:10:38".into(),
            took: Some(Duration::from_secs(5)),
            total_tokens: 0,
            rounds: 1,
            ..TurnSummary::default()
        }),
    ]
}

/// 启动头只有标题的字能点；空白处、下面几行和内容下方的空屏都没有反应。
#[tokio::test]
async fn only_the_title_of_the_header_can_be_clicked() {
    let mut app = test_support::app();
    app.main.header = Some(Header {
        tools: vec!["read".into(), "bash".into()],
        ..Header::default()
    });
    app.main.show_entries(&[]);
    let expanded = |app: &mut App| draw(app).contains("escape twice");
    let screen = draw(&mut app);
    let (x, title) = screen.find("ahx v");
    let (_, tools) = screen.find("Tools");
    let inert = [
        (40, title),
        (x, title - 1),
        (x, title + 1),
        (x, tools),
        (40, tools),
        (x, 15),
    ];
    for at in inert {
        click(&mut app, at).await;
        assert!(!expanded(&mut app), "{at:?}");
    }

    // 展开后标题还在原处，再点一下收起。
    click(&mut app, (x, title)).await;
    assert!(expanded(&mut app));
    app.last_click = None;
    click(&mut app, (x, title)).await;
    assert!(!expanded(&mut app));
}

/// 展开的内容用来读和选字，点了不收起；空白处也一样。
#[tokio::test]
async fn blanks_and_opened_content_are_not_clickable() {
    let mut app = app_with(finished_turn("ls", "one two\n\nfour"));
    let (x, work) = draw(&mut app).find("Ran 2 commands");
    for at in [(50, work), (x, work - 1)] {
        click(&mut app, at).await;
        assert!(draw(&mut app).contains("▸ Ran 2 commands"), "{at:?}");
    }
    click(&mut app, (1, work)).await;
    let step = draw(&mut app).find("$ ls");
    click(&mut app, step).await;

    let (x, y) = draw(&mut app).find("two");
    for at in [(50, y), (x, y + 1), (x, y)] {
        click(&mut app, at).await;
        assert!(draw(&mut app).contains("one two"), "{at:?}");
    }
    click(&mut app, (x, y)).await;
    assert_eq!(crate::clipboard::copied(), "two");
}

/// `!` 命令的输出省略了一部分时才能点，点命令或者那句说明都行。
#[tokio::test]
async fn a_shell_command_unfolds_only_when_output_is_hidden() {
    use crate::transcript::{ShellRun, ShellStatus};

    let ran = |lines: usize| {
        Item::Shell(ShellRun {
            output: (1..=lines).map(|line| format!("line {line}\n")).collect(),
            status: ShellStatus::Finished(Some(0)),
            ..ShellRun::new("seq".into(), false)
        })
    };
    let draw = |app: &mut App| Screen::of(app, SIZE.0, 40);
    let mut app = app_with([ran(20)]);
    let command = draw(&mut app).find("! seq");
    send(&mut app, MouseEventKind::Moved, command).await;
    assert_eq!(app.hovered(), None);

    for target in ["! seq", "… 5 earlier lines"] {
        let mut app = app_with([ran(25)]);
        let at = draw(&mut app).find(target);
        click(&mut app, at).await;
        assert!(draw(&mut app).contains("line 1"), "{target}");
        let at = draw(&mut app).find("line 25");
        click(&mut app, at).await;
        assert!(draw(&mut app).contains("line 1"), "输出不能点");
        app.last_click = None;
        let at = draw(&mut app).find("! seq");
        let plain = draw(&mut app).cell("! seq").style();
        send(&mut app, MouseEventKind::Moved, at).await;
        let lit = draw(&mut app).cell("! seq").style();
        assert_ne!(lit, plain, "底色相同时也要看得出");
        click(&mut app, at).await;
        assert!(!draw(&mut app).contains("line 5"), "{target}");
    }
}

/// 新建的文件太长时只列开头：点标题收起，点省略的说明看全部，两处各亮各的。
#[tokio::test]
async fn a_long_new_file_can_be_folded_or_read_in_full() {
    let content: String = (1..=14).map(|line| format!("line {line}\n")).collect();
    let mut app = app_with([done(
        "write",
        json!({"path": "a", "content": content}),
        "ok",
    )]);
    app.theme = crate::theme::Theme::markers();
    let selected = app.theme.color(crate::theme::Token::SelectedBg);
    let (title, more) = ("Write a", "… 4 more lines");
    let screen = draw(&mut app);
    for (lit, dark) in [(title, more), (more, title)] {
        send(&mut app, MouseEventKind::Moved, screen.find(lit)).await;
        let screen = draw(&mut app);
        assert_eq!(screen.cell(lit).bg, selected, "{lit}");
        assert_ne!(screen.cell(dark).bg, selected, "{dark}");
    }
    let (x, y) = screen.find("line 3");
    for blank in [(x, y), (x + 20, screen.find(more).1)] {
        click(&mut app, blank).await;
        assert!(draw(&mut app).contains(more), "{blank:?}");
    }

    click(&mut app, screen.find(more)).await;
    let whole = draw(&mut app);
    assert!(whole.contains("line 14") && !whole.contains(more));
    click(&mut app, screen.find(title)).await;
    let closed = draw(&mut app);
    assert_eq!(closed.find(title), screen.find(title));
    assert!(!closed.contains("line 1"));
    app.last_click = None;
    click(&mut app, screen.find(title)).await;
    assert_eq!(draw(&mut app).find(more), screen.find(more));
}

/// 收起末尾一处很长的改动，标题停在指针下面，原地再点一下就恢复；发消息也不让画面跳走。
#[tokio::test]
async fn a_long_change_at_the_end_folds_in_place() {
    let content: String = (1..=60).map(|line| format!("line {line}\n")).collect();
    let new_file = done("write", json!({"path": "a", "content": content}), "ok");
    let mut app = app_with([long_reply(30), new_file, Item::Reply("写好了".into())]);
    let more = draw(&mut app).find("… 50 more lines");
    click(&mut app, more).await;
    let open = draw(&mut app);
    let title = open.find("Write a");
    click(&mut app, title).await;
    let folded = draw(&mut app);
    assert_eq!(folded.find("Write a"), title);
    assert!(folded.contains("写好了") && !folded.contains("Jump to latest"));
    assert_eq!(
        folded.rows()[..usize::from(title.1)],
        open.rows()[..usize::from(title.1)]
    );

    let answer = folded.find("写好了");
    test_support::submit(&mut app, "/motion").await;
    let screen = draw(&mut app);
    assert_eq!(
        (screen.find("Write a"), screen.find("写好了")),
        (title, answer)
    );
    app.last_click = None;
    click(&mut app, title).await;
    assert_eq!(draw(&mut app).find("Write a"), title);
}

/// 点开并成的一行，再点开其中一步，复制出来的只有内容。
#[tokio::test]
async fn copying_leaves_out_the_marks_and_the_indentation() {
    let mut app = app_with(finished_turn("ls", "one\n  two"));
    let work = draw(&mut app).find("Ran 2 commands");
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
    let work = draw(&mut app).find("Ran 2 commands");
    let answer = draw(&mut app).find("好了");
    assert!(send(&mut app, MouseEventKind::Moved, work).await);
    assert!(lit(&mut app, "Ran 2 commands"));
    assert!(
        !send(&mut app, MouseEventKind::Moved, (work.0 + 3, work.1)).await,
        "还在同一行，不必重画"
    );
    // 亮的只有标题的字，右边的空白不亮，指着也不亮。
    let blank = (45, work.1);
    assert_ne!(draw(&mut app).at(blank.0, blank.1).bg, selected);
    assert!(send(&mut app, MouseEventKind::Moved, blank).await);
    assert!(!lit(&mut app, "Ran 2 commands"));
    send(&mut app, MouseEventKind::Moved, work).await;
    assert!(send(&mut app, MouseEventKind::Moved, answer).await);
    assert!(!lit(&mut app, "Ran 2 commands") && !lit(&mut app, "好了"));

    // 拖到窗口外才松开时收不到松开；指针再移回来，拖选已经结束，照常提亮。
    down(&mut app, answer).await;
    send(&mut app, MouseEventKind::Moved, work).await;
    assert!(lit(&mut app, "Ran 2 commands"));

    // 开始打字后不再提亮。
    send(&mut app, MouseEventKind::Moved, work).await;
    press(&mut app, KeyCode::Char('a')).await;
    assert!(!lit(&mut app, "Ran 2 commands"));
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

    // 整行选中时，左边的提示符和空白不带进去。
    app.main.editor.set_text("第一行\n第二行");
    let (_, y) = draw(&mut app).find("第一行");
    down(&mut app, (0, y)).await;
    drag(&mut app, (59, y + 1)).await;
    up(&mut app, (59, y + 1)).await;
    assert_eq!(crate::clipboard::copied(), "第一行\n第二行");
    let (x, y) = draw(&mut app).find("test-model");
    down(&mut app, (0, y)).await;
    drag(&mut app, (x + 9, y)).await;
    up(&mut app, (x + 9, y)).await;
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
    assert_eq!(app.main.editor.text(), "你好，世界");

    // `!` 画在提示符的位置，点正文时要算上它。
    app.main.editor.set_text("!make test");
    let at = draw(&mut app).find("test");
    click(&mut app, at).await;
    type_text(&mut app, "-j8 ").await;
    assert_eq!(app.main.editor.text(), "!make -j8 test");

    app.main.editor.set_text("");
    type_text(&mut app, "/mo").await;
    let motion = draw(&mut app).find("motion");
    send(&mut app, MouseEventKind::ScrollDown, motion).await;
    assert_eq!(app.completion.as_ref().unwrap().selected, 1);
    click(&mut app, motion).await;
    assert_eq!(app.main.editor.text(), "/motion ");
    assert!(app.completion.is_none());
}

// ---- 看命令时，它钉在最上面 ----

/// 正在看一条命令，已经输出了 `lines` 行。
fn viewing(command: &str, lines: usize) -> App {
    let mut page = Transcript::of_command(Command {
        text: command.into(),
        started: Some("18:08:28".into()),
        limit: None,
        file: Some("/tmp/a.log".into()),
    });
    let output: Vec<String> = (1..=lines).map(|line| format!("line {line}")).collect();
    page.print(&output.join("\n"));
    let mut app = test_support::app();
    app.open_view(JobView::of("3fa9c1d2", page));
    app
}

/// 上面钉住的和下面滚动的之间隔着没显示出来的，从哪一块开始选就只在哪一块里选。
#[tokio::test]
async fn the_command_and_its_output_are_selected_apart() {
    let mut app = viewing("make all", 50);
    let screen = draw(&mut app);
    let (last, command) = (screen.find("line 50"), screen.find("make all"));
    // 停在命令的任何一行上都往回滚。
    let above = (0, command.1 + 1);
    down(&mut app, (last.0 + 6, last.1)).await;
    drag(&mut app, above).await;
    for _ in 0..4 {
        draw(&mut app);
    }
    up(&mut app, above).await;
    let copied = crate::clipboard::copied();
    // 选到的一行不缺，也没有命令。
    let shown = usize::from(app.regions.chat.height) - app.page().head();
    let lines: Vec<&str> = copied.lines().collect();
    assert!(lines.len() > shown, "{copied}");
    let expected = (51 - lines.len()..=50).map(|line| format!("line {line}"));
    assert_eq!(lines, expected.collect::<Vec<_>>());

    down(&mut app, command).await;
    drag(&mut app, last).await;
    up(&mut app, last).await;
    let copied = crate::clipboard::copied();
    assert!(
        copied.starts_with("make all\nstarted 18:08:28 · /tmp"),
        "{copied}"
    );
    assert!(!copied.contains("line"));

    // 连点三下选中一行，不带 `$`。
    for _ in 0..3 {
        click(&mut app, command).await;
    }
    assert_eq!(crate::clipboard::copied(), "make all");
}

#[tokio::test]
async fn only_the_output_scrolls() {
    let mut app = viewing("make all", 50);
    draw(&mut app);
    let head = app.page().head() as u16;
    assert_eq!(head, 3);
    let right = SIZE.0 - 1;
    send(&mut app, MouseEventKind::Moved, (right, 0)).await;
    draw(&mut app);
    let track = app.regions.scrollbar;
    assert_eq!((track.y, track.bottom()), (head, app.regions.chat.bottom()));

    down(&mut app, (right, head)).await;
    let screen = draw(&mut app);
    assert_eq!(
        (screen.find("$ make all").1, screen.find("line 1").1),
        (0, 3)
    );
    drag(&mut app, (right, track.bottom() + 5)).await;
    up(&mut app, (right, track.bottom() + 5)).await;
    assert!(draw(&mut app).contains("line 50"));

    send(&mut app, MouseEventKind::ScrollUp, (9, 9)).await;
    let screen = draw(&mut app);
    assert!(!screen.contains("line 50"));
    let jump = screen.find("Jump to latest output");
    click(&mut app, jump).await;
    assert!(draw(&mut app).contains("line 50"));
}

/// 太长的命令只有第一行和省略的说明点得到；点开之后从头看，再点回到原来看的地方。
#[tokio::test]
async fn a_long_command_unfolds_when_clicked() {
    let script: Vec<String> = (1..=20).map(|line| format!("step {line}")).collect();
    let mut app = viewing(&script.join("\n"), 50);
    let screen = draw(&mut app);
    let (title, body) = (screen.find("step 1"), screen.find("step 2"));
    let more = screen.find("… 17 more lines");
    let before = screen.rows();

    click(&mut app, body).await;
    assert_eq!(draw(&mut app).rows(), before);
    // 展开步骤的开关管不到这里。
    app.toggle_tools();
    app.flash = None;
    assert_eq!(draw(&mut app).rows(), before);
    send(&mut app, MouseEventKind::Moved, more).await;
    let lit = |screen: &Screen, at: (u16, u16)| screen.at(at.0, at.1).bg != screen.at(0, at.1).bg;
    let screen = draw(&mut app);
    let underlined = ratatui::style::Modifier::UNDERLINED;
    let marked =
        |at: (u16, u16)| lit(&screen, at) || screen.at(at.0, at.1).modifier.contains(underlined);
    assert!(marked(more) && !marked(title) && !marked(body));

    click(&mut app, more).await;
    let screen = draw(&mut app);
    assert_eq!(screen.find("step 1"), title);
    assert!(!screen.contains("more lines") && !screen.contains("line 50"));
    click(&mut app, title).await;
    assert_eq!(draw(&mut app).rows(), before);
}

/// 窗口放不下而折开的一行，复制出来还是一行：命令粘到 shell 里才能用。
#[tokio::test]
async fn wrapped_lines_are_copied_whole() {
    let command = "cargo test --workspace --locked  -- --nocapture --test-threads 4 retry";
    let mut app = viewing(&format!("cd demo\n{command}"), 0);
    let error = "error: ".to_owned() + &"path/to/a/file.rs ".repeat(6) + "not found";
    app.page_mut().print(&format!("one\n{error}\n\ntwo\n"));
    let screen = draw(&mut app);
    let whole = format!("cd demo\n{command}\nstarted 18:08:28 · /tmp/a.log");
    let output = format!("one\n{error}\n\ntwo");
    for (from, to, expected) in [
        (screen.find("cd demo"), screen.find("/tmp/a.log"), whole),
        (screen.find("one"), screen.find("two"), output),
    ] {
        down(&mut app, from).await;
        drag(&mut app, (SIZE.0 - 2, to.1)).await;
        up(&mut app, (SIZE.0 - 2, to.1)).await;
        assert_eq!(crate::clipboard::copied(), expected);
    }
    // 收起了一部分时，省略的说明另起一行。
    let mut app = viewing(&"word ".repeat(80), 0);
    let screen = draw(&mut app);
    let (more, from) = (screen.find("more lines"), screen.find("word"));
    down(&mut app, from).await;
    drag(&mut app, (SIZE.0 - 2, more.1)).await;
    up(&mut app, (SIZE.0 - 2, more.1)).await;
    let copied = crate::clipboard::copied();
    let lines: Vec<&str> = copied.lines().collect();
    assert_eq!(lines.len(), 2, "{copied}");
    assert!(lines[1].starts_with("… "), "{copied}");
}
