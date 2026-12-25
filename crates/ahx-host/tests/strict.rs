//! 严格约束：受约束的模型读到约定、执行收不回来的命令要用户同意；换模型和派出子代理时，
//! 都看正在用的是哪个模型。

#[allow(dead_code)]
mod support;

use ahx_host::{Answer as Choice, PreparedHost, PromptSource, Reply, StartupOptions};
use serde_json::{Value, json};
use std::fs;
use support::{Answer, Rig, from_subagent, said, system, turn};

/// 看起来要推送，其实不会执行到；执行了就留下 ran 这个文件。
const PUSH: &str = "false && git push; echo ran > ran";

/// `deep-1` 不受约束，`plain-1` 受约束；全局和项目各有一份约定。
fn rig(answer: impl Fn(&Value) -> Answer + Send + Sync + 'static) -> Rig {
    let rig = Rig::new(answer);
    let path = rig.options().config_path.unwrap();
    let mut settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    settings["agentsStrict"] = json!({"exempt":["Deep-*"]});
    fs::write(path, settings.to_string()).unwrap();
    fs::create_dir_all(rig.home()).unwrap();
    fs::write(rig.home().join("AGENTS.strict.md"), "GLOBAL-STRICT").unwrap();
    fs::write(rig.work().join("AGENTS.strict.md"), "PROJECT-STRICT").unwrap();
    rig
}

fn with(rig: &Rig, model: &str) -> StartupOptions {
    StartupOptions {
        model: Some(model.into()),
        ..rig.options()
    }
}

/// 说 go 就推送一次，别的都答 ok。
fn pushes(body: &Value) -> Answer {
    match said(body).last() {
        Some((_, text)) if text == "go" => Answer::Call(vec![("bash", json!({"command":PUSH}))]),
        _ => Answer::Say("ok".into()),
    }
}

/// 最后一次请求里工具的结果。
fn result(rig: &Rig) -> String {
    let (role, text) = said(rig.requests().last().unwrap()).pop().unwrap();
    assert_eq!(role, "tool");
    text
}

fn ran(rig: &Rig) -> bool {
    let path = rig.work().join("ran");
    let ran = path.exists();
    let _ = fs::remove_file(path);
    ran
}

fn switch(host: &mut PreparedHost, model: &str) {
    let index = host.catalog.exact(model).unwrap();
    let switch = host.catalog.connect(index).unwrap();
    host.agent
        .set_model(switch.model, switch.temperature, switch.max_tool_rounds);
    host.catalog.entries()[index].record(&mut host.agent);
}

#[tokio::test]
async fn only_bound_models_read_the_rules_and_switching_follows() {
    let rig = rig(|_| Answer::Say("ok".into()));
    let mut host = rig.open(rig.options()).await;
    turn(&mut host, "hello").await;
    switch(&mut host, "p/plain-1");
    turn(&mut host, "hello").await;
    switch(&mut host, "p/deep-1");
    turn(&mut host, "hello").await;

    let requests = rig.requests();
    let count = |body: &Value| system(body).matches("STRICT").count();
    assert_eq!(requests.iter().map(count).collect::<Vec<_>>(), [0, 2, 0]);
    assert_eq!(system(&requests[0]), system(&requests[2]));

    // 接在各份约定之后，越具体的越靠后。
    let bound = system(&requests[1]);
    let places = [
        "PROJECT-RULE",
        "GLOBAL-STRICT",
        "PROJECT-STRICT",
        "</project_context>",
    ];
    let places = places.map(|text| bound.find(text).unwrap());
    assert!(places.is_sorted(), "{bound}");
}

#[tokio::test]
async fn the_startup_screen_lists_the_rules_in_effect() {
    let rig = rig(|_| Answer::Say("ok".into()));
    let listed = |host: &PreparedHost| {
        let sources = host.prompt_sources.iter();
        let files = sources.filter_map(|source| match source {
            PromptSource::File(path) => path.file_name()?.to_str().map(str::to_owned),
            PromptSource::Argument(_) => None,
        });
        files.filter(|name| name.contains("strict")).count()
    };
    assert_eq!(listed(&rig.open(rig.options()).await), 0);
    assert_eq!(listed(&rig.open(with(&rig, "plain")).await), 2);

    // 不读 AGENTS.md 时，全局的那份照样带上。
    let bare = StartupOptions {
        no_context_files: true,
        ..with(&rig, "plain")
    };
    let mut host = rig.open(bare).await;
    assert_eq!(listed(&host), 1);
    turn(&mut host, "hello").await;
    let body = &rig.requests()[0];
    assert!(system(body).contains("GLOBAL-STRICT") && !system(body).contains("PROJECT"));
}

#[tokio::test]
async fn a_bound_model_waits_for_the_user() {
    let rig = rig(pushes);
    let mut host = rig.open(with(&rig, "plain")).await;
    for (chosen, expected) in [(0, false), (1, true)] {
        let questions = host.questions.clone();
        let answer = async {
            let (id, asked) = loop {
                match questions.pending() {
                    Some(pending) => break pending,
                    None => tokio::task::yield_now().await,
                }
            };
            assert_eq!(asked[0].text, "plain-1 要推送\n\ngit push");
            let chosen = vec![chosen];
            let answers = vec![Some(Choice {
                chosen,
                ..Choice::default()
            })];
            let reply = Reply {
                answers,
                ..Reply::default()
            };
            assert!(questions.answer(id, reply));
        };
        tokio::join!(turn(&mut host, "go"), answer);
        assert_eq!(ran(&rig), expected);
        assert_eq!(result(&rig).contains("用户没有同意"), !expected);
    }

    // 换成不受约束的就不问了。
    switch(&mut host, "p/deep-1");
    turn(&mut host, "go").await;
    assert!(ran(&rig));
}

#[tokio::test]
async fn without_an_interface_there_is_nobody_to_ask() {
    let rig = rig(pushes);
    let options = StartupOptions {
        interactive: false,
        ..with(&rig, "plain")
    };
    let mut host = rig.open(options).await;
    turn(&mut host, "go").await;
    assert!(!ran(&rig));
    assert!(result(&rig).contains("这里问不到用户"));
}

/// 不受约束的模型把活派给受约束的：约束的是干活的那个。
#[tokio::test]
async fn a_subagent_is_bound_by_its_own_model() {
    let rig = rig(|body| {
        let said = said(body);
        let (role, text) = said.last().unwrap();
        if role == "tool" {
            return Answer::Say("ok".into());
        }
        if from_subagent(body) {
            return Answer::Call(vec![("bash", json!({"command":PUSH}))]);
        }
        let input = json!({
            "description":"push it", "prompt":"push", "subagent_type":"general",
            "run_in_background":false, "model":text
        });
        Answer::Call(vec![("agent", input)])
    });
    let mut host = rig.open(rig.options()).await;
    for (model, bound) in [("p/plain-1", true), ("p/deep-1", false)] {
        turn(&mut host, model).await;
        let requests = rig.delegated();
        let last = requests.last().unwrap();
        assert_eq!(system(last).contains("GLOBAL-STRICT"), bound);
        let (_, result) = said(last).pop().unwrap();
        assert_eq!(result.contains("这里问不到用户"), bound, "{result}");
        assert_eq!(ran(&rig), !bound);
    }
    assert!(host.questions.pending().is_none());
}

#[tokio::test]
async fn says_so_when_there_are_no_rules_to_apply() {
    let rig = rig(pushes);
    let plugins = |host: &PreparedHost| {
        let manifests = host.agent.plugins().manifests();
        manifests.iter().any(|plugin| plugin.name == "strict")
    };
    assert!(plugins(&rig.open(rig.options()).await));

    fs::remove_file(rig.home().join("AGENTS.strict.md")).unwrap();
    let mut host = rig.open(with(&rig, "plain")).await;
    assert!(!plugins(&host));
    let warned = host.file_warnings.iter();
    let warned: Vec<_> = warned
        .filter(|text| text.starts_with("agentsStrict：没有"))
        .collect();
    assert_eq!(warned.len(), 1);
    turn(&mut host, "go").await;
    assert!(ran(&rig));
    assert!(!system(&rig.requests()[0]).contains("STRICT"));
}
