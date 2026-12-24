//! 登记处：并行、排队、说话、停下、报告送给谁。

use ahx_core::{
    Agent, AgentConfig, AgentEvent, AssistantMessage, CancellationToken, CompactionSettings,
    CompletionRequest, ContentBlock, CustomMessage, Message, Model, ModelError, StopReason,
    TextSink, Tool, ToolCall, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolRegistry,
    TurnResult, Usage, async_trait,
};
use ahx_crew::{
    Crew, Ending, Hired, Order, Recruiter, Report, Sent, Spoken, Step, Stopper, Ticket, Tools,
    Words,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

/// 按任务的内容表现不同的模型：
/// `hold` 等到放行才回答，`tool` 先用一次工具、放行后再回答，`fail` 用过工具后出错，
/// `panic` 崩溃，`full` 回答完上下文就满了，其余直接回答。之后又听到别的话时回答 `heard <话>`。
struct Scripted {
    task: String,
    gate: Arc<Semaphore>,
}

#[async_trait]
impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let first = request.messages.len() == 1;
        let text = |text: String| ContentBlock::Text {
            text,
            text_signature: None,
        };
        let mut users = request.messages.iter().filter_map(|message| match message {
            Message::User(user) => Some(user.content.as_str()),
            _ => None,
        });
        let last = users.next_back().unwrap_or_default();
        let content = match self.task.as_str() {
            task if last != task => vec![text(format!("heard {last}"))],
            "hold" => {
                self.gate.acquire().await.unwrap().forget();
                vec![text("released".into())]
            }
            "tool" | "fail" if first => vec![
                text("looking".into()),
                ContentBlock::ToolCall(ToolCall {
                    id: "c".into(),
                    name: "look".into(),
                    arguments: json!({"at": "src"}),
                    thought_signature: None,
                }),
            ],
            "tool" => {
                self.gate.acquire().await.unwrap().forget();
                vec![text("did tool".into())]
            }
            "fail" => return Err(ModelError::Response("bad request".into())),
            "panic" => panic!("模型适配器崩溃"),
            task => vec![text(format!("did {task}"))],
        };
        let calls = content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolCall(_)));
        Ok(AssistantMessage {
            api: None,
            provider: Some("mock".into()),
            model: Some("scripted".into()),
            content,
            usage: Usage {
                input: if last == "full" { 1_000_000 } else { 0 },
                output: 7,
                ..Usage::default()
            },
            stop_reason: if calls {
                StopReason::ToolUse
            } else {
                StopReason::Stop
            },
            error_message: None,
        })
    }
}

struct Look;

#[async_trait]
impl Tool for Look {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "look".into(),
            description: "Look.".into(),
            parameters: json!({"type":"object"}),
        }
    }

    async fn execute(&self, _: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput {
            content: "seen".into(),
            images: vec![],
            details: None,
        })
    }
}

#[derive(Clone, Default)]
struct Office {
    gate: Option<Arc<Semaphore>>,
    /// 各次运行的结局。
    closed: Arc<Mutex<Vec<String>>>,
    /// 各个子代理的会话里先后多了什么，例如 `user:task`、`assistant:did it`。
    heard: Arc<Mutex<Vec<(String, String)>>>,
    /// 派出过的编号和任务。
    known: Arc<Mutex<Vec<(String, Order)>>>,
}

impl Office {
    fn known(&self, id: &str) -> Option<Order> {
        let known = self.known.lock().unwrap();
        let order = known.iter().find(|(known, _)| known == id);
        order.map(|(_, order)| order.clone())
    }
}

impl Recruiter for Office {
    fn hire(&self, id: &str, order: &Order) -> Result<Hired, String> {
        if order.role == "nobody" {
            return Err("no such role".into());
        }
        self.known.lock().unwrap().push((id.into(), order.clone()));
        let mut tools = ToolRegistry::new();
        tools.register_tools(vec![Box::new(Look)]).unwrap();
        let model = Scripted {
            task: order.task.clone(),
            gate: self.gate.clone().unwrap(),
        };
        let config = AgentConfig {
            compaction: CompactionSettings {
                keep_recent_tokens: 0,
                ..CompactionSettings::default()
            },
            ..AgentConfig::default()
        };
        Ok(Hired {
            agent: Agent::new(model, tools, config),
            model: None,
            transcript: Some("/sessions/x.jsonl".into()),
        })
    }

    fn heard(&self, id: &str, event: &AgentEvent) {
        let AgentEvent::MessageAdded { message } = event else {
            return;
        };
        let line = match message {
            Message::User(user) => format!("user:{}", user.content),
            Message::Custom(custom) => format!("{}:{}", custom.custom_type, custom.content),
            Message::Assistant(reply) => format!("assistant:{}", reply.text()),
            _ => return,
        };
        self.heard.lock().unwrap().push((id.into(), line));
    }

    fn closed(&self, _: &str, _: &mut Agent, result: &TurnResult, _: &Ending, _: Duration) {
        let reason = format!("{:?}", result.end_reason);
        self.closed.lock().unwrap().push(reason);
    }

    fn recall(&self, id: &str) -> Result<Hired, String> {
        let order = self.known(id).unwrap();
        self.hire(id, &order)
    }

    fn past(&self, id: &str) -> Option<Report> {
        let order = self.known(id)?;
        Some(Report {
            id: id.into(),
            role: order.role,
            label: order.label,
            model: None,
            ending: Ending::Completed,
            text: String::new(),
            tools: 0,
            tokens: 0,
            took: Duration::ZERO,
            transcript: None,
            told: Vec::new(),
        })
    }
}

/// 派活的一方，记下送到它那里的消息。
struct Reader(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl Model for Reader {
    fn name(&self) -> &str {
        "reader"
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let texts = request.messages.iter().map(|message| match message {
            Message::User(user) => user.content.clone(),
            other => format!("{other:?}"),
        });
        self.0.lock().unwrap().extend(texts);
        Err(ModelError::Response("enough".into()))
    }
}

struct Rig {
    crew: Crew,
    parent: Agent,
    read: Arc<Mutex<Vec<String>>>,
    gate: Arc<Semaphore>,
    office: Office,
}

fn rig() -> Rig {
    let gate = Arc::new(Semaphore::new(0));
    let office = Office {
        gate: Some(Arc::clone(&gate)),
        ..Office::default()
    };
    let read = Arc::new(Mutex::new(Vec::new()));
    let model = Reader(Arc::clone(&read));
    let parent = Agent::new(model, ToolRegistry::new(), AgentConfig::default());
    let crew = Crew::default();
    crew.set_recruiter(Arc::new(office.clone()));
    crew.report_to(parent.queue_handle());
    Rig {
        crew,
        parent,
        read,
        gate,
        office,
    }
}

impl Rig {
    fn start(&self, task: &str) -> Ticket {
        self.crew.start(order(task)).unwrap()
    }

    fn running(&self) -> usize {
        let list = self.crew.list();
        list.iter()
            .filter(|member| member.started.is_some())
            .count()
    }

    async fn started(&self, count: usize) {
        while self.running() < count {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    async fn settled(&self, left: usize) {
        while self.crew.list().len() > left {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// `id` 的会话里先后多了什么。
    fn heard(&self, id: &str) -> Vec<String> {
        let heard = self.office.heard.lock().unwrap();
        let own = heard.iter().filter(|(known, _)| known == id);
        own.map(|(_, line)| line.clone()).collect()
    }

    /// 送到派活的一方的通知。
    async fn delivered(&mut self) -> Vec<String> {
        let cancellation = CancellationToken::new();
        self.parent.run_queued(cancellation, |_| {}).await;
        self.read.lock().unwrap().clone()
    }
}

fn order(task: &str) -> Order {
    Order {
        label: format!("Do {task}"),
        role: "general".into(),
        instructions: String::new(),
        tools: Tools::All,
        model: None,
        thinking: None,
        task: task.into(),
    }
}

fn notice(report: &Report) -> CustomMessage {
    CustomMessage {
        custom_type: "agent".into(),
        content: format!("{}: {:?} {}", report.label, report.ending, report.text),
        display: true,
        details: None,
    }
}

/// 用户直接对它说的话。
fn from_user(text: &str) -> Words {
    Words::User {
        text: text.into(),
        message: CustomMessage {
            custom_type: "direct".into(),
            content: format!("[direct] {text}"),
            display: true,
            details: None,
        },
    }
}

#[tokio::test]
async fn reports_back_with_progress_on_the_way() {
    let rig = rig();
    let mut ticket = rig.start("tool");
    let progress = loop {
        match ticket.next().await {
            Step::Progress(progress) if progress.doing.is_some() => break progress,
            Step::Progress(_) => {}
            Step::Done(report) => panic!("{report:?}"),
        }
    };
    let doing = progress.doing.unwrap();
    assert_eq!(
        (&*doing.name, &doing.arguments),
        ("look", &json!({"at": "src"}))
    );
    assert_eq!((progress.tools, progress.background), (1, false));

    rig.gate.add_permits(1);
    let report = ticket.report().await;
    assert_eq!(report.ending, Ending::Completed);
    assert_eq!((report.text.as_str(), report.tools), ("did tool", 1));
    assert_eq!(report.label, "Do tool");
    assert_eq!(
        report.transcript.as_deref(),
        Some("/sessions/x.jsonl".as_ref())
    );

    // 用量按回复分别记下，取走一次。
    let replies = rig.crew.take_replies();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0].provider.as_deref(), Some("mock"));
    assert_eq!(replies[0].usage.output, 7);
    assert!(rig.crew.take_replies().is_empty());
    assert!(rig.crew.list().is_empty());
    assert_eq!(*rig.office.closed.lock().unwrap(), ["Completed"]);

    // 压缩也要请求模型，同样算。
    rig.start("full").report().await;
    let used = rig.crew.take_replies();
    let used: Vec<u64> = used.iter().map(|reply| reply.usage.input).collect();
    assert_eq!(used, [1_000_000, 0]);
}

#[tokio::test]
async fn failures_keep_the_last_words_and_a_crash_still_reports() {
    let rig = rig();
    let report = rig.start("fail").report().await;
    assert!(matches!(&report.ending, Ending::Failed(why) if why.contains("bad request")));
    assert_eq!(report.text, "looking");

    let report = rig.start("panic").report().await;
    assert_eq!(report.ending, Ending::Failed("the subagent crashed".into()));
    // 名额还回来了，别的照常。
    assert_eq!(rig.start("on").report().await.ending, Ending::Completed);

    let mut nobody = order("x");
    nobody.role = "nobody".into();
    assert_eq!(
        rig.crew.start(nobody).err().as_deref(),
        Some("no such role")
    );
    assert!(rig.crew.list().is_empty());
}

/// 最多八个同时跑，其余按派出的先后等着。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_eight_run_at_once_and_the_rest_wait_in_order() {
    let rig = rig();
    let tickets: Vec<_> = (0..11).map(|_| rig.start("hold")).collect();
    let waiting = |rig: &Rig| {
        let crew = rig.crew.list().into_iter();
        let waiting = crew.filter(|member| member.started.is_none());
        waiting.map(|member| member.id).collect::<Vec<_>>()
    };
    let ids: Vec<_> = tickets.iter().map(|t| t.id().to_owned()).collect();
    rig.started(8).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(waiting(&rig), ids[8..]);

    // 空出一个，轮到最早派出的那个。
    rig.gate.add_permits(1);
    rig.settled(10).await;
    rig.started(8).await;
    assert_eq!(waiting(&rig), ids[9..]);

    // 还在排队的也停得掉，不占名额。
    assert!(rig.crew.stop(&ids[10], Stopper::User));
    rig.settled(9).await;
    assert_eq!(waiting(&rig), ids[9..10]);

    rig.gate.add_permits(9);
    let mut endings = Vec::new();
    for ticket in tickets {
        endings.push(ticket.report().await.ending.clone());
    }
    let done = |ending: &&Ending| **ending == Ending::Completed;
    assert_eq!(endings.iter().filter(done).count(), 10);
    assert_eq!(endings[10], Ending::Stopped(Stopper::User));
}

#[tokio::test]
async fn background_reports_reach_the_parent_once() {
    let mut rig = rig();
    // 先交代、后结束，和先结束、后交代，都只送一次。
    let early = rig.start("hold");
    early.deliver(notice);
    assert!(rig.crew.list()[0].background);
    rig.gate.add_permits(1);
    rig.settled(0).await;

    let late = rig.start("late");
    rig.settled(0).await;
    late.deliver(notice);

    // 没有交代就丢掉凭据的，报告没人要。
    drop(rig.start("dropped"));
    rig.settled(0).await;

    assert_eq!(
        rig.delivered().await,
        ["Do hold: Completed released", "Do late: Completed did late"]
    );
}

#[tokio::test]
async fn claiming_and_stopping_hand_the_report_to_the_caller() {
    let rig = rig();
    let ticket = rig.start("hold");
    let id = ticket.id().to_owned();
    ticket.deliver(notice);

    let claimed = rig.crew.claim(&id).unwrap();
    assert!(rig.crew.stop(&id, Stopper::Parent));
    // 先按下的算数。
    rig.crew.stop(&id, Stopper::User);
    let report = claimed.report().await;
    assert_eq!(report.ending, Ending::Stopped(Stopper::Parent));
    assert!(!rig.parent.queue_handle().has_notices());

    assert!(!rig.crew.stop(&id, Stopper::User));
    assert!(rig.crew.claim(&id).is_none());
}

#[tokio::test]
async fn leaving_the_branch_stops_what_was_started_on_it() {
    let rig = rig();
    let (kept, gone) = (rig.start("hold"), rig.start("hold"));
    rig.started(2).await;
    let id = kept.id().to_owned();
    kept.deliver(notice);
    gone.deliver(notice);

    // 结束了、报告还没送到的：收回，由派活的一方看历史补。
    let ended = rig.start("quick");
    let ended_id = ended.id().to_owned();
    ended.deliver(notice);
    rig.settled(2).await;
    assert!(rig.parent.queue_handle().has_notices());

    let ids = HashSet::from([id.clone(), ended_id]);
    let running = rig.crew.keep(&ids);
    assert_eq!(running, HashSet::from([id.clone()]));
    assert!(!rig.parent.queue_handle().has_notices());
    let stopping: Vec<_> = rig.crew.list().iter().map(|m| m.stopping).collect();
    assert_eq!(stopping, [false, true]);
    rig.settled(1).await;
    assert_eq!(rig.crew.list()[0].id, id);

    rig.crew.shutdown().await;
    assert!(rig.crew.list().is_empty());
    assert!(!rig.parent.queue_handle().has_notices());
    assert_eq!(
        *rig.office.closed.lock().unwrap(),
        ["Completed", "Interrupted", "Interrupted"]
    );
}

#[tokio::test]
async fn waiting_can_be_cut_short_by_the_user() {
    let rig = rig();
    let mut speaking = std::pin::pin!(rig.crew.interrupted());
    let waited = tokio::time::timeout(Duration::from_millis(10), &mut speaking);
    assert!(waited.await.is_err());
    rig.parent.queue_handle().steer("wait, look at this first");
    speaking.await;
}

async fn heard_in(sent: Sent, ticket: Ticket) -> String {
    let ticket = match sent {
        Sent::Heard(_) => ticket,
        Sent::Resumed(ticket) => ticket,
    };
    let report = ticket.report().await;
    report.text.clone()
}

#[tokio::test]
async fn a_running_one_hears_what_it_is_told() {
    let rig = rig();
    let ticket = rig.start("tool");
    while ticket.progress().tools == 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let sent = rig.crew.send(ticket.id(), "look left").await.unwrap();
    assert!(matches!(&sent, Sent::Heard(progress) if progress.label == "Do tool"));
    rig.gate.add_permits(1);
    // 话送到时它正说到最后：那段也在报告里，不会只剩后来的回答。
    let expected = "did tool\n\n---\n\nheard look left";
    assert_eq!(heard_in(sent, ticket).await, expected);
    // 只算一次运行。
    assert_eq!(*rig.office.closed.lock().unwrap(), ["Completed"]);
}

#[tokio::test]
async fn a_finished_one_continues_under_the_same_name() {
    let rig = rig();
    let ticket = rig.start("a");
    let id = ticket.id().to_owned();
    ticket.report().await;
    let Ok(Sent::Resumed(again)) = rig.crew.send(&id, "and b?").await else {
        panic!("应当接着跑");
    };
    assert_eq!(again.id(), id);
    let report = again.report().await;
    assert_eq!(
        (report.label.as_str(), report.text.as_str()),
        ("Do a", "heard and b?")
    );

    let error = rig.crew.send("nope", "hello").await.err().unwrap();
    assert_eq!(error, "There is no subagent \"nope\" in this session.");
}

/// 刚让停下的，等它停好再接着用；同时说两句只会有一个在跑。
#[tokio::test]
async fn it_never_runs_twice_at_once() {
    let rig = rig();
    let ticket = rig.start("hold");
    let id = ticket.id().to_owned();
    rig.started(1).await;
    rig.crew.stop(&id, Stopper::User);
    let (one, two) = tokio::join!(rig.crew.send(&id, "one"), rig.crew.send(&id, "two"));
    let sent = [one.unwrap(), two.unwrap()];
    let resumed = sent.iter().filter(|sent| matches!(sent, Sent::Resumed(_)));
    assert_eq!(resumed.count(), 1);
    let stopped = ticket.report().await;
    assert_eq!(stopped.ending, Ending::Stopped(Stopper::User));
}

/// 交完报告又被追问，查到一半停下了：报告和最后说的都在。
#[test]
fn a_report_already_given_survives_what_follows() {
    let reply = |text: &str, stop_reason| AssistantMessage {
        api: None,
        provider: None,
        model: None,
        content: vec![ContentBlock::Text {
            text: text.into(),
            text_signature: None,
        }],
        usage: Usage::default(),
        stop_reason,
        error_message: None,
    };
    let mut spoken = Spoken::default();
    spoken.add(&reply("looking", StopReason::ToolUse));
    assert_eq!((&*spoken.text(true), &*spoken.text(false)), ("", "looking"));
    spoken.add(&reply("the report", StopReason::Stop));
    assert_eq!(spoken.text(false), "the report");
    spoken.add(&reply("one more look", StopReason::ToolUse));
    spoken.add(&reply(" ", StopReason::Aborted));
    assert_eq!(spoken.text(true), "the report");
    assert_eq!(spoken.text(false), "the report\n\n---\n\none more look");
}

/// 话送到时它可能刚好做完：不论早一点晚一点，都有一份报告回应它。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn words_sent_at_the_last_moment_are_not_lost() {
    let rig = rig();
    let mut resumed = 0;
    for round in 0..400 {
        let ticket = rig.start("quick");
        let id = ticket.id().to_owned();
        // 隔 0 到 1 毫秒，有时它还在跑，有时已经做完。
        let moment = Instant::now() + Duration::from_micros(round % 50 * 20);
        while Instant::now() < moment {
            tokio::task::yield_now().await;
        }
        let sent = rig.crew.send(&id, "wait").await.unwrap();
        resumed += usize::from(matches!(sent, Sent::Resumed(_)));
        let text = heard_in(sent, ticket).await;
        assert!(text.ends_with("heard wait"), "round {round}: {text}");
    }
    assert!((1..400).contains(&resumed), "两种情况都要碰到：{resumed}");
}

#[tokio::test]
async fn the_user_can_speak_to_a_running_one() {
    let rig = rig();
    let ticket = rig.start("tool");
    let id = ticket.id().to_owned();
    while ticket.progress().tools == 0 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let send = async |text: &str| rig.crew.send(&id, from_user(text)).await.unwrap();
    assert!(matches!(send("nothing").await, Sent::Heard(_)));
    assert_eq!(rig.crew.waiting(&id), ["nothing"]);
    // 读到之前可以取回。
    assert_eq!(rig.crew.take_back(&id), ["nothing"]);
    assert!(rig.crew.take_back(&id).is_empty() && rig.crew.waiting(&id).is_empty());

    send("look left").await;
    rig.gate.add_permits(1);
    let report = ticket.report().await;
    assert_eq!(report.text, "did tool\n\n---\n\nheard [direct] look left");
    assert_eq!(report.told, ["look left"]);
    assert!(rig.crew.waiting(&id).is_empty());
    assert_eq!(
        rig.heard(&id),
        [
            "user:tool",
            "assistant:looking",
            "assistant:did tool",
            "direct:[direct] look left",
            "assistant:heard [direct] look left",
        ]
    );
}

#[tokio::test]
async fn the_user_can_continue_a_finished_one() {
    let mut rig = rig();
    let ticket = rig.start("a");
    let id = ticket.id().to_owned();
    ticket.report().await;
    let sent = rig.crew.send(&id, from_user("and b?")).await;
    let Ok(Sent::Resumed(again)) = sent else {
        panic!("应当接着跑");
    };
    // 就是为这句话跑起来的，取不回来。
    assert!(rig.crew.take_back(&id).is_empty());
    again.deliver(notice);
    rig.settled(0).await;
    let reported = rig.crew.reported();
    assert_eq!(reported[0].told, ["and b?"]);
    // 派活的一方没有在等：不为它起一轮，空闲时记进会话就算送到了。
    assert!(!rig.parent.queue_handle().has_notices());
    let mut recorded = Vec::new();
    rig.parent.settle_notices(|event| {
        if let AgentEvent::MessageAdded {
            message: Message::Custom(message),
        } = event
        {
            recorded.push(message.content);
        }
    });
    assert_eq!(recorded, ["Do a: Completed heard [direct] and b?"]);
    assert!(rig.crew.reported().is_empty());
}

/// 用户让它接着做，派活的一方后来也对它说了话：有人在等了，照常起一轮。
#[tokio::test]
async fn a_report_the_parent_waits_for_still_wakes_it() {
    let rig = rig();
    let ticket = rig.start("a");
    let id = ticket.id().to_owned();
    ticket.report().await;
    // 占满位置，它先排着。
    let holding: Vec<_> = (0..8).map(|_| rig.start("hold")).collect();
    let sent = rig.crew.send(&id, from_user("and b?")).await;
    let Ok(Sent::Resumed(again)) = sent else {
        panic!("应当接着跑");
    };
    again.deliver(notice);
    let heard = rig.crew.send(&id, "and c?").await.unwrap();
    assert!(matches!(heard, Sent::Heard(_)));
    rig.gate.add_permits(holding.len());
    rig.settled(0).await;
    assert!(rig.parent.queue_handle().has_notices());
}

/// 值得等的只有派到后台、报告会送来的：有人当面在等的、正在停的、用户自己让它接着做的都不算。
#[tokio::test]
async fn only_reports_that_will_arrive_are_awaited() {
    let rig = rig();
    let done = rig.start("a");
    let id = done.id().to_owned();
    done.report().await;
    // 占满位置，后来的都排着。
    let held: Vec<_> = (0..8).map(|_| rig.start("hold")).collect();
    let sent = rig.crew.send(&id, from_user("and b?")).await;
    let Ok(Sent::Resumed(revived)) = sent else {
        panic!("应当接着跑");
    };
    revived.deliver(notice);
    assert_eq!(rig.crew.list().len(), 9);
    assert!(rig.crew.awaited().is_empty());

    let mut held = held.into_iter();
    let (stopped, awaited) = (held.next().unwrap(), held.next().unwrap());
    let (stopped_id, awaited_id) = (stopped.id().to_owned(), awaited.id().to_owned());
    stopped.deliver(notice);
    awaited.deliver(notice);
    rig.crew.stop(&stopped_id, Stopper::Parent);
    let ids: Vec<String> = rig.crew.awaited().into_iter().map(|one| one.id).collect();
    assert_eq!(ids, [awaited_id]);
}

/// 用户直接让它接着做的，派活的一方的历史里没有痕迹，换分支时留着报告；派出它的那次不在这条
/// 分支上时才不要。
#[tokio::test]
async fn a_follow_up_survives_a_change_of_branch() {
    let rig = rig();
    let ticket = rig.start("a");
    let id = ticket.id().to_owned();
    ticket.report().await;
    let sent = rig.crew.send(&id, from_user("and b?")).await;
    let Ok(Sent::Resumed(again)) = sent else {
        panic!("应当接着跑");
    };
    again.deliver(notice);
    rig.settled(0).await;
    let queue = rig.parent.queue_handle();
    rig.crew.keep(&HashSet::from([id]));
    assert!(queue.has_only_left() && rig.crew.reported().len() == 1);
    rig.crew.keep(&HashSet::new());
    assert!(!queue.has_only_left() && rig.crew.reported().is_empty());
}

/// 还没轮到它时先说的话，排在任务后面。
#[tokio::test]
async fn words_told_before_it_starts_follow_the_task() {
    let rig = rig();
    let holding: Vec<_> = (0..8).map(|_| rig.start("hold")).collect();
    let ticket = rig.start("a");
    let id = ticket.id().to_owned();
    rig.crew.send(&id, from_user("mind c")).await.unwrap();
    assert_eq!(rig.crew.waiting(&id), ["mind c"]);
    rig.gate.add_permits(8);
    ticket.report().await;
    let expected = ["user:a", "direct:[direct] mind c"];
    assert_eq!(rig.heard(&id)[..2], expected);
    for ticket in holding {
        ticket.report().await;
    }
}

/// 出错之后还有没读的话，就再试一次，不把话丢掉。
#[tokio::test]
async fn unread_words_get_another_try_after_a_failure() {
    let rig = rig();
    let ticket = rig.start("fail");
    let id = ticket.id().to_owned();
    // 第一次请求之前就排着，要到出错之后才读到：一次只读一句。
    rig.crew.send(&id, "one").await.unwrap();
    let report = ticket.report().await;
    assert_eq!(report.ending, Ending::Completed);
    assert_eq!(report.text, "heard one");
}

/// 用户自己停掉的不急着告诉派活的一方，别的报告到了再一起送。
#[tokio::test]
async fn stopping_one_yourself_does_not_wake_the_parent() {
    let mut rig = rig();
    let (one, two) = (rig.start("hold"), rig.start("hold"));
    rig.started(2).await;
    let id = one.id().to_owned();
    one.deliver(notice);
    two.deliver(notice);
    rig.crew.stop(&id, Stopper::User);
    rig.settled(1).await;
    assert!(!rig.parent.queue_handle().has_notices());
    let reported = rig.crew.reported();
    let endings: Vec<_> = reported.iter().map(|report| &report.ending).collect();
    assert_eq!(endings, [&Ending::Stopped(Stopper::User)]);

    rig.gate.add_permits(1);
    rig.settled(0).await;
    assert!(rig.parent.queue_handle().has_notices());
    assert_eq!(
        rig.delivered().await,
        ["Do hold: Stopped(User) ", "Do hold: Completed released"]
    );
}
