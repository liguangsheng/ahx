//! 派活、等待、插话、停下，以及换分支或续接之后补上没送到的报告。

use ahx_agent::{
    AgentPlugin, ModelChoice, Options, Role as AgentRole, from_user, notice, said_by_user,
    tool_view,
};
use ahx_core::{
    Agent, AgentConfig, AgentEvent, AgentQueue, AssistantMessage, Boundary, CancellationToken,
    CompletionRequest, ContentBlock, CustomMessage, Entry, EntryPayload, History, Message, Model,
    ModelError, Plugin, SessionId, StopReason, TextSink, Tool, ToolContext, ToolOutput,
    ToolRegistry, ToolResultMessage, TurnResult, Usage, async_trait,
};
use ahx_crew::{Crew, Ending, Hired, Order, Recruiter, Report, Stopper, Tools, Words};
use ahx_view::{Call, Output, Record, Role, Stage};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

/// 放行后回答 `did <任务>`；任务是 `fail` 时出错。
struct Scripted(String, Arc<Semaphore>);

#[async_trait]
impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        self.1.acquire().await.unwrap().forget();
        if self.0 == "fail" {
            return Err(ModelError::Response("bad request".into()));
        }
        Ok(AssistantMessage {
            api: None,
            provider: None,
            model: None,
            content: vec![ContentBlock::Text {
                text: format!("did {}", self.0),
                text_signature: None,
            }],
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
        })
    }
}

struct Office {
    gate: Arc<Semaphore>,
    orders: Mutex<Vec<Order>>,
    /// 以前派出、已经结束的。
    past: Mutex<Vec<Report>>,
}

struct Desk(Arc<Office>);

fn order(label: &str, task: &str) -> Order {
    Order {
        label: label.into(),
        role: "general".into(),
        instructions: String::new(),
        tools: Tools::All,
        model: None,
        thinking: None,
        task: task.into(),
    }
}

impl Recruiter for Desk {
    fn hire(&self, _: &str, order: &Order) -> Result<Hired, String> {
        self.0.orders.lock().unwrap().push(order.clone());
        let model = Scripted(order.task.clone(), Arc::clone(&self.0.gate));
        Ok(Hired {
            agent: Agent::new(model, ToolRegistry::new(), AgentConfig::default()),
            model: order.model.clone(),
            transcript: None,
        })
    }

    /// 接回来的把新的话当任务。
    fn recall(&self, id: &str) -> Result<Hired, String> {
        let past = self.past(id).unwrap();
        self.hire(id, &order(&past.label, "again"))
    }

    fn heard(&self, _: &str, _: &AgentEvent) {}

    fn closed(&self, _: &str, _: &mut Agent, _: &TurnResult, _: &Ending, _: Duration) {}

    fn past(&self, id: &str) -> Option<Report> {
        let past = self.0.past.lock().unwrap();
        past.iter().find(|report| report.id == id).cloned()
    }
}

struct Rig {
    plugin: AgentPlugin,
    crew: Crew,
    parent: AgentQueue,
    office: Arc<Office>,
}

fn rig(background: bool) -> Rig {
    equipped(Options {
        background,
        ..Options::default()
    })
}

fn equipped(options: Options) -> Rig {
    let (crew, parent) = (Crew::default(), AgentQueue::default());
    let office = Arc::new(Office {
        gate: Arc::new(Semaphore::new(0)),
        orders: Mutex::default(),
        past: Mutex::default(),
    });
    crew.set_recruiter(Arc::new(Desk(Arc::clone(&office))));
    crew.report_to(parent.clone());
    Rig {
        plugin: AgentPlugin::new(crew.clone(), options),
        crew,
        parent,
        office,
    }
}

impl Rig {
    fn tool(&self, name: &str) -> Box<dyn Tool> {
        let mut tools = self.plugin.tools().into_iter();
        tools.find(|tool| tool.definition().name == name).unwrap()
    }

    async fn call(&self, name: &str, input: Value) -> Result<ToolOutput, String> {
        let context = ToolContext::new(SessionId::now_v7(), "/work".into());
        let result = self.tool(name).execute(input, context).await;
        result.map_err(|error| error.to_string())
    }

    async fn start(&self, task: &str) -> ToolOutput {
        let input = json!({"description": "Do it", "prompt": task});
        self.call("agent", input).await.unwrap()
    }

    fn boundary(&self, compacted: bool) -> Vec<CustomMessage> {
        self.plugin.on_boundary(&Boundary::Request {
            round: 1,
            output_tokens: 0,
            compacted,
        })
    }

    fn orders(&self) -> Vec<Order> {
        self.office.orders.lock().unwrap().clone()
    }
}

fn agent_id(output: &ToolOutput) -> String {
    let details = output.details.as_ref().unwrap();
    details["agent"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn starts_in_the_background_and_says_what_to_expect() {
    let rig = rig(true);
    let output = rig.start("task").await;
    let id = agent_id(&output);
    let started = format!("Started subagent {id} in the background. Its report will arrive");
    assert!(output.content.starts_with(&started), "{}", output.content);
    assert!(output.content.contains("end your turn"));
    let order = &rig.orders()[0];
    assert_eq!(
        (order.role.as_str(), order.label.as_str()),
        ("general", "Do it")
    );
    assert_eq!((order.task.as_str(), &order.tools), ("task", &Tools::All));
    assert!(order.instructions.starts_with("You are a subagent."));

    rig.office.gate.add_permits(1);
    while !rig.parent.has_notices() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert_eq!(rig.crew.reported()[0].ending, Ending::Completed);
    // 收回时按这个来源找。
    rig.parent.withdraw("agent");
    assert!(rig.crew.reported().is_empty());
}

#[tokio::test]
async fn read_only_role_loses_the_editing_tools() {
    let rig = rig(true);
    // Claude Code 的叫法和大小写都认。
    for name in ["explore", "Explore", "Plan"] {
        let input = json!({"description": "Look", "prompt": "x", "subagent_type": name});
        rig.call("agent", input).await.unwrap();
    }
    for order in rig.orders() {
        assert_eq!(order.role, "explore");
        assert_eq!(
            order.tools,
            Tools::Except(vec!["edit".into(), "write".into()])
        );
        assert!(order.instructions.contains("read-only"));
    }
    let input = json!({"prompt": "x", "subagent_type": "general-purpose"});
    rig.call("agent", input).await.unwrap();
    assert_eq!(rig.orders()[3].role, "general");
}

#[tokio::test]
async fn bad_input_is_explained() {
    let rig = rig(true);
    let input = json!({"description": "x"});
    assert_eq!(
        rig.call("agent", input).await.unwrap_err(),
        "prompt is required"
    );
    let input = json!({"description": "x", "prompt": "y", "subagent_type": "vision"});
    assert_eq!(
        rig.call("agent", input).await.unwrap_err(),
        "Unknown subagent type \"vision\". Available: general, explore"
    );
    assert_eq!(
        rig.call("agent_stop", json!({"agent": "nope"}))
            .await
            .unwrap_err(),
        "Subagent \"nope\" is not running; it may have finished already. No subagent is running."
    );
    // 没写任务名时取任务的开头。
    rig.call("agent", json!({"prompt": "Look at a.rs\nthen b.rs"}))
        .await
        .unwrap();
    assert_eq!(rig.orders()[0].label, "Look at a.rs");
}

#[tokio::test]
async fn waiting_returns_the_report_itself() {
    let rig = rig(true);
    rig.office.gate.add_permits(2);
    // 有的模型把布尔值写成字符串。
    for wait in [json!(false), json!("false")] {
        let input = json!({"description": "Do it", "prompt": "task", "run_in_background": wait});
        let output = rig.call("agent", input).await.unwrap();
        let (head, report) = output.content.split_once("\n\n").unwrap();
        assert_eq!(report, "did task");
        let id = agent_id(&output);
        assert_eq!(
            head,
            format!(
                "[subagent {id} \"Do it\" finished · 0 tool calls · 0s]\nThis is the subagent's report, not a message from the user."
            )
        );
    }
    assert!(!rig.parent.has_notices());

    rig.office.gate.add_permits(1);
    let input = json!({"description": "Do it", "prompt": "fail", "run_in_background": false});
    let error = rig.call("agent", input).await.unwrap_err();
    assert!(error.contains("failed · 0 tool calls"), "{error}");
    assert!(error.contains("\nError: "), "{error}");
    assert!(error.ends_with("(no text output)"), "{error}");
}

/// 打印和 JSON 模式没有后台，也不提它。
#[tokio::test]
async fn without_a_background_it_always_waits() {
    let rig = rig(false);
    let definition = rig.tool("agent").definition();
    assert!(!definition.description.contains("background"));
    let properties = &definition.parameters["properties"];
    assert!(properties["run_in_background"].is_null());

    rig.office.gate.add_permits(1);
    let input = json!({"description": "Do it", "prompt": "task", "run_in_background": true});
    let output = rig.call("agent", input).await.unwrap();
    assert!(output.content.ends_with("did task"));
}

#[tokio::test]
async fn user_message_ends_the_wait_but_not_the_work() {
    let rig = rig(true);
    let input = json!({"description": "Do it", "prompt": "task", "run_in_background": false});
    let waiting = rig.call("agent", input);
    let speak = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!rig.crew.list()[0].background);
        rig.parent.steer("by the way");
    };
    let (output, ()) = tokio::join!(waiting, speak);
    let output = output.unwrap();
    assert!(output.content.contains("moved to the background"));
    assert_eq!(output.details.unwrap()["state"], "background");
    assert!(rig.crew.list()[0].background);

    rig.office.gate.add_permits(1);
    while !rig.parent.has_notices() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test]
async fn interrupting_the_wait_stops_it() {
    let rig = rig(true);
    let cancellation = CancellationToken::new();
    let context =
        ToolContext::with_cancellation(SessionId::now_v7(), "/work".into(), cancellation.clone());
    let input = json!({"description": "Do it", "prompt": "task", "run_in_background": false});
    let tool = rig.tool("agent");
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        cancellation.cancel();
    };
    let (result, ()) = tokio::join!(tool.execute(input, context), cancel);
    assert_eq!(result.unwrap_err().to_string(), "cancelled");
    assert!(rig.crew.list().is_empty());
    assert!(!rig.parent.has_notices());
}

#[tokio::test]
async fn stopping_brings_back_the_last_words() {
    let rig = rig(true);
    let id = agent_id(&rig.start("task").await);
    let output = rig.call("agent_stop", json!({"agent": id})).await.unwrap();
    assert!(
        output
            .content
            .starts_with(&format!("[subagent {id} \"Do it\" was stopped")),
        "{}",
        output.content
    );
    assert_eq!(output.details.unwrap()["state"], "stopped");
    // 不再另送一条通知。
    assert!(!rig.parent.has_notices());
}

#[tokio::test]
async fn sending_reaches_a_running_one_or_wakes_a_finished_one() {
    let rig = rig(true);
    let id = agent_id(&rig.start("task").await);
    let input = json!({"agent": id, "message": "look left"});
    let output = rig.call("agent_send", input).await.unwrap();
    let text = "is still running and will read the message before its next step.";
    assert_eq!(output.content, format!("Subagent {id} {text}"));
    // 报告还是会送来，续接时据此知道有没有漏掉。
    assert_eq!(output.details.unwrap()["state"], "background");

    *rig.office.past.lock().unwrap() = vec![past("a1", Ending::Completed)];
    let input = json!({"agent": "a1", "message": "and then?"});
    let output = rig.call("agent_send", input.clone()).await.unwrap();
    let text = "Subagent a1 is continuing in the background. Its report will arrive";
    assert!(output.content.starts_with(text), "{}", output.content);
    assert_eq!(output.details.as_ref().unwrap()["label"], "Do it");
    assert_eq!(rig.crew.list().len(), 2);

    // 也可以等。
    rig.crew.stop_all(Stopper::User);
    while !rig.crew.list().is_empty() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    rig.office.gate.add_permits(1);
    let mut wait = input;
    wait["run_in_background"] = false.into();
    let output = rig.call("agent_send", wait).await.unwrap();
    assert!(
        output
            .content
            .starts_with("[subagent a1 \"Do it\" finished"),
        "{}",
        output.content
    );

    for (input, expected) in [
        (json!({"message": "x"}), "agent is required"),
        (
            json!({"agent": "a1", "message": " "}),
            "message is required",
        ),
        (
            json!({"agent": "zz", "message": "x"}),
            "There is no subagent \"zz\" in this session.",
        ),
    ] {
        assert_eq!(rig.call("agent_send", input).await.unwrap_err(), expected);
    }
}

/// 角色文件里的排在自带的后面，同名时取代自带的；通用的几条规矩都带着。
#[tokio::test]
async fn role_files_add_and_replace_roles() {
    let role = |name: &str, model: Option<&str>| AgentRole {
        name: name.into(),
        description: format!("custom {name}"),
        instructions: "Only look.".into(),
        tools: Tools::Only(vec!["read".into()]),
        model: model.map(str::to_owned),
        thinking: None,
    };
    let rig = equipped(Options {
        background: true,
        roles: vec![role("explore", None), role("vision", Some("opus"))],
        models: Vec::new(),
    });
    let schema = rig.tool("agent").definition().parameters;
    let types = &schema["properties"]["subagent_type"];
    assert_eq!(types["enum"], json!(["general", "explore", "vision"]));
    let about = types["description"].as_str().unwrap();
    assert!(
        about.ends_with("explore: custom explore. vision: custom vision"),
        "{about}"
    );
    // 没有可选的模型时不提它。
    assert!(schema["properties"]["model"].is_null());

    for name in ["explore", "Vision"] {
        let input = json!({"description": "Look", "prompt": "x", "subagent_type": name});
        rig.call("agent", input).await.unwrap();
    }
    let orders = rig.orders();
    for order in &orders {
        assert!(order.instructions.starts_with("You are a subagent."));
        assert!(order.instructions.ends_with("\n\nOnly look."));
        assert_eq!(order.tools, Tools::Only(vec!["read".into()]));
    }
    assert_eq!(orders[0].model, None);
    assert_eq!(orders[1].model.as_deref(), Some("opus"));
}

#[tokio::test]
async fn a_model_can_be_named_for_one_task() {
    let models = [("opus", true), ("flash", false)].map(|(name, reads_images)| ModelChoice {
        name: name.into(),
        reads_images,
    });
    let rig = equipped(Options {
        background: true,
        models: models.into(),
        ..Options::default()
    });
    let schema = rig.tool("agent").definition().parameters;
    let model = &schema["properties"]["model"];
    assert_eq!(model["enum"], json!(["opus", "flash"]));
    let about = model["description"].as_str().unwrap();
    assert!(about.ends_with("These can read images: opus."), "{about}");

    let input = json!({"description": "Look", "prompt": "x", "model": "opus"});
    rig.call("agent", input).await.unwrap();
    assert_eq!(rig.orders()[0].model.as_deref(), Some("opus"));
}

fn entry(payload: EntryPayload) -> Entry {
    Entry {
        id: ahx_core::new_entry_id(|_| false),
        parent_id: None,
        timestamp: String::new(),
        timestamp_ms: 0,
        payload,
    }
}

/// 工具结果在会话里的样子。
fn result(output: &ToolOutput) -> Entry {
    entry(EntryPayload::Message(Message::ToolResult(
        ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: "agent".into(),
            content: output.content.clone(),
            details: output.details.clone(),
            is_error: false,
        },
    )))
}

fn custom(message: &CustomMessage) -> Entry {
    entry(EntryPayload::Message(Message::Custom(message.clone())))
}

fn past(id: &str, ending: Ending) -> Report {
    Report {
        id: id.into(),
        role: "general".into(),
        label: "Do it".into(),
        model: None,
        ending,
        text: "found it".into(),
        tools: 3,
        tokens: 0,
        took: Duration::from_secs(130),
        transcript: None,
        told: Vec::new(),
    }
}

/// 续接，或者跳到报告送到之前：补上没见到的报告，只补一次。
#[tokio::test]
async fn missed_reports_are_delivered_with_the_next_request() {
    let source = rig(true);
    let launched = [source.start("a").await, source.start("b").await];
    let ids = launched.each_ref().map(agent_id);
    let entries = launched.each_ref().map(result);

    let rig = rig(true);
    *rig.office.past.lock().unwrap() = vec![past(&ids[0], Ending::Completed)];
    let load = |context: &[Entry]| {
        rig.plugin.load_branch(History {
            context,
            ..History::default()
        });
    };
    load(&entries);
    let messages = rig.boundary(false);
    assert_eq!(messages.len(), 2);
    assert!(messages.iter().all(|message| message.display));
    let head = format!(
        "[subagent {} \"Do it\" finished · 3 tool calls · 2m 10s]",
        ids[0]
    );
    assert!(
        messages[0].content.starts_with(&head),
        "{}",
        messages[0].content
    );
    assert!(messages[0].content.ends_with("\n\nfound it"));
    // 记录找不到的，只能说没做完。
    assert!(
        messages[1]
            .content
            .contains("was stopped before it finished")
    );
    assert!(rig.boundary(false).is_empty());

    // 报告也在这条分支上的，不再提。
    let mut both = entries.to_vec();
    both.extend(messages.iter().map(custom));
    load(&both);
    assert!(rig.boundary(false).is_empty());

    // 派出它的那次调用已经压缩掉的，早就有了交代。
    rig.plugin.load_branch(History {
        earlier_results: &entries,
        context: &[],
    });
    assert!(rig.boundary(false).is_empty());
}

#[tokio::test]
async fn compaction_reminds_the_model_what_is_still_running() {
    let rig = rig(true);
    assert!(rig.boundary(true).is_empty());
    let output = rig.start("task").await;
    let id = agent_id(&output);
    assert!(rig.boundary(false).is_empty());

    let reminder = rig.boundary(true).pop().unwrap();
    assert!(!reminder.display);
    assert!(reminder.content.ends_with(&format!("\n- {id} \"Do it\"")));

    // 派出它的调用压缩掉之后，这句提醒就是它还没交报告的凭据。
    let context = [custom(&reminder)];
    let history = History {
        earlier_results: &[result(&output)],
        context: &context,
    };
    rig.plugin.load_branch(history);
    assert!(rig.boundary(false).is_empty(), "还在跑，不用补");
    rig.crew.stop_all(Stopper::User);
    while !rig.crew.list().is_empty() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    rig.plugin.load_branch(history);
    assert_eq!(rig.boundary(false).len(), 1);
}

#[tokio::test]
async fn leaving_the_branch_stops_them() {
    let rig = rig(true);
    let kept = rig.start("a").await;
    rig.start("b").await;
    rig.plugin.load_branch(History {
        context: &[result(&kept)],
        ..History::default()
    });
    let stopping: Vec<_> = rig.crew.list().iter().map(|m| m.stopping).collect();
    assert_eq!(stopping, [false, true]);
    rig.plugin.load_branch(History::default());
    assert!(rig.crew.list().iter().all(|member| member.stopping));
}

fn shown(name: &str, arguments: Value, text: &str, details: Value, expanded: bool) -> Record {
    let call = Call {
        arguments: &arguments,
        output: (!details.is_null()).then_some(Output {
            text,
            details: &details,
        }),
        failed: false,
        expanded,
    };
    tool_view(name).unwrap()(&call).unwrap()
}

fn rows(record: &Record) -> Vec<String> {
    let text = |row: &ahx_view::Row| row.text.iter().map(|part| &*part.text).collect();
    record.rows.iter().map(text).collect()
}

#[test]
fn record_shows_what_it_does_and_how_it_went() {
    let input =
        json!({"description": "Map it", "prompt": "Map\nthe crate", "subagent_type": "explore"});
    let details = |state: &str| {
        json!({
            "agent": "a1", "role": "explore", "label": "Map it", "state": state,
            "tools": 12, "tokens": 45_200
        })
    };

    let record = shown("agent", input.clone(), "", Value::Null, false);
    assert_eq!(
        (record.stage, rows(&record)),
        (Stage::Lasting, vec!["Agentexplore  Map it".into()])
    );

    // 正在做什么写在名单里，这里只有一行。
    let record = shown("agent", input.clone(), "", details("running"), false);
    assert_eq!(record.rows.len(), 1);
    assert_eq!(record.result.unwrap().text, "12 tools · 45k tokens");

    // 刚派到后台的，展开只有任务；还不知道有几步，也点得进去。
    let text = "Started subagent a1 in the background.";
    let mut launched = details("background");
    (launched["tools"], launched["tokens"]) = (0.into(), 0.into());
    let record = shown("agent", input.clone(), text, launched, true);
    let expected = ["in background", "… steps", "Map", "the crate"];
    assert_eq!(rows(&record)[1..], expected);
    let inside = |record: &Record| record.rows.iter().find_map(|row| row.subagent.clone());
    assert_eq!(inside(&record).as_deref(), Some("a1"));

    // 晚到的报告没有参数，展开是报告原文，不含写给模型看的开头。
    let mut done = details("finished");
    done["tookMs"] = 80_000.into();
    let text =
        "[subagent a1 \"Map it\" finished]\nThis is the report.\n\nOne entry point.\n\nDone.";
    let record = shown("agent", Value::Null, text, done, true);
    assert_eq!(
        rows(&record)[1..],
        [
            "12 tools · 45k tokens",
            "… 12 steps",
            "One entry point.",
            "",
            "Done."
        ]
    );
    assert_eq!(inside(&record).as_deref(), Some("a1"));
    assert_eq!(record.took, Some(Duration::from_secs(80)));

    let text = "[subagent a1 \"Map it\" failed]\nError: quota exceeded\nBelow…\n\n(no text output)";
    let record = shown("agent", Value::Null, text, details("failed"), false);
    let reason = record.result.unwrap();
    assert_eq!(
        (reason.role, reason.text.as_str()),
        (Role::Error, "quota exceeded")
    );

    // 等着的那个出错时只有文字，编号写在开头。
    let call = Call {
        arguments: &input,
        output: Some(Output {
            text,
            details: &Value::Null,
        }),
        failed: true,
        expanded: true,
    };
    let record = tool_view("agent").unwrap()(&call).unwrap();
    assert_eq!(inside(&record).as_deref(), Some("a1"));
    // 还没派出就被拒绝的，没有里面可看。
    let refused = Call {
        output: Some(Output {
            text: "Unknown subagent type",
            details: &Value::Null,
        }),
        ..call
    };
    let record = tool_view("agent").unwrap()(&refused).unwrap();
    assert_eq!(inside(&record), None);

    let record = shown(
        "agent_stop",
        json!({"agent": "a1"}),
        text,
        details("stopped"),
        false,
    );
    assert_eq!(rows(&record), ["StopMap it"]);
    assert_eq!(record.stage, Stage::Step);

    let sent = json!({"agent": "a1", "message": "And the tests?"});
    let record = shown("agent_send", sent.clone(), "", Value::Null, false);
    assert_eq!(rows(&record), ["Messagea1"]);
    let mut background = details("background");
    background["model"] = "opus".into();
    let record = shown("agent_send", sent, "Subagent a1…", background, true);
    assert_eq!(
        rows(&record),
        [
            "Messageexplore  Map it",
            "opus · in background · 12 tools · 45k tokens",
            "… 12 steps",
            "And the tests?"
        ]
    );
}

#[test]
fn words_from_the_user_are_marked_and_can_be_told_apart() {
    let Words::User { text, message } = from_user("look left\n\nthen right") else {
        panic!("应当是用户说的");
    };
    assert_eq!(text, "look left\n\nthen right");
    // 前面写明是谁说的，以及回答之后还要接着做。
    let (about, words) = message.content.split_once("\n\n").unwrap();
    assert_eq!(words, text);
    assert!(about.starts_with("The user wrote this to you directly."));
    assert!(about.contains("this does not end your task"));
    assert_eq!(said_by_user(&message), Some(text.as_str()));
    let report = notice(&past("a1", Ending::Completed));
    assert_eq!(said_by_user(&report), None);
}

/// 派活的一方没听到用户说了什么，报告里写明。
#[test]
fn a_report_quotes_what_the_user_told_it() {
    let mut report = past("a1", Ending::Completed);
    report.told = vec!["look left\n\nthen right".into(), "字".repeat(2_000)];
    let message = notice(&report);
    let (head, body) = message.content.split_once("\n\n").unwrap();
    assert_eq!(body, "found it");
    let (note, long) = head.rsplit_once("\n>\n").unwrap();
    let expected = "This is the subagent's report, not a message from the user.\nThe user spoke to it directly:\n> look left\n>\n> then right";
    assert!(note.ends_with(expected), "{note}");
    assert!(long.starts_with("> 字字") && long.ends_with("字 …"));
    assert!(long.len() < 2_100, "{}", long.len());

    // 展开后仍然只有报告原文。
    let details = message.details.unwrap();
    let record = shown("agent", Value::Null, &message.content, details, true);
    assert_eq!(rows(&record)[1..], ["3 tools", "… 3 steps", "found it"]);
}
