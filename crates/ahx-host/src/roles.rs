//! 角色文件：全局的 `~/.ahx/agents/*.md`，和项目里的 `.ahx/agents/*.md`。
//!
//! 头部写名字和用途，正文是对子代理的要求，格式同 Claude Code：
//!
//! ```text
//! ---
//! name: vision
//! description: reads screenshots and other images
//! tools: read, bash
//! model: claude-opus-5-6
//! thinking: low
//! ---
//! Describe only what you can see.
//! ```

use crate::models::Catalog;
use ahx_agent::Role;
use ahx_core::ThinkingLevel;
use ahx_crew::Tools;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

const DIRECTORY: &str = "agents";

pub(crate) struct Sources {
    global: PathBuf,
    /// 项目目录就是全局目录时没有。
    project: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct Loaded {
    pub(crate) roles: Vec<Role>,
    pub(crate) warnings: Vec<String>,
}

/// 角色文件里可以写的工具和模型。
pub(crate) struct Offer<'a> {
    /// 主会话开着的工具里，子代理也能用的。
    pub(crate) tools: &'a [String],
    pub(crate) catalog: &'a Catalog,
}

#[derive(Deserialize)]
struct Head {
    name: Option<String>,
    description: Option<String>,
    tools: Option<Names>,
    model: Option<String>,
    #[serde(alias = "effort")]
    thinking: Option<String>,
    #[serde(flatten)]
    rest: BTreeMap<String, Value>,
}

/// `read, bash`，或者写成列表。
#[derive(Deserialize)]
#[serde(untagged)]
enum Names {
    Line(String),
    List(Vec<String>),
}

impl Sources {
    pub(crate) fn new(home: &Path, project: Option<&Path>) -> Self {
        Self {
            global: home.join(DIRECTORY),
            project: project.map(|project| project.join(DIRECTORY)),
        }
    }

    /// 要先信任才能用的项目目录；里面没有角色文件时不必问。
    pub(crate) fn project_files(&self) -> Vec<PathBuf> {
        let project = self.project.iter();
        project
            .filter(|project| !files(project).is_empty())
            .cloned()
            .collect()
    }

    /// 项目里的和全局的同名时，用项目里的。
    pub(crate) fn load(&self, trusted: bool, offer: &Offer<'_>) -> Loaded {
        let mut loaded = Loaded::default();
        let mut taken = HashSet::new();
        let project = self.project.as_ref().filter(|_| trusted);
        for directory in project.into_iter().chain([&self.global]) {
            let mut here = HashSet::new();
            for file in files(directory) {
                let mut problems = Vec::new();
                match read(&file, offer, &mut problems) {
                    Ok(role) if !here.insert(role.name.clone()) => {
                        problems.push(format!("角色 {} 在同一个目录里有两份，用前一份", role.name));
                    }
                    Ok(role) if !taken.contains(&role.name) => loaded.roles.push(role),
                    Ok(_) => {}
                    Err(problem) => problems.push(format!("{problem}，没有载入")),
                }
                let problems = problems.into_iter();
                let warning = |problem| format!("{}: {problem}", file.display());
                loaded.warnings.extend(problems.map(warning));
            }
            taken.extend(here);
        }
        loaded
    }
}

/// 目录里的 `*.md`，按文件名排序。
fn files(directory: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(directory).into_iter().flatten().flatten();
    let mut files: Vec<_> = entries
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|suffix| suffix == "md") && path.is_file())
        .collect();
    files.sort();
    files
}

/// 能凑合用的问题写进 `problems`；用不了的返回原因。
fn read(file: &Path, offer: &Offer<'_>, problems: &mut Vec<String>) -> Result<Role, String> {
    let text = fs::read_to_string(file).map_err(|error| error.to_string())?;
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let (head, body) = split(&text).ok_or("开头没有用 --- 括起来的头部")?;
    let head: Head = serde_yaml_ng::from_str(head).map_err(|error| format!("头部无效：{error}"))?;

    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let name = head.name.as_deref().map_or(&*stem, str::trim).to_owned();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return Err(format!("名字不能为空或含空白：\"{name}\""));
    }
    // 写进工具的说明里，压成一行。
    let description = head.description.unwrap_or_default();
    let description: Vec<&str> = description.split_whitespace().collect();
    if description.is_empty() {
        return Err("缺少 description".into());
    }

    // `color` 只是装饰，不必提醒。
    let mut unused: Vec<String> = head.rest.into_keys().collect();
    unused.retain(|key| key != "color");
    if !unused.is_empty() {
        problems.push(format!(
            "不支持 {}，已忽略；可以写的有 name、description、tools、model、thinking",
            unused.join("、")
        ));
    }
    let tools = head.tools.map(|names| tools(names, offer, problems));
    Ok(Role {
        name,
        description: description.join(" "),
        instructions: body.trim().to_owned(),
        tools: tools.transpose()?.unwrap_or(Tools::All),
        model: head.model.and_then(|name| model(name, offer, problems)),
        thinking: head.thinking.and_then(|level| thinking(&level, problems)),
    })
}

/// 头部和正文。
fn split(text: &str) -> Option<(&str, &str)> {
    let (head, rest) = text.strip_prefix("---\n")?.split_once("\n---")?;
    // 后面这一行除了 `---` 什么都没有。
    let (line, body) = rest.split_once('\n').unwrap_or((rest, ""));
    line.trim().is_empty().then_some((head, body))
}

fn tools(names: Names, offer: &Offer<'_>, problems: &mut Vec<String>) -> Result<Tools, String> {
    let names = match names {
        Names::Line(line) => line.split(',').map(str::to_owned).collect(),
        Names::List(list) => list,
    };
    let mut only = Vec::new();
    for name in names
        .iter()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
    {
        // 也认 Claude Code 里的叫法。
        let known = match name.to_lowercase() {
            glob if glob == "glob" => "find".into(),
            name => name,
        };
        if offer.tools.contains(&known) {
            only.push(known);
        } else {
            problems.push(format!(
                "工具 {name} 没有启用或者子代理不能用，已忽略；要启用时在 defaultTools 里加 \"+{known}\""
            ));
        }
    }
    if only.is_empty() {
        return Err("tools 里没有能用的工具".into());
    }
    Ok(Tools::Only(only))
}

fn model(name: String, offer: &Offer<'_>, problems: &mut Vec<String>) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name == "inherit" {
        return None;
    }
    let problem = match offer.catalog.exact(name) {
        Some(index) => offer.catalog.entries()[index].problem.clone(),
        None => Some("没有这个模型".into()),
    };
    match problem {
        None => Some(name.to_owned()),
        Some(problem) => {
            problems.push(format!("不能用模型 {name}（{problem}），改用主会话的"));
            None
        }
    }
}

fn thinking(level: &str, problems: &mut Vec<String>) -> Option<ThinkingLevel> {
    let parsed = level.trim().parse();
    parsed
        .inspect_err(|error| problems.push(format!("thinking 无效（{error}），改用主会话的")))
        .ok()
}

#[cfg(test)]
mod tests;
