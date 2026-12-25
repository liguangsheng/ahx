use crate::{
    Choice, SessionId, StartupOptions, ThinkingLevel, Toolset, TrustDecider, TrustDecision,
    TrustPrompt, config,
    models::{Catalog, Tuning},
    prepare,
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

fn config(workspace: &Path) -> config::Config {
    config::Settings::default()
        .resolve(config::Overrides {
            workspace: Some(workspace.to_path_buf()),
            ..config::Overrides::default()
        })
        .unwrap()
}

/// 目录里没有可以另选的模型。
fn toolset(workspace: &Path, choice: &Choice<'_>, interactive: bool) -> anyhow::Result<Toolset> {
    let catalog = Catalog::new(config::Settings::default(), Tuning::default());
    let config = Arc::new(config(workspace));
    crate::toolset(&config, workspace, &Arc::new(catalog), choice, interactive)
}

/// 选好工具，派活的插件也登记了；没有角色文件。
fn chosen(workspace: &Path, choice: &Choice<'_>, interactive: bool) -> Toolset {
    let mut toolset = toolset(workspace, choice, interactive).unwrap();
    let options = ahx_agent::Options {
        background: interactive,
        ..ahx_agent::Options::default()
    };
    toolset.complete(options).unwrap();
    toolset
}

fn declared(choice: &Choice<'_>) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let registry = chosen(dir.path(), choice, true).registry;
    registry
        .definitions()
        .iter()
        .map(|definition| definition.name.clone())
        .collect()
}

fn declared_json(choice: &Choice<'_>) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let registry = chosen(dir.path(), choice, true).registry;
    registry
        .definitions()
        .iter()
        .map(|definition| {
            json!({
                "type": "function",
                "function": {
                    "name": definition.name,
                    "description": definition.description,
                    "parameters": definition.parameters,
                }
            })
        })
        .collect()
}

/// 期望值来自 Pi 1.9.0 的默认工具集（`tests/fixtures/pi_default_tools.json`，由 Node 生成）。
#[test]
fn default_tools_match_pi_in_name_order_description_and_schema() {
    let fixture: Value =
        serde_json::from_str(include_str!("../tests/fixtures/pi_default_tools.json")).unwrap();
    assert_eq!(
        json!(declared(&Choice::default())),
        json!(["read", "bash", "edit", "write"])
    );
    assert_eq!(json!(declared_json(&Choice::default())), fixture);
}

#[test]
fn tool_selection_keeps_pi_order() {
    let pick = |entries: &[&str]| {
        let entries: Vec<String> = entries.iter().map(|entry| (*entry).to_owned()).collect();
        declared(&Choice {
            tools: Some(&entries),
            ..Choice::default()
        })
    };
    // 确切名字按给出顺序。
    assert_eq!(pick(&["write", "read"]), ["write", "read"]);
    // 模式命中的工具按 Pi 注册顺序排在确切名字之后。
    assert_eq!(pick(&["gr*", "read"]), ["read", "grep"]);
    assert_eq!(
        pick(&["*"]),
        [
            "read",
            "bash",
            "edit",
            "write",
            "grep",
            "find",
            "ls",
            "todo",
            "ask_user_question",
            "bash_background",
            "bash_stop",
            "web_search",
            "web_fetch",
            "agent",
            "agent_send",
            "agent_stop"
        ]
    );

    let defaults = vec!["-bash".to_owned()];
    assert_eq!(
        declared(&Choice {
            default_tools: Some(&defaults),
            ..Choice::default()
        }),
        ["read", "edit", "write"]
    );

    let excluded = vec!["write".to_owned()];
    assert_eq!(
        declared(&Choice {
            exclude: &excluded,
            ..Choice::default()
        }),
        ["read", "bash", "edit"]
    );
}

fn picked(tools: &str, exclude: &str, interactive: bool) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let (tools, exclude) = (crate::tools::split(tools), crate::tools::split(exclude));
    let choice = Choice {
        tools: Some(&tools),
        exclude: &exclude,
        ..Choice::default()
    };
    let toolset = chosen(dir.path(), &choice, interactive);
    let definitions = toolset.registry.definitions().iter();
    definitions.map(|tool| tool.name.clone()).collect()
}

#[test]
fn stopping_a_command_comes_with_leaving_it_in_the_background() {
    assert_eq!(
        picked("bash_background,read", "", true),
        ["bash_background", "bash_stop", "read"]
    );
    assert_eq!(picked("read,bash_stop", "", true), ["read"]);
    assert_eq!(
        picked("bash_background", "bash_stop", true),
        ["bash_background"]
    );
    // 没有人接收后台的结果。
    assert_eq!(picked("bash,bash_background", "", false), ["bash"]);

    let dir = tempfile::tempdir().unwrap();
    let all = vec!["*".to_owned()];
    let choice = Choice {
        tools: Some(&all),
        ..Choice::default()
    };
    let toolset = chosen(dir.path(), &choice, true);
    let theirs = [
        "read",
        "bash",
        "edit",
        "write",
        "grep",
        "find",
        "ls",
        "web_search",
        "web_fetch",
    ];
    assert_eq!(toolset.for_subagents(), theirs);
}

#[test]
fn talking_to_subagents_comes_with_starting_them() {
    assert_eq!(
        picked("read,agent", "", true),
        ["read", "agent", "agent_send", "agent_stop"]
    );
    // 单独写它们没有意义，明确排除时照办。
    assert_eq!(picked("read,agent_stop", "", true), ["read"]);
    assert_eq!(picked("agent", "agent_s*", true), ["agent"]);
    let defaults = ["+agent", "-agent_stop"].map(String::from);
    let choice = Choice {
        default_tools: Some(&defaults),
        ..Choice::default()
    };
    assert_eq!(declared(&choice)[4..], ["agent", "agent_send"]);
    // 打印和 JSON 模式一律等结果，没有后台可停。
    let all = picked("*", "", false);
    assert_eq!(all.last().unwrap(), "agent_send");
}

#[test]
fn unselected_tools_stay_registered_but_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let chosen = chosen(dir.path(), &Choice::default(), true).registry;
    assert!(chosen.get("grep").is_none());
    assert!(chosen.get("find").is_none());
    assert_eq!(
        chosen.names(),
        [
            "ls",
            "read",
            "grep",
            "write",
            "edit",
            "find",
            "bash",
            "todo",
            "ask_user_question",
            "bash_background",
            "bash_stop",
            "web_search",
            "web_fetch",
            "agent",
            "agent_send",
            "agent_stop"
        ]
    );

    // 读写文件和执行命令是基本功能，不算插件。
    let plugins: Vec<_> = chosen.manifests().iter().map(|item| &item.name).collect();
    assert_eq!(
        plugins,
        [
            "todo",
            "ask",
            "background",
            "goal",
            "rename",
            "web",
            "agent"
        ]
    );

    let typo = vec!["nope".to_owned()];
    let error = toolset(
        dir.path(),
        &Choice {
            tools: Some(&typo),
            ..Choice::default()
        },
        true,
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("'nope'"), "{error}");
}

#[test]
fn tools_that_wait_for_the_user_need_an_interface() {
    let dir = tempfile::tempdir().unwrap();
    let extra = vec!["+todo".to_owned(), "+ask_user_question".to_owned()];
    let choice = Choice {
        default_tools: Some(&extra),
        ..Choice::default()
    };
    let offered = |interactive| {
        let registry = chosen(dir.path(), &choice, interactive).registry;
        let definitions = registry.definitions().iter();
        definitions
            .map(|definition| definition.name.clone())
            .collect::<Vec<_>>()
    };
    let basic = ["read", "bash", "edit", "write", "todo"];
    assert_eq!(offered(false), basic);
    assert_eq!(offered(true), [&basic[..], &["ask_user_question"]].concat());
}

fn write_prompt_files(root: &std::path::Path, files: Option<&Value>) {
    let Some(files) = files.and_then(Value::as_object) else {
        return;
    };
    for (name, content) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content.as_str().unwrap()).unwrap();
    }
}

fn render_prompt_case(
    case: &Value,
    workspace: &std::path::Path,
    global: &std::path::Path,
) -> String {
    write_prompt_files(global, case.get("global_files"));
    write_prompt_files(workspace, case.get("workspace_files"));
    write_prompt_files(
        &workspace.join(crate::prompt::PROJECT_DIR),
        case.get("project_files"),
    );
    let cwd = match case.get("cwd_subdir").and_then(Value::as_str) {
        Some(subdir) => workspace.join(subdir),
        None => workspace.to_path_buf(),
    };
    std::fs::create_dir_all(&cwd).unwrap();

    let system_prompt = case.get("system_prompt").and_then(Value::as_str);
    let append: Vec<String> = case
        .get("append_system_prompt")
        .and_then(Value::as_str)
        .map(|text| vec![text.to_owned()])
        .unwrap_or_default();
    let selected = case
        .get("tools")
        .and_then(Value::as_str)
        .map(crate::tools::split);
    let choice = Choice {
        tools: selected.as_deref(),
        ..Choice::default()
    };
    let registry = chosen(workspace, &choice, true).registry;
    let sources = crate::prompt::Sources {
        system: system_prompt,
        append: &append,
        project: &workspace.join(crate::prompt::PROJECT_DIR),
        global,
        workspace: &cwd,
        no_context_files: case
            .get("no_context_files")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        exempt: None,
    };
    let prompt = sources
        .assemble(
            case.get("trusted")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        )
        .unwrap();
    let model = case.get("model").map(|model| {
        let mut config = config(workspace);
        config.model = model["id"].as_str().unwrap().into();
        config.model_name = model["name"].as_str().unwrap().into();
        config.provider = model["provider"].as_str().unwrap().into();
        crate::models::connect(&config).unwrap()
    });
    let skills = crate::skills::Sources::new(global, &cwd, None, &[], &[], false).load(
        case.get("trusted")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    );
    crate::prompt::render(&prompt, &registry, &cwd, &skills.skills)
        .render(model.as_ref().map(|model| model as &dyn ahx_core::Model))
}

#[test]
fn developer_prompt_model_section_matches_pi_fixture() {
    let fixture: Value =
        serde_json::from_str(include_str!("../tests/fixtures/pi_developer_prompt.json")).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let global = root.path().join("global");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        let actual = render_prompt_case(case, &workspace, &global)
            .replace(&workspace.display().to_string(), "<WS>");
        assert_eq!(
            actual,
            case["expected"].as_str().unwrap(),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn complete_tools_skills_and_model_prompt_matches_pi_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../tests/fixtures/pi_tools_skills_prompt.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let global = root.path().join("global");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        let actual = render_prompt_case(case, &workspace, &global)
            .replace(&global.display().to_string(), "<GLOBAL>")
            .replace(&workspace.display().to_string(), "<WS>");
        assert_eq!(
            actual,
            case["expected"].as_str().unwrap(),
            "{}",
            case["name"]
        );
    }
}

/// 期望值来自 Pi 1.9.0 的 system 消息（去掉 <docs>，路径归一化）。
#[test]
fn system_prompt_matches_pi_fixture() {
    let fixture: Value =
        serde_json::from_str(include_str!("../tests/fixtures/pi_system_prompt.json")).unwrap();
    let mut failures = Vec::new();
    for case in fixture["cases"].as_array().unwrap() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let global = root.path().join("global");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&global).unwrap();
        let actual = render_prompt_case(case, &workspace, &global)
            .replace(&global.display().to_string(), "<GLOBAL>")
            .replace(&workspace.display().to_string(), "<WS>");
        let expected = case["expected"].as_str().unwrap();
        if actual != expected {
            failures.push(format!(
                "{}: system 消息不一致\n--- Pi ---\n{expected}\n--- ahx ---\n{actual}",
                case["name"]
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

struct NoTrust;

#[ahx_core::async_trait]
impl TrustDecider for NoTrust {
    async fn decide(&mut self, _: TrustPrompt) -> anyhow::Result<TrustDecision> {
        panic!("没有要信任的项目文件")
    }
}

/// 换档位那一条也在文件里，否则再续接时从那里往前的历史都接不上。
#[tokio::test]
async fn resuming_with_another_thinking_level_is_recorded() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let config = root.path().join("settings.json");
    let settings = json!({
        "defaultProvider":"p", "defaultModel":"m",
        "providers":{"p":{
            "api":"openai-completions", "baseUrl":"http://p.invalid", "apiKey":"x",
            "models":{"m":{"model":"m", "reasoning":true}}
        }}
    });
    std::fs::write(&config, settings.to_string()).unwrap();
    let records = [
        json!({"type":"session", "id":SessionId::now_v7().to_string(), "cwd":workspace}),
        json!({
            "type":"message", "id":"a", "parentId":null, "timestamp":"2026-12-23T00:00:00.000Z",
            "message":{"role":"user", "content":"start"}
        }),
        json!({
            "type":"thinking_level_change", "id":"b", "parentId":"a",
            "timestamp":"2026-12-23T00:00:00.000Z", "thinkingLevel":"low"
        }),
    ];
    let path = root.path().join("session.jsonl");
    std::fs::write(&path, records.map(|record| format!("{record}\n")).concat()).unwrap();

    let options = StartupOptions {
        config_path: Some(config),
        workspace: Some(workspace),
        session: Some(path.display().to_string()),
        thinking_level: Some(ThinkingLevel::High),
        no_skills: true,
        no_context_files: true,
        ..StartupOptions::default()
    };
    let prepared = prepare(options, &mut NoTrust).await.unwrap().unwrap();
    let leaf = prepared.agent.active_leaf_id().unwrap();
    let saved = prepared.session_log.entry(leaf).unwrap().unwrap();
    assert_eq!(saved.parent_id.as_deref(), Some("b"));
}

/// 任务计划在压缩掉的那部分里，续接后照样显示；用量也按整个会话算。
#[tokio::test]
async fn resuming_a_compacted_session_restores_plugins_and_usage() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    let config = root.path().join("settings.json");
    std::fs::write(&config, r#"{"defaultTools":["+todo"]}"#).unwrap();
    let message = |id: &str, parent: &str, message: Value| {
        json!({
            "type":"message", "id":id, "parentId":parent,
            "timestamp":"2026-12-23T00:00:00.000Z", "message":message
        })
    };
    let usage = json!({"input":10, "output":3, "totalTokens":13});
    let plan = json!({"action":"set", "state":{"phases":[
        {"name":"A", "tasks":[{"name":"early step", "description":"detail", "status":"pending"}]}
    ]}});
    let records = [
        json!({"type":"session", "id":SessionId::now_v7().to_string(), "cwd":workspace}),
        message("a", "", json!({"role":"user", "content":"start"})),
        message(
            "b",
            "a",
            json!({
                "role":"assistant", "usage":usage, "stopReason":"toolUse",
                "content":[{"type":"toolCall", "id":"call", "name":"todo", "arguments":{}}]
            }),
        ),
        message(
            "c",
            "b",
            json!({
                "role":"toolResult", "toolCallId":"call", "toolName":"todo",
                "content":[{"type":"text", "text":"saved"}], "details":plan
            }),
        ),
        message("d", "c", json!({"role":"user", "content":"go on"})),
        message(
            "e",
            "d",
            json!({
                "role":"assistant", "usage":usage, "stopReason":"stop",
                "content":[{"type":"text", "text":"done"}]
            }),
        ),
        json!({
            "type":"compaction", "id":"f", "parentId":"e", "firstKeptEntryId":"d",
            "timestamp":"2026-12-23T00:00:00.000Z", "summary":"checkpoint", "tokensBefore":9
        }),
    ];
    let path = root.path().join("session.jsonl");
    std::fs::write(&path, records.map(|record| format!("{record}\n")).concat()).unwrap();

    let options = StartupOptions {
        config_path: Some(config),
        workspace: Some(workspace),
        session: Some(path.display().to_string()),
        no_skills: true,
        no_context_files: true,
        ..StartupOptions::default()
    };
    let prepared = prepare(options, &mut NoTrust).await.unwrap().unwrap();
    let ids: Vec<_> = prepared.agent.entries().iter().map(|e| &e.id).collect();
    assert_eq!(ids, ["d", "e", "f"]);
    assert_eq!(prepared.replies.len(), 2);
    let views: Vec<_> = prepared.live_views.iter().map(|view| view()).collect();
    assert!(format!("{views:?}").contains("early step"), "{views:?}");
}
