//! 进到子代理里：看过程、说话、停下、回来，都不碰主会话。

use super::*;
use crate::test_support::{Screen, chord, last_notice, outline_of, press, submit, type_text, user};
use crate::theme::Token;
use ahx_core::{ToolContext, ToolResultMessage};
use ahx_host::{
    StartupOptions, TrustDecider, TrustDecision, TrustPrompt, prepare, view::question::Question,
};
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};
use tempfile::TempDir;

struct NoTrust;

#[ahx_host::async_trait]
impl TrustDecider for NoTrust {
    async fn decide(&mut self, _: TrustPrompt) -> anyhow::Result<TrustDecision> {
        panic!("没有要信任的项目文件")
    }
}

/// 一次放行一步：开几次，等着的就走几步。
#[derive(Clone, Default)]
struct Gate(Arc<std::sync::Mutex<usize>>);

impl Gate {
    fn open(&self) {
        *self.0.lock().unwrap() += 1;
    }

    fn pass(&self) {
        loop {
            let mut left = self.0.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return;
            }
            drop(left);
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// 子代理的服务端：任务是 `quick` 时直接回答 `re: <最后一句话>`；其余先说半句，放行后说完并读一个文件，
/// 再放行才回答。
fn answer(body: &Value, gate: &Gate, stream: &mut TcpStream) {
    let messages = body["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    let text = last["content"].as_str().unwrap_or_default();
    let quick = messages[1]["content"] == "quick" || last["role"] == "user" && messages.len() > 2;
    let mut send = |delta: Value, reason: Value| {
        let event = json!({
            "choices":[{"index":0, "delta":delta, "finish_reason":reason}],
            "usage":{"prompt_tokens":900, "completion_tokens":100, "total_tokens":1000}
        });
        let _ = write!(stream, "data: {event}\n\n");
        let _ = stream.flush();
    };
    if quick {
        let line = text.lines().last().unwrap_or_default();
        send(json!({"content":format!("re: {line}")}), json!("stop"));
    } else if last["role"] == "tool" {
        gate.pass();
        send(json!({"content":"All mapped."}), json!("stop"));
    } else {
        send(json!({"content":"Looking "}), Value::Null);
        gate.pass();
        let call = json!({
            "index":0, "id":"c1", "type":"function",
            "function":{"name":"read", "arguments":"{\"path\":\"notes.txt\"}"}
        });
        let delta = json!({"content":"around.", "tool_calls":[call]});
        send(delta, json!("tool_calls"));
    }
    let _ = write!(stream, "data: [DONE]\n\n");
}

fn serve(gate: Gate) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let gate = gate.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    let line = line.to_ascii_lowercase();
                    if let Some(value) = line.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let _ = write!(stream, "{head}");
                answer(&serde_json::from_slice(&body).unwrap(), &gate, &mut stream);
            });
        }
    });
    url
}

struct Rig {
    app: App,
    gate: Gate,
    _root: TempDir,
}

async fn rig() -> Rig {
    let gate = Gate::default();
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("settings.json");
    let settings = json!({"defaultTools":["+agent"], "autoName":{"enabled":false}});
    std::fs::write(&config, settings.to_string()).unwrap();
    std::fs::write(root.path().join("notes.txt"), "some notes\n").unwrap();
    let options = StartupOptions {
        config_path: Some(config),
        workspace: Some(root.path().to_path_buf()),
        session_dir: Some(root.path().join("sessions")),
        base_url: Some(serve(gate.clone())),
        model: Some("m".into()),
        api_key: Some("x".into()),
        no_skills: true,
        no_context_files: true,
        interactive: true,
        ..StartupOptions::default()
    };
    let host = prepare(options, &mut NoTrust).await.unwrap().unwrap();
    let mut app = App::new(host.agent, host.session_log, host.workspace, true);
    app.session_store = Some(host.session_store);
    app.set_subagents(host.subagents);
    app.agent.lock().await.record_message(user("go"));
    Rig {
        app,
        gate,
        _root: root,
    }
}

impl Rig {
    /// 派出一个到后台，返回它的编号。
    async fn launch(&mut self, label: &str, task: &str) -> String {
        let mut agent = self.app.agent.lock().await;
        let context = ToolContext::new(agent.session_id(), "/".into());
        let input = json!({"description":label, "prompt":task, "subagent_type":"explore"});
        let tool = agent.tools().get("agent").unwrap();
        let output = tool.execute(input, context).await.unwrap();
        let id = output.details.as_ref().unwrap()["agent"].as_str().unwrap();
        let id = id.to_owned();
        agent.record_message(Message::ToolResult(ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: "agent".into(),
            content: output.content,
            details: output.details,
            is_error: false,
            asked: Vec::new(),
        }));
        drop(agent);
        self.app.poll_subagents().await;
        id
    }

    /// 等到 `done`；每次先像主循环那样刷新一遍。
    async fn until(&mut self, what: &str, mut done: impl FnMut(&App) -> bool) {
        for _ in 0..5_000 {
            self.app.motion.now += Duration::from_millis(1);
            self.app.poll_subagents().await;
            if done(&self.app) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        panic!("一直没有等到：{what}");
    }

    fn screen(&mut self) -> Screen {
        Screen::of(&mut self.app, 100, 24)
    }

    async fn mouse(&mut self, (column, row): (u16, u16), kind: MouseEventKind) -> bool {
        let event = Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
        self.app.handle_event(event).await
    }

    /// 按下和松开之间也会重画。
    async fn click(&mut self, at: (u16, u16)) {
        self.mouse(at, MouseEventKind::Moved).await;
        self.screen();
        self.mouse(at, MouseEventKind::Down(MouseButton::Left))
            .await;
        self.screen();
        self.mouse(at, MouseEventKind::Up(MouseButton::Left)).await;
    }
}

fn visited(app: &App) -> Option<&str> {
    app.visit.as_ref().map(|visit| visit.id.as_str())
}

fn inside(app: &App) -> Vec<String> {
    outline_of(app.here())
}

#[tokio::test]
async fn tab_walks_through_the_roster_and_back() {
    let mut rig = rig().await;
    let one = rig.launch("Map it", "map").await;
    let two = rig.launch("Fix it", "fix").await;
    // 写着字的时候 Tab 还是补全。
    type_text(&mut rig.app, "a").await;
    press(&mut rig.app, KeyCode::Tab).await;
    assert_eq!(visited(&rig.app), None);
    press(&mut rig.app, KeyCode::Backspace).await;

    for expected in [Some(&*one), Some(&*two), None, Some(&*one)] {
        press(&mut rig.app, KeyCode::Tab).await;
        assert_eq!(visited(&rig.app), expected);
    }
    // 换了会话，里面的也不在了。
    press(&mut rig.app, KeyCode::Esc).await;
    submit(&mut rig.app, "/new").await;
    rig.app.poll_subagents().await;
    press(&mut rig.app, KeyCode::Tab).await;
    assert_eq!(visited(&rig.app), None);
}

/// 进来时它正说到一半：已经说出的看得到，之后的接着来，做完了留着看。
#[tokio::test]
async fn inside_you_see_its_own_course() {
    let mut rig = rig().await;
    rig.app.session_name = Some("主会话的名字".into());
    let id = rig.launch("Map it", "map").await;
    rig.until("它开口", |app| {
        app.roster[0].state != MemberState::Waiting
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let main = outline_of(&rig.app.main);
    rig.app.enter(&id);
    rig.until("说了半句", |app| {
        inside(app) == ["told: map", "reply: Looking"]
    })
    .await;
    let screen = rig.screen();
    // 派给它的任务用暗的竖线，用户自己说的才是亮的。
    let (x, y) = screen.find("map");
    let bar = screen.at(x - 3, y);
    assert_eq!((bar.symbol(), Some(bar.fg)), ("▌", rig.app.theme.rule().fg));
    assert!(screen.contains("explore  Map it"), "{}", screen.text());
    assert!(!screen.contains("主会话的名字"));
    assert!(
        screen.rows().iter().any(|row| row.trim_end() == " main"),
        "{}",
        screen.text()
    );
    assert!(rig.app.here().busy && !rig.app.main.busy);

    rig.gate.open();
    rig.gate.open();
    rig.until("做完", |app| !app.here().busy).await;
    let expected = [
        "told: map",
        "reply: Looking around.",
        "read Done: some notes\n",
        "reply: All mapped.",
        "turn: Done",
    ];
    assert_eq!(inside(&rig.app), expected);
    assert_eq!(outline_of(&rig.app.main), main, "主会话里什么也没多");
    // 名单里留着它，写明做完了。
    assert_eq!(rig.app.roster[0].state, MemberState::Ended("finished"));
    let screen = rig.screen();
    assert!(
        screen.contains("explore  Map it · finished · 1 tool · 1.0k tokens"),
        "{}",
        screen.text()
    );

    // 出去再进来，从记录里读出来的也一样。
    press(&mut rig.app, KeyCode::Esc).await;
    rig.app.enter(&id);
    assert_eq!(inside(&rig.app), expected);
}

#[tokio::test]
async fn words_typed_inside_go_to_it() {
    let mut rig = rig().await;
    let id = rig.launch("Map it", "map").await;
    rig.app.enter(&id);
    rig.until("说了半句", |app| inside(app).len() == 2).await;
    submit(&mut rig.app, "mind the tabs").await;
    rig.until("排上队", |app| {
        app.here().queued_messages.steering == ["mind the tabs"]
    })
    .await;
    assert!(rig.screen().contains("↳ mind the tabs"));
    // 读到之前可以取回来改。
    chord(&mut rig.app, KeyModifiers::ALT, KeyCode::Up).await;
    assert_eq!(rig.app.here().editor.text(), "mind the tabs");
    assert!(rig.app.here().queued_messages.is_empty());
    press(&mut rig.app, KeyCode::Enter).await;

    rig.gate.open();
    rig.until("做完", |app| !app.here().busy).await;
    let shown = inside(&rig.app);
    assert_eq!(
        shown[4..],
        [
            "user: mind the tabs",
            "reply: re: mind the tabs",
            "turn: Done"
        ]
    );
    assert!(rig.app.here().queued_messages.is_empty());

    // 做完了也能接着问，还在这里看着它答。
    submit(&mut rig.app, "and then?").await;
    rig.until("又答完", |app| inside(app).len() == shown.len() + 3)
        .await;
    assert_eq!(
        inside(&rig.app)[7..],
        ["user: and then?", "reply: re: and then?", "turn: Done"]
    );
    // 它自己的输入历史。
    press(&mut rig.app, KeyCode::Up).await;
    assert_eq!(rig.app.here().editor.text(), "and then?");
    assert_eq!(rig.app.main.editor.text(), "");
    // 每做完一次都向主会话报告。
    let subagents = rig.app.subagents.clone().unwrap();
    let told: Vec<_> = subagents
        .reported()
        .iter()
        .map(|r| r.told.clone())
        .collect();
    assert_eq!(told, [["mind the tabs"], ["and then?"]]);
}

/// 出去时它接着做；有人习惯连按两下 `Esc`，第二下不能打断主会话。
#[tokio::test]
async fn escape_leaves_without_stopping_anything() {
    let mut rig = rig().await;
    let id = rig.launch("Map it", "map").await;
    rig.app.begin_work();
    rig.app.enter(&id);
    type_text(&mut rig.app, "half a thou").await;
    for _ in 0..3 {
        press(&mut rig.app, KeyCode::Esc).await;
    }
    assert_eq!(visited(&rig.app), None);
    assert!(rig.app.main.busy && !rig.app.quiet);
    assert_eq!(rig.app.running().subagents, 1);

    // 写了一半的还在，主会话的输入框里没有。
    assert_eq!(rig.app.main.editor.text(), "");
    rig.app.enter(&id);
    assert_eq!(rig.app.here().editor.text(), "half a thou");

    // 过一会儿再按就算数了。
    press(&mut rig.app, KeyCode::Esc).await;
    tokio::time::sleep(Duration::from_millis(550)).await;
    press(&mut rig.app, KeyCode::Esc).await;
    assert!(rig.app.quiet && !rig.app.main.busy);
}

#[tokio::test]
async fn stop_inside_stops_only_that_one() {
    let mut rig = rig().await;
    let one = rig.launch("Map it", "map").await;
    let two = rig.launch("Fix it", "fix").await;
    rig.app.enter(&one);
    rig.until("说了半句", |app| inside(app).len() == 2).await;
    submit(&mut rig.app, "one more thing").await;
    // 还没交到它手上，或者交到了还没读，停下时都要收回。
    submit(&mut rig.app, "/stop").await;
    rig.until("停下", |app| !app.here().busy).await;
    assert_eq!(inside(&rig.app).last().unwrap(), "turn: Stopped");
    // 没读到的话放回输入框。
    assert_eq!(rig.app.here().editor.text(), "one more thing");
    assert!(rig.app.here().queued_messages.is_empty());
    assert_eq!(rig.app.running().subagents, 1);
    assert!(!rig.app.start_queued_turn(), "自己停的，不为它起一轮");
    submit(&mut rig.app, "/stop").await;
    assert_eq!(inside(&rig.app).last().unwrap(), "· Not running");

    // 名单里各在原处；回到主会话再停就是全部。
    let ids: Vec<_> = rig.app.roster.iter().map(|m| m.id.clone()).collect();
    assert_eq!(ids, [one, two]);
    press(&mut rig.app, KeyCode::Esc).await;
    submit(&mut rig.app, "/stop").await;
    assert_eq!(last_notice(&rig.app), "Stopped 1 subagent");
    // 自己停的，不用留在名单里告诉他。
    rig.until("名单空了", |app| app.roster.is_empty()).await;
}

/// 名字点了进去，`×` 只在指着那一行时出现，点它只停那一个；空白处点了没有反应。
#[tokio::test]
async fn the_roster_can_be_clicked() {
    let mut rig = rig().await;
    rig.app.theme = Theme::markers();
    let one = rig.launch("Map it", "map").await;
    let two = rig.launch("Fix it", "fix").await;
    let screen = rig.screen();
    assert!(!screen.contains("×"));
    let (x, first) = screen.find("explore  Map it");
    let (_, second) = screen.find("explore  Fix it");
    assert_eq!(x, 1);

    assert!(rig.mouse((60, second), MouseEventKind::Moved).await);
    assert!(
        !rig.mouse((61, second), MouseEventKind::Moved).await,
        "没有变化不必重画"
    );
    let screen = rig.screen();
    assert_eq!(screen.at(98, second).symbol(), "×");
    assert_ne!(screen.at(98, first).symbol(), "×");
    let selected = rig.app.theme.color(Token::SelectedBg);
    let lit = |screen: &Screen, at| screen.at(at, second).bg == selected;
    assert!(!lit(&screen, 1) && !lit(&screen, 98));
    // 亮着的就是点得到的。
    for (at, elsewhere) in [(2, 98), (98, 2)] {
        rig.mouse((at, second), MouseEventKind::Moved).await;
        let screen = rig.screen();
        assert!(lit(&screen, at) && !lit(&screen, elsewhere), "{at}");
    }
    rig.click((60, second)).await;
    assert_eq!(visited(&rig.app), None);
    assert_eq!(rig.app.running().subagents, 2);

    // 打字之后 `×` 不见了，这时点在那里不算。
    press(&mut rig.app, KeyCode::Char('a')).await;
    rig.screen();
    for kind in [MouseEventKind::Down, MouseEventKind::Up] {
        rig.mouse((98, second), kind(MouseButton::Left)).await;
        rig.screen();
    }
    assert_eq!(rig.app.running().subagents, 2);
    tokio::time::sleep(Duration::from_millis(510)).await;

    rig.click((98, second)).await;
    // 手快又点了一下，中间没来得及重画：不会再停下别的，也不当成选字复制出去。
    for kind in [MouseEventKind::Down, MouseEventKind::Up] {
        rig.mouse((98, second), kind(MouseButton::Left)).await;
    }
    assert_eq!(crate::clipboard::copied(), "");
    rig.until("停下一个", |app| app.running().subagents == 1)
        .await;
    rig.until("名单里去掉它", |app| app.roster.len() == 1).await;
    assert_ne!(rig.app.roster[0].id, two);
    let (_, first) = rig.screen().find("explore  Map it");

    rig.click((3, first)).await;
    assert_eq!(visited(&rig.app), Some(&*one));
    let (_, main) = rig.screen().find("main");
    rig.click((2, main)).await;
    assert_eq!(visited(&rig.app), None);
    assert_eq!(rig.app.running().subagents, 1);
}

/// 主会话这时要用户回答：在里面看得到，回去才弹出来，也不会被同一下 `Esc` 取消。
#[tokio::test]
async fn questions_wait_until_you_are_back() {
    let mut rig = rig().await;
    let id = rig.launch("Map it", "map").await;
    rig.app.enter(&id);
    type_text(&mut rig.app, "typing").await;
    let question = Question {
        text: "Which one?".into(),
        ..Question::default()
    };
    let questions = rig.app.questions.clone();
    let asked = tokio::spawn(async move { questions.ask(vec![question]).await });
    while !rig.app.poll_questions() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(rig.app.bell);
    let screen = rig.screen();
    assert!(
        screen.contains("main · waiting for you"),
        "{}",
        screen.text()
    );
    assert!(!screen.contains("Which one?"));
    type_text(&mut rig.app, "1").await;
    assert_eq!(rig.app.here().editor.text(), "typing1");

    press(&mut rig.app, KeyCode::Esc).await;
    press(&mut rig.app, KeyCode::Esc).await;
    assert!(rig.screen().contains("Which one?"));
    assert!(!asked.is_finished());
}

/// 已经结束、不在名单里的：在对话流里点开那一行，再点下面的 `… 1 step`。
#[tokio::test]
async fn a_finished_one_opens_from_the_conversation() {
    let mut rig = rig().await;
    rig.gate.open();
    rig.gate.open();
    let id = rig.launch("Map it", "map").await;
    rig.until("做完", |app| app.running().subagents == 0).await;
    rig.app.start_queued_turn();
    rig.until("主会话读到报告", |app| app.roster.is_empty())
        .await;
    while !outline_of(&rig.app.main)
        .iter()
        .any(|line| line.contains("All mapped."))
    {
        rig.app.drain_events();
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let (x, y) = rig.screen().find("Agent explore  Map it");
    rig.click((x + 2, y)).await;
    let screen = rig.screen();
    let (x, y) = screen.find("… 1 step");
    // 前面的字和右边的空白都不算。
    rig.click((x + 20, y)).await;
    assert_eq!(visited(&rig.app), None);
    rig.click((x + 2, y)).await;
    assert_eq!(visited(&rig.app), Some(&*id));
    let screen = rig.screen();
    assert!(
        screen.contains("explore  Map it · finished"),
        "{}",
        screen.text()
    );
    assert!(!screen.contains("steps"));
}

/// 追问做完的那个：报告直接记进主会话，看得到，也写进了文件，但不为它起一轮。
#[tokio::test]
async fn a_follow_up_is_recorded_without_starting_a_turn() {
    let mut rig = rig().await;
    let id = rig.launch("Map it", "quick").await;
    rig.until("做完", |app| app.running().subagents == 0).await;
    // 主会话在等的第一份，照常为它起一轮。
    assert!(!rig.app.settle_notices().await);
    assert!(rig.app.start_queued_turn());
    while rig.app.main.busy {
        rig.app.drain_events();
        rig.app.reap_task().await;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    rig.app.enter(&id);
    submit(&mut rig.app, "and then?").await;
    let before = outline_of(&rig.app.main).len();
    rig.until("又答完", |app| {
        inside(app).last().unwrap() == "turn: Done" && !app.here().busy && inside(app).len() > 3
    })
    .await;
    assert!(!rig.app.start_queued_turn());
    assert!(rig.app.settle_notices().await);
    let main = outline_of(&rig.app.main);
    assert_eq!(main.len(), before + 1);
    let report = main.last().unwrap();
    assert!(report.starts_with("agent Done: [subagent "), "{report}");
    assert!(
        report.contains("\n> and then?\n\nre: and then?"),
        "{report}"
    );
    assert!(!rig.app.main.busy);
    let saved = std::fs::read_to_string(rig.app.log.path().unwrap()).unwrap();
    assert!(saved.lines().last().unwrap().contains("> and then?"));

    // 已经送到了，出来之后名单里不再留着。
    press(&mut rig.app, KeyCode::Esc).await;
    rig.app.poll_subagents().await;
    assert!(rig.app.roster.is_empty());
}

/// 在里面时，主会话的命令和按键不起作用，也不会误当成对它说的话。
#[tokio::test]
async fn main_session_commands_do_not_work_inside() {
    let mut rig = rig().await;
    let id = rig.launch("Map it", "map").await;
    rig.app.enter(&id);
    for command in ["/model x", "/new", "/compact", "/thinking high", "!ls"] {
        submit(&mut rig.app, command).await;
        let last = inside(&rig.app).pop().unwrap();
        assert!(last.starts_with("· 主会话里才能用 "), "{command}: {last}");
    }
    chord(&mut rig.app, KeyModifiers::CONTROL, KeyCode::Char('l')).await;
    press(&mut rig.app, KeyCode::BackTab).await;
    assert!(rig.app.here().dialog.is_none() && rig.app.main.dialog.is_none());
    assert!(!rig.app.shell_running());
    assert!(rig.app.here().queued_messages.is_empty());
    assert_eq!(visited(&rig.app), Some(&*id));

    // 菜单里也只有用得上的。
    type_text(&mut rig.app, "/").await;
    let menu = rig.app.completion.as_ref().unwrap();
    let names: Vec<_> = menu.items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(
        names,
        ["copy", "hotkeys", "stop", "plugins", "motion", "quit"]
    );
}

/// 送不到时放回输入框，说明原因。
#[tokio::test]
async fn words_that_cannot_be_delivered_come_back() {
    let mut rig = rig().await;
    let id = rig.launch("Map it", "quick").await;
    rig.until("做完", |app| app.running().subagents == 0).await;
    rig.app.enter(&id);
    let records = rig.app.log.path().unwrap().with_extension("agents");
    std::fs::remove_dir_all(records).unwrap();
    submit(&mut rig.app, "still there?").await;
    rig.until("说明原因", |app| {
        inside(app)
            .last()
            .unwrap()
            .starts_with("✗ 没能送到子代理：")
    })
    .await;
    assert_eq!(rig.app.here().editor.text(), "still there?");
    assert!(rig.app.here().queued_messages.is_empty());
}

/// 说了话让它接着做，还没轮到就停了它。这时人已经不在里面，话也要给他留着。
#[tokio::test]
async fn words_that_never_got_their_turn_come_back() {
    let mut rig = rig().await;
    let id = rig.launch("Map it", "quick").await;
    rig.until("做完", |app| app.running().subagents == 0).await;
    for _ in 0..8 {
        rig.launch("Hold it", "hold").await;
    }
    rig.app.enter(&id);
    submit(&mut rig.app, "and then?").await;
    rig.until("排上队", |app| app.running().subagents == 9)
        .await;
    press(&mut rig.app, KeyCode::Esc).await;
    assert!(rig.app.stop_subagent(&id).await);
    rig.until("停下", |app| app.running().subagents == 8).await;
    rig.app.enter(&id);
    assert_eq!(rig.app.here().editor.text(), "and then?");
}

/// 它异常退出，没有结果的调用不会一直转。
#[tokio::test]
async fn a_call_without_a_result_does_not_spin_forever() {
    let mut rig = rig().await;
    let (sender, events) = tokio::sync::mpsc::unbounded_channel();
    let call = AgentEvent::ToolCallStarted {
        call_id: "c1".into(),
        name: "bash".into(),
        arguments: json!({"command":"make"}),
    };
    for event in [AgentEvent::RunStarted, call] {
        sender.send((Instant::now(), event)).unwrap();
    }
    let watch = ahx_host::Watch {
        model: "m".into(),
        thinking_level: ThinkingLevel::Off,
        context_usage: ContextUsage::new(1_000),
        entries: Vec::new(),
        events,
    };
    rig.app.open_visit("gone", watch);
    assert_eq!(inside(&rig.app), ["bash Failed: No result recorded"]);
    assert!(!rig.app.here().busy);
}

/// 还没轮到的：进去看得到派给它的是什么，开始之后不会再说一遍。
#[tokio::test]
async fn one_that_is_still_waiting_shows_its_task() {
    let mut rig = rig().await;
    for _ in 0..8 {
        rig.launch("Hold it", "hold").await;
    }
    let id = rig.launch("Map it", "quick").await;
    rig.app.enter(&id);
    assert_eq!(inside(&rig.app), ["told: quick"]);
    assert!(!rig.app.here().busy);
    let screen = rig.screen();
    assert!(
        screen.contains("explore  Map it · waiting for a slot"),
        "{}",
        screen.text()
    );
    // 名单太长时留住正在看的这个，和回主会话的那一行。
    assert!(screen.contains(" main") && screen.contains("more"));

    // 八个各走两步才做完，放行九步，至少有一个让出位置。
    for _ in 0..9 {
        rig.gate.open();
    }
    rig.until("轮到它并做完", |app| {
        matches!(app.roster.last().unwrap().state, MemberState::Ended(_))
    })
    .await;
    assert_eq!(
        inside(&rig.app),
        ["told: quick", "reply: re: quick", "turn: Done"]
    );
}
