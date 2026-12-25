use ahx_core::SessionId;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{self, Error, ErrorKind},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::Mutex as AsyncMutex;
use url::Url;

use super::edit_diff::{self, EditBlock};
use super::rules::{FileRules, Revision};
use crate::{remarked, truncate};

const READ_MAX_LINES: usize = truncate::MAX_LINES;
const READ_MAX_BYTES: usize = truncate::MAX_BYTES;
/// 覆盖前的文件超过这么大就不读出来比较。
const MAX_COMPARED_BYTES: u64 = 1024 * 1024;

pub(super) struct ListResult {
    pub(super) content: String,
    pub(super) details: Option<Value>,
}

pub(super) struct ReadResult {
    pub(super) content: String,
    pub(super) image: Option<ahx_core::ImageContent>,
    pub(super) truncation: Option<serde_json::Value>,
}

pub(super) struct WriteResult {
    pub(super) content: String,
    /// 覆盖了已有的文本文件时，写改了哪里。
    pub(super) details: Option<Value>,
}

pub(super) struct EditResult {
    pub(super) content: String,
    pub(super) details: serde_json::Value,
}

pub(super) struct Workspace {
    root: PathBuf,
    home: Option<PathBuf>,
    mutation_queues: Mutex<HashMap<PathBuf, Weak<AsyncMutex<()>>>>,
    rules: Option<Arc<dyn FileRules>>,
}

impl Workspace {
    pub(super) fn open(root: &Path, rules: Option<Arc<dyn FileRules>>) -> io::Result<Self> {
        let root = root.canonicalize()?;
        Ok(Self {
            root,
            home: dirs::home_dir(),
            mutation_queues: Mutex::new(HashMap::new()),
            rules,
        })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        resolve_path(path, &self.root, self.home.as_deref())
    }

    pub(super) fn mutation_queue(&self, path: &Path) -> io::Result<std::sync::Arc<AsyncMutex<()>>> {
        let resolved = self.resolve(path)?;
        let key = match resolved.canonicalize() {
            Ok(real_path) => real_path,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                resolved
            }
            Err(error) => return Err(error),
        };
        let mut queues = self
            .mutation_queues
            .lock()
            .map_err(|_| Error::other("file mutation queue poisoned"))?;
        queues.retain(|_, queue| queue.strong_count() > 0);
        if let Some(queue) = queues.get(&key).and_then(Weak::upgrade) {
            return Ok(queue);
        }
        let queue = std::sync::Arc::new(AsyncMutex::new(()));
        queues.insert(key, std::sync::Arc::downgrade(&queue));
        Ok(queue)
    }

    /// 同 Pi 的 ls：按小写名排序，目录加 `/`；条目数和字节数各自封顶。
    pub(super) fn list(&self, path: &Path, limit: Option<f64>) -> io::Result<ListResult> {
        let resolved = self.resolve(path)?;
        if !resolved.exists() {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("Path not found: {}", resolved.display()),
            ));
        }
        if !resolved.is_dir() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("Not a directory: {}", resolved.display()),
            ));
        }
        let limit = limit.map_or(500usize, |value| {
            (value.floor().max(1.0).min(usize::MAX as f64)) as usize
        });
        let mut names = fs::read_dir(&resolved)
            .map_err(|error| Error::new(error.kind(), format!("Cannot read directory: {error}")))?
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .collect::<Vec<_>>();
        names.sort_by_key(|name| name.to_string_lossy().to_lowercase());

        let mut entries = Vec::new();
        let mut entry_limit_reached = false;
        for name in names {
            if entries.len() >= limit {
                entry_limit_reached = true;
                break;
            }
            let Ok(metadata) = fs::metadata(resolved.join(&name)) else {
                continue;
            };
            let suffix = if metadata.is_dir() { "/" } else { "" };
            entries.push(format!("{}{suffix}", name.to_string_lossy()));
        }
        if entries.is_empty() {
            return Ok(ListResult {
                content: "(empty directory)".into(),
                details: None,
            });
        }

        let truncation = truncate::truncate_head(&entries.join("\n"), usize::MAX);
        let mut content = truncation.content.clone();
        let mut details = serde_json::Map::new();
        let mut notices = Vec::new();
        if entry_limit_reached {
            notices.push(format!(
                "{limit} entries limit reached. Use limit={} for more",
                limit * 2
            ));
            details.insert("entryLimitReached".into(), json!(limit));
        }
        if truncation.truncated {
            notices.push(format!(
                "{} limit reached",
                truncate::format_size(truncate::MAX_BYTES)
            ));
            details.insert("truncation".into(), json!(truncation));
        }
        if !notices.is_empty() {
            content.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }
        Ok(ListResult {
            content,
            details: (!details.is_empty()).then_some(Value::Object(details)),
        })
    }

    pub(super) fn read(
        &self,
        session: SessionId,
        path: &Path,
        offset: Option<f64>,
        limit: Option<f64>,
    ) -> io::Result<ReadResult> {
        let resolved = self.resolve(path)?;
        let bytes = read_file(&resolved)?;
        if let Some(image) = ahx_core::ImageContent::from_bytes(&bytes)
            .map_err(|error| Error::new(ErrorKind::InvalidInput, error))?
        {
            return Ok(ReadResult {
                content: format!("Read image file [{}]", image.mime_type),
                image: Some(image),
                truncation: None,
            });
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let lines: Vec<&str> = text.split('\n').collect();
        let start = line_index(offset);
        if start >= lines.len() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "Offset {} is beyond end of file ({} lines total)",
                    format_number(offset.unwrap_or_default()),
                    lines.len()
                ),
            ));
        }
        let end = selection_end(start, limit, lines.len());
        let selected = lines[start..end].join("\n");
        let truncation = truncate::truncate_head(&selected, READ_MAX_LINES);
        let start_display = start + 1;
        let user_limited_lines = limit.map(|value| {
            let raw_end = start as f64 + value;
            raw_end.min(lines.len() as f64).trunc() as isize - start as isize
        });
        let content = if truncation.first_line_exceeds_limit {
            format!(
                "[Line {start_display} is {}, exceeds {} limit. Use bash: sed -n '{start_display}p' {} | head -c {}]",
                truncate::format_size(first_line_bytes(&selected)),
                truncate::format_size(READ_MAX_BYTES),
                path.to_string_lossy(),
                READ_MAX_BYTES
            )
        } else if truncation.truncated {
            let end_display = start_display + truncation.output_lines - 1;
            let next_offset = end_display + 1;
            let notice = match truncation.truncated_by {
                Some("lines") => format!(
                    "[Showing lines {start_display}-{end_display} of {}. Use offset={next_offset} to continue.]",
                    lines.len()
                ),
                _ => format!(
                    "[Showing lines {start_display}-{end_display} of {} ({} limit). Use offset={next_offset} to continue.]",
                    lines.len(),
                    truncate::format_size(READ_MAX_BYTES)
                ),
            };
            format!("{}\n\n{notice}", truncation.content)
        } else if let Some(user_limited_lines) = user_limited_lines
            && start as isize + user_limited_lines < lines.len() as isize
        {
            let remaining = lines.len() as isize - (start as isize + user_limited_lines);
            let next_offset = start as isize + user_limited_lines + 1;
            format!(
                "{}\n\n[{remaining} more lines in file. Use offset={next_offset} to continue.]",
                truncation.content
            )
        } else {
            truncation.content.clone()
        };
        let whole = selected.len() == text.len() && !truncation.truncated;
        let remark = self.rules.as_deref().and_then(|rules| {
            let text = whole.then_some(text.as_str());
            rules.on_read(session, &resolved, text)
        });
        let details = truncation
            .truncated
            .then(|| json!({"truncation": truncation}));
        Ok(ReadResult {
            content: remarked(content, remark),
            image: None,
            truncation: details,
        })
    }

    /// 编辑单个文件的多段替换。匹配一律针对原文，全部成功才写盘；BOM 与未触碰行的换行风格保留。
    pub(super) fn edit(
        &self,
        session: SessionId,
        path: &Path,
        edits: &[EditBlock],
    ) -> io::Result<EditResult> {
        let resolved = self.resolve(path)?;
        let display = path.to_string_lossy();
        access_for_edit(&resolved).map_err(|error| edit_access_error(&display, error))?;
        let raw = read_file(&resolved)?;
        let raw_text = String::from_utf8_lossy(&raw).into_owned();
        // 模型不会在 oldText 里带上不可见的 BOM，先拆掉再比对。
        let (bom, content) = edit_diff::split_bom(&raw_text);
        let normalized = edit_diff::normalize_to_lf(content);
        let applied = edit_diff::apply_edits_to_normalized(&normalized, edits, &display)?;
        // 先算 diff 再写盘：写完之后再算失败就改不回去了。
        let details = edit_diff::generate_edit_diff(
            &display,
            &applied.base_content,
            &applied.new_content,
            &applied.replacements,
        );
        // 没有 CR 时原文等于归一化文本，直接写归一化结果。
        let final_content = if content == normalized {
            applied.new_content
        } else {
            edit_diff::apply_replacements_to_original(content, &applied.replacements)
        };
        let revision = self.revise(session, &resolved, format!("{bom}{final_content}"), false)?;
        fs::write(&resolved, revision.text)?;
        let content = format!(
            "Successfully replaced {} block(s) in {display}.",
            edits.len()
        );
        Ok(EditResult {
            content: remarked(content, revision.remark),
            details,
        })
    }

    /// 同 Pi 的 write：自动建父目录，存在则覆盖；错误带 syscall 与绝对路径。
    pub(super) fn write(
        &self,
        session: SessionId,
        path: &Path,
        content: String,
    ) -> io::Result<WriteResult> {
        let resolved = self.resolve(path)?;
        let revision = self.revise(session, &resolved, content, true)?;
        if let Some(parent) = resolved.parent() {
            fs::create_dir_all(parent).map_err(|error| node_fs_error(error, "mkdir", parent))?;
        }
        let details = existing_text(&resolved)
            .and_then(|old| edit_diff::generate_overwrite_diff(&old, &revision.text));
        fs::write(&resolved, revision.text)
            .map_err(|error| node_fs_error(error, "open", &resolved))?;
        let content = format!("Successfully wrote to {}", path.to_string_lossy());
        Ok(WriteResult {
            content: remarked(content, revision.remark),
            details,
        })
    }

    /// 问过规矩之后，真正要写进去的内容。
    fn revise(
        &self,
        session: SessionId,
        path: &Path,
        text: String,
        whole: bool,
    ) -> io::Result<Revision> {
        let rules = self.rules.as_deref();
        let revision = rules.map(|rules| rules.on_write(session, path, &text, whole));
        let revision = revision.transpose().map_err(Error::other)?.flatten();
        Ok(revision.unwrap_or(Revision { text, remark: None }))
    }
}

/// 覆盖前的内容，只用来显示改了什么，读不出来不影响写入。
/// 管道之类的特殊文件不能读，会一直等下去。
fn existing_text(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_COMPARED_BYTES {
        return None;
    }
    String::from_utf8(fs::read(path).ok()?).ok()
}

/// 读权限加写权限，语义同 `access(2)`：可写的目录也算通过，到读取时才报 EISDIR。
#[cfg(unix)]
fn access_for_edit(path: &Path) -> io::Result<()> {
    rustix::fs::access(
        path,
        rustix::fs::Access::READ_OK | rustix::fs::Access::WRITE_OK,
    )
    .map_err(|error| io::Error::from_raw_os_error(error.raw_os_error()))
}

#[cfg(not(unix))]
fn access_for_edit(path: &Path) -> io::Result<()> {
    let meta = fs::metadata(path)?;
    if meta.permissions().readonly() {
        return Err(Error::new(ErrorKind::PermissionDenied, "read-only"));
    }
    Ok(())
}

fn edit_access_error(path: &str, error: io::Error) -> Error {
    let code = match error.kind() {
        ErrorKind::NotFound => "ENOENT",
        ErrorKind::PermissionDenied => "EACCES",
        _ => {
            return Error::new(
                error.kind(),
                format!("Could not edit file: {path}. {error}."),
            );
        }
    };
    Error::new(
        error.kind(),
        format!("Could not edit file: {path}. Error code: {code}."),
    )
}

/// Node 的 fs 报错形状：`<CODE>: <原因>, <syscall> '<绝对路径>'`；其他错误保留原样。
fn node_fs_error(error: Error, syscall: &str, path: &Path) -> Error {
    let code = match error.kind() {
        ErrorKind::NotFound => "ENOENT: no such file or directory",
        ErrorKind::PermissionDenied => "EACCES: permission denied",
        ErrorKind::IsADirectory => "EISDIR: illegal operation on a directory",
        ErrorKind::AlreadyExists => "EEXIST: file already exists",
        ErrorKind::NotADirectory => "ENOTDIR: not a directory",
        _ => return error,
    };
    Error::new(
        error.kind(),
        format!("{code}, {syscall} '{}'", path.display()),
    )
}

fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    fs::read(path).map_err(|error| {
        let message = match error.kind() {
            ErrorKind::NotFound => {
                format!(
                    "ENOENT: no such file or directory, access '{}'",
                    path.display()
                )
            }
            ErrorKind::PermissionDenied => {
                format!("EACCES: permission denied, access '{}'", path.display())
            }
            ErrorKind::IsADirectory => "EISDIR: illegal operation on a directory, read".into(),
            _ => error.to_string(),
        };
        Error::new(error.kind(), message)
    })
}

fn line_index(offset: Option<f64>) -> usize {
    let Some(offset) = offset else { return 0 };
    if offset == 0.0 || !offset.is_finite() {
        return 0;
    }
    (offset - 1.0).max(0.0).trunc() as usize
}

fn selection_end(start: usize, limit: Option<f64>, total: usize) -> usize {
    let Some(limit) = limit else { return total };
    if !limit.is_finite() {
        return total;
    }
    let end = (start as f64 + limit).trunc();
    if end < 0.0 {
        (total as f64 + end).max(0.0) as usize
    } else {
        (end as usize).min(total)
    }
}

fn first_line_bytes(content: &str) -> usize {
    content.split('\n').next().map_or(0, str::len)
}

fn format_number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

fn resolve_path(path: &Path, base: &Path, home: Option<&Path>) -> io::Result<PathBuf> {
    let mut value: String = path
        .to_string_lossy()
        .chars()
        .map(|character| match character {
            '\u{00a0}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
            character => character,
        })
        .collect();
    if value.starts_with('@') {
        value.remove(0);
    }
    #[cfg(windows)]
    {
        value = normalize_windows_shell_path(&value);
    }
    if value == "~" || value.starts_with("~/") || (cfg!(windows) && value.starts_with("~\\")) {
        let home =
            home.ok_or_else(|| Error::new(ErrorKind::NotFound, "home directory not found"))?;
        if value == "~" {
            return Ok(home.to_path_buf());
        }
        return Ok(normalize_components(&home.join(&value[2..])));
    }
    if value.starts_with("file://") {
        let url = Url::parse(&value).map_err(|error| Error::new(ErrorKind::InvalidInput, error))?;
        let path = url
            .to_file_path()
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "invalid file URL"))?;
        return Ok(normalize_components(&path));
    }
    let path = PathBuf::from(value);
    let absolute = if path.is_absolute() {
        path
    } else {
        base.join(path)
    };
    Ok(normalize_components(&absolute))
}

fn normalize_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() && !path.is_absolute() {
                    normalized.push("..");
                }
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

#[cfg(windows)]
fn normalize_windows_shell_path(path: &str) -> String {
    if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
        return path.to_owned();
    }

    let mut remaining = &path[1..];
    if remaining
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("mnt/"))
    {
        remaining = &remaining[4..];
    } else if remaining
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cygdrive/"))
    {
        remaining = &remaining[9..];
    }

    let Some(drive) = remaining.as_bytes().first().copied() else {
        return path.to_owned();
    };
    if !drive.is_ascii_alphabetic() {
        return path.to_owned();
    }

    let remainder = &remaining[1..];
    let suffix = if remainder.is_empty() {
        ""
    } else if let Some(suffix) = remainder.strip_prefix('/') {
        suffix
    } else {
        return path.to_owned();
    };
    format!("{}:\\{suffix}", (drive as char).to_ascii_uppercase()).replace('/', "\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn mutation_queues_serialize_same_file_and_allow_distinct_files() {
        let root = tempdir().unwrap();
        let first_path = root.path().join("first.txt");
        let second_path = root.path().join("second.txt");
        fs::write(&first_path, "first").unwrap();
        fs::write(&second_path, "second").unwrap();
        let workspace = Workspace::open(root.path(), None).unwrap();
        let first_queue = workspace.mutation_queue(&first_path).unwrap();
        let alias_queue = workspace
            .mutation_queue(&root.path().join("nested/../first.txt"))
            .unwrap();
        assert!(std::sync::Arc::ptr_eq(&first_queue, &alias_queue));

        let first_guard = first_queue.clone().try_lock_owned().unwrap();
        assert!(alias_queue.clone().try_lock_owned().is_err());

        let other_queue = workspace.mutation_queue(&second_path).unwrap();
        let other_guard = other_queue
            .try_lock_owned()
            .expect("different files should use independent locks");
        drop(other_guard);
        drop(first_guard);
        let available = alias_queue.try_lock_owned().unwrap();
        drop(available);
    }

    #[test]
    fn resolves_relative_absolute_and_home_paths() {
        let root = tempdir().unwrap();
        let home = tempdir().unwrap();
        let absolute = home.path().join("outside.txt");
        fs::write(&absolute, "outside").unwrap();
        fs::write(home.path().join("home.txt"), "home").unwrap();
        let workspace = Workspace {
            root: root.path().to_path_buf(),
            home: Some(home.path().to_path_buf()),
            mutation_queues: Mutex::new(HashMap::new()),
            rules: None,
        };

        let session = SessionId::nil();

        assert_eq!(
            workspace
                .resolve(Path::new("./nested/../file.txt"))
                .unwrap(),
            root.path().join("file.txt")
        );
        assert_eq!(
            workspace
                .read(session, &absolute, None, None)
                .unwrap()
                .content,
            "outside"
        );
        assert_eq!(
            workspace
                .read(session, Path::new("~/home.txt"), None, None)
                .unwrap()
                .content,
            "home"
        );
        assert_eq!(
            resolve_path(
                Path::new("@sub\u{00a0}dir/file"),
                root.path(),
                Some(home.path())
            )
            .unwrap(),
            root.path().join("sub dir/file")
        );
    }

    #[test]
    fn resolves_file_urls() {
        let root = tempdir().unwrap();
        let file = root.path().join("file name.txt");
        let url = Url::from_file_path(&file).unwrap();
        assert_eq!(
            resolve_path(Path::new(url.as_str()), root.path(), None).unwrap(),
            file
        );
    }
}
