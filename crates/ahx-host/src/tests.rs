use crate::{Choice, config, registry};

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
    let mut names: Vec<_> = registry
        .definitions()
        .iter()
        .map(|definition| definition.name.clone())
        .collect();
    names.sort();
    names
}

#[test]
fn default_registry_declares_read_ls_grep_only() {
    assert_eq!(declared(&Choice::default()), ["grep", "ls", "read"]);
    let dir = tempfile::tempdir().unwrap();
    let (read_only, _) = registry(&config(dir.path()), &Choice::default()).unwrap();
    // edit、find 与 bash 已注册但不进默认选择：只由工具选择决定。
    assert!(read_only.get("write").is_none());
    assert!(read_only.get("edit").is_none());
    assert!(read_only.get("bash").is_none());
    assert_eq!(
        read_only.names(),
        ["ls", "read", "grep", "write", "edit", "find", "bash"]
    );
}

#[test]
fn tool_selection_alone_controls_write() {
    assert_eq!(declared(&Choice::default()), ["grep", "ls", "read"]);

    let only = vec!["read".to_owned()];
    assert_eq!(
        declared(&Choice {
            tools: Some(&only),
            ..Choice::default()
        }),
        ["read"]
    );

    let writable = vec!["read".to_owned(), "write".to_owned()];
    assert_eq!(
        declared(&Choice {
            tools: Some(&writable),
            ..Choice::default()
        }),
        ["read", "write"]
    );

    let defaults = vec!["+write".to_owned()];
    assert_eq!(
        declared(&Choice {
            default_tools: Some(&defaults),
            ..Choice::default()
        }),
        ["grep", "ls", "read", "write"]
    );

    let dir = tempfile::tempdir().unwrap();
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
