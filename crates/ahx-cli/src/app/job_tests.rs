//! 后台的命令：在名单里怎么写、怎么停，进到里面看什么，在对话流里怎么写，
//! 换会话、换分支和退出时怎么收。

use super::{
    subagent_tests::{app, call, jump, launch, until},
    *,
};
use crate::{
    test_support::{
        self, Screen, chord, ctrl, last_notice, press, reply, submit, tool_result, user,
    },
    theme::Token,
};
use ahx_core::{CompactionReason, CompactionResult};
use ahx_host::{
    CustomMessage,
    view::{Part, Role, question::Question},
};
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::{Value, json};

/// 一条命令的输出文件，用完删掉。
struct Saved(PathBuf);

impl Drop for Saved {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 模型在后台启动 `script`，等它有了输出。
async fn run(app: &App, script: &str) -> Saved {
    let input = json!({"command": script, "description": "Full build"});
    let details = call(app, "bash_background", input).await;
    let speaks = |job: &ahx_host::jobs::Job| details["job"] == job.id && !job.last_line.is_empty();
    until(|| app.jobs.list().iter().any(speaks)).await;
    Saved(details["file"].as_str().unwrap().into())
}

/// 命令等在这里，打开之后才往下走。
struct Gate {
    file: PathBuf,
    wait: String,
}

impl Gate {
    fn new(root: &tempfile::TempDir) -> Self {
        let file = root.path().join("gate");
        let wait = format!("until [ -e {} ]; do sleep 0.01; done", file.display());
        Self { file, wait }
    }

    fn open(&self) {
        std::fs::write(&self.file, "").unwrap();
    }
}

/// 像主循环那样一遍遍刷新，直到画面里有 `text`。
async fn see(app: &mut App, text: &str) -> Screen {
    for _ in 0..5_000 {
        app.poll_subagents().await;
        let screen = Screen::of(app, 80, 20);
        if screen.contains(text) {
            return screen;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("一直没有 {text:?}：\n{}", Screen::of(app, 80, 20).text());
}

async fn click(app: &mut App, at: (u16, u16)) {
    let left = MouseButton::Left;
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Down(left),
        MouseEventKind::Up(left),
    ] {
        app.handle_event(Event::Mouse(MouseEvent {
            kind,
            column: at.0,
            row: at.1,
            modifiers: KeyModifiers::NONE,
        }))
        .await;
        Screen::of(app, 80, 20);
    }
}

/// 名单里写着名字和最近一行输出；点 `×` 停下，不为它起一轮。
#[tokio::test]
async fn a_command_sits_in_the_roster_until_it_is_stopped() {
    let (mut app, _root) = app(false).await;
    let _saved = run(&app, "echo compiling; echo linking; sleep 60").await;
    until(|| app.jobs.list()[0].last_line == "linking").await;
    app.poll_subagents().await;
    let screen = Screen::of(&mut app, 80, 20);
    let (x, y) = screen.find("$  Full build");
    let row = &screen.rows()[usize::from(y)];
    assert!(x == 1 && row.trim_end().ends_with(" · linking"), "{row}");

    click(&mut app, (78, y)).await;
    assert!(app.inside().is_none());
    until(|| app.jobs.list().is_empty()).await;
    assert!(app.agent_queue.has_only_left() && !app.start_queued_turn());
    app.poll_subagents().await;
    assert!(app.roster.is_empty());
}

/// 做完了、模型还没读到的留在名单里；`Tab` 按名单的次序走，子代理和命令都进得去。
#[tokio::test]
async fn finished_commands_stay_until_they_are_read() {
    let (mut app, root) = app(false).await;
    let gate = Gate::new(&root);
    let mut saved = Vec::new();
    for code in [0, 3] {
        saved.push(run(&app, &format!("echo hi; {}; exit {code}", gate.wait)).await);
    }
    launch(&app).await;
    app.poll_subagents().await;
    gate.open();
    until(|| app.jobs.reported().len() == 2).await;
    app.poll_subagents().await;
    let states: Vec<_> = app.roster.iter().map(|member| member.state).collect();
    assert_eq!(states.len(), 3);
    for how in ["finished", "failed"] {
        assert!(states.contains(&MemberState::Ended(how)), "{states:?}");
    }

    let ids: Vec<String> = app.roster.iter().map(|member| member.id.clone()).collect();
    for expected in ids.iter().map(Some).chain([None, ids.first()]) {
        press(&mut app, KeyCode::Tab).await;
        assert_eq!(app.inside(), expected.map(String::as_str));
        assert!(app.visit.is_none() || app.viewed.is_none());
    }
    app.shutdown().await;
}

#[tokio::test]
async fn stop_command_covers_both_kinds() {
    let (mut app, _root) = app(false).await;
    launch(&app).await;
    let _saved = [
        run(&app, "echo hi; sleep 60").await,
        run(&app, "echo hi; sleep 60").await,
    ];
    submit(&mut app, "/stop").await;
    assert_eq!(last_notice(&app), "Stopped 1 subagent, 2 commands");
    assert_eq!(app.running(), subagents::Headcount::default());
    until(|| app.jobs.list().is_empty()).await;
    assert!(!app.start_queued_turn());
    submit(&mut app, "/stop").await;
    assert_eq!(last_notice(&app), "Nothing is running in the background");
}

#[tokio::test]
async fn leaving_the_session_or_the_branch_stops_commands() {
    let (mut app, _root) = app(false).await;
    let say = async |app: &App, text: &str| app.agent.lock().await.record_message(reply(text));
    app.agent.lock().await.record_message(user("go"));
    say(&app, "before").await;
    let _first = run(&app, "echo hi; sleep 60").await;
    say(&app, "launched").await;
    say(&app, "later").await;

    // 启动它的那次调用还在，接着跑。
    jump(&mut app, "launched").await;
    assert_eq!(last_notice(&app), "Navigated to selected point");
    assert_eq!(app.running().commands, 1);
    jump(&mut app, "before").await;
    let stopped = "Navigated to selected point · stopped 1 command";
    assert_eq!(last_notice(&app), stopped);

    let _second = run(&app, "echo hi; sleep 60").await;
    submit(&mut app, "/new").await;
    assert_eq!(last_notice(&app), "New session started · stopped 1 command");
    let _third = run(&app, "echo hi; sleep 60").await;
    app.shutdown().await;
    assert!(app.jobs.list().is_empty() && app.jobs.reported().is_empty());
}

fn started(id: &str, name: &str, arguments: Value) -> AgentEvent {
    AgentEvent::ToolCallStarted {
        call_id: id.into(),
        name: name.into(),
        arguments,
    }
}

fn finished(id: &str, name: &str, details: Value) -> AgentEvent {
    let mut message = tool_result(id, name, "Started command 3fa9c1d2…", false);
    if let Message::ToolResult(result) = &mut message {
        result.details = Some(details);
    }
    AgentEvent::ToolCallFinished {
        call_id: id.into(),
        message,
        duration_ms: 3,
        cancelled: false,
    }
}

/// 启动算执行了一条命令，和别的步骤并成一行；`bash` 转到后台的也一样。
#[tokio::test]
async fn starting_one_is_a_step_like_any_other_command() {
    let mut app = test_support::app();
    let running = json!({"job": "3fa9c1d2", "label": "Full build", "state": "background"});
    let build = json!({"command": "set -eu\nmake", "description": "Full build"});
    app.apply_event(started("a", "bash_background", build));
    app.apply_event(finished("a", "bash_background", running.clone()));
    let screen = Screen::of(&mut app, 80, 16);
    assert!(
        screen.contains("$ Full build  in background"),
        "{}",
        screen.text()
    );

    app.apply_event(started("b", "bash", json!({"command": "make slow"})));
    app.apply_event(finished("b", "bash", running));
    let screen = Screen::of(&mut app, 80, 16);
    assert!(
        screen.contains("$ make slow  in background"),
        "{}",
        screen.text()
    );

    let message = reply("Meanwhile.");
    app.apply_event(AgentEvent::MessageAdded { message });
    let screen = Screen::of(&mut app, 80, 16);
    assert!(screen.contains("Ran 2 commands"), "{}", screen.text());
    assert!(!screen.contains("in background"));
}

/// 结束时单独一行，后面又做了别的也一直看得到；没成功的标红，展开看输出。
#[tokio::test]
async fn its_end_is_a_line_that_stays_and_opens() {
    let mut app = test_support::app();
    let notice = |state: &str, code: Option<i32>, output: &str| {
        Message::Custom(CustomMessage {
            custom_type: "bash_background".into(),
            content: format!("[command 3fa9c1d2 \"Full build\" …]\nThis is…\n\n{output}"),
            display: true,
            details: Some(json!({
                "job": "3fa9c1d2", "label": "Full build", "state": state, "code": code,
                "tookMs": 130_000, "file": "/tmp/a.log", "cut": false
            })),
        })
    };
    for message in [
        notice("exited", Some(0), "one\nall good"),
        notice("exited", Some(2), "one\nboom"),
    ] {
        app.apply_event(AgentEvent::MessageAdded { message });
    }
    for id in ["a", "b"] {
        app.apply_event(started(id, "bash", json!({"command": "ls"})));
        app.apply_event(finished(id, "bash", Value::Null));
    }
    let message = reply("Done.");
    app.apply_event(AgentEvent::MessageAdded { message });

    let screen = Screen::of(&mut app, 80, 20);
    let (_, good) = screen.find("$ Full build  all good");
    let (x, bad) = screen.find("$ Full build  exit 2 · boom");
    for y in [good, bad] {
        let row = &screen.rows()[usize::from(y)];
        assert!(row.trim_end().ends_with("2m 10s"), "{row}");
    }
    let rail = |y| screen.at(x - 2, y).fg;
    assert_eq!(rail(bad), app.theme.fg(Token::Error).fg.unwrap());
    assert_ne!(rail(good), rail(bad));
    assert!(screen.contains("Ran 2 commands"), "{}", screen.text());

    ctrl(&mut app, 'o').await;
    let screen = Screen::of(&mut app, 80, 30);
    assert!(
        screen.contains("one") && !screen.contains("This is…"),
        "{}",
        screen.text()
    );
}

// ---- 进到里面 ----

/// 点名字进去：上面是命令，下面是实时的输出，最后写怎么结束的；输入框还是主会话的。
#[tokio::test]
async fn inside_you_see_the_command_and_its_output() {
    let (mut app, root) = app(true).await;
    app.session_name = Some("主会话的名字".into());
    app.main
        .transcript
        .push(Item::Reply("在主会话里说的".into()));
    let gate = Gate::new(&root);
    let script = format!("echo compiling; {}; echo boom; exit 101", gate.wait);
    let _saved = run(&app, &script).await;
    let screen = see(&mut app, "$  Full build").await;
    let (x, y) = screen.find("Full build");
    click(&mut app, (x, y)).await;
    let id = app.jobs.list()[0].id.clone();
    assert_eq!(app.inside(), Some(&*id));

    let screen = see(&mut app, "   compiling").await;
    assert!(app.watching_output());
    let rows = screen.rows();
    assert!(
        rows[0].starts_with("▌  $ echo compiling; until"),
        "{rows:?}"
    );
    assert!(screen.contains("started ") && !screen.contains("stops after"));
    assert!(!screen.contains("在主会话里说的"));
    assert!(screen.contains("─ 主会话的名字"), "{}", screen.text());
    // 名单第一行回主会话；正看着的不再写最后一行输出。
    let (_, main) = screen.find("main");
    let row = &rows[usize::from(main) + 1];
    assert!(row.starts_with(" $  Full build · ") && !row.contains("compiling"));

    gate.open();
    let screen = see(&mut app, "● Exit 101 after").await;
    assert!(!app.watching_output());
    assert!(screen.contains("   boom") && screen.contains(" · 15B"));
    assert!(
        screen.contains("$  Full build · failed"),
        "{}",
        screen.text()
    );

    // 模型读到之后，正看着的还留着；回去之后就不在名单里了。
    assert!(app.start_queued_turn());
    until(|| app.jobs.reported().is_empty()).await;
    app.poll_subagents().await;
    let screen = Screen::of(&mut app, 80, 20);
    assert!(screen.contains("$  Full build · failed") && screen.contains("boom"));
    let (_, main) = screen.find("main");
    click(&mut app, (2, main)).await;
    assert_eq!(app.inside(), None);
    app.poll_subagents().await;
    assert!(app.roster.is_empty());
    assert!(Screen::of(&mut app, 80, 20).contains("在主会话里说的"));
}

/// 已经结束的也能进去看，从头到尾都在；输出文件没了时说明原因。
#[tokio::test]
async fn a_finished_command_can_still_be_opened() {
    let (mut app, _root) = app(false).await;
    let input = json!({"command": "echo one; echo two", "description": "Quick", "timeout": 900});
    let details = call(&app, "bash_background", input).await;
    let saved = Saved(details["file"].as_str().unwrap().into());
    until(|| app.jobs.list().is_empty()).await;
    app.poll_subagents().await;
    press(&mut app, KeyCode::Tab).await;
    let screen = Screen::of(&mut app, 80, 20);
    for shown in ["$ echo one; echo two", "   one", "   two", "● Completed in"] {
        assert!(screen.contains(shown), "{}", screen.text());
    }
    assert!(!screen.contains("stops after"));

    press(&mut app, KeyCode::Esc).await;
    std::fs::remove_file(&saved.0).unwrap();
    press(&mut app, KeyCode::Tab).await;
    let screen = Screen::of(&mut app, 80, 20);
    assert!(
        screen.contains("× 无法读取输出：No such file"),
        "{}",
        screen.text()
    );
    assert!(screen.contains("● Completed in"));
}

/// 为送来的结果起一轮，等它说完。
async fn hear(app: &mut App) {
    assert!(app.start_queued_turn());
    while app.main.busy {
        app.drain_events();
        app.reap_task().await;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    app.poll_subagents().await;
}

/// 在对话流里点开写着 `title` 的那一行，再点下面写着 `more` 的。返回这时的画面。
async fn go_inside(app: &mut App, title: &str, more: &str) -> Screen {
    let (x, y) = Screen::of(app, 80, 20).find(title);
    click(app, (x + 2, y)).await;
    let (x, y) = Screen::of(app, 80, 20).find(more);
    // 右边的空白不算。
    click(app, (x + 40, y)).await;
    assert_eq!(app.inside(), None);
    click(app, (x + 2, y)).await;
    Screen::of(app, 80, 20)
}

/// 已经结束、不在名单里的：在对话流里点开那一行，再点下面的 `… 28.2KB of output`，从头到尾都看得到。
/// 重新打开会话之后登记处不认识它了，照会话里的记录打开，看到的一样。
#[tokio::test]
async fn a_finished_command_opens_from_the_conversation() {
    let (mut app, _root) = app(true).await;
    app.agent.lock().await.record_message(user("go"));
    let script = "for n in $(seq 3000); do echo line $n; done; exit 3";
    let input = json!({"command": script, "description": "Full build", "timeout": 900});
    let details = call(&app, "bash_background", input).await;
    let saved = Saved(details["file"].as_str().unwrap().into());
    let id = details["job"].as_str().unwrap();
    until(|| app.jobs.list().is_empty()).await;
    hear(&mut app).await;
    assert!(app.roster.is_empty());

    let path = app.log.path().unwrap().to_owned();
    for reopened in [false, true] {
        if reopened {
            app.resume_session(&path).await.unwrap();
            app.jobs = Jobs::default();
        }
        let screen = go_inside(
            &mut app,
            "$ Full build  exit 3 · line 3000",
            "… 28.2KB of output",
        )
        .await;
        assert_eq!(app.inside(), Some(id));
        let rows = screen.rows();
        assert!(rows[0].starts_with(&format!("▌  $ {script}")));
        assert!(rows[1].starts_with("▌    started ") && !rows[1].contains("stops after"));
        assert!(screen.contains("   line 3000") && screen.contains("● Exit 3 after "));
        assert!(screen.contains(" · 28.2KB") && screen.contains("$  Full build · failed"));
        // 点名单里它自己的名字，看到哪里还在哪里。
        chord(&mut app, KeyModifiers::CONTROL, KeyCode::Home).await;
        let (x, y) = Screen::of(&mut app, 80, 20).find("$  Full build");
        click(&mut app, (x + 3, y)).await;
        let rows = Screen::of(&mut app, 80, 20).rows();
        assert!(
            rows.iter().any(|row| row.trim_end() == "   line 1"),
            "{rows:?}"
        );

        // 它早就结束了，没有可停的。回去之后还是点开时的样子。
        submit(&mut app, "/stop").await;
        assert!(Screen::of(&mut app, 80, 20).contains("Not running"));
        press(&mut app, KeyCode::Esc).await;
        assert_eq!(app.inside(), None);
        assert!(Screen::of(&mut app, 80, 20).contains("… 28.2KB of output"));
        app.poll_subagents().await;
        assert!(app.roster.is_empty());
    }

    // 输出在临时目录里，后来可能没了。
    std::fs::remove_file(&saved.0).unwrap();
    let (x, y) = Screen::of(&mut app, 80, 20).find("… 28.2KB of output");
    click(&mut app, (x, y)).await;
    let screen = Screen::of(&mut app, 80, 20);
    assert!(
        screen.contains("× 无法读取输出：No such file"),
        "{}",
        screen.text()
    );
    assert!(screen.contains("$ for n in") && screen.contains("● Exit 3 after "));
}

/// 启动那一步也点得进去。之后记下了怎么结束的，以后来的为准；没有的，是跟着 ahx 停下的。
#[tokio::test]
async fn the_step_that_started_it_leads_inside_too() {
    let mut app = test_support::app();
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "compiling\nboom\n").unwrap();
    let record = |more: Value| {
        let mut details = json!({"job": "3fa9c1d2", "label": "Full build", "file": file.path()});
        let fields = details.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        details
    };
    let started_at = json!({"state": "background", "command": "make -j8", "startedMs": 0});
    let input = json!({"command": "make -j8", "description": "Full build"});
    app.apply_event(started("a", "bash_background", input));
    app.apply_event(finished("a", "bash_background", record(started_at)));
    let screen = go_inside(&mut app, "$ Full build  in background", "… output").await;
    for shown in ["$ make -j8", "started ", "   boom", "● Stopped with ahx"] {
        assert!(screen.contains(shown), "{}", screen.text());
    }
    press(&mut app, KeyCode::Esc).await;

    // 以前的版本没有记命令和时间，只有名字。
    let ended = json!({"state": "exited", "code": 2, "tookMs": 130_000, "cut": false});
    let message = Message::Custom(CustomMessage {
        custom_type: "bash_background".into(),
        content: "[command 3fa9c1d2 …]\nThis is…\n\nboom".into(),
        display: true,
        details: Some(record(ended)),
    });
    app.apply_event(AgentEvent::MessageAdded { message });
    let (x, y) = Screen::of(&mut app, 80, 20).find("… output");
    click(&mut app, (x, y)).await;
    let screen = Screen::of(&mut app, 80, 20);
    let rows = screen.rows();
    assert_eq!(rows[0].trim_end(), "▌  $ Full build");
    assert!(!screen.contains("started "), "{}", screen.text());
    assert!(screen.contains("   compiling") && screen.contains("● Exit 2 after 2m 10s"));
}

/// 在里面打的字是给主会话的：回去看它怎么答，写了一半的也还在。`Esc` 不停下任何东西。
#[tokio::test]
async fn words_typed_there_go_to_the_main_session() {
    let (mut app, _root) = app(false).await;
    let _saved = run(&app, "echo hi; sleep 60").await;
    app.poll_subagents().await;
    app.begin_work();
    press(&mut app, KeyCode::Tab).await;
    app.main.editor.set_text("half a thou");
    for _ in 0..3 {
        press(&mut app, KeyCode::Esc).await;
    }
    assert!(app.inside().is_none() && app.main.busy);
    assert_eq!(app.main.editor.text(), "half a thou");
    assert_eq!(app.running().commands, 1);

    app.main.editor.set_text("");
    for submits in [KeyModifiers::NONE, KeyModifiers::ALT] {
        press(&mut app, KeyCode::Tab).await;
        assert!(app.viewed.is_some());
        app.main.editor.set_text("how is it going");
        chord(&mut app, submits, KeyCode::Enter).await;
        assert!(app.inside().is_none());
    }
    let queued = app.agent_queue.snapshot();
    assert_eq!(queued.steering, ["how is it going"]);
    assert_eq!(queued.follow_up, ["how is it going"]);

    // 命令也是对主会话做的。
    press(&mut app, KeyCode::Tab).await;
    submit(&mut app, "/plugins").await;
    assert!(app.inside().is_none());
    press(&mut app, KeyCode::Tab).await;
    press(&mut app, KeyCode::F(1)).await;
    assert!(app.inside().is_none());
    app.shutdown().await;
}

/// 在里面 `/stop` 只停这一条，还留在里面看它怎么结束的。
#[tokio::test]
async fn stop_inside_stops_only_that_command() {
    let (mut app, _root) = app(false).await;
    let _saved = [
        run(&app, "echo first; sleep 60").await,
        run(&app, "echo second; sleep 60").await,
    ];
    launch(&app).await;
    app.poll_subagents().await;
    let first = app.jobs.list()[0].id.clone();
    app.enter(&first);
    submit(&mut app, "/stop").await;
    let screen = see(&mut app, "● Stopped after").await;
    assert_eq!(app.inside(), Some(&*first));
    assert!(
        screen.contains("$  Full build · stopped"),
        "{}",
        screen.text()
    );
    let running = app.running();
    assert_eq!((running.subagents, running.commands), (1, 1));
    assert!(!app.start_queued_turn(), "自己停的，不为它起一轮");
    // 已经停下的再停，说一声。
    submit(&mut app, "/stop").await;
    assert!(Screen::of(&mut app, 80, 20).contains("Not running"));
    assert_eq!(app.inside(), Some(&*first));
    // 名单里各在原处。
    let at = |app: &App| app.roster.iter().position(|member| member.id == first);
    assert_eq!(at(&app), Some(1));

    press(&mut app, KeyCode::Esc).await;
    submit(&mut app, "/stop").await;
    assert_eq!(last_notice(&app), "Stopped 1 subagent, 1 command");
    app.shutdown().await;
}

/// 输入框是主会话的，所以提问照样弹在那里；这时 `Esc` 是回去看上文，不是取消它。
#[tokio::test]
async fn a_question_waits_below_the_output() {
    let (mut app, _root) = app(false).await;
    let _saved = run(&app, "echo hi; sleep 60").await;
    app.poll_subagents().await;
    press(&mut app, KeyCode::Tab).await;
    let questions = app.questions.clone();
    let asked = Question {
        header: "Way".into(),
        text: "Which way?".into(),
        options: Vec::new(),
        multiple: false,
    };
    let answer = tokio::spawn(async move { questions.ask(vec![asked]).await });
    until(|| app.questions.pending().is_some()).await;
    assert!(app.poll_questions());
    let screen = Screen::of(&mut app, 80, 24);
    assert!(screen.contains("   hi") && screen.contains("Which way?"));
    for _ in 0..2 {
        press(&mut app, KeyCode::Esc).await;
        assert!(app.inside().is_none() && app.main.dialog.is_some());
    }
    assert!(!answer.is_finished());
    answer.abort();
    app.shutdown().await;
}

/// 主会话照样在跑：它的面板先不显示，它压缩了上下文，也不影响这里选着的字。
#[tokio::test]
async fn the_main_session_goes_on_meanwhile() {
    let (mut app, _root) = app(false).await;
    let _saved = run(&app, "echo hi; sleep 60").await;
    app.poll_subagents().await;
    app.plugin_views = vec![PluginView {
        status: None,
        panel: vec![Part::new(Role::Plain, "1. 任务计划")],
    }];
    assert!(Screen::of(&mut app, 80, 20).contains("任务计划"));
    press(&mut app, KeyCode::Tab).await;
    let screen = see(&mut app, "   hi").await;
    assert!(!screen.contains("任务计划"), "{}", screen.text());

    let at = screen.find("hi");
    for _ in 0..2 {
        click(&mut app, at).await;
    }
    assert!(app.selection.is_some());
    let result = CompactionResult {
        summary: "做完了一半".into(),
        first_kept_entry_id: String::new(),
        tokens_before: 9_000,
        estimated_tokens_after: 900,
        details: Value::Null,
    };
    app.apply_event(AgentEvent::CompactionFinished {
        reason: CompactionReason::Threshold,
        result: Some(result),
        aborted: false,
        will_retry: false,
        error_message: None,
        asked: Vec::new(),
        entries: Vec::new(),
    });
    assert!(app.selection.is_some());
    app.shutdown().await;
}

/// 换了会话，正在看的也关掉。
#[tokio::test]
async fn a_new_session_closes_it() {
    let (mut app, _root) = app(false).await;
    let _saved = run(&app, "echo hi; sleep 60").await;
    app.poll_subagents().await;
    press(&mut app, KeyCode::Tab).await;
    submit(&mut app, "/new").await;
    assert!(app.inside().is_none());
    assert_eq!(last_notice(&app), "New session started · stopped 1 command");
}

/// 一点点来的输出一直跟得上，前面的渐渐去掉。
#[tokio::test]
async fn a_steady_stream_is_followed_to_its_end() {
    let (mut app, root) = app(false).await;
    let gate = root.path().join("gate");
    // 每次放行半兆多，一共三兆。
    let script = format!(
        "echo ready; for part in 1 2 3 4 5; do until [ -e {}$part ]; do sleep 0.01; done; seq -f \"$part %097.0f\" 6000; done",
        gate.display()
    );
    let _saved = run(&app, &script).await;
    app.poll_subagents().await;
    press(&mut app, KeyCode::Tab).await;
    for part in 1..=5 {
        std::fs::write(root.path().join(format!("gate{part}")), "").unwrap();
        // 最后一行折成两行，上一行开头是第几次。
        see(&mut app, &format!("   {part} 0000000000")).await;
        see(&mut app, "00006000").await;
        assert!(app.page().output_size() <= 2 << 20);
    }
    let screen = see(&mut app, "● Completed in").await;
    assert!(screen.contains(" · 2.9MB"), "{}", screen.text());
}

/// 输出再多，界面里也只留末尾一两兆。往上翻着看，或者选着字的时候，眼前的不动，攒够了先不读；
/// 回到末尾就接上，一共省略了多少写在前面。
#[tokio::test]
async fn a_flood_of_output_stays_bounded() {
    const MEGABYTE: usize = 1 << 20;
    // 一行一百字节，三万行将近三兆。
    let numbered = |from: usize| format!("seq -f %099.0f {from} {}", from + 29_999);
    for selecting in [false, true] {
        let (mut app, root) = app(false).await;
        let gate = Gate::new(&root);
        let script = format!("{}; {}; {}", numbered(1), gate.wait, numbered(30_001));
        let _saved = run(&app, &script).await;
        until(|| app.jobs.list()[0].last_line.ends_with("30000")).await;
        app.poll_subagents().await;
        press(&mut app, KeyCode::Tab).await;
        see(&mut app, "30000").await;
        let held = app.page().output_size();
        assert!((MEGABYTE - 200..=MEGABYTE).contains(&held), "{held}");

        if selecting {
            click(&mut app, (9, 9)).await;
            click(&mut app, (9, 9)).await;
            assert!(app.selection.is_some());
        } else {
            press(&mut app, KeyCode::PageUp).await;
        }
        let first = |app: &mut App| {
            Screen::of(app, 80, 20);
            let at = app.page().head();
            app.page().line(app.visible[at]).unwrap().to_string()
        };
        let before = first(&mut app);
        gate.open();
        until(|| app.jobs.list().is_empty()).await;
        for _ in 0..9 {
            app.poll_subagents().await;
            Screen::of(&mut app, 80, 20);
        }
        let held = app.page().output_size();
        assert!(
            (2 * MEGABYTE - 200..=2 * MEGABYTE).contains(&held),
            "{held}"
        );
        if !selecting {
            assert_eq!(first(&mut app), before);
        }

        chord(&mut app, KeyModifiers::CONTROL, KeyCode::End).await;
        assert!(app.selection.is_none());
        let screen = see(&mut app, "● Completed in").await;
        assert!(screen.contains("060000"), "{}", screen.text());
        let held = app.page().output_size();
        assert!(held <= 2 * MEGABYTE, "{held}");
        chord(&mut app, KeyModifiers::CONTROL, KeyCode::Home).await;
        let earlier = ahx_host::format_size(6_000_000 - held);
        let screen = Screen::of(&mut app, 80, 20);
        let (_, y) = screen.find(&format!("… {earlier} of earlier output"));
        // 从一整行开始，它折成两行。
        let rows = &screen.rows()[usize::from(y) + 1..][..2];
        let digits = rows.concat().replace(|c: char| !c.is_ascii_digit(), "");
        assert_eq!(digits, format!("{:0>99}", 60_001 - held / 100));
        app.shutdown().await;
    }
}
