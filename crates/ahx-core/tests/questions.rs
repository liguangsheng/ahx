//! 工具向用户提问：排队、撤回，以及没有人能回答的情形。

use ahx_core::{
    Answer, CancellationToken, Question, Questions, Reply, SessionId, ToolContext, ToolError,
};
use std::time::Duration;

fn question(text: &str) -> Vec<Question> {
    vec![Question {
        text: text.into(),
        ..Question::default()
    }]
}

fn chose(option: usize) -> Reply {
    Reply {
        answers: vec![Some(Answer {
            chosen: vec![option],
            ..Answer::default()
        })],
        ..Reply::default()
    }
}

fn context(cancellation: &CancellationToken) -> ToolContext {
    ToolContext::with_cancellation(SessionId::nil(), "/".into(), cancellation.clone())
}

/// 等到最前面的是这个问题，返回它的编号。
async fn shown(questions: &Questions, text: &str) -> u64 {
    loop {
        if let Some((id, asked)) = questions.pending()
            && asked[0].text == text
        {
            return id;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test]
async fn questions_are_answered_one_group_at_a_time() {
    let questions = Questions::default();
    let context = context(&CancellationToken::new()).with_questions(questions.clone());
    let user = async {
        let first = shown(&questions, "one").await;
        assert!(questions.answer(first, chose(1)));
        assert!(!questions.answer(first, chose(0)), "只能回答一次");
        let second = shown(&questions, "two").await;
        assert!(questions.answer(second, chose(2)));
    };
    let (one, two, ()) = tokio::join!(
        context.ask(question("one")),
        context.ask(question("two")),
        user
    );
    assert_eq!((one.unwrap(), two.unwrap()), (chose(1), chose(2)));
    assert!(questions.pending().is_none());
}

#[tokio::test]
async fn cancelling_the_turn_withdraws_the_question() {
    let questions = Questions::default();
    let cancellation = CancellationToken::new();
    let context = context(&cancellation).with_questions(questions.clone());
    let user = async {
        let id = shown(&questions, "one").await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancellation.cancel();
        id
    };
    let (reply, id) = tokio::join!(context.ask(question("one")), user);
    assert!(reply.is_err());
    assert!(questions.pending().is_none());
    assert!(!questions.answer(id, chose(0)));

    let waited = questions.waited();
    assert!(waited >= Duration::from_millis(20));
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(questions.waited(), waited, "没有问题时不再计时");
}

#[tokio::test]
async fn asking_fails_at_once_when_nobody_can_answer() {
    let context = context(&CancellationToken::new());
    let reply = tokio::time::timeout(Duration::from_secs(1), context.ask(question("one"))).await;
    assert!(matches!(reply, Ok(Err(ToolError::Direct(_)))));
}
