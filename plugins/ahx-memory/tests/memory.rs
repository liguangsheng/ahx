//! 系统提示词里的那一段和 Pi 的扩展逐字相同；样本由 `scripts/pi_memory_fixtures.mjs` 驱动扩展生成。

use ahx_core::{Plugin, SessionId};
use ahx_memory::Memory;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

/// 表情在 JavaScript 里算两个字符。
fn escape(path: &Path) -> String {
    let units = path.to_str().unwrap().encode_utf16();
    let plain = |unit| u8::try_from(unit).ok().filter(u8::is_ascii_alphanumeric);
    units
        .map(|unit| plain(unit).map_or('-', char::from))
        .collect()
}

/// 一个项目，和它的记忆目录里的文件；写成 `[文字, 次数]` 的重复这么多遍。
struct Project {
    root: TempDir,
    path: PathBuf,
    notes: PathBuf,
}

fn project(bare: bool, files: &Value) -> Project {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("项目🙂 a.b");
    fs::create_dir_all(&path).unwrap();
    if !bare {
        fs::create_dir(path.join(".git")).unwrap();
    }
    let notes = root
        .path()
        .join("memory")
        .join(escape(&path))
        .join("memory");
    let project = Project { root, path, notes };
    for (name, text) in files.as_object().into_iter().flatten() {
        let text = match text.as_array() {
            Some(repeated) => {
                let times = repeated[1].as_u64().unwrap() as usize;
                repeated[0].as_str().unwrap().repeat(times)
            }
            None => text.as_str().unwrap().to_owned(),
        };
        project.write(name, &text);
    }
    project
}

impl Project {
    fn write(&self, name: &str, text: &str) {
        fs::create_dir_all(&self.notes).unwrap();
        fs::write(self.notes.join(name), text).unwrap();
    }

    fn memory(&self, from: &str) -> Memory {
        let workspace = self.path.join(from);
        fs::create_dir_all(&workspace).unwrap();
        Memory::new(self.root.path().join("memory"), &workspace)
    }

    /// 临时目录换成占位的名字。
    fn section(&self, from: &str, session: SessionId) -> String {
        let section = self.memory(from).system_prompt(session).unwrap();
        let root = self.root.path();
        section
            .replace(root.to_str().unwrap(), "<root>")
            .replace(&escape(root), "<escaped>")
    }
}

#[test]
fn the_section_matches_the_extension() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/pi_memory.json")).unwrap();
    let session = fixture["session"].as_str().unwrap().parse().unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 8);
    for case in cases {
        let project = project(case["bare"].as_bool().unwrap(), &case["files"]);
        let section = project.section(case["from"].as_str().unwrap(), session);
        let name = &case["name"];
        if let Some(expected) = case["section"].as_str() {
            assert_eq!(section, expected, "{name}");
            continue;
        }
        let end = case["end"].as_str().unwrap();
        assert!(
            section.ends_with(end),
            "{name}: {}",
            &section[section.len() - 900..]
        );
        assert_eq!(section.encode_utf16().count(), case["length"], "{name}");
    }
}

fn note(description: &str, body: &str) -> String {
    format!("---\nname: x\ndescription: {description}\nmetadata:\n  type: project\n---\n{body}\n")
}

#[test]
fn notes_are_listed_and_searched() {
    let project = project(false, &Value::Null);
    let memory = project.memory("");
    assert!(memory.list("").unwrap().is_empty(), "还没有记过");
    assert_eq!(memory.directory(), project.notes);

    project.write(
        "MEMORY.md",
        "- [部署](deploy.md)\n- [别的](https://a.b/c.md)\n",
    );
    project.write(
        "deploy.md",
        &note("\"部署到 cbt1\"", "先 make clean，再 make Deploy。"),
    );
    project.write("lint.md", &note("检查", "提交前 make lint"));
    let found = |words: &str| -> Vec<String> {
        let entries = memory.list(words).unwrap();
        entries.into_iter().map(|entry| entry.slug).collect()
    };
    assert_eq!(found(""), ["deploy", "lint"]);
    assert_eq!(found("  MAKE  lint "), ["lint", "deploy"], "有得多的在前");
    assert_eq!(found("检查"), ["lint"]);
    assert!(found("没有").is_empty());

    let entries = memory.list("").unwrap();
    assert_eq!(entries[0].description, "部署到 cbt1");
    assert_eq!((entries[0].indexed, entries[1].indexed), (true, false));
    assert_eq!(entries[1].kind, "project");
    // 网址不当成文件名去补。
    let section = project.section("", SessionId::nil());
    assert!(section.contains("[别的](https://a.b/c.md)"), "{section}");
}

/// 同一个仓库的子目录共用，别的仓库看不到。
#[test]
fn a_project_is_the_nearest_repository() {
    let project = project(false, &json!({"MEMORY.md": "- [一](one.md)\n"}));
    let inner = project.memory("inner/src").directory().to_owned();
    assert_eq!(inner, project.notes);
    fs::create_dir(project.path.join("inner/.git")).unwrap();
    assert_ne!(project.memory("inner/src").directory(), project.notes);
}

#[test]
fn an_unreadable_directory_is_reported() {
    let project = project(false, &Value::Null);
    fs::create_dir_all(project.notes.parent().unwrap()).unwrap();
    fs::write(&project.notes, "not a directory").unwrap();
    let section = project.section("", SessionId::nil());
    assert!(section.contains("记忆目录读取失败："), "{section}");
    assert!(section.contains("记忆根目录：<root>/memory\n"), "{section}");
}
