//! `/strict` 只是把约定放进对话：输入之前什么都没有，输入之后除了多一条消息，别的都不变。

#[allow(dead_code)]
mod support;

use ahx_host::{PreparedHost, strict_message};
use serde_json::{Value, json};
use std::fs;
use support::{Answer, Rig, said, system, turn};

fn messages(body: &Value) -> &[Value] {
    body["messages"].as_array().unwrap()
}

/// 用户在空闲时输入 `/strict`，界面做的事。
fn strict(host: &mut PreparedHost) {
    let message = strict_message(&host.strict_rules).unwrap();
    host.agent.queue_handle().leave(message);
    host.agent.settle_notices(|_| {});
}

#[tokio::test]
async fn the_rules_go_into_the_conversation_and_nothing_else_changes() {
    let rig = Rig::new(|body| match said(body).last() {
        Some((_, text)) if text == "go" => {
            // 看起来要推送，其实不会执行到。
            let command = "false && git push; echo ran > ran";
            Answer::Call(vec![("bash", json!({"command":command}))])
        }
        _ => Answer::Say("ok".into()),
    });
    let mut host = rig.open(rig.options()).await;
    assert!(strict_message(&host.strict_rules).is_err());
    fs::create_dir_all(rig.home()).unwrap();
    fs::write(rig.home().join("AGENTS.strict.md"), "STRICT-RULE").unwrap();
    turn(&mut host, "one").await;
    strict(&mut host);
    turn(&mut host, "two").await;

    let requests = rig.requests();
    let [before, after] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert!(!before.to_string().contains("STRICT"));
    // 系统提示词、工具和前面的话都没变，缓存还能用。
    assert_eq!(system(before), system(after));
    assert_eq!(before["tools"], after["tools"]);
    assert!(messages(after).starts_with(messages(before)));
    let said = said(after);
    let [.., (role, rules), (_, two)] = said.as_slice() else {
        panic!("{said:?}");
    };
    assert_eq!((role.as_str(), two.as_str()), ("user", "two"));
    assert!(rules.starts_with("[strict]\n") && rules.contains("\nSTRICT-RULE\n"));

    // 不拦命令，也没有要问的。
    turn(&mut host, "go").await;
    assert!(rig.work().join("ran").exists());
    assert!(host.questions.pending().is_none());
}

/// 以前按名单自动生效。现在不起作用了，启动时要说。
#[tokio::test]
async fn the_old_setting_is_reported() {
    let rig = Rig::new(|_| Answer::Say("ok".into()));
    let path = rig.options().config_path.unwrap();
    let mut settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    settings["agentsStrict"] = json!({"exempt":["deep-*"]});
    fs::write(path, settings.to_string()).unwrap();
    let host = rig.open(rig.options()).await;
    let [warning] = host.file_warnings.as_slice() else {
        panic!("{:?}", host.file_warnings);
    };
    assert!(warning.contains("agentsStrict 不再使用"), "{warning}");
}
