//! 期望值由 scripts/pi_todo_fixtures.mjs 驱动原扩展生成。
use ahx_core::{
    Boundary, Entry, EntryPayload, History, Message, Plugin, SessionId, Tool, ToolContext,
    ToolOutput, ToolResultMessage,
};
use ahx_todo::TodoPlugin;
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/pi_todo.json")).unwrap()
}

fn tool(plugin: &TodoPlugin) -> Box<dyn Tool> {
    plugin.tools().pop().unwrap()
}

async fn call(plugin: &TodoPlugin, input: &Value) -> Result<ToolOutput, String> {
    let context = ToolContext::new(SessionId::now_v7(), "/workspace".into());
    tool(plugin)
        .execute(input.clone(), context)
        .await
        .map_err(|error| error.to_string())
}

fn result_entry(index: usize, output: &ToolOutput, is_error: bool) -> Entry {
    Entry {
        id: format!("{index:08x}"),
        parent_id: index.checked_sub(1).map(|parent| format!("{parent:08x}")),
        timestamp: "2026-12-22T00:00:00.000Z".into(),
        timestamp_ms: 0,
        payload: EntryPayload::Message(Message::ToolResult(ToolResultMessage {
            tool_call_id: format!("call-{index}"),
            tool_name: "todo".into(),
            content: output.content.clone(),
            details: output.details.clone(),
            is_error,
            asked: Vec::new(),
        })),
    }
}

fn plan(task: &str) -> Value {
    json!({"action":"set", "phases":[
        {"name":"A", "tasks":[{"name":task, "description":"detail"}]}
    ]})
}

fn panel(plugin: &TodoPlugin) -> Vec<String> {
    let lines = plugin.view().panel;
    lines.into_iter().map(|line| line.text).collect()
}

#[test]
fn definition_and_prompt_match_the_extension() {
    let tool = tool(&TodoPlugin::default());
    let (definition, prompt) = (tool.definition(), tool.prompt());
    let actual = json!({
        "name":definition.name, "description":definition.description,
        "promptSnippet":prompt.snippet, "promptGuidelines":prompt.guidelines,
        "parameters":definition.parameters
    });
    assert_eq!(actual, fixture()["definition"]);
}

#[tokio::test]
async fn results_details_and_errors_match_the_extension() {
    for (name, steps) in fixture()["calls"].as_object().unwrap() {
        let plugin = TodoPlugin::default();
        for (index, step) in steps.as_array().unwrap().iter().enumerate() {
            let actual = match call(&plugin, &step["input"]).await {
                Ok(output) => json!({
                    "input":step["input"], "text":output.content, "details":output.details
                }),
                Err(error) => json!({"input":step["input"], "error":error}),
            };
            assert_eq!(&actual, step, "{name}[{index}]");
        }
    }
}

#[tokio::test]
async fn reminders_match_the_extension_request_by_request() {
    for (name, runs) in fixture()["reminders"].as_object().unwrap() {
        let plugin = TodoPlugin::default();
        let (mut output_tokens, mut compacted) = (0, false);
        for (run, requests) in runs.as_array().unwrap().iter().enumerate() {
            for (index, request) in requests.as_array().unwrap().iter().enumerate() {
                let messages = plugin.on_boundary(&Boundary::Request {
                    round: index + 1,
                    output_tokens,
                    compacted,
                });
                let expected = request["reminder"].as_str();
                let actual = messages.first().map(|message| message.content.as_str());
                assert_eq!(actual, expected, "{name}[{run}][{index}]");
                assert!(messages.iter().all(|message| !message.display));

                for input in request["calls"].as_array().into_iter().flatten() {
                    call(&plugin, input).await.unwrap();
                }
                output_tokens = request["output"].as_u64().unwrap();
                compacted = request["compact"] == true;
            }
        }
    }
}

#[tokio::test]
async fn plan_is_restored_from_the_latest_usable_result_on_the_branch() {
    let source = TodoPlugin::default();
    let first = call(&source, &plan("first")).await.unwrap();
    let second = call(&source, &plan("second")).await.unwrap();
    let mut broken = second.clone();
    broken.details.as_mut().unwrap()["state"]["phases"][0]["tasks"] = json!([]);

    let plugin = TodoPlugin::default();
    let branch = [
        result_entry(0, &first, false),
        result_entry(1, &second, true),
        result_entry(2, &broken, false),
    ];
    plugin.load_branch(History {
        context: &branch,
        ..History::default()
    });
    assert_eq!(panel(&plugin), ["1. A · 0/1", "   ○ first"]);

    plugin.load_branch(History::default());
    assert!(panel(&plugin).is_empty());
    assert_eq!(
        call(&plugin, &json!({"action":"view"}))
            .await
            .unwrap()
            .content,
        "No todo tasks."
    );
}

#[tokio::test]
async fn finished_plan_from_an_old_session_is_not_shown() {
    let source = TodoPlugin::default();
    call(&source, &plan("only")).await.unwrap();
    let done = json!({"action":"transition", "transitions":[
        {"phase":"A", "task":"only", "status":"completed"}
    ]});
    let output = call(&source, &done).await.unwrap();
    assert_eq!(panel(&source), ["1. A · 1/1", "   1 项完成"]);

    let plugin = TodoPlugin::default();
    plugin.load_branch(History {
        context: &[result_entry(0, &output, false)],
        ..History::default()
    });
    assert!(panel(&plugin).is_empty());
}
