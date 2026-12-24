//! 记忆放在哪里、怎么读。一条一个 Markdown 文件，`MEMORY.md` 是唯一的索引；目录和格式同 Claude Code。

use crate::front;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) const INDEX: &str = "MEMORY.md";

/// 一条记忆。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    /// 文件名去掉 `.md`，例如 `sync-to-win`。
    pub slug: String,
    /// `user`、`feedback`、`project` 或 `reference`；没写时为空，说明也一样。
    pub kind: String,
    pub description: String,
    /// 在 `MEMORY.md` 里登记过；没登记的，别的会话不知道有它。
    pub indexed: bool,
    body: String,
}

/// 一个项目的记忆。
pub(crate) struct Store {
    pub(crate) directory: PathBuf,
}

/// 记忆目录里的一个文件。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Page {
    Index,
    Note,
}

impl Store {
    pub(crate) fn new(root: &Path, workspace: &Path) -> Self {
        let directory = root.join(escape(&project(workspace))).join("memory");
        Self { directory }
    }

    /// `path` 是不是这里的一页；别的文件返回 None。
    pub(crate) fn page(&self, path: &Path) -> Option<Page> {
        let name = path.file_name()?.to_str()?;
        if !name.ends_with(".md") {
            return None;
        }
        let parent = path.parent()?;
        // 可能是经过符号链接来的。
        let same = || Some(parent.canonicalize().ok()? == self.directory.canonicalize().ok()?);
        let here = parent == self.directory || same().unwrap_or(false);
        here.then_some(if name == INDEX {
            Page::Index
        } else {
            Page::Note
        })
    }

    /// `MEMORY.md` 的原文；还没有这个文件时为 None。
    pub(crate) fn index(&self) -> io::Result<Option<String>> {
        let index = existing(fs::read(self.directory.join(INDEX)))?;
        Ok(index.map(|index| String::from_utf8_lossy(&index).into_owned()))
    }

    /// 按名字排。
    pub(crate) fn entries(&self) -> io::Result<Vec<Entry>> {
        let index = self.index()?.unwrap_or_default();
        let mut entries = Vec::new();
        let files = existing(fs::read_dir(&self.directory))?;
        for file in files.into_iter().flatten() {
            let file = file?;
            let name = file.file_name();
            let Some(name) = name.to_str().filter(|_| file.path().is_file()) else {
                continue;
            };
            let slug = name.strip_suffix(".md").filter(|_| name != INDEX);
            let Some(slug) = slug else {
                continue;
            };
            // 别的会话可能刚删掉它。
            let Some(text) = existing(fs::read(file.path()))? else {
                continue;
            };
            let note = front::parse(&String::from_utf8_lossy(&text));
            entries.push(Entry {
                slug: slug.to_owned(),
                kind: note.kind,
                description: note.description,
                indexed: index.contains(&format!("({name})")),
                body: note.body,
            });
        }
        entries.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(entries)
    }
}

/// 往上最近的 Git 仓库根目录，没有时就是 `workspace` 自己：同一个仓库的子目录和 worktree 共用一套。
fn project(workspace: &Path) -> PathBuf {
    // 结尾的 `/` 去掉，不然目录名会多一个 `-`。
    let workspace: PathBuf = workspace.components().collect();
    let mut above = workspace.ancestors();
    match above.find(|directory| directory.join(".git").exists()) {
        Some(root) => main_checkout(root).unwrap_or_else(|| root.to_path_buf()),
        None => workspace,
    }
}

/// `root` 是 worktree 时，它的主仓库。worktree 的 `.git` 是一个文件，
/// 例如写着 `gitdir: /repo/.git/worktrees/name`；子模块的指向 `modules`，仍然各算各的。
fn main_checkout(root: &Path) -> Option<PathBuf> {
    let link = fs::read_to_string(root.join(".git")).ok()?;
    let own = root.join(link.strip_prefix("gitdir:")?.trim());
    let own = own.canonicalize().ok()?;
    let worktrees = own.parent().filter(|path| path.ends_with("worktrees"))?;
    let git = worktrees.parent()?;
    // 裸仓库没有自己的工作目录，就用它本身。
    let main = if git.ends_with(".git") {
        git.parent()?
    } else {
        git
    };
    Some(main.to_path_buf())
}

/// 还没有时为 None，不算出错。
fn existing<T>(read: io::Result<T>) -> io::Result<Option<T>> {
    match read {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        read => read.map(Some),
    }
}

/// 同 Claude Code 的目录名：字母数字以外的一律换成 `-`，不合并，
/// 例如 `/home/me/.agents` 是 `-home-me--agents`。
fn escape(path: &Path) -> String {
    // JavaScript 按 UTF-16 数字符，表情这类占两个。
    let replace = |c: char| match c {
        c if c.is_ascii_alphanumeric() => c.to_string(),
        c => "-".repeat(c.len_utf16()),
    };
    path.to_string_lossy().chars().map(replace).collect()
}

/// 名字、说明或正文里有这些词的，有得多的在前；没给词时全都要。
pub(crate) fn matching(mut entries: Vec<Entry>, words: &str) -> Vec<Entry> {
    let words = words.to_lowercase();
    let words: Vec<&str> = words.split_whitespace().collect();
    if words.is_empty() {
        return entries;
    }
    let found = |entry: &Entry| {
        let text = [&entry.slug, &entry.description, &entry.body].map(String::as_str);
        let text = text.join("\n").to_lowercase();
        words.iter().filter(|word| text.contains(**word)).count()
    };
    entries.retain(|entry| found(entry) > 0);
    entries.sort_by_key(|entry| std::cmp::Reverse(found(entry)));
    entries
}
