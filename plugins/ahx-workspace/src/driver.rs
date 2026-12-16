use serde::Serialize;
use serde_json::json;
use std::{
    fs::{self, File},
    io::{self, Error, ErrorKind, Read},
    path::{Component, Path, PathBuf},
};
use url::Url;

use crate::edit_diff::{self, EditBlock};

const MAX_FILE: u64 = 1024 * 1024;
const READ_MAX_LINES: usize = 2_000;
const READ_MAX_BYTES: usize = 50 * 1024;

pub(super) struct ListResult {
    pub(super) path: String,
    pub(super) entries: Vec<String>,
    pub(super) truncated: bool,
}

pub(super) struct ReadResult {
    pub(super) content: String,
    pub(super) truncation: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Truncation {
    pub(super) content: String,
    pub(super) truncated: bool,
    #[serde(rename = "truncatedBy")]
    pub(super) truncated_by: Option<&'static str>,
    #[serde(rename = "totalLines")]
    pub(super) total_lines: usize,
    #[serde(rename = "totalBytes")]
    pub(super) total_bytes: usize,
    #[serde(rename = "outputLines")]
    pub(super) output_lines: usize,
    #[serde(rename = "outputBytes")]
    pub(super) output_bytes: usize,
    #[serde(rename = "lastLinePartial")]
    pub(super) last_line_partial: bool,
    #[serde(rename = "firstLineExceedsLimit")]
    pub(super) first_line_exceeds_limit: bool,
    #[serde(rename = "maxLines")]
    pub(super) max_lines: usize,
    #[serde(rename = "maxBytes")]
    pub(super) max_bytes: usize,
}

pub(super) struct SearchResult {
    pub(super) matches: Vec<SearchMatch>,
    pub(super) truncated: bool,
}

pub(super) struct SearchMatch {
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) text: String,
}

pub(super) struct WriteResult {
    pub(super) path: String,
}

pub(super) struct EditResult {
    pub(super) content: String,
    pub(super) details: serde_json::Value,
}

pub(super) struct Workspace {
    root: PathBuf,
    home: Option<PathBuf>,
}

impl Workspace {
    pub(super) fn open(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        Ok(Self {
            root,
            home: dirs::home_dir(),
        })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        resolve_path(path, &self.root, self.home.as_deref())
    }

    pub(super) fn list(&self, path: &Path) -> io::Result<ListResult> {
        let resolved = self.resolve(path)?;
        let mut entries = Vec::new();
        let mut truncated = false;
        for entry in fs::read_dir(resolved)? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if !(kind.is_dir() || kind.is_file()) {
                continue;
            }
            if entries.len() == 256 {
                truncated = true;
                break;
            }
            let suffix = if kind.is_dir() { "/" } else { "" };
            entries.push(format!("{}{suffix}", name.to_string_lossy()));
        }
        entries.sort();
        Ok(ListResult {
            path: path.to_string_lossy().into_owned(),
            entries,
            truncated,
        })
    }

    fn text(&self, path: &Path) -> io::Result<String> {
        let meta = fs::metadata(path)?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "expected a regular file up to 1 MiB",
            ));
        }
        let mut text = String::new();
        File::open(path)?
            .take(MAX_FILE + 1)
            .read_to_string(&mut text)?;
        if text.len() as u64 > MAX_FILE || text.contains('\0') {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "oversized or binary file",
            ));
        }
        Ok(text)
    }

    pub(super) fn read(
        &self,
        path: &Path,
        offset: Option<f64>,
        limit: Option<f64>,
    ) -> io::Result<ReadResult> {
        let resolved = self.resolve(path)?;
        let bytes = read_file(&resolved)?;
        if is_supported_image(&bytes) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "image files are not supported by ahx read",
            ));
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
        let truncation = truncate_head(&selected);
        let start_display = start + 1;
        let user_limited_lines = limit.map(|value| {
            let raw_end = start as f64 + value;
            raw_end.min(lines.len() as f64).trunc() as isize - start as isize
        });
        let content = if truncation.first_line_exceeds_limit {
            format!(
                "[Line {start_display} is {}, exceeds {} limit. Use bash: sed -n '{start_display}p' {} | head -c {}]",
                format_size(first_line_bytes(&selected)),
                format_size(READ_MAX_BYTES),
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
                    format_size(READ_MAX_BYTES)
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
        let details = truncation
            .truncated
            .then(|| json!({"truncation": truncation}));
        Ok(ReadResult {
            content,
            truncation: details,
        })
    }

    /// 编辑单个文件的多段替换。匹配一律针对原文，全部成功才写盘；BOM 与未触碰行的换行风格保留。
    pub(super) fn edit(&self, path: &Path, edits: &[EditBlock]) -> io::Result<EditResult> {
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
        fs::write(&resolved, format!("{bom}{final_content}"))?;
        Ok(EditResult {
            content: format!(
                "Successfully replaced {} block(s) in {display}.",
                edits.len()
            ),
            details,
        })
    }

    /// 同 Pi 的 write：自动建父目录，存在则覆盖；错误带 syscall 与绝对路径。
    pub(super) fn write(&self, path: &Path, content: &str) -> io::Result<WriteResult> {
        let resolved = self.resolve(path)?;
        if let Some(parent) = resolved.parent() {
            fs::create_dir_all(parent).map_err(|error| node_fs_error(error, "mkdir", parent))?;
        }
        fs::write(&resolved, content).map_err(|error| node_fs_error(error, "open", &resolved))?;
        Ok(WriteResult {
            path: path.to_string_lossy().into_owned(),
        })
    }

    pub(super) fn search(
        &self,
        root: &Path,
        query: &str,
        sensitive: bool,
        max: usize,
    ) -> io::Result<SearchResult> {
        let root = self.resolve(root)?;
        let lower = query.to_lowercase();
        let mut stack = vec![root];
        let mut matches = Vec::new();
        let mut visited = 0;
        let mut bytes = 0;
        let mut truncated = false;
        'scan: while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir)? {
                visited += 1;
                if visited > 10_000 || bytes >= 32 * 1024 * 1024 {
                    truncated = true;
                    break 'scan;
                }
                let entry = entry?;
                let name = entry.file_name();
                if matches!(name.to_str(), Some("target" | "node_modules")) {
                    continue;
                }
                let path = dir.join(name);
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    stack.push(path);
                } else if kind.is_file() {
                    bytes += entry.metadata()?.len().min(MAX_FILE);
                    let Ok(text) = self.text(&path) else { continue };
                    for (line, value) in text.lines().enumerate() {
                        if value.contains(query)
                            || (!sensitive && value.to_lowercase().contains(&lower))
                        {
                            if matches.len() == max {
                                truncated = true;
                                break 'scan;
                            }
                            let display_path = path.strip_prefix(&self.root).unwrap_or(&path);
                            matches.push(SearchMatch {
                                path: display_path.to_string_lossy().into_owned(),
                                line: line + 1,
                                text: value.chars().take(240).collect(),
                            });
                        }
                    }
                }
            }
        }
        Ok(SearchResult { matches, truncated })
    }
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

fn is_supported_image(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xd8, 0xff])
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"BM")
        || bytes.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'])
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

fn truncate_head(content: &str) -> Truncation {
    let mut lines: Vec<&str> = if content.is_empty() {
        Vec::new()
    } else {
        content.split('\n').collect()
    };
    if content.ends_with('\n') {
        lines.pop();
    }
    let total_lines = lines.len();
    let total_bytes = content.len();
    if total_lines <= READ_MAX_LINES && total_bytes <= READ_MAX_BYTES {
        return Truncation {
            content: content.into(),
            truncated: false,
            truncated_by: None,
            total_lines,
            total_bytes,
            output_lines: total_lines,
            output_bytes: total_bytes,
            last_line_partial: false,
            first_line_exceeds_limit: false,
            max_lines: READ_MAX_LINES,
            max_bytes: READ_MAX_BYTES,
        };
    }

    let first_bytes = lines.first().map_or(0, |line| line.len());
    if first_bytes > READ_MAX_BYTES {
        return Truncation {
            content: String::new(),
            truncated: true,
            truncated_by: Some("bytes"),
            total_lines,
            total_bytes,
            output_lines: 0,
            output_bytes: 0,
            last_line_partial: false,
            first_line_exceeds_limit: true,
            max_lines: READ_MAX_LINES,
            max_bytes: READ_MAX_BYTES,
        };
    }

    let mut output = Vec::new();
    let mut bytes = 0;
    let mut truncated_by = "lines";
    for (index, line) in lines.iter().enumerate().take(READ_MAX_LINES) {
        let line_bytes = line.len() + usize::from(index > 0);
        if bytes + line_bytes > READ_MAX_BYTES {
            truncated_by = "bytes";
            break;
        }
        output.push(*line);
        bytes += line_bytes;
    }
    if output.len() == READ_MAX_LINES && bytes <= READ_MAX_BYTES {
        truncated_by = "lines";
    }
    let output = output.join("\n");
    Truncation {
        content: output.clone(),
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
        output_lines: output.split('\n').count(),
        output_bytes: output.len(),
        last_line_partial: false,
        first_line_exceeds_limit: false,
        max_lines: READ_MAX_LINES,
        max_bytes: READ_MAX_BYTES,
    }
}

fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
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
        };

        assert_eq!(
            workspace
                .resolve(Path::new("./nested/../file.txt"))
                .unwrap(),
            root.path().join("file.txt")
        );
        assert_eq!(
            workspace.read(&absolute, None, None).unwrap().content,
            "outside"
        );
        assert_eq!(
            workspace
                .read(Path::new("~/home.txt"), None, None)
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
