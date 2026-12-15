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
    assert_eq!(output.content, "hello agent");
    assert_eq!(output.details.as_ref().unwrap()["path"], "note.txt");
    assert!(output.details.as_ref().unwrap().get("content").is_none());

    let file_text = "{\"content\":\"not a preview field\"}\nquoted: \"text\"\\path";
    std::fs::write(root.path().join("literal.json"), file_text).unwrap();
    let raw = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"literal.json"}), context())
        .await
        .unwrap();
    assert_eq!(raw.content, file_text);
    assert_eq!(raw.details.as_ref().unwrap()["path"], "literal.json");
    assert!(raw.details.as_ref().unwrap().get("content").is_none());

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

    let output = registry
        .get("write")
        .unwrap()
        .execute(json!({"path":"nested/out.txt","content":"new"}), context())
        .await
        .unwrap();
    assert_eq!(output.content, "Wrote nested/out.txt (3 bytes).");
    assert_eq!(output.details.as_ref().unwrap()["bytes"], 3);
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
    assert!(!listing.content.contains(".ahx"));
    assert_eq!(listing.details.as_ref().unwrap()["truncated"], false);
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

#[tokio::test]
async fn read_returns_file_text_and_a_continuation_hint() {
    const PAGE: usize = 16_384;
    let root = tempdir().unwrap();
    let text = format!("{}!", "x".repeat(PAGE));
    std::fs::write(root.path().join("large.txt"), &text).unwrap();
    let registry = registry(root.path());

    let first = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"large.txt"}), context())
        .await
        .unwrap();
    assert!(first.content.starts_with(&"x".repeat(PAGE)));
    assert!(first.content.ends_with(&format!(
        "[Showing characters 1-{PAGE} of {}. Use offset={PAGE} to continue.]",
        PAGE + 1
    )));
    let details = first.details.as_ref().unwrap();
    assert_eq!(details["offset"], 0);
    assert_eq!(details["total_chars"], PAGE + 1);
    assert_eq!(details["next_offset"], PAGE);
    assert!(details.get("content").is_none());
    assert!(!first.content.starts_with('{'));

    let second = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":"large.txt", "offset":PAGE}), context())
        .await
        .unwrap();
    assert_eq!(second.content, "!");
    assert_eq!(
        second.details.as_ref().unwrap()["next_offset"],
        serde_json::Value::Null
    );
}

#[tokio::test]
async fn ls_returns_entries_and_marks_truncation_in_text() {
    let root = tempdir().unwrap();
    for index in 0..257 {
        std::fs::write(root.path().join(format!("entry-{index:03}")), "").unwrap();
    }
    let registry = registry(root.path());

    let result = registry
        .get("ls")
        .unwrap()
        .execute(json!({}), context())
        .await
        .unwrap();
    assert_eq!(result.details.as_ref().unwrap()["truncated"], true);
    assert!(result.details.as_ref().unwrap().get("entries").is_none());
    assert!(
        result
            .content
            .ends_with("[Listing truncated after 256 entries.]")
    );
}

#[tokio::test]
async fn grep_formats_matches_and_reports_empty_or_truncated_results() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/lib.rs"), "hit one\nmiss\nhit two\n").unwrap();
    let registry = registry(root.path());

    let result = registry
        .get("grep")
        .unwrap()
        .execute(
            json!({"path":"src", "query":"hit", "max_results":1}),
            context(),
        )
        .await
        .unwrap();
    assert!(result.content.starts_with("src/lib.rs:1: hit one"));
    assert!(result.content.contains("[Search results truncated;"));
    assert_eq!(result.details.as_ref().unwrap()["truncated"], true);
    assert!(result.details.as_ref().unwrap().get("matches").is_none());

    let empty = registry
        .get("grep")
        .unwrap()
        .execute(json!({"path":"src", "query":"absent"}), context())
        .await
        .unwrap();
    assert_eq!(empty.content, "No matches found.");
}

#[tokio::test]
async fn ls_formats_directories_with_a_slash() {
    let root = tempdir().unwrap();
    std::fs::create_dir(root.path().join("folder")).unwrap();
    std::fs::write(root.path().join("file.txt"), "").unwrap();
    let registry = registry(root.path());

    let result = registry
        .get("ls")
        .unwrap()
        .execute(json!({}), context())
        .await
        .unwrap();
    assert_eq!(result.content, "file.txt\nfolder/");
}

#[tokio::test]
async fn workspace_rejects_absolute_and_symlink_paths() {
    let root = tempdir().unwrap();
    let outside = tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
    let registry = registry(root.path());

    let absolute = registry
        .get("read")
        .unwrap()
        .execute(json!({"path":outside.path().join("secret.txt")}), context())
        .await;
    assert!(absolute.is_err());

    #[cfg(unix)]
    {
        let linked = registry
            .get("read")
            .unwrap()
            .execute(json!({"path":"link/secret.txt"}), context())
            .await;
        assert!(linked.is_err());
    }
}

fn context() -> ahx_core::ToolContext {
    ahx_core::ToolContext {
        session_id: ahx_core::SessionId::new_v4(),
        working_dir: std::env::temp_dir(),
    }
}
