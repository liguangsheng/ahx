use crate::{Choice, config, registry};
use serde_json::{Value, json};

fn config(workspace: &std::path::Path) -> config::Config {
    config::Settings::default()
        .resolve(config::Overrides {
            workspace: Some(workspace.to_path_buf()),
            ..config::Overrides::default()
        })
        .unwrap()
}

fn declared(choice: &Choice<'_>) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry(&config(dir.path()), choice).unwrap();
    registry
        .definitions()
        .iter()
        .map(|definition| definition.name.clone())
        .collect()
}

fn declared_json(choice: &Choice<'_>) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry(&config(dir.path()), choice).unwrap();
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
        ["read", "bash", "edit", "write", "grep", "find", "ls"]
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

#[test]
fn unselected_tools_stay_registered_but_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let (chosen, _) = registry(&config(dir.path()), &Choice::default()).unwrap();
    assert!(chosen.get("grep").is_none());
    assert!(chosen.get("find").is_none());
    assert_eq!(
        chosen.names(),
        ["ls", "read", "grep", "write", "edit", "find", "bash"]
    );

    let typo = vec!["nope".to_owned()];
    let error = registry(
        &config(dir.path()),
        &Choice {
            tools: Some(&typo),
            ..Choice::default()
        },
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("'nope'"), "{error}");
}
