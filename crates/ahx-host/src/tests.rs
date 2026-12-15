use crate::{Choice, registry};
fn declared(choice: &Choice<'_>) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let (registry, _) = registry(dir.path(), choice).unwrap();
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
    let (read_only, _) = registry(dir.path(), &Choice::default()).unwrap();
    assert!(read_only.get("write").is_none());
    assert_eq!(read_only.names(), ["ls", "read", "grep", "write"]);
}

#[test]
fn allow_write_and_tools_flags_reach_the_registry() {
    let writable = Choice {
        allow_write: true,
        ..Choice::default()
    };
    assert_eq!(declared(&writable), ["grep", "ls", "read", "write"]);

    let only = vec!["read".to_owned()];
    let read = Choice {
        tools: Some(&only),
        ..Choice::default()
    };
    assert_eq!(declared(&read), ["read"]);

    let dir = tempfile::tempdir().unwrap();
    let typo = vec!["nope".to_owned()];
    let error = registry(
        dir.path(),
        &Choice {
            tools: Some(&typo),
            ..Choice::default()
        },
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("'nope'"), "{error}");

    let persistent = Choice {
        tools: Some(&only),
        write_by_default: true,
        ..Choice::default()
    };
    assert_eq!(declared(&persistent), ["read"]);
}
