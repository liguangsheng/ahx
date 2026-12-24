//! 持久记忆：索引什么时候进系统提示词，什么时候更新。

// 其余的由别的测试用。
#[allow(dead_code)]
mod support;

use ahx_host::{CancellationToken, PreparedHost};
use serde_json::{Value, json};
use std::fs;
use support::{Answer, Rig, from_subagent, said, system, turn};

/// 在设置里打开；写成相对路径，基于配置目录，那里不是临时的，所以这里写完整的。
fn remembering(rig: &Rig) {
    let path = rig.options().config_path.unwrap();
    let mut settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    settings["memory"] = json!(path.with_file_name("notes"));
    fs::write(path, settings.to_string()).unwrap();
}

fn index(host: &PreparedHost, text: &str) {
    let directory = host.memory.as_ref().unwrap().directory();
    fs::create_dir_all(directory).unwrap();
    fs::write(directory.join("MEMORY.md"), text).unwrap();
}

/// 主会话最近一次请求的系统提示词。
fn prompt(rig: &Rig) -> String {
    let requests = rig.requests();
    let mut own = requests.iter().filter(|body| !from_subagent(body));
    system(own.next_back().unwrap()).to_owned()
}

/// 平时不更新：系统提示词一变，整段对话的缓存就作废。
#[tokio::test]
async fn the_index_is_read_again_only_when_the_cache_is_lost_anyway() {
    let rig = Rig::new(|_| Answer::Say("done".into()));
    remembering(&rig);
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "hi").await;
    let first = prompt(&rig);
    let session = host.agent.session_id();
    assert!(first.contains("还没有 MEMORY.md"), "{first}");
    assert!(first.contains(&format!("originSessionId: {session}\n")));
    assert!(first.trim_end().ends_with("</persistent_memory>"));

    index(&host, "- [一](one.md)\n");
    turn(&mut host, "again").await;
    assert_eq!(prompt(&rig), first);

    let compacting = host
        .agent
        .compact(None, CancellationToken::new(), |_| {})
        .await;
    compacting.unwrap();
    turn(&mut host, "after compaction").await;
    let renewed = prompt(&rig);
    assert!(renewed.contains("memory/one.md)\n"), "{renewed}");
    // 其余的一字不差。
    let before = |prompt: &str| {
        prompt
            .split("<persistent_memory>")
            .next()
            .unwrap()
            .to_owned()
    };
    assert_eq!(before(&renewed), before(&first));

    // 续接时再读一次；没有变就和原来一样，用得上缓存。
    let path = host.session_log.path().unwrap().display().to_string();
    drop(host);
    let options = || ahx_host::StartupOptions {
        session: Some(path.clone()),
        ..rig.options()
    };
    let mut host = rig.open(options()).await;
    turn(&mut host, "resumed").await;
    assert_eq!(prompt(&rig), renewed);
    index(&host, "- [二](two.md)\n");
    drop(host);
    let mut host = rig.open(options()).await;
    turn(&mut host, "resumed again").await;
    assert!(prompt(&rig).contains("memory/two.md)\n"));
}

/// 子代理不带：用得到的由派活的一方写进任务。没打开时谁都没有。
#[tokio::test]
async fn subagents_and_other_sessions_do_not_carry_it() {
    let task = json!({"description":"Look", "prompt":"look around", "run_in_background":false});
    let answer = move |body: &Value| match said(body).last() {
        _ if from_subagent(body) => Answer::Say("Looked.".into()),
        Some((role, _)) if role == "user" => Answer::Call(vec![("agent", task.clone())]),
        _ => Answer::Say("done".into()),
    };
    let rig = Rig::new(answer.clone());
    remembering(&rig);
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "go").await;
    assert!(prompt(&rig).contains("<persistent_memory>"));
    let delegated = rig.delegated();
    assert!(!delegated.is_empty());
    let mut carried = delegated
        .iter()
        .filter(|body| system(body).contains("memory"));
    assert!(carried.next().is_none());

    let plain = Rig::new(answer);
    let mut host = plain.open(plain.options()).await;
    assert!(host.memory.is_none());
    turn(&mut host, "go").await;
    assert!(!prompt(&plain).contains("memory"));
}
