use ahx_core::ToolRegistry;
use ahx_workspace::WorkspacePlugin;
use serde_json::json;
use tempfile::tempdir;

fn registry(root: &std::path::Path) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry
        .register_plugin(WorkspacePlugin::new(root).unwrap())
        .unwrap();
    registry
}

#[test]
fn plugin_offers_four_tools_named_like_pi() {
    let root = tempdir().unwrap();
    let registry = registry(root.path());
    assert_eq!(registry.names(), ["ls", "read", "grep", "write"]);
    let offered: Vec<_> = registry
        .definitions()
        .iter()
        .map(|def| def.name.as_str())
        .collect();
    assert_eq!(offered, ["ls", "read", "grep", "write"]);
}

#[tokio::test]
async fn read_tools_are_sandboxed_and_write_can_be_deselected() {
    let root = tempdir().unwrap();
    std::fs::write(root.path().join("note.txt"), "hello agent").unwrap();

    // 只读由宿主选择：插件仍注册 write，取消选中后模型看不到也调不到。
    let mut registry = registry(root.path());
    registry.retain(|name| name != "write");
    assert!(registry.get("write").is_none());
    assert!(registry.definitions().iter().all(|def| def.name != "write"));

    let output = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"note.txt"}), context())
        .await
        .unwrap();
    assert_eq!(output["content"], "hello agent");

    let outside = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"../note.txt"}), context())
        .await;
    assert!(outside.is_err());
}

#[tokio::test]
async fn write_tool_replaces_file_atomically() {
    let root = tempdir().unwrap();
    let registry = registry(root.path());

    registry
        .get("write")
        .unwrap()
        .execute(json!({"path":"nested/out.txt","content":"new"}), context())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.path().join("nested/out.txt")).unwrap(),
        "new"
    );
}

#[tokio::test]
async fn agent_cannot_reach_project_prompt_directory() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join(".ahx")).unwrap();
    std::fs::write(root.path().join(".ahx/SYSTEM.md"), "project prompt").unwrap();
    let registry = registry(root.path());

    let listing = registry
        .get("ls")
        .unwrap()
        .execute(json!({}), context())
        .await
        .unwrap();
    assert!(!listing.to_string().contains(".ahx"));
    for (tool, input) in [
        ("read", json!({"path": ".ahx/SYSTEM.md"})),
        (
            "write",
            json!({"path": ".ahx/SYSTEM.md", "content": "hijack"}),
        ),
    ] {
        let result = registry.get(tool).unwrap().execute(input, context()).await;
        assert!(result.is_err(), "{tool} reached .ahx");
    }
    assert_eq!(
        std::fs::read_to_string(root.path().join(".ahx/SYSTEM.md")).unwrap(),
        "project prompt"
    );
}

fn context() -> ahx_core::ToolContext {
    ahx_core::ToolContext {
        session_id: ahx_core::SessionId::new_v4(),
        working_dir: std::env::temp_dir(),
    }
}
