//! 从会话里听到什么、什么时候去问、问哪个模型，和中途停下时怎么交代。

use ahx_core::{
    Agent, AgentConfig, AssistantMessage, CompactionEntry, CompletionRequest, ContentBlock,
    CustomMessage, DeltaSink, Entry, EntryPayload, History, Message, Model, ModelError, Plugin,
    ReplyUsage, SessionId, StopReason, StreamDelta, TextSink, ToolRegistry, Usage, UserMessage,
    async_trait,
};
use ahx_rename::{News, Rename, Rules, Surroundings, Using};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

/// 一次提问：问的是哪个模型，和给它看的文字。
type Asked = (Option<Using>, String);

/// 依次给出 `answers`，每次答之前先等 `gate` 放行；答完了的再问就出错。
struct World {
    answers: Mutex<VecDeque<&'static str>>,
    asked: Mutex<Vec<Asked>>,
    gate: Semaphore,
}

struct Desk(Arc<World>);

struct Oracle {
    world: Arc<World>,
    using: Option<Using>,
}

impl Surroundings for Desk {
    fn connect(&self, using: Option<&Using>) -> Result<Box<dyn Model>, String> {
        if using.is_some_and(|using| using.id == "gone") {
            return Err("没有这个模型".into());
        }
        Ok(Box::new(Oracle {
            world: Arc::clone(&self.0),
            using: using.cloned(),
        }))
    }

    fn said_by_user<'a>(&self, message: &'a CustomMessage) -> Option<&'a str> {
        (message.custom_type == "goal").then_some(&message.content)
    }
}

fn usage() -> Usage {
    Usage {
        total_tokens: 7,
        ..Usage::default()
    }
}

#[async_trait]
impl Model for Oracle {
    fn name(&self) -> &str {
        "oracle"
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        unreachable!()
    }

    async fn complete_with_deltas(
        &self,
        request: CompletionRequest<'_>,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let Message::User(said) = &request.messages[0] else {
            panic!("只该有一条用户消息");
        };
        let text = said.content.clone();
        let asked = (self.using.clone(), text);
        self.world.asked.lock().unwrap().push(asked);
        on_delta(StreamDelta::Usage(usage()));
        self.world.gate.acquire().await.unwrap().forget();
        let answer = self.world.answers.lock().unwrap().pop_front();
        let answer = answer.ok_or_else(|| ModelError::Api("busy".into()))?;
        Ok(reply(answer))
    }
}

fn reply(text: &str) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,
        content: vec![ContentBlock::Text {
            text: text.into(),
            text_signature: None,
        }],
        usage: usage(),
        stop_reason: StopReason::Stop,
        error_message: None,
    }
}

struct Rig {
    world: Arc<World>,
    rename: Rename,
    agent: Agent,
}

/// 新会话，`open` 次提问马上就有回答。
fn rig(auto: bool, answers: &[&'static str], open: usize) -> Rig {
    let world = Arc::new(World {
        answers: Mutex::new(answers.iter().copied().collect()),
        asked: Mutex::default(),
        gate: Semaphore::new(open),
    });
    let rules = Rules {
        auto,
        language: "中文".into(),
        max_length: 10,
    };
    let rename = Rename::new(rules, Arc::new(Desk(Arc::clone(&world))));
    let mut registry = ToolRegistry::new();
    registry.register_plugin(rename.clone()).unwrap();
    let main = Oracle {
        world: Arc::clone(&world),
        using: None,
    };
    let mut agent = Agent::new(main, registry, AgentConfig::default());
    rename.report_to(agent.queue_handle());
    agent.begin_session();
    Rig {
        world,
        rename,
        agent,
    }
}

impl Rig {
    fn say(&mut self, words: &str) {
        self.agent.record_message(user(words));
    }

    /// 到现在问过什么，不带要求。
    fn asked(&self) -> Vec<String> {
        let asked = self.world.asked.lock().unwrap();
        let text = asked.iter().map(|(_, text)| text.clone());
        text.map(|text| {
            let text = text.replace("<session>\n", "");
            text.replace("\n</session>", "")
        })
        .collect()
    }

    fn using(&self) -> Option<Using> {
        let asked = self.world.asked.lock().unwrap();
        asked.last().and_then(|(using, _)| using.clone())
    }

    async fn until_asked(&self, times: usize) {
        while self.asked().len() < times {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    async fn news(&self) -> News {
        loop {
            if let Some(news) = self.rename.news() {
                return news;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// 记进会话的名字，和为它问过几次。
    fn settled(&mut self) -> Option<(Option<String>, usize)> {
        let before = self.agent.entries().len();
        self.agent.settle_notices(|_| {});
        let entry = self.agent.entries().get(before)?;
        match &entry.payload {
            EntryPayload::SessionInfo { name, asked } => Some((name.clone(), asked.len())),
            _ => None,
        }
    }
}

fn user(words: &str) -> Message {
    Message::User(UserMessage {
        content: words.into(),
    })
}

fn named(name: &str) -> News {
    News::Named(name.into())
}

/// 还在问的时候又说了话，而那一次没有起出来：不用等到下一句，也不会同时问两个。
#[tokio::test(start_paused = true)]
async fn words_said_meanwhile_are_asked_about_right_away() {
    let mut rig = rig(true, &["-", "日志清理"], 0);
    // 例如只贴了一张图。
    rig.say("  ");
    let quiet = || tokio::time::sleep(Duration::from_secs(60));
    quiet().await;
    assert!(rig.asked().is_empty());
    rig.say("继续");
    rig.until_asked(1).await;
    rig.say("清理旧日志");
    quiet().await;
    assert_eq!(rig.asked().len(), 1);
    rig.world.gate.add_permits(2);
    assert_eq!(rig.news().await, named("日志清理"));
    assert_eq!(rig.asked(), ["继续", "继续\n\n清理旧日志"]);

    // 起好就不再问，还没有记进会话时也一样。
    rig.say("再看看别的");
    quiet().await;
    assert_eq!(rig.settled(), Some((Some("日志清理".into()), 2)));
    rig.say("还有一件事");
    quiet().await;
    assert_eq!(rig.asked().len(), 2);
}

/// 问到一半停下：花掉的照样交出去；已经有一个长的，截断了用。
#[tokio::test(start_paused = true)]
async fn stopping_halfway_still_hands_in_the_bill() {
    for (answers, settled) in [
        (&[][..], (None, 1)),
        (
            &["会话树里的编号对不上的原因"][..],
            (Some("会话树里的编号对不…".to_owned()), 2),
        ),
    ] {
        let mut rig = rig(true, answers, answers.len());
        rig.say("看看会话树");
        rig.until_asked(answers.len() + 1).await;
        rig.rename.leave().await;
        assert_eq!(rig.settled(), Some(settled));
        assert_eq!(rig.rename.news(), None);
    }

    // 一次都没问过的没有可交的。
    let mut rig = rig(true, &["日志清理"], 1);
    rig.rename.leave().await;
    assert_eq!(rig.settled(), None);

    // 起好了、界面还没来得及取走的，不留到下一个会话。
    rig.say("清理旧日志");
    while !rig.agent.queue_handle().has_only_left() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    tokio::time::sleep(Duration::from_millis(1)).await;
    rig.rename.leave().await;
    assert_eq!(rig.rename.news(), None);
}

/// 重新起名取代正在自动起的；起不出来时说明原因，之后还会自动起。
#[tokio::test(start_paused = true)]
async fn renaming_replaces_what_is_under_way_and_says_why_it_failed() {
    let mut rig = rig(true, &[], 0);
    rig.say("看看会话树");
    rig.until_asked(1).await;
    assert!(rig.rename.again().await);
    rig.world.gate.add_permits(3);
    let News::Renamed(Err(problem)) = rig.news().await else {
        panic!("没有答案，起不出来");
    };
    assert!(problem.contains("busy"), "{problem}");
    assert_eq!(rig.asked()[1..], ["User: 看看会话树"; 3]);
    assert_eq!(rig.settled(), Some((None, 4)));

    rig.world.answers.lock().unwrap().push_back("会话树的编号");
    rig.world.gate.add_permits(1);
    rig.say("编号对不上");
    assert_eq!(rig.news().await, named("会话树的编号"));

    rig.agent.record_model_change("p", "gone", None);
    assert!(rig.rename.again().await);
    let failed = News::Renamed(Err("没有这个模型".into()));
    assert_eq!(rig.news().await, failed);
}

/// 问的是会话正在用的那个：同一个 ID 配了几种时，靠名字和协议分清。
#[tokio::test(start_paused = true)]
async fn the_model_in_use_is_told_apart_by_alias_and_protocol() {
    let mut rig = rig(false, &["一", "二", "三"], 3);
    let answered = |provider: &str, model: &str, api: &str| {
        Message::Assistant(AssistantMessage {
            api: Some(api.into()),
            provider: Some(provider.into()),
            model: Some(model.into()),
            ..reply("好了。")
        })
    };
    let using = |id: &str, alias: Option<&str>, api: Option<&str>| {
        Some(Using {
            provider: "p".into(),
            id: id.into(),
            alias: alias.map(str::to_owned),
            api: api.map(str::to_owned),
        })
    };
    rig.agent.record_model_change("p", "sol", Some("sol-chat"));
    rig.say("看看会话树");
    for (message, expected) in [
        (None, using("sol", Some("sol-chat"), None)),
        (
            Some(answered("p", "sol", "chat")),
            using("sol", Some("sol-chat"), Some("chat")),
        ),
        // 换了模型却没有记切换。
        (
            Some(answered("p", "opus", "messages")),
            using("opus", None, Some("messages")),
        ),
    ] {
        if let Some(message) = message {
            rig.agent.record_message(message);
        }
        assert!(rig.rename.again().await);
        rig.news().await;
        assert_eq!(rig.using(), expected);
    }
}

fn entry(payload: EntryPayload) -> Entry {
    Entry {
        id: "e".into(),
        parent_id: None,
        timestamp: String::new(),
        timestamp_ms: 0,
        payload,
    }
}

/// 只有从头开始、还没有名字的会话自动起；同一个会话里换分支不重新开始。
#[tokio::test(start_paused = true)]
async fn only_a_session_that_starts_here_is_named() {
    let info = |name: Option<&str>| {
        entry(EntryPayload::SessionInfo {
            name: name.map(str::to_owned),
            asked: vec![ReplyUsage::default()],
        })
    };
    let summary = entry(EntryPayload::Compaction(CompactionEntry {
        summary: "在清理旧日志".into(),
        first_kept_entry_id: "e".into(),
        tokens_before: 0,
        asked: Vec::new(),
        details: None,
        from_hook: None,
        system_message: None,
    }));
    let goal = entry(EntryPayload::Message(Message::Custom(CustomMessage {
        custom_type: "goal".into(),
        content: "/goal 测试全绿".into(),
        display: true,
        details: None,
    })));
    let said = entry(EntryPayload::Message(user("看看会话树")));
    for (context, times) in [
        (vec![], 1),
        (vec![info(None)], 1),
        (vec![info(Some("分叉前起的"))], 0),
        (vec![said.clone()], 0),
        (vec![goal.clone()], 0),
        (vec![summary.clone()], 0),
    ] {
        let rig = rig(true, &["名字"], 1);
        let load = |session, context: &[Entry]| {
            rig.rename.load_branch(History {
                session,
                context,
                ..History::default()
            });
        };
        let session = SessionId::now_v7();
        load(session, &context);
        // 回到开头，名字还在。
        if times == 0 {
            load(session, &[]);
        }
        rig.rename.on_entry(&said);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(rig.asked().len(), times, "{context:?}");
    }

    // 压缩掉的看摘要，目标算用户说的话，一轮里只看最后一段答复。
    let rig = rig(false, &["名字"], 1);
    rig.rename.on_entry(&summary);
    rig.rename.on_entry(&goal);
    for text in ["先跑一遍。", "", "全绿了。"] {
        let answer = Message::Assistant(reply(text));
        rig.rename.on_entry(&entry(EntryPayload::Message(answer)));
    }
    assert!(rig.rename.again().await);
    rig.news().await;
    assert_eq!(
        rig.asked(),
        ["Assistant: 在清理旧日志\n\nUser: /goal 测试全绿\nAssistant: 全绿了。"]
    );
}
