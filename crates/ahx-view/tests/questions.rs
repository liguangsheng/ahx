use ahx_view::question::{Answer, Question, Questions, Reply};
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
    let user = async {
        let first = shown(&questions, "one").await;
        assert!(questions.answer(first, chose(1)));
        assert!(!questions.answer(first, chose(0)), "只能回答一次");
        let second = shown(&questions, "two").await;
        assert!(questions.answer(second, chose(2)));
    };
    let (one, two, ()) = tokio::join!(
        questions.ask(question("one")),
        questions.ask(question("two")),
        user
    );
    assert_eq!((one, two), (chose(1), chose(2)));
    assert!(questions.pending().is_none());
}

#[tokio::test]
async fn question_is_withdrawn_when_nobody_waits_for_it() {
    let questions = Questions::default();
    let patience = Duration::from_millis(20);
    let user = shown(&questions, "one");
    let asking = tokio::time::timeout(patience, questions.ask(question("one")));
    let (reply, id) = tokio::join!(asking, user);
    assert!(reply.is_err());
    assert!(questions.pending().is_none());
    assert!(!questions.answer(id, chose(0)));

    let waited = questions.waited();
    assert!(waited >= patience);
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(questions.waited(), waited, "没有问题时不再计时");
}
