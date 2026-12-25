//! 系统提示词：段落格式与 Pi 1.10.0 的 `dist/core/system-prompt.js` 一致。
//!
//! 基础段：--system-prompt > 已信任的项目 .ahx/SYSTEM.md > 全局 SYSTEM.md > 内置 preamble。
//! 追加段：--append-system-prompt（可多次，按空行拼接）> 已信任的项目 .ahx/APPEND_SYSTEM.md > 全局 APPEND_SYSTEM.md。
//! 上下文文件：全局目录的 AGENTS/CLAUDE，再从工作区根到 cwd 逐级；不要求项目信任。
//! 严格约定：全局目录和每个上下文文件旁边的 AGENTS.strict.md，只有受约束的模型读得到。
//! 自定义基础段存在时仍保留 addendum、project_context、skills、model、cwd，不含默认工具与准则。

use crate::strict::{self, Exempt};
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
    /// 启用了严格约束时，不受约束的模型。
    pub(crate) exempt: Option<Exempt>,
}

/// 系统提示词的一个来源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptSource {
    File(PathBuf),
    /// 直接写在命令行上的文字，记的是选项名，例如 `--system-prompt`。
    Argument(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContextFile {
    pub(crate) path: PathBuf,
    pub(crate) content: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Prompt {
    /// 自定义基础段；None 或空串时使用内置 preamble 与工具段。
    pub(crate) preamble: Option<String>,
    pub(crate) append: Option<String>,
    pub(crate) context: Vec<ContextFile>,
    pub(crate) strict: Option<Strict>,
    pub(crate) sources: Vec<PromptSource>,
    /// 存在但因未信任而跳过的项目提示词文件。
    pub(crate) skipped: Vec<PathBuf>,
}

/// 只有受约束的模型读得到的约定。
#[derive(Clone, Debug)]
pub(crate) struct Strict {
    pub(crate) exempt: Exempt,
    pub(crate) files: Vec<ContextFile>,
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
            sources.extend(
                files
                    .iter()
                    .map(|file| PromptSource::File(file.path.clone())),
            );
            files
        };

        let strict = self.exempt.clone().map(|exempt| Strict {
            exempt,
            files: self.strict_files(&context),
        });

        Ok(Prompt {
            preamble,
            append,
            context,
            strict,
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
                        sources.push(PromptSource::File(project));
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
                sources.push(PromptSource::File(global));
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

    /// 全局的那份总是带上，不读 AGENTS.md 时也一样；`context` 里每个文件旁边也可以放一份，
    /// 只管那个目录。越具体的越靠后。
    fn strict_files(&self, context: &[ContextFile]) -> Vec<ContextFile> {
        let mut seen = Vec::new();
        let beside = context.iter().filter_map(|file| file.path.parent());
        std::iter::once(self.global)
            .chain(beside)
            .filter_map(|directory| {
                let path = directory.join(strict::FILE);
                let real = path.canonicalize().ok()?;
                if seen.contains(&real) {
                    return None;
                }
                seen.push(real);
                load(path)
            })
            .collect()
    }

    // 工作区就是 home 时，<workspace>/.ahx 与全局目录是同一个，按全局处理，无需信任。
    pub(crate) fn project_is_global(&self) -> bool {
        match (self.project.canonicalize(), self.global.canonicalize()) {
            (Ok(project), Ok(global)) => project == global,
            _ => self.project == self.global,
        }
    }
}

/// 目录里第一个存在的候选文件。
fn load_context_file(directory: &Path) -> Option<ContextFile> {
    let mut candidates = CONTEXT_CANDIDATES.iter().map(|name| directory.join(name));
    candidates.find_map(load)
}

/// 内容只去掉 BOM，不做裁剪；读不出来的跳过。
fn load(path: PathBuf) -> Option<ContextFile> {
    if !path.is_file() {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let content = text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned();
    Some(ContextFile { path, content })
}

// 与 Pi 一致：已存在的文件按文件读取，否则当作字面文本。
fn resolve(input: &str, flag: &str) -> Result<(String, PromptSource)> {
    let path = Path::new(input);
    if path.is_file() {
        Ok((read(path)?, PromptSource::File(path.to_owned())))
    } else {
        Ok((input.to_owned(), PromptSource::Argument(flag.to_owned())))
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
    parts: Vec<Part>,
    /// 启用了严格约束时，不受约束的模型。
    exempt: Option<Exempt>,
    cwd: String,
}

struct Part {
    text: String,
    /// 受约束的模型读到的；和别的模型一样时没有。
    strict: Option<String>,
}

impl From<String> for Part {
    fn from(text: String) -> Self {
        Self { text, strict: None }
    }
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
        let id = model.and_then(ahx_core::Model::model_id);
        let bound = self.exempt.as_ref().is_some_and(|exempt| exempt.binds(id));
        self.parts
            .iter()
            .map(|part| match &part.strict {
                Some(strict) if bound => strict.as_str(),
                _ => part.text.as_str(),
            })
            .filter(|text| !text.is_empty())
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
    let parts = base(prompt, registry);
    assemble(parts, prompt, registry, cwd, skills)
}

/// 子代理用的：基础段之后接角色的要求，不带技能清单。清单往往占提示词的大半，
/// 用得到时派活的一方会把技能文件的路径写进任务。
pub(crate) fn render_subagent(
    prompt: &Prompt,
    registry: &ToolRegistry,
    cwd: &Path,
    role: &str,
) -> Template {
    let mut parts = base(prompt, registry);
    parts.push(wrap("role", role));
    assemble(parts, prompt, registry, cwd, &[])
}

fn base(prompt: &Prompt, registry: &ToolRegistry) -> Vec<String> {
    match prompt.preamble.as_deref().filter(|text| !text.is_empty()) {
        Some(custom) => vec![custom.to_owned()],
        // Pi 的 <docs> 段指向安装包里的文档路径；ahx 没有等价文件，不输出。
        None => vec![
            DEFAULT_PREAMBLE.to_owned(),
            wrap("tools", &tools_section(registry)),
            wrap("rules", &rules_section(registry)),
        ],
    }
}

fn assemble(
    parts: Vec<String>,
    prompt: &Prompt,
    registry: &ToolRegistry,
    cwd: &Path,
    skills: &[crate::skills::Skill],
) -> Template {
    let mut parts: Vec<Part> = parts.into_iter().map(Part::from).collect();
    if let Some(append) = prompt.append.as_deref().filter(|text| !text.is_empty()) {
        parts.push(wrap("addendum", append).into());
    }
    let strict = prompt.strict.as_ref();
    parts.push(Part {
        text: project_context(prompt.context.iter()),
        strict: strict.map(|strict| project_context(prompt.context.iter().chain(&strict.files))),
    });
    let reader = ["read", "bash"]
        .into_iter()
        .find(|name| registry.get(name).is_some());
    if let Some(reader) = reader
        && let Some(skills) = crate::skills::format(skills, reader)
    {
        parts.push(wrap("skills", &skills).into());
    }
    Template {
        parts,
        exempt: strict.map(|strict| strict.exempt.clone()),
        cwd: wrap("cwd", &cwd.to_string_lossy().replace('\\', "/")),
    }
}

/// 没有文件时是空串。
fn project_context<'a>(files: impl Iterator<Item = &'a ContextFile>) -> String {
    let sections: Vec<_> = files
        .map(|file| {
            format!(
                "\n\n<project_instructions path=\"{}\">\n{}\n</project_instructions>",
                file.path.display(),
                file.content
            )
        })
        .collect();
    if sections.is_empty() {
        return String::new();
    }
    let title = "Project-specific instructions and guidelines:";
    wrap("project_context", &format!("{title}{}", sections.concat()))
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
