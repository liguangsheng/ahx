use super::{Loaded, Skill};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use serde_yaml_ng::Value;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub(super) fn load(path: &Path) -> Loaded {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let path = path.as_path();
    let mut result = Loaded::default();
    if path.is_file() {
        if path.extension().is_some_and(|extension| extension == "md") {
            load_file(path, &mut result);
        }
    } else if path.is_dir() {
        walk(path, true, &[], &mut HashSet::new(), &mut result);
    }
    result
}

fn ignored(path: &Path, directory: bool, rules: &[Gitignore]) -> bool {
    rules
        .iter()
        .rev()
        .find_map(|rule| {
            let matched = rule.matched_path_or_any_parents(path, directory);
            if matched.is_none() {
                None
            } else {
                Some(matched.is_ignore())
            }
        })
        .unwrap_or(false)
}

fn walk(
    dir: &Path,
    root_files: bool,
    inherited: &[Gitignore],
    seen: &mut HashSet<PathBuf>,
    result: &mut Loaded,
) {
    let Ok(real) = dir.canonicalize() else { return };
    if !seen.insert(real) {
        return;
    }
    let mut rules = inherited.to_vec();
    let mut builder = GitignoreBuilder::new(dir);
    for name in [".gitignore", ".ignore", ".fdignore"] {
        let path = dir.join(name);
        if path.is_file()
            && let Some(error) = builder.add(&path)
        {
            result.warnings.push(format!("{}: {error}", path.display()));
        }
    }
    if let Ok(rule) = builder.build() {
        rules.push(rule);
    }
    let declared = dir.join("SKILL.md");
    if declared.is_file() && !ignored(&declared, false, &rules) {
        load_file(&declared, result);
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            result.warnings.push(format!("{}: {error}", dir.display()));
            return;
        }
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        let directory = path.is_dir();
        if ignored(&path, directory, &rules) {
            continue;
        }
        if directory {
            walk(&path, false, &rules, seen, result);
        } else if root_files && path.extension().is_some_and(|extension| extension == "md") {
            load_file(&path, result);
        }
    }
}

fn load_file(path: &Path, result: &mut Loaded) {
    let warn = |result: &mut Loaded, message: String| {
        result
            .warnings
            .push(format!("{}: {message}", path.display()));
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            warn(result, error.to_string());
            return;
        }
    };
    let normalized = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let header = normalized
        .strip_prefix("---\n")
        .and_then(|text| text.split_once("\n---").map(|(header, _)| header));
    let metadata: Value = match header.map(serde_yaml_ng::from_str).transpose() {
        Ok(Some(value)) => value,
        Ok(None) => Value::Null,
        Err(error) => {
            if path.file_name().is_some_and(|name| name == "SKILL.md") {
                warn(result, format!("技能 frontmatter 无效：{error}"));
            }
            return;
        }
    };
    let Some(description) = metadata
        .get("description")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
    else {
        if path.file_name().is_some_and(|name| name == "SKILL.md") {
            warn(result, "技能缺少 description".into());
        }
        return;
    };
    let fallback = path
        .parent()
        .and_then(Path::file_name)
        .unwrap_or_default()
        .to_string_lossy();
    let name = metadata
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or(&fallback);
    if name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
        || name.is_empty()
    {
        warn(
            result,
            format!("技能名称 '{name}' 不符合 Agent Skills 命名规范"),
        );
    }
    if description.chars().count() > 1024 {
        warn(result, "技能 description 超过 1024 字符".into());
    }
    result.skills.push(Skill {
        name: name.into(),
        description: description.into(),
        path: path.to_path_buf(),
        disabled: metadata
            .get("disable-model-invocation")
            .and_then(Value::as_bool)
            == Some(true),
    });
}
