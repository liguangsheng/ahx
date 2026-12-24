//! 持久记忆：发给模型的请求里，怎么记和记着什么各在哪里，什么时候会变。

// 其余的由别的测试用。
#[allow(dead_code)]
mod support;

use ahx_host::{CancellationToken, PreparedHost, StartupOptions};
use serde_json::{Value, json};
use std::fs;
use support::{Answer, Rig, from_subagent, said, system, turn};

/// 在设置里打开。
fn remembering(rig: &Rig) {
    let path = rig.options().config_path.unwrap();
    let mut settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    settings["memory"] = json!(true);
    fs::write(path, settings.to_string()).unwrap();
}

fn put(host: &PreparedHost, name: &str, text: &str) {
    let directory = host.memory.as_ref().unwrap().directory();
    fs::create_dir_all(directory).unwrap();
    fs::write(directory.join(name), text).unwrap();
}

/// 主会话最近一次请求。
fn request(rig: &Rig) -> Value {
    let mut requests = rig.requests();
    requests.retain(|body| !from_subagent(body));
    requests.pop().unwrap()
}

/// 用户说的话，和自动送的话。
fn heard(body: &Value) -> Vec<String> {
    let mut heard = said(body);
    heard.retain(|(role, _)| role == "user");
    heard.into_iter().map(|(_, text)| text).collect()
}

/// 前面的一字不差，缓存还能用。
fn extends(later: &Value, earlier: &Value) -> bool {
    let messages = |body: &Value| body["messages"].as_array().unwrap().clone();
    later["tools"] == earlier["tools"] && messages(later).starts_with(&messages(earlier))
}

#[tokio::test]
async fn the_index_comes_before_the_user_and_never_changes_what_was_sent() {
    let rig = Rig::new(|_| Answer::Say("done".into()));
    remembering(&rig);
    let mut host = rig.open(rig.options()).await;
    put(&host, "MEMORY.md", "- [一](one.md)\n- [二](two.md)\n");
    turn(&mut host, "hi").await;
    let first = request(&rig);
    let directory = host.memory.as_ref().unwrap().directory();
    assert_eq!(directory.parent().unwrap(), rig.home().join("memory"));
    let place = format!("Markdown files in {}", directory.display());
    assert!(system(&first).contains(&place));
    assert!(!system(&first).contains("one.md"));
    let words = heard(&first);
    assert!(words[0].ends_with("\n\n- [一](one.md)\n- [二](two.md)"));
    assert_eq!(words[1..], ["hi"]);

    turn(&mut host, "again").await;
    assert_eq!(heard(&request(&rig))[1..], ["hi", "again"]);
    put(&host, "MEMORY.md", "- [一](one.md)\n");
    turn(&mut host, "third").await;
    let third = request(&rig);
    let words = heard(&third);
    assert!(words[3].ends_with("\n\nNo longer in it:\n- [二](two.md)"));
    assert_eq!(words[4..], ["third"]);
    assert!(extends(&third, &first));

    // 续接：没变就接着原来的，变了也只加在后面。
    let path = host.session_log.path().unwrap().display().to_string();
    let options = || StartupOptions {
        session: Some(path.clone()),
        ..rig.options()
    };
    drop(host);
    let mut host = rig.open(options()).await;
    turn(&mut host, "resumed").await;
    let resumed = request(&rig);
    assert_eq!(heard(&resumed)[4..], ["third", "resumed"]);
    assert!(extends(&resumed, &third));
    put(&host, "MEMORY.md", "- [一](one.md)\n- [三](three.md)\n");
    drop(host);
    let mut host = rig.open(options()).await;
    turn(&mut host, "resumed again").await;
    let later = request(&rig);
    let words = heard(&later);
    assert!(words[6].ends_with("\n\nNew in it:\n- [三](three.md)"));
    assert_eq!(words[7..], ["resumed again"]);
    assert!(extends(&later, &resumed));

    // 压缩：前面的本来就要重算，整份重放一遍。
    let compacting = host
        .agent
        .compact(None, CancellationToken::new(), |_| {})
        .await;
    compacting.unwrap();
    turn(&mut host, "after compaction").await;
    let compacted = request(&rig);
    let words = heard(&compacted);
    let [.., index, last] = words.as_slice() else {
        panic!("{words:?}");
    };
    assert!(index.ends_with("\n\n- [一](one.md)\n- [三](three.md)"));
    assert_eq!(last, "after compaction");
    assert_eq!(system(&compacted), system(&first));
}

/// 模型用自己的工具记：来历自动补上，写完不再告诉它一遍；没读过的不让覆盖。
#[tokio::test]
async fn the_model_keeps_notes_with_its_own_tools() {
    let rig = Rig::new(|body| {
        let messages = body["messages"].as_array().unwrap();
        let last = messages.last().unwrap();
        let text = last["content"].as_str().unwrap_or_default();
        // 用户的话就是要调用的工具和参数。
        match text.split_once(' ') {
            Some((name, input)) if last["role"] == "user" => {
                let name = ["write", "read"].into_iter().find(|tool| *tool == name);
                Answer::Call(vec![(name.unwrap(), serde_json::from_str(input).unwrap())])
            }
            _ => Answer::Say("done".into()),
        }
    });
    remembering(&rig);
    let mut host = rig.open(rig.options()).await;
    let directory = host.memory.as_ref().unwrap().directory().to_owned();
    let session = host.agent.session_id();
    let result = async |host: &mut PreparedHost, tool: &str, input: Value| {
        turn(host, &format!("{tool} {input}")).await;
        let (role, text) = said(&request(&rig)).pop().unwrap();
        assert_eq!(role, "tool");
        text
    };

    let note = directory.join("db.md");
    let text = "---\nname: db\ndescription: 连真库\nmetadata:\n  type: feedback\n---\n正文\n";
    let input = json!({"path":note, "content":text});
    result(&mut host, "write", input.clone()).await;
    let written = fs::read_to_string(&note).unwrap();
    assert!(written.contains(&format!("  originSessionId: {session}\n")));
    let index = directory.join("MEMORY.md");
    let line = json!({"path":index, "content":"- [连真库](db.md)\n"});
    result(&mut host, "write", line).await;
    let read = result(&mut host, "read", json!({"path":note})).await;
    assert_eq!(read, written);
    let words = heard(&request(&rig));
    assert!(words.iter().all(|text| !text.starts_with("[memory]")));

    // 别的会话改过：要先读。
    put(&host, "db.md", "别人写的");
    let refused = result(&mut host, "write", input).await;
    assert!(refused.contains("Read it first"), "{refused}");
    assert_eq!(fs::read_to_string(&note).unwrap(), "别人写的");
}

/// 子代理看得到记着什么，不带怎么记。没打开时谁都没有。
#[tokio::test]
async fn subagents_see_the_index_only() {
    let task = json!({"description":"Look", "prompt":"look around", "run_in_background":false});
    let answer = move |body: &Value| match said(body).last() {
        _ if from_subagent(body) => Answer::Say("Looked.".into()),
        Some((role, text)) if role == "user" && text == "go" => {
            Answer::Call(vec![("agent", task.clone())])
        }
        _ => Answer::Say("done".into()),
    };
    let rig = Rig::new(answer.clone());
    remembering(&rig);
    let mut host = rig.open(rig.options()).await;
    put(&host, "MEMORY.md", "- [一](one.md)\n");
    turn(&mut host, "go").await;
    assert!(system(&request(&rig)).contains("<memory>"));
    let delegated = rig.delegated();
    let words = heard(&delegated[0]);
    assert!(words[0].starts_with("[memory]\n") && words[0].ends_with("\n\n- [一](one.md)"));
    assert_eq!(words[1..], ["look around"]);
    assert!(!system(&delegated[0]).contains("<memory>"));

    let plain = Rig::new(answer);
    let mut host = plain.open(plain.options()).await;
    assert!(host.memory.is_none());
    turn(&mut host, "go").await;
    assert_eq!(plain.delegated().len(), 1);
    assert!(!json!(plain.requests()).to_string().contains("memory"));
}

#[tokio::test]
async fn an_unusable_directory_is_reported_at_startup() {
    let rig = Rig::new(|_| Answer::Say("done".into()));
    remembering(&rig);
    assert!(rig.open(rig.options()).await.file_warnings.is_empty());
    let notes = rig.home().join("memory");
    fs::create_dir_all(rig.home()).unwrap();
    fs::write(&notes, "不是目录").unwrap();
    let mut host = rig.open(rig.options()).await;
    let warnings = &host.file_warnings;
    assert!(
        warnings.len() == 1 && warnings[0].contains(notes.to_str().unwrap()),
        "{warnings:?}"
    );
    turn(&mut host, "hi").await;
    assert_eq!(heard(&request(&rig)), ["hi"]);
}
