use std::{
    fs::{self, File},
    io::{self, Error, ErrorKind, Read},
    path::{Component, Path, PathBuf},
};
use url::Url;

const MAX_FILE: u64 = 1024 * 1024;
const PAGE: usize = 16_384;

pub(super) struct ListResult {
    pub(super) path: String,
    pub(super) entries: Vec<String>,
    pub(super) truncated: bool,
}

pub(super) struct ReadResult {
    pub(super) path: String,
    pub(super) content: String,
    pub(super) offset: usize,
    pub(super) total_chars: usize,
    pub(super) next_offset: Option<usize>,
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
    pub(super) bytes: usize,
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

    pub(super) fn read(&self, path: &Path, offset: usize) -> io::Result<ReadResult> {
        let resolved = self.resolve(path)?;
        let text = self.text(&resolved)?;
        let total_chars = text.chars().count();
        let mut chars = text.chars().skip(offset);
        let content: String = chars.by_ref().take(PAGE).collect();
        let next = chars.next().map(|_| offset + PAGE);
        Ok(ReadResult {
            path: path.to_string_lossy().into_owned(),
            content,
            offset,
            total_chars,
            next_offset: next,
        })
    }

    pub(super) fn write(&self, path: &Path, content: &str) -> io::Result<WriteResult> {
        let resolved = self.resolve(path)?;
        if content.len() as u64 > MAX_FILE || content.contains('\0') {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "expected text up to 1 MiB",
            ));
        }
        if let Some(parent) = resolved.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&resolved, content)?;
        Ok(WriteResult {
            path: path.to_string_lossy().into_owned(),
            bytes: content.len(),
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
        assert_eq!(workspace.read(&absolute, 0).unwrap().content, "outside");
        assert_eq!(
            workspace.read(Path::new("~/home.txt"), 0).unwrap().content,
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
