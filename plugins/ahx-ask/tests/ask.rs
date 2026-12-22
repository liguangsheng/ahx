//! 期望值由 scripts/pi_ask_fixtures.mjs 驱动原扩展生成。
use ahx_ask::AskPlugin;
use ahx_core::{
    Answer, Plugin, Question, Questions, Reply, SessionId, Tool, ToolContext, ToolError, ToolOutput,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/pi_ask.json")).unwrap()
}

fn tool() -> Box<dyn Tool> {
    AskPlugin.tools().pop().unwrap()
}

/// 调用工具，用户看到问题后给出 `reply`；同时返回用户看到的问题。
async fn call(input: &Value, reply: Reply) -> (Result<ToolOutput, ToolError>, Vec<Question>) {
    let questions = Questions::default();
    let context = ToolContext::new(SessionId::nil(), "/".into()).with_questions(questions.clone());
    let tool = tool();
    let mut working = tool.execute(input.clone(), context);
    let mut asked = Vec::new();
    loop {
        tokio::select! {
            biased;
            output = &mut working => return (output, asked),
            () = tokio::task::yield_now() => {}
        }
        if let Some((id, group)) = questions.pending() {
            asked = group.to_vec();
            questions.answer(id, reply.clone());
        }
    }
}

fn reply(value: &Value) -> Reply {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let answers = value["answers"].as_array().into_iter().flatten();
    Reply {
        answers: answers
            .map(|answer| {
                let chosen = answer["chosen"].as_array()?.iter();
                Some(Answer {
                    chosen: chosen.map(|n| n.as_u64().unwrap() as usize).collect(),
                    text: text(&answer["text"]),
                    note: text(&answer["note"]),
                })
            })
            .collect(),
        note: text(&value["note"]),
        cancelled: value["cancelled"] == true,
    }
}

#[test]
fn definition_and_prompt_match_the_extension() {
    let tool = tool();
    let (definition, prompt) = (tool.definition(), tool.prompt());
    let actual = json!({
        "name": definition.name,
        "description": definition.description,
        "parameters": definition.parameters,
        "snippet": prompt.snippet,
        "guidelines": prompt.guidelines,
    });
    assert_eq!(actual, fixture()["tool"]);
}

#[tokio::test]
async fn results_match_the_extension() {
    for case in fixture()["calls"].as_array().unwrap() {
        let (output, asked) = call(&case["args"], reply(&case["reply"])).await;
        let output = output.unwrap();
        assert_eq!(output.content, case["text"].as_str().unwrap());
        assert_eq!(output.details.as_ref(), Some(&case["details"]));
        assert_eq!(asked.is_empty(), case["reply"].is_null(), "有问题时不弹出");
    }
}

#[tokio::test]
async fn unreadable_arguments_name_the_place() {
    let two = json!([{ "label": "a" }, { "label": "b" }]);
    for (input, expected) in [
        (json!({}), "arguments: missing field `questions`"),
        (
            json!({ "questions": "text" }),
            "questions: expected an array",
        ),
        (
            json!({ "questions": [{ "title": "?", "options": two }] }),
            "questions.0: missing field `question`",
        ),
        (
            json!({ "questions": [{ "question": "?", "options": [{ "label": "a" }, {}] }] }),
            "questions.0.options.1: missing field `label`",
        ),
    ] {
        let error = call(&input, Reply::default()).await.0.err().unwrap();
        assert_eq!(error.to_string(), format!("invalid input: {expected}"));
    }
}
