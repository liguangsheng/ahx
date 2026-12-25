use super::{ask::QUIET, *};
use crate::test_support::{Screen, app_and_questions, ctrl, press, type_text};
use ahx_host::view::question::{Answer, Question, QuestionOption, Reply};
use crossterm::event::{Event, KeyCode};
use tokio::task::JoinHandle;

fn question(text: &str, multiple: bool) -> Question {
    let option = |label: &str| QuestionOption {
        label: label.into(),
        ..QuestionOption::default()
    };
    Question {
        text: text.into(),
        options: vec![option("甲"), option("乙")],
        multiple,
        ..Question::default()
    }
}

/// 工具在另一个任务里提问，返回等回答的句柄。
async fn ask(questions: &Questions, asked: Vec<Question>) -> JoinHandle<Reply> {
    let questions = questions.clone();
    let task = tokio::spawn(async move { questions.ask(asked).await });
    tokio::task::yield_now().await;
    task
}

fn answer(chosen: &[usize], text: Option<&str>) -> Option<Answer> {
    Some(Answer {
        chosen: chosen.to_vec(),
        text: text.map(str::to_owned),
        note: None,
    })
}

#[tokio::test]
async fn dialog_waits_until_the_user_stops_typing() {
    let (mut app, questions) = app_and_questions();
    type_text(&mut app, "草稿").await;
    let task = ask(&questions, vec![question("哪个？", false)]).await;

    assert!(!app.poll_questions());
    type_text(&mut app, "1").await;
    assert!(app.main.dialog.is_none() && !app.bell, "手上的数字还是草稿");

    app.last_typed = app.last_typed.map(|at| at - QUIET);
    assert!(app.poll_questions() && app.bell);
    press(&mut app, KeyCode::Char('1')).await;
    let reply = task.await.unwrap();
    assert_eq!(reply.answers, [answer(&[0], None)]);
    assert_eq!(app.main.editor.text(), "草稿1", "草稿原样保留");
}

#[tokio::test]
async fn groups_are_shown_one_after_another_and_withdrawn_with_the_turn() {
    let (mut app, questions) = app_and_questions();
    let first = ask(&questions, vec![question("第一组？", false)]).await;
    let second = ask(&questions, vec![question("第二组？", false)]).await;
    app.poll_questions();
    assert!(Screen::of(&mut app, 80, 24).contains("第一组？"));
    press(&mut app, KeyCode::Esc).await;
    assert!(first.await.unwrap().cancelled);

    app.poll_questions();
    assert!(Screen::of(&mut app, 80, 24).contains("第二组？"));
    second.abort();
    assert!(second.await.is_err());
    assert!(app.poll_questions() && app.main.dialog.is_none());
}

#[tokio::test]
async fn tab_leaves_a_half_written_answer_and_keeps_it() {
    let (mut app, questions) = app_and_questions();
    let asked = vec![question("单选？", false), question("多选？", true)];
    let task = ask(&questions, asked).await;
    app.poll_questions();
    for (own_row, text) in [('3', "写了一半"), ('3', "也选上")] {
        press(&mut app, KeyCode::Char(own_row)).await;
        type_text(&mut app, text).await;
        press(&mut app, KeyCode::Tab).await;
    }

    // 单选没按 Enter 就不算回答，草稿还在；多选写了就算。
    let screen = Screen::of(&mut app, 80, 24);
    assert!(screen.contains("remaining questions before submitting: Q1"));
    press(&mut app, KeyCode::Tab).await;
    assert!(Screen::of(&mut app, 80, 24).contains("3. 写了一半"));
    press(&mut app, KeyCode::BackTab).await;
    press(&mut app, KeyCode::Enter).await;
    let reply = task.await.unwrap();
    assert_eq!(reply.answers, [None, answer(&[], Some("也选上"))]);
}

#[tokio::test]
async fn question_without_options_is_answered_in_words() {
    let (mut app, questions) = app_and_questions();
    let asked = Question {
        options: Vec::new(),
        ..question("叫什么？", false)
    };
    let task = ask(&questions, vec![asked]).await;
    app.poll_questions();
    type_text(&mut app, "阿").await;
    press(&mut app, KeyCode::Up).await;
    press(&mut app, KeyCode::Down).await;
    type_text(&mut app, "新").await;
    assert!(Screen::of(&mut app, 80, 24).contains("❯ 1. 阿新"));
    press(&mut app, KeyCode::Enter).await;
    let reply = task.await.unwrap();
    assert_eq!(reply.answers, [answer(&[], Some("阿新"))]);
}

#[tokio::test]
async fn editing_goes_to_the_answer_and_scrolling_to_the_conversation() {
    let (mut app, questions) = app_and_questions();
    let long = "一行\n\n".repeat(60);
    app.main.transcript.push(Item::Reply(long));
    let task = ask(&questions, vec![question("哪个？", false)]).await;
    app.poll_questions();
    let bottom = Screen::of(&mut app, 80, 24).text();
    press(&mut app, KeyCode::PageUp).await;
    assert_ne!(Screen::of(&mut app, 80, 24).text(), bottom);

    press(&mut app, KeyCode::Up).await;
    app.handle_event(Event::Paste("粘贴\n两行".into())).await;
    ctrl(&mut app, 'g').await;
    assert!(matches!(app.detour.take(), Some(Detour::Editor(_))));
    assert_eq!(app.main.editing().expanded(), "粘贴\n两行");
    app.main.editing().set_text("改过的");
    press(&mut app, KeyCode::Enter).await;
    let reply = task.await.unwrap();
    assert_eq!(reply.answers, [answer(&[], Some("改过的"))]);
    assert!(app.main.editor.is_empty());
}

#[tokio::test]
async fn waiting_for_the_user_is_not_working_time() {
    let (mut app, questions) = app_and_questions();
    app.begin_work();
    let timer = events::Timer::start(questions.clone());
    let task = ask(&questions, vec![question("哪个？", false)]).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    app.motion.now += Duration::from_millis(60);
    app.poll_questions();
    press(&mut app, KeyCode::Char('2')).await;
    task.await.unwrap();
    assert!(app.elapsed() < Duration::from_millis(30));
    assert!(timer.elapsed() < Duration::from_millis(30));
}

/// 等上几小时也不用一直重画；同时还有命令在跑时例外，那一步在转圈。
#[tokio::test]
async fn waiting_for_an_answer_does_not_keep_the_screen_busy() {
    let start = |app: &mut App, id: &str, name: &str| {
        app.apply_event(AgentEvent::ToolCallStarted {
            call_id: id.into(),
            name: name.into(),
            arguments: serde_json::json!({}),
        });
    };
    let (mut app, questions) = app_and_questions();
    app.begin_work();
    start(&mut app, "ask", "ask_user_question");
    let task = ask(&questions, vec![question("哪个？", false)]).await;
    app.poll_questions();
    assert!(app.main.dialog.is_some() && !app.animating());
    let row = |app: &mut App| {
        let screen = Screen::of(app, 80, 24);
        let (_, row) = screen.find("Ask");
        screen.rows()[usize::from(row)].clone()
    };
    assert_eq!(row(&mut app), " │ Ask", "等用户时不转圈");

    start(&mut app, "make", "bash");
    assert!(app.animating());
    task.abort();
}
