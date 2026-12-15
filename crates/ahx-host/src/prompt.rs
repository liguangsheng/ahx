//! 系统提示词：来源与优先级同 Pi。
//!
//! 基础段：--system-prompt > 已信任的项目 .ahx/SYSTEM.md > 全局 SYSTEM.md > 内置。
//! 追加段：--append-system-prompt（可多次）> 已信任的项目 .ahx/APPEND_SYSTEM.md > 全局 APPEND_SYSTEM.md。
//! 同名文件不合并：项目文件存在且已信任时，全局同名文件不再读取。

use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) const BUILTIN: &str = "You are a concise, reliable coding assistant. Inspect the workspace before making claims. Use the available tools when they help, and explain important changes briefly.";
pub(crate) const PROJECT_DIR: &str = ".ahx";
const SYSTEM_FILE: &str = "SYSTEM.md";
const APPEND_FILE: &str = "APPEND_SYSTEM.md";

pub(crate) struct Sources<'a> {
    /// --system-prompt：文本，或已存在文件的路径。
    pub(crate) system: Option<&'a str>,
    /// --append-system-prompt：可多次给出；给出时取代发现的 APPEND_SYSTEM.md。
    pub(crate) append: &'a [String],
    /// 项目配置目录，即 <workspace>/.ahx。
    pub(crate) project: &'a Path,
    /// 全局配置目录，即 AHX_HOME 或 ~/.ahx。
    pub(crate) global: &'a Path,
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

#[derive(Debug)]
pub(crate) struct Prompt {
    pub(crate) system: String,
    pub(crate) append: Option<String>,
    pub(crate) sources: Vec<PromptSource>,
    /// 存在但因未信任而跳过的项目文件。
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
        let system = match self.system {
            Some(input) => {
                let (text, source) = resolve(input, "--system-prompt")?;
                keep(text, source, &mut sources)
            }
            None => self.discover(SYSTEM_FILE, trusted, &mut sources, &mut skipped)?,
        };
        let append = if self.append.is_empty() {
            self.discover(APPEND_FILE, trusted, &mut sources, &mut skipped)?
        } else {
            let mut parts = Vec::new();
            for input in self.append {
                let (text, source) = resolve(input, "--append-system-prompt")?;
                parts.extend(keep(text, source, &mut sources));
            }
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        };
        Ok(Prompt {
            system: system.unwrap_or_else(|| BUILTIN.into()),
            append,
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
                    return Ok(keep(
                        read(&project)?,
                        PromptSource::file(PromptOrigin::Project, name),
                        sources,
                    ));
                }
                skipped.push(project);
            }
        }
        let global = self.global.join(name);
        if global.is_file() {
            return Ok(keep(
                read(&global)?,
                PromptSource::file(PromptOrigin::Global, name),
                sources,
            ));
        }
        Ok(None)
    }

    // 工作区就是 home 时，<workspace>/.ahx 与全局目录是同一个，按全局处理，无需信任。
    fn project_is_global(&self) -> bool {
        match (self.project.canonicalize(), self.global.canonicalize()) {
            (Ok(project), Ok(global)) => project == global,
            _ => self.project == self.global,
        }
    }
}

// 与 Pi 一致：已存在的文件按文件读取，否则当作字面文本。
fn resolve(input: &str, flag: &str) -> Result<(String, PromptSource)> {
    let path = Path::new(input);
    if path.is_file() {
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        Ok((
            read(path)?,
            PromptSource::command_line(flag, name.to_string()),
        ))
    } else {
        Ok((
            input.to_owned(),
            PromptSource::command_line(flag, String::new()),
        ))
    }
}

// 空内容视为未配置：不进提示词，也不显示来源。
fn keep(text: String, source: PromptSource, sources: &mut Vec<PromptSource>) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    sources.push(source);
    Some(text)
}

fn read(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("读取提示词文件 {} 失败", path.display()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    Ok(text.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{TempDir, tempdir};

    struct Dirs {
        _root: TempDir,
        project: PathBuf,
        global: PathBuf,
    }

    fn dirs() -> Dirs {
        let root = tempdir().unwrap();
        let project = root.path().join("repo/.ahx");
        let global = root.path().join("home/.ahx");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&global).unwrap();
        Dirs {
            _root: root,
            project,
            global,
        }
    }

    fn sources<'a>(dirs: &'a Dirs, system: Option<&'a str>, append: &'a [String]) -> Sources<'a> {
        Sources {
            system,
            append,
            project: &dirs.project,
            global: &dirs.global,
        }
    }

    #[test]
    fn builtin_prompt_when_nothing_is_configured() {
        let dirs = dirs();
        let prompt = sources(&dirs, None, &[]).assemble(false).unwrap();
        assert_eq!(prompt.system, BUILTIN);
        assert_eq!(prompt.append, None);
        assert!(prompt.sources.is_empty() && prompt.skipped.is_empty());
    }

    #[test]
    fn trusted_project_files_replace_global_files_without_merging() {
        let dirs = dirs();
        fs::write(dirs.global.join("SYSTEM.md"), "GLOBAL").unwrap();
        fs::write(dirs.global.join("APPEND_SYSTEM.md"), "GLOBAL-APPEND").unwrap();
        fs::write(dirs.project.join("SYSTEM.md"), "\u{feff}PROJECT\n").unwrap();
        fs::write(dirs.project.join("APPEND_SYSTEM.md"), "PROJECT-APPEND").unwrap();
        let sources = sources(&dirs, None, &[]);
        assert_eq!(sources.project_files().len(), 2);

        let trusted = sources.assemble(true).unwrap();
        assert_eq!(trusted.system, "PROJECT");
        assert_eq!(trusted.append.as_deref(), Some("PROJECT-APPEND"));
        assert_eq!(
            trusted.sources,
            [
                PromptSource::file(PromptOrigin::Project, "SYSTEM.md"),
                PromptSource::file(PromptOrigin::Project, "APPEND_SYSTEM.md"),
            ]
        );

        let untrusted = sources.assemble(false).unwrap();
        assert_eq!(untrusted.system, "GLOBAL");
        assert_eq!(untrusted.append.as_deref(), Some("GLOBAL-APPEND"));
        assert_eq!(
            untrusted.sources,
            [
                PromptSource::file(PromptOrigin::Global, "SYSTEM.md"),
                PromptSource::file(PromptOrigin::Global, "APPEND_SYSTEM.md"),
            ]
        );
        assert_eq!(untrusted.skipped.len(), 2);
    }

    #[test]
    fn empty_trusted_project_file_falls_back_to_builtin_not_global() {
        let dirs = dirs();
        fs::write(dirs.global.join("SYSTEM.md"), "GLOBAL").unwrap();
        fs::write(dirs.project.join("SYSTEM.md"), "  \n").unwrap();
        let prompt = sources(&dirs, None, &[]).assemble(true).unwrap();
        assert_eq!(prompt.system, BUILTIN);
        assert!(prompt.sources.is_empty());
    }

    #[test]
    fn flags_replace_files_and_accept_text_or_path() {
        let dirs = dirs();
        fs::write(dirs.project.join("SYSTEM.md"), "PROJECT").unwrap();
        fs::write(dirs.project.join("APPEND_SYSTEM.md"), "PROJECT-APPEND").unwrap();
        let notes = dirs.global.join("notes.md");
        fs::write(&notes, "FROM-FILE").unwrap();
        let append = vec![notes.to_string_lossy().into_owned(), "FROM-TEXT".to_owned()];
        let sources = sources(&dirs, Some("FLAG"), &append);
        // 命令行已取代两类文件，无需为它们做信任决策。
        assert!(sources.project_files().is_empty());

        let prompt = sources.assemble(true).unwrap();
        assert_eq!(prompt.system, "FLAG");
        assert_eq!(prompt.append.as_deref(), Some("FROM-FILE\n\nFROM-TEXT"));
        assert_eq!(
            prompt.sources,
            [
                PromptSource::command_line("--system-prompt", String::new()),
                PromptSource::command_line("--append-system-prompt", "notes.md".into()),
                PromptSource::command_line("--append-system-prompt", String::new()),
            ]
        );
    }

    #[test]
    fn workspace_at_home_uses_global_files_without_trust() {
        let dirs = dirs();
        fs::write(dirs.global.join("SYSTEM.md"), "GLOBAL").unwrap();
        let same = Sources {
            system: None,
            append: &[],
            project: &dirs.global,
            global: &dirs.global,
        };
        assert!(same.project_files().is_empty());
        let prompt = same.assemble(false).unwrap();
        assert_eq!(prompt.system, "GLOBAL");
        assert!(prompt.skipped.is_empty());
    }
}
