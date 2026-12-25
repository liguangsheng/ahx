//! 会话名：新会话什么时候自动起、问什么，`/rename` 怎么重新起，名字和花费怎么留在会话里。

// 其余的由别的测试用。
#[allow(dead_code)]
mod support;

use ahx_core::Naming;
use ahx_host::{CancellationToken, PreparedHost, StartupOptions, ThinkingLevel, names::News};
use serde_json::{Value, json};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use support::{Answer, Rig, said, system, turn};

/// 起名的请求；没有工具，也不是接着对话问的。
fn asks_for_a_name(body: &Value) -> bool {
    system(body).starts_with("You name a coding session")
}

/// `names` 是起名请求依次得到的回答，用完了就一直是最后一个；主会话只说好了。
fn rig(names: &'static [&'static str]) -> Rig {
    let asked = AtomicUsize::new(0);
    let rig = Rig::new(move |body| {
        if !asks_for_a_name(body) {
            return Answer::Say("done".into());
        }
        let at = asked.fetch_add(1, Ordering::Relaxed).min(names.len() - 1);
        Answer::Say(names[at].into())
    });
    configure(&rig, json!({}));
    rig
}

/// 改设置里的 `autoName`，下次打开时生效。
fn configure(rig: &Rig, auto_name: Value) {
    let path = rig.options().config_path.unwrap();
    let mut settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    settings["autoName"] = auto_name;
    fs::write(path, settings.to_string()).unwrap();
}

fn naming(rig: &Rig) -> Vec<Value> {
    let mut requests = rig.requests();
    requests.retain(asks_for_a_name);
    requests
}

async fn pause() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

/// 用户说一句。到这时起名应当一共问过 `asked` 次，等最后一次有了结果。
async fn say(rig: &Rig, host: &mut PreparedHost, words: &str, asked: usize) {
    let expected = recorded(host).len() < asked;
    turn(host, words).await;
    if !expected {
        // 不该有的请求也给它时间露面。
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    settle(host, asked).await;
    assert_eq!(naming(rig).len(), asked);
}

/// 等到起过 `times` 次，都记进会话。
async fn settle(host: &mut PreparedHost, times: usize) {
    let waiting = |host: &PreparedHost| usize::from(host.agent.queue_handle().has_only_left());
    while recorded(host).len() + waiting(host) < times {
        pause().await;
    }
    host.agent.settle_notices(|_| {});
}

/// 会话文件里起名的那几条。
fn recorded(host: &PreparedHost) -> Vec<Value> {
    let file = fs::read_to_string(host.session_log.path().unwrap()).unwrap_or_default();
    let entries = file.lines().map(|line| serde_json::from_str(line).unwrap());
    entries
        .filter(|entry: &Value| entry["type"] == "session_info")
        .collect()
}

/// 关掉再打开同一个会话。
async fn reopen(rig: &Rig, host: PreparedHost) -> PreparedHost {
    let path = host.session_log.path().unwrap().display().to_string();
    drop(host);
    let options = StartupOptions {
        session: Some(path),
        ..rig.options()
    };
    rig.open(options).await
}

#[tokio::test]
async fn a_new_session_is_named_after_what_the_user_typed() {
    let rig = rig(&["\"会话树的编号\""]);
    let options = StartupOptions {
        thinking_level: Some(ThinkingLevel::High),
        ..rig.options()
    };
    let mut host = rig.open(options).await;
    say(&rig, &mut host, "看看会话树里的编号为什么对不上", 1).await;
    let named = News::Named("会话树的编号".into());
    assert_eq!(host.rename.news(), Some(named));
    assert_eq!(host.rename.news(), None, "只取一次");

    let request = &naming(&rig)[0];
    let words = said(request);
    assert_eq!(
        words,
        [(
            "user".to_owned(),
            "<session>\n看看会话树里的编号为什么对不上\n</session>".to_owned()
        )]
    );
    assert!(system(request).contains("Write in English,"));
    assert!(system(request).contains("at most 60 characters"));
    assert_eq!(request["model"], "deep-1");
    assert_eq!(request["reasoning_effort"], "low", "主会话是 high");
    assert!(request.get("tools").is_none_or(|tools| tools == &json!([])));

    let entries = recorded(&host);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"], "会话树的编号");
    assert_eq!(entries[0]["asked"][0]["usage"]["totalTokens"], 12);

    // 起好就不再问。主会话看不到这些。
    say(&rig, &mut host, "再看看别的", 1).await;
    let main = rig.requests().pop().unwrap();
    assert!(!main.to_string().contains("会话树的编号"));

    // 续接：名字在，也算进合计；不再起。
    let mut host = reopen(&rig, host).await;
    assert_eq!(host.session_name.as_deref(), Some("会话树的编号"));
    let used: Vec<u64> = host.replies.iter().map(|r| r.usage.total_tokens).collect();
    assert_eq!(used, [12, 12, 12]);
    say(&rig, &mut host, "接着做", 1).await;
}

/// 照设置的语言和长度起。太长的带着字数再问一次，两次的花费记在一起。
#[tokio::test]
async fn names_follow_the_language_and_length_in_the_settings() {
    let rig = rig(&["会话树里的编号对不上的原因", "会话树的编号"]);
    configure(&rig, json!({"language":"中文", "maxLength":10}));
    let mut host = rig.open(rig.options()).await;
    let words = "why are the numbers in the session tree off";
    turn(&mut host, words).await;
    settle(&mut host, 1).await;

    let requests = naming(&rig);
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(system(request).contains("Write in 中文,"));
        assert!(system(request).contains("at most 10 characters"));
    }
    let again = "You answered \"会话树里的编号对不上的原因\", which is 13 characters. Give a name of at most 10.";
    let again = format!("<session>\n{words}\n</session>\n\n{again}");
    assert_eq!(said(&requests[1]), [("user".to_owned(), again)]);

    let entries = recorded(&host);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"], "会话树的编号");
    assert_eq!(entries[0]["asked"].as_array().unwrap().len(), 2);
}

/// 看不出要做什么的先不起，连同后面的话再问；最多三次。
#[tokio::test]
async fn words_that_say_nothing_wait_for_the_next_ones() {
    let rig = rig(&["-", "-", "日志清理", "别的"]);
    let mut host = rig.open(rig.options()).await;
    for (words, asked) in [("继续", 1), ("嗯", 2), ("清理旧日志", 3)] {
        say(&rig, &mut host, words, asked).await;
    }
    let requests = naming(&rig);
    let last = &said(&requests[2])[0].1;
    assert_eq!(last, "<session>\n继续\n\n嗯\n\n清理旧日志\n</session>");
    let entries = recorded(&host);
    let names: Vec<_> = entries.iter().map(|entry| entry["name"].as_str()).collect();
    assert_eq!(names, [None, None, Some("日志清理")]);
    assert!(entries.iter().all(|entry| entry["asked"][0].is_object()));

    // 没有写名字的只记花费，不把起好的名字去掉。
    host.agent.queue_handle().name(Naming {
        name: None,
        asked: vec![host.replies.first().cloned().unwrap_or_default()],
    });
    host.agent.settle_notices(|_| {});
    assert_eq!(recorded(&host).len(), 4);
    let listed = host.session_store.list_all();
    assert_eq!(listed[0].name.as_deref(), Some("日志清理"));
    let host = reopen(&rig, host).await;
    assert_eq!(host.session_name.as_deref(), Some("日志清理"));

    let silent = self::rig(&["-"]);
    let mut host = silent.open(silent.options()).await;
    for (words, asked) in [("一", 1), ("二", 2), ("三", 3), ("四", 3), ("五", 3)] {
        say(&silent, &mut host, words, asked).await;
    }
}

/// 问出去了才换会话的：停下，答来的名字不会落到下一个会话头上。
#[tokio::test]
async fn a_late_name_does_not_reach_the_next_session() {
    let rig = Rig::new(|body| {
        if asks_for_a_name(body) {
            std::thread::sleep(Duration::from_millis(50));
        }
        Answer::Say("名字".into())
    });
    configure(&rig, json!({}));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "看看会话树").await;
    while naming(&rig).is_empty() {
        pause().await;
    }
    host.rename.leave().await;
    host.agent.settle_notices(|_| {});
    let (header, log) = host.session_store.create(host.agent.session_id());
    host.agent.set_log(log.clone());
    host.agent
        .start_new_session(header["id"].as_str().unwrap().parse().unwrap());
    host.session_log = log;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(host.rename.news(), None);
    assert!(!host.agent.queue_handle().has_only_left());
    assert!(recorded(&host).is_empty());
}

/// 用户自己写了名字，或者关掉了，都不自动起。
#[tokio::test]
async fn naming_can_be_called_off() {
    let rig = rig(&["名字"]);
    let mut host = rig.open(rig.options()).await;
    host.agent.record_session_name(Some("自己写的".into()));
    turn(&mut host, "看看会话树").await;
    let options = StartupOptions {
        session_name: Some("启动时写的".into()),
        ..rig.options()
    };
    turn(&mut rig.open(options).await, "看看会话树").await;

    let options = StartupOptions {
        interactive: false,
        ..rig.options()
    };
    turn(&mut rig.open(options).await, "看看会话树").await;
    configure(&rig, json!({"enabled":false}));
    turn(&mut rig.open(rig.options()).await, "看看会话树").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(naming(&rig).len(), 0);
}

/// `/rename` 照最近几轮的问答起，关掉自动起名之后也能用；续接的会话也一样。
#[tokio::test]
async fn renaming_looks_at_the_last_few_turns() {
    let rig = rig(&["日志清理", "定时任务"]);
    configure(&rig, json!({"enabled":false, "language":"中文"}));
    let mut host = rig.open(rig.options()).await;
    assert!(!host.rename.again().await, "还没有说过话");
    for words in ["一", "二", "三", "四", "五", "清理旧日志"] {
        turn(&mut host, words).await;
    }
    assert!(host.rename.again().await);
    settle(&mut host, 1).await;
    let renamed = |name: &str| Some(News::Renamed(Ok(name.into())));
    assert_eq!(host.rename.news(), renamed("日志清理"));
    let request = &naming(&rig)[0];
    assert!(system(request).contains("its last few exchanges"));
    assert!(system(request).contains("Write in 中文,"));
    let earlier = ["二", "三", "四", "五"].map(|said| format!("User: {said}\nAssistant: done\n\n"));
    let text = format!(
        "<session>\n{}User: 清理旧日志\nAssistant: done\n</session>",
        earlier.concat()
    );
    assert_eq!(said(request), [("user".to_owned(), text)]);

    let mut host = reopen(&rig, host).await;
    assert_eq!(host.session_name.as_deref(), Some("日志清理"));
    turn(&mut host, "改成每周日跑").await;
    assert!(host.rename.again().await);
    settle(&mut host, 2).await;
    assert_eq!(host.rename.news(), renamed("定时任务"));
    let text = &said(&naming(&rig)[1])[0].1;
    assert!(text.starts_with("<session>\nUser: 三\n"), "{text}");
    assert!(text.ends_with("User: 改成每周日跑\nAssistant: done\n</session>"));
    let host = reopen(&rig, host).await;
    assert_eq!(host.session_name.as_deref(), Some("定时任务"));
}

/// 用会话正在用的模型去问；用 `/goal` 设下的目标也算用户说的话。
#[tokio::test]
async fn the_model_in_use_is_asked_about_a_goal_too() {
    let rig = rig(&["测试全绿"]);
    let mut host = rig.open(rig.options()).await;
    let plain = host.catalog.exact("plain").unwrap();
    let switch = host.catalog.connect(plain).unwrap();
    host.agent
        .set_model(switch.model, switch.temperature, switch.max_tool_rounds);
    host.catalog.entries()[plain].record(&mut host.agent);
    host.goal.set("测试全部通过");
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    host.agent
        .run_queued(cancel, |_| {
            // 第一条回复就够了，不用等目标达成。
            if !naming(&rig).is_empty() {
                stop.cancel();
            }
        })
        .await;
    settle(&mut host, 1).await;
    let request = &naming(&rig)[0];
    assert_eq!(request["model"], "plain-1");
    let text = "<session>\n/goal 测试全部通过\n</session>";
    assert_eq!(said(request)[0].1, text);
}
