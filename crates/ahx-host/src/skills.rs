mod driver;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(crate) struct Skill {
    pub(crate) name: String,
    description: String,
    path: PathBuf,
    disabled: bool,
}

#[derive(Default)]
pub(crate) struct Loaded {
    pub(crate) skills: Vec<Skill>,
    pub(crate) warnings: Vec<String>,
}

pub(crate) struct Sources {
    defaults: Vec<PathBuf>,
    project: Vec<PathBuf>,
    explicit: Vec<PathBuf>,
}

impl Sources {
    pub(crate) fn new(
        global: &Path,
        workspace: &Path,
        user_home: Option<&Path>,
        configured: &[PathBuf],
        explicit: &[PathBuf],
        no_skills: bool,
    ) -> Self {
        let mut defaults = Vec::new();
        let mut project = Vec::new();
        if !no_skills {
            defaults.extend(
                configured
                    .iter()
                    .map(|path| expand(path, global, user_home)),
            );
            defaults.push(global.join("skills"));
            let shared = user_home.map(|home| home.join(".agents/skills"));
            if let Some(shared) = &shared {
                defaults.push(shared.clone());
            }
            let native = workspace.join(".ahx/skills");
            if native != global.join("skills") {
                project.push(native);
            }
            for ancestor in workspace.ancestors() {
                let path = ancestor.join(".agents/skills");
                if shared.as_ref() != Some(&path) {
                    project.push(path);
                }
                if ancestor.join(".git").exists() {
                    break;
                }
            }
        }
        Self {
            defaults,
            project,
            explicit: explicit
                .iter()
                .map(|path| expand(path, workspace, user_home))
                .collect(),
        }
    }

    pub(crate) fn project_files(&self) -> Vec<PathBuf> {
        self.project
            .iter()
            .filter(|path| path.is_dir())
            .cloned()
            .collect()
    }

    pub(crate) fn load(&self, trusted: bool) -> Loaded {
        let mut result = Loaded::default();
        let mut paths = HashSet::new();
        let mut names = HashSet::new();
        let roots = self
            .explicit
            .iter()
            .chain(self.project.iter().filter(|_| trusted))
            .chain(&self.defaults);
        for root in roots {
            if !root.exists() {
                if self.explicit.contains(root) {
                    result
                        .warnings
                        .push(format!("{}: 技能路径不存在", root.display()));
                }
                continue;
            }
            let loaded = driver::load(root);
            result.warnings.extend(loaded.warnings);
            for skill in loaded.skills {
                let real = skill
                    .path
                    .canonicalize()
                    .unwrap_or_else(|_| skill.path.clone());
                if !paths.insert(real) {
                    continue;
                }
                if !names.insert(skill.name.clone()) {
                    result.warnings.push(format!(
                        "{}: 技能名称 '{}' 重复，保留先加载的技能",
                        skill.path.display(),
                        skill.name
                    ));
                    continue;
                }
                result.skills.push(skill);
            }
        }
        result
    }

    pub(crate) fn skipped(&self, trusted: bool) -> Vec<PathBuf> {
        if trusted {
            Vec::new()
        } else {
            self.project_files()
        }
    }
}

fn expand(path: &Path, base: &Path, user_home: Option<&Path>) -> PathBuf {
    if let Some(home) = user_home {
        if path == Path::new("~") {
            return home.to_path_buf();
        }
        if let Ok(relative) = path.strip_prefix("~") {
            return home.join(relative);
        }
    }
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

pub(crate) fn format(skills: &[Skill], reader: &str) -> Option<String> {
    let skills: Vec<_> = skills.iter().filter(|skill| !skill.disabled).collect();
    if skills.is_empty() {
        return None;
    }
    let hint = if reader == "bash" {
        "Use bash to load a skill's file when the task matches its description."
    } else {
        "Use the read tool to load a skill's file when the task matches its description."
    };
    let mut text = format!(
        "The following skills provide specialized instructions for specific tasks.\n{hint}\nResolve relative paths against the skill's directory (parent of SKILL.md). Use absolute paths in tool calls.\n\n<available_skills>"
    );
    for skill in skills {
        text.push_str(&std::format!(
            "\n  <skill>\n    <name>{}</name>\n    <description>{}</description>\n    <location>{}</location>\n  </skill>",
            escape(&skill.name), escape(&skill.description), escape(&skill.path.to_string_lossy())
        ));
    }
    text.push_str("\n</available_skills>");
    Some(text)
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests;
