//! 记忆放在哪里、怎么读。一条一个 Markdown 文件，`MEMORY.md` 是唯一的索引；目录和格式同 Pi 的扩展。

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

const INDEX: &str = "MEMORY.md";
const KINDS: [&str; 4] = ["user", "feedback", "project", "reference"];

/// 一条记忆。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    /// 文件名去掉 `.md`，例如 `sync-to-win`。
    pub slug: String,
    /// `user`、`feedback`、`project` 或 `reference`。
    pub kind: String,
    pub description: String,
    /// 在 `MEMORY.md` 里登记过；没登记的，别的会话不知道有它。
    pub indexed: bool,
    body: String,
}

/// 一个项目的记忆。
pub(crate) struct Store {
    pub(crate) project: PathBuf,
    pub(crate) directory: PathBuf,
}

#[derive(Default)]
pub(crate) struct Contents {
    /// `MEMORY.md` 的原文；还没有这个文件时为 None。
    pub(crate) index: Option<String>,
    /// 按名字排。
    pub(crate) entries: Vec<Entry>,
}

impl Store {
    /// 项目取 `workspace` 往上最近的 Git 根目录，没有时就是它自己：同一个项目的子目录共用一套。
    pub(crate) fn new(root: &Path, workspace: &Path) -> Self {
        // 结尾的 `/` 去掉，不然目录名会多一个 `-`。
        let workspace: PathBuf = workspace.components().collect();
        let mut above = workspace.ancestors();
        let project = above.find(|directory| directory.join(".git").exists());
        let project = project.unwrap_or(&workspace).to_path_buf();
        let directory = root.join(escape(&project)).join("memory");
        Self { project, directory }
    }

    pub(crate) fn read(&self) -> io::Result<Contents> {
        let index = existing(fs::read(self.directory.join(INDEX)))?;
        let index = index.map(|index| String::from_utf8_lossy(&index).into_owned());
        let mut entries = Vec::new();
        let files = existing(fs::read_dir(&self.directory))?;
        for file in files.into_iter().flatten() {
            let file = file?;
            let name = file.file_name();
            let slug = name.to_str().and_then(|name| name.strip_suffix(".md"));
            let Some(slug) = slug.filter(|slug| is_slug(slug) && file.path().is_file()) else {
                continue;
            };
            // 别的会话可能刚删掉它。
            let Some(text) = existing(fs::read(file.path()))? else {
                continue;
            };
            let text = String::from_utf8_lossy(&text);
            let indexed = index.as_deref();
            let indexed = indexed.is_some_and(|index| index.contains(&format!("{slug}.md")));
            entries.extend(parse(slug, &text, indexed));
        }
        entries.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(Contents { index, entries })
    }

    /// 索引里的相对链接补成绝对路径，模型可以直接读。
    pub(crate) fn absolute_links(&self, index: &str) -> String {
        let mut text = String::with_capacity(index.len());
        let mut rest = index;
        while let Some(at) = rest.find("](") {
            let (before, link) = rest.split_at(at + 2);
            text.push_str(before);
            let end = link.find(|c: char| c == ')' || c.is_whitespace());
            let target = &link[..end.unwrap_or(link.len())];
            let closed = link[target.len()..].starts_with(')');
            if closed && target.ends_with(".md") && target.len() > 3 && !target.contains("://") {
                text.push_str(&join(&self.directory, target).display().to_string());
            } else {
                text.push_str(target);
            }
            rest = &link[target.len()..];
        }
        text + rest
    }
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

/// 小写字母和数字，中间可以有 `.`、`_`、`-`。
fn is_slug(name: &str) -> bool {
    let mut parts = name.split(['.', '_', '-']);
    parts.all(|part| {
        let plain = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
        !part.is_empty() && part.bytes().all(plain)
    })
}

/// 接上相对路径，`./` 和 `../` 都化掉。
fn join(directory: &Path, target: &str) -> PathBuf {
    let mut path = directory.to_path_buf();
    for part in Path::new(target).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                path.pop();
            }
            part => path.push(part),
        }
    }
    path
}

/// 开头两行 `---` 之间是说明，之后是正文。说明里没有认得的类型，或者正文是空的，不算一条。
fn parse(slug: &str, text: &str, indexed: bool) -> Option<Entry> {
    let text = text.replace("\r\n", "\n");
    let (head, body) = text.strip_prefix("---\n")?.split_once("\n---\n")?;
    let titled = |line: &&str| {
        let rest = line.strip_prefix("metadata:");
        rest.is_none_or(|rest| !rest.trim().is_empty())
    };
    let nested = head.lines().skip_while(titled).skip(1);
    let nested = nested.take_while(|line| line.is_empty() || line.starts_with([' ', '\t']));
    let kind = Some(value(nested.map(str::trim_start), "type"));
    let kind = kind.filter(|kind| !kind.is_empty());
    let entry = Entry {
        slug: slug.to_owned(),
        // 早先的写在最外层。
        kind: kind.unwrap_or_else(|| value(head.lines(), "type")),
        description: value(head.lines(), "description"),
        indexed,
        body: body.trim().to_owned(),
    };
    let valid = KINDS.contains(&entry.kind.as_str()) && !entry.body.is_empty();
    valid.then_some(entry)
}

/// `键: 值` 里的值，去掉两头的引号；没有这一行时为空。
fn value<'a>(mut lines: impl Iterator<Item = &'a str>, key: &str) -> String {
    let found = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix(':'));
    let found = found.unwrap_or_default().trim();
    serde_json::from_str(found).unwrap_or_else(|_| {
        let found = found.strip_prefix(['"', '\'']).unwrap_or(found);
        found.strip_suffix(['"', '\'']).unwrap_or(found).to_owned()
    })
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
