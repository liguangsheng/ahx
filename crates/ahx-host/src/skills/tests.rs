use super::*;
use std::fs;
use tempfile::tempdir;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn skill(path: &Path, name: &str) {
    write(
        path,
        &std::format!("---\nname: {name}\ndescription: Use {name}\n---\nSECRET BODY\n"),
    );
}

fn names(loaded: &Loaded) -> Vec<&str> {
    loaded
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .collect()
}

#[test]
fn discovery_uses_project_precedence_and_stops_at_repository_root() {
    let root = tempdir().unwrap();
    let home = root.path().join("user");
    let global = home.join(".ahx");
    let repo = root.path().join("repo");
    let cwd = repo.join("src");
    fs::create_dir_all(&cwd).unwrap();
    write(&repo.join(".git"), "gitdir: somewhere");
    skill(&global.join("skills/global/SKILL.md"), "global");
    skill(&home.join(".agents/skills/shared/SKILL.md"), "shared");
    skill(&cwd.join(".ahx/skills/native/SKILL.md"), "native");
    skill(&cwd.join(".agents/skills/nearest/SKILL.md"), "nearest");
    skill(&repo.join(".agents/skills/shared/SKILL.md"), "shared");
    skill(
        &root.path().join(".agents/skills/outside/SKILL.md"),
        "outside",
    );
    let sources = Sources::new(&global, &cwd, Some(&home), &[], &[], false);
    let trusted = sources.load(true);
    assert_eq!(names(&trusted), ["native", "nearest", "shared", "global"]);
    assert!(trusted.skills[2].path.starts_with(&repo));
    assert_eq!(trusted.warnings.len(), 1);
    let untrusted = sources.load(false);
    assert_eq!(names(&untrusted), ["global", "shared"]);
    assert_eq!(sources.skipped(false).len(), 3);
    assert!(sources.skipped(true).is_empty());
}

#[test]
fn explicit_paths_work_with_no_skills_and_configuration_paths_use_global_base() {
    let root = tempdir().unwrap();
    let home = root.path().join("user");
    let global = home.join(".ahx");
    let cwd = root.path().join("workspace");
    skill(&global.join("extra/SKILL.md"), "configured");
    skill(&home.join("manual/SKILL.md"), "manual");
    skill(&cwd.join("one.md"), "explicit");
    skill(&global.join("skills/default/SKILL.md"), "default");
    let configured = [PathBuf::from("extra")];
    let explicit = [PathBuf::from("~/manual"), PathBuf::from("one.md")];
    let sources = Sources::new(&global, &cwd, Some(&home), &configured, &explicit, false);
    assert_eq!(
        names(&sources.load(false)),
        ["manual", "explicit", "configured", "default"]
    );
    let sources = Sources::new(&global, &cwd, Some(&home), &configured, &explicit, true);
    assert_eq!(names(&sources.load(false)), ["manual", "explicit"]);
}

#[test]
fn discovery_obeys_ignore_rules_skill_roots_and_hidden_directories() {
    let root = tempdir().unwrap();
    skill(&root.path().join("root.md"), "standalone");
    skill(&root.path().join("group/one/SKILL.md"), "one");
    skill(&root.path().join("group/two.md"), "not-a-skill-root");
    skill(&root.path().join("declared/SKILL.md"), "declared");
    skill(&root.path().join("declared/nested/SKILL.md"), "nested");
    skill(&root.path().join("ignored/SKILL.md"), "ignored");
    skill(&root.path().join("fd-ignored/SKILL.md"), "fd-ignored");
    skill(&root.path().join(".hidden/SKILL.md"), "hidden");
    skill(
        &root.path().join("node_modules/dependency/SKILL.md"),
        "dependency",
    );
    write(&root.path().join(".gitignore"), "ignored/\n");
    write(&root.path().join(".fdignore"), "fd-ignored/\n");
    write(&root.path().join("README.md"), "Ordinary documentation");
    let loaded = driver::load(root.path());
    assert_eq!(names(&loaded), ["declared", "one", "standalone"]);
    assert!(loaded.warnings.is_empty());
}

#[test]
fn frontmatter_supports_yaml_multiline_bom_and_xml_escaping_without_loading_bodies() {
    let root = tempdir().unwrap();
    write(
        &root.path().join("fallback/SKILL.md"),
        "\u{feff}---\r\ndescription: >-\r\n  Read <files> & \"data\"\r\n  when needed.\r\nmetadata:\r\n  owner: example\r\n---\r\nSECRET BODY\r\n",
    );
    write(
        &root.path().join("hidden/SKILL.md"),
        "---\nname: hidden\ndescription: Hidden skill\ndisable-model-invocation: true\n---\nDo not advertise\n",
    );
    let loaded = driver::load(root.path());
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let prompt = format(&loaded.skills, "read").unwrap();
    assert!(prompt.contains("<name>fallback</name>"));
    assert!(prompt.contains("Read &lt;files&gt; &amp; &quot;data&quot; when needed."));
    assert!(!prompt.contains("SECRET BODY"));
    assert!(!prompt.contains("<name>hidden</name>"));
    assert!(
        format(&loaded.skills, "bash")
            .unwrap()
            .contains("Use bash to load")
    );
}

#[test]
fn invalid_metadata_is_diagnostic_and_does_not_abort_other_skills() {
    let root = tempdir().unwrap();
    write(
        &root.path().join("bad/SKILL.md"),
        "---\nname: [broken\n---\n",
    );
    write(
        &root.path().join("empty/SKILL.md"),
        "---\nname: empty\n---\n",
    );
    write(
        &root.path().join("number/SKILL.md"),
        "---\ndescription: 123\n---\n",
    );
    skill(&root.path().join("valid/SKILL.md"), "valid");
    let loaded = driver::load(root.path());
    assert_eq!(names(&loaded), ["valid"]);
    assert_eq!(loaded.warnings.len(), 3);
}

#[cfg(unix)]
#[test]
fn symlinks_are_followed_deduplicated_and_cycles_are_skipped() {
    use std::os::unix::fs::symlink;
    let root = tempdir().unwrap();
    let global = root.path().join("global");
    let cwd = root.path().join("workspace");
    let shared = root.path().join("actual");
    skill(&shared.join("one/SKILL.md"), "one");
    fs::create_dir_all(global.join("skills")).unwrap();
    symlink(&shared, global.join("skills/link")).unwrap();
    symlink(&shared, shared.join("cycle")).unwrap();
    let explicit = [shared];
    let sources = Sources::new(&global, &cwd, None, &[], &explicit, false);
    let loaded = sources.load(false);
    assert_eq!(names(&loaded), ["one"]);
    assert!(loaded.warnings.is_empty());
}
