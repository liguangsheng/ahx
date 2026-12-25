use super::*;
use ahx_question::Reply;
use std::path::PathBuf;

/// 模型 `weak` 受约束，别的不受。
fn strict(questions: Option<&Questions>) -> Strict {
    Strict::new(|model| model == Some("weak"), questions.cloned())
}

fn using(model: &str) -> ToolContext {
    let mut context = ToolContext::new(SessionId::new_v4(), PathBuf::new());
    context.model.model = Some(model.into());
    context
}

fn chosen(option: usize) -> Answer {
    Answer {
        chosen: vec![option],
        ..Answer::default()
    }
}

/// 替用户依次回答；回答完了还有问题就不理。返回问过的话。
fn answering(questions: &Questions, answers: Vec<Option<Answer>>) -> Arc<Mutex<Vec<String>>> {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (questions, seen) = (questions.clone(), Arc::clone(&asked));
    tokio::spawn(async move {
        for answer in answers {
            let (id, question) = loop {
                match questions.pending() {
                    Some(pending) => break pending,
                    None => tokio::task::yield_now().await,
                }
            };
            seen.lock().unwrap().push(question[0].text.clone());
            let cancelled = answer.is_none();
            let answers = vec![answer];
            questions.answer(
                id,
                Reply {
                    answers,
                    cancelled,
                    ..Reply::default()
                },
            );
        }
    });
    asked
}

#[tokio::test]
async fn the_user_decides_and_can_allow_a_kind_for_the_whole_session() {
    let questions = Questions::default();
    let strict = strict(Some(&questions));
    let weak = using("weak");
    let run = async |command: &str| strict.before_run(command, &weak).await;
    let answers = vec![
        Some(chosen(0)),
        None,
        Some(chosen(ONCE)),
        Some(chosen(SESSION)),
        Some(chosen(0)),
    ];
    let asked = answering(&questions, answers);

    let refused = run("git push 1").await.unwrap_err();
    let expected = "git push 1\n\n没有执行：推送要用户同意，用户没有同意。";
    assert!(refused.starts_with(expected), "{refused}");
    assert!(run("git push 2").await.is_err());
    assert_eq!(run("git push 3").await, Ok(None));
    assert_eq!(run("git push 4").await, Ok(None));
    // 推送放行了，部署照样问。
    assert_eq!(run("git push 5").await, Ok(None));
    assert!(run("make deploy").await.is_err());
    assert_eq!(run("git status").await, Ok(None));

    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked[0], "weak 要推送\n\ngit push 1");
    assert_eq!(asked.len(), 5);

    // 换个会话要重新问。
    let asked = answering(&questions, vec![Some(chosen(0))]);
    let other = using("weak");
    assert!(strict.before_run("git push", &other).await.is_err());
    assert_eq!(asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn only_the_models_it_is_told_about_are_bound() {
    let strict = strict(None);
    assert_eq!(
        strict.before_run("git push", &using("good")).await,
        Ok(None)
    );
    // 没有界面和子代理里都问不到用户。
    for strict in [strict.clone(), strict.for_subagents()] {
        let refused = strict.before_run("git push", &using("weak")).await;
        assert!(refused.unwrap_err().contains("这里问不到用户"));
    }
}

#[tokio::test(start_paused = true)]
async fn gives_up_when_nobody_answers() {
    let questions = Questions::default();
    let strict = strict(Some(&questions));
    let started = tokio::time::Instant::now();
    let refused = strict.before_run("git push", &using("weak")).await;
    assert!(refused.unwrap_err().contains("没有人应"));
    assert_eq!(started.elapsed(), PATIENCE);
    // 问题撤回了，对话框跟着关掉。
    assert!(questions.pending().is_none());
}

#[tokio::test]
async fn what_the_user_writes_reaches_the_model() {
    let questions = Questions::default();
    let strict = strict(Some(&questions));
    let own = Answer {
        text: Some("先跑测试".into()),
        ..Answer::default()
    };
    let noted = Answer {
        note: Some("推完告诉我".into()),
        ..chosen(ONCE)
    };
    answering(&questions, vec![Some(own), Some(noted)]);
    let weak = using("weak");
    assert_eq!(
        strict.before_run("git push", &weak).await.unwrap_err(),
        "git push\n\n没有执行：推送要用户同意。用户说：先跑测试"
    );
    assert_eq!(
        strict.before_run("git push", &weak).await,
        Ok(Some("用户说：推完告诉我".into()))
    );
}

/// 一条回复里同时来几条：一条一条问，第一条放行了的，后面不再问。
#[tokio::test]
async fn commands_that_arrive_together_are_asked_one_by_one() {
    let questions = Questions::default();
    let strict = strict(Some(&questions));
    let asked = answering(&questions, vec![Some(chosen(SESSION))]);
    let weak = using("weak");
    let both = tokio::join!(
        strict.before_run("git push 1", &weak),
        strict.before_run("git push 2", &weak),
    );
    assert_eq!(both, (Ok(None), Ok(None)));
    assert_eq!(asked.lock().unwrap().len(), 1);
}
