//! 系统提示词：段落格式与 Pi 1.10.0 的 `dist/core/system-prompt.js` 一致。
//!
//! 基础段：--system-prompt > 已信任的项目 .ahx/SYSTEM.md > 全局 SYSTEM.md > 内置 preamble。
//! 追加段：--append-system-prompt（可多次，按空行拼接）> 已信任的项目 .ahx/APPEND_SYSTEM.md > 全局 APPEND_SYSTEM.md。
//! 上下文文件：全局目录的 AGENTS/CLAUDE，再从工作区根到 cwd 逐级；不要求项目信任。
//! 自定义基础段存在时仍保留 addendum、project_context、skills、model、cwd，不含默认工具与准则。

use ahx_core::ToolRegistry;
use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) const PROJECT_DIR: &str = ".ahx";
const SYSTEM_FILE: &str = "SYSTEM.md";
const APPEND_FILE: &str = "APPEND_SYSTEM.md";
/// 同 Pi 的候选顺序：靠前的优先，目录里只取第一个。
const CONTEXT_CANDIDATES: [&str; 5] = [
    "AGENTS.override.md",
    "AGENTS.md",
    "AGENTS.MD",
    "CLAUDE.md",
    "CLAUDE.MD",
];
pub(crate) const DEFAULT_PREAMBLE: &str = "You are a coding assistant running inside pi, a coding agent harness. Help users inspect files, run commands, and modify code.";

pub(crate) struct Sources<'a> {
    /// --system-prompt：文本，或已存在文件的路径。
    pub(crate) system: Option<&'a str>,
    /// --append-system-prompt：可多次给出；给出时取代发现的 APPEND_SYSTEM.md。
    pub(crate) append: &'a [String],
    /// 项目配置目录，即 <workspace>/.ahx。
    pub(crate) project: &'a Path,
    /// 全局配置目录，即 AHX_HOME 或 ~/.ahx。
    pub(crate) global: &'a Path,
    /// 工作区，用于发现上下文文件。
    pub(crate) workspace: &'a Path,
    /// --no-context-files：不加载 AGENTS.md、CLAUDE.md。
    pub(crate) no_context_files: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptOrigin {
    CommandLine,
    Project,
    Global,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptSource {
    pub origin: PromptOrigin,
    pub name: String,
    pub argument: Option<String>,
}

impl PromptSource {
    fn command_line(argument: &str, name: String) -> Self {
        Self {
            origin: PromptOrigin::CommandLine,
            name,
            argument: Some(argument.to_owned()),
        }
    }

    fn file(origin: PromptOrigin, name: &str) -> Self {
        Self {
            origin,
            name: name.to_owned(),
            argument: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContextFile {
    pub(crate) path: PathBuf,
    pub(crate) content: String,
}

#[derive(Debug)]
pub(crate) struct Prompt {
    /// 自定义基础段；None 或空串时使用内置 preamble 与工具段。
    pub(crate) preamble: Option<String>,
    pub(crate) append: Option<String>,
    pub(crate) context: Vec<ContextFile>,
    pub(crate) sources: Vec<PromptSource>,
    /// 存在但因未信任而跳过的项目提示词文件。
    pub(crate) skipped: Vec<PathBuf>,
}

impl Sources<'_> {
    /// 本次会用到、因而需要信任决策的项目文件。已被命令行取代的那一类不算。
    pub(crate) fn project_files(&self) -> Vec<PathBuf> {
        if self.project_is_global() {
            return Vec::new();
        }
        let wanted = [
            (self.system.is_none(), SYSTEM_FILE),
            (self.append.is_empty(), APPEND_FILE),
        ];
        wanted
            .into_iter()
            .filter(|(used, _)| *used)
            .map(|(_, name)| self.project.join(name))
            .filter(|path| path.is_file())
            .collect()
    }

    pub(crate) fn assemble(&self, trusted: bool) -> Result<Prompt> {
        let mut sources = Vec::new();
        let mut skipped = Vec::new();
        let preamble = match self.system {
            // Pi 把空串视作“没有自定义基础段”，且不再去发现 SYSTEM.md。
            Some("") => None,
            Some(input) => {
                let (text, source) = resolve(input, "--system-prompt")?;
                if text.is_empty() {
                    None
                } else {
                    sources.push(source);
                    Some(text)
                }
            }
            None => self
                .discover(SYSTEM_FILE, trusted, &mut sources, &mut skipped)?
                .filter(|text| !text.is_empty()),
        };

        let append = if self.append.is_empty() {
            self.discover(APPEND_FILE, trusted, &mut sources, &mut skipped)?
        } else {
            let mut parts = Vec::new();
            for input in self.append {
                let (text, source) = resolve(input, "--append-system-prompt")?;
                if !text.trim().is_empty() {
                    sources.push(source);
                }
                parts.push(text);
            }
            let joined = parts.join("\n\n");
            (!joined.is_empty()).then_some(joined)
        };

        let context = if self.no_context_files {
            Vec::new()
        } else {
            let files = self.discover_context_files();
            for file in &files {
                let origin = if file.path.starts_with(self.global) {
                    PromptOrigin::Global
                } else {
                    PromptOrigin::Project
                };
                let name = file
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                sources.push(PromptSource::file(origin, &name));
            }
            files
        };

        Ok(Prompt {
            preamble,
            append,
            context,
            sources,
            skipped,
        })
    }

    // 已信任的项目文件存在即返回，即使内容为空，也不再回落到全局文件，与 Pi 一致。
    fn discover(
        &self,
        name: &str,
        trusted: bool,
        sources: &mut Vec<PromptSource>,
        skipped: &mut Vec<PathBuf>,
    ) -> Result<Option<String>> {
        if !self.project_is_global() {
            let project = self.project.join(name);
            if project.is_file() {
                if trusted {
                    let text = read(&project)?;
                    if !text.is_empty() {
                        sources.push(PromptSource::file(PromptOrigin::Project, name));
                    }
                    return Ok(Some(text));
                }
                skipped.push(project);
            }
        }
        let global = self.global.join(name);
        if global.is_file() {
            let text = read(&global)?;
            if !text.is_empty() {
                sources.push(PromptSource::file(PromptOrigin::Global, name));
            }
            return Ok(Some(text));
        }
        Ok(None)
    }

    /// 全局目录取一个，再从工作区根目录到 cwd 逐级各取一个；同路径只算一次。
    fn discover_context_files(&self) -> Vec<ContextFile> {
        let mut files = Vec::new();
        let mut seen = Vec::new();
        if let Some(file) = load_context_file(self.global) {
            seen.push(file.path.clone());
            files.push(file);
        }
        let mut ancestors = Vec::new();
        let mut current = Some(self.workspace);
        while let Some(directory) = current {
            if let Some(file) = load_context_file(directory)
                && !seen.contains(&file.path)
            {
                seen.push(file.path.clone());
                ancestors.push(file);
            }
            current = directory.parent();
        }
        ancestors.reverse();
        files.extend(ancestors);
        files
    }

    // 工作区就是 home 时，<workspace>/.ahx 与全局目录是同一个，按全局处理，无需信任。
    fn project_is_global(&self) -> bool {
        match (self.project.canonicalize(), self.global.canonicalize()) {
            (Ok(project), Ok(global)) => project == global,
            _ => self.project == self.global,
        }
    }
}

/// 目录里第一个存在的候选文件；内容只去掉 BOM，不做裁剪。
fn load_context_file(directory: &Path) -> Option<ContextFile> {
    for name in CONTEXT_CANDIDATES {
        let path = directory.join(name);
        if !path.is_file() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let content = text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned();
        return Some(ContextFile { path, content });
    }
    None
}

// 与 Pi 一致：已存在的文件按文件读取，否则当作字面文本。
fn resolve(input: &str, flag: &str) -> Result<(String, PromptSource)> {
    let path = Path::new(input);
    if path.is_file() {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        Ok((read(path)?, PromptSource::command_line(flag, name.into())))
    } else {
        Ok((
            input.to_owned(),
            PromptSource::command_line(flag, String::new()),
        ))
    }
}

fn read(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("读取提示词文件 {} 失败", path.display()))?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

fn wrap(name: &str, content: &str) -> String {
    format!("<{name}>\n{content}\n</{name}>")
}

pub(crate) struct Template {
    parts: Vec<String>,
    cwd: String,
}

impl Template {
    pub(crate) fn render(&self, model: Option<&dyn ahx_core::Model>) -> String {
        let identity = model.and_then(|model| {
            let id = model.model_id()?;
            let provider = model.provider()?;
            let name = model.name();
            let details = if name == id {
                format!("provider: {provider}")
            } else {
                format!("id: {id}, provider: {provider}")
            };
            Some(wrap(
                "model",
                &format!("You are powered by the model {name} ({details})."),
            ))
        });
        self.parts
            .iter()
            .map(String::as_str)
            .chain(identity.as_deref())
            .chain(std::iter::once(self.cwd.as_str()))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// 静态段只组装一次，模型身份在启动、切换与恢复会话时按当前模型渲染。
pub(crate) fn render(
    prompt: &Prompt,
    registry: &ToolRegistry,
    cwd: &Path,
    skills: &[crate::skills::Skill],
) -> Template {
    let mut parts = Vec::new();
    match prompt.preamble.as_deref().filter(|text| !text.is_empty()) {
        Some(custom) => parts.push(custom.to_owned()),
        None => {
            parts.push(DEFAULT_PREAMBLE.to_owned());
            parts.push(wrap("tools", &tools_section(registry)));
            parts.push(wrap("rules", &rules_section(registry)));
            // Pi 的 <docs> 段指向安装包里的文档路径；ahx 没有等价文件，不输出。
        }
    }
    if let Some(append) = prompt.append.as_deref().filter(|text| !text.is_empty()) {
        parts.push(wrap("addendum", append));
    }
    if !prompt.context.is_empty() {
        let mut body = String::from("Project-specific instructions and guidelines:");
        for file in &prompt.context {
            body.push_str(&format!(
                "\n\n<project_instructions path=\"{}\">\n{}\n</project_instructions>",
                file.path.display(),
                file.content
            ));
        }
        parts.push(wrap("project_context", &body));
    }
    let reader = ["read", "bash"]
        .into_iter()
        .find(|name| registry.get(name).is_some());
    if let Some(reader) = reader
        && let Some(skills) = crate::skills::format(skills, reader)
    {
        parts.push(wrap("skills", &skills));
    }
    Template {
        parts,
        cwd: wrap("cwd", &cwd.to_string_lossy().replace('\\', "/")),
    }
}

fn tools_section(registry: &ToolRegistry) -> String {
    let mut lines = Vec::new();
    for definition in registry.definitions() {
        if let Some(snippet) = registry
            .tool_prompt(&definition.name)
            .and_then(|prompt| prompt.snippet.as_deref())
        {
            lines.push(format!("- {}: {snippet}", definition.name));
        }
    }
    let tools = if lines.is_empty() {
        "(none)".to_owned()
    } else {
        lines.join("\n")
    };
    format!("{tools}\n\nAdditional tools may be available.")
}

fn rules_section(registry: &ToolRegistry) -> String {
    let names: Vec<&str> = registry
        .definitions()
        .iter()
        .map(|definition| definition.name.as_str())
        .collect();
    let has = |name: &str| names.contains(&name);
    let mut rules: Vec<String> = Vec::new();
    let mut add = |rule: &str| {
        let rule = rule.trim();
        if !rule.is_empty() && !rules.iter().any(|existing| existing == rule) {
            rules.push(rule.to_owned());
        }
    };
    if has("bash") && !has("grep") && !has("find") && !has("ls") {
        add("Use bash for file operations like ls, rg, find");
    }
    for name in &names {
        if let Some(prompt) = registry.tool_prompt(name) {
            for rule in &prompt.guidelines {
                add(rule);
            }
        }
    }
    add("Be concise in your responses");
    add("Show file paths clearly when working with files");
    rules
        .iter()
        .map(|rule| format!("- {rule}"))
        .collect::<Vec<_>>()
        .join("\n")
}
