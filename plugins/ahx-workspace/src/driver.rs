use cap_std::{ambient_authority, fs::Dir};
use cap_tempfile::TempFile;
use std::io::{self, Error, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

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
    dir: Dir,
    root: PathBuf,
}

impl Workspace {
    pub(super) fn open(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let dir = Dir::open_ambient_dir(&root, ambient_authority())?;
        Ok(Self { dir, root })
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    // 路径策略与目录句柄配合：不跟随链接，实际 I/O 也不依赖进程当前目录。
    fn check(&self, path: &Path) -> io::Result<()> {
        if path.as_os_str().is_empty() {
            return Err(Error::new(ErrorKind::InvalidInput, "empty path"));
        }
        let mut current = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => continue,
                Component::Normal(name) if !excluded(Path::new(name)) => current.push(name),
                _ => {
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        "restricted workspace path",
                    ));
                }
            }
            match self.dir.symlink_metadata(&current) {
                Ok(meta) if meta.is_symlink() => {
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        "symlink not allowed",
                    ));
                }
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn list(&self, path: &Path) -> io::Result<ListResult> {
        self.check(path)?;
        let mut entries = Vec::new();
        let mut truncated = false;
        for entry in self.dir.read_dir(path)? {
            let entry = entry?;
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if excluded(Path::new(&name)) || !(kind.is_dir() || kind.is_file()) {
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
        let meta = self.dir.symlink_metadata(path)?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "expected a regular file up to 1 MiB",
            ));
        }
        let mut text = String::new();
        self.dir
            .open(path)?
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
        self.check(path)?;
        let text = self.text(path)?;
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
        self.check(path)?;
        let name = path.file_name().ok_or(ErrorKind::InvalidInput)?;
        if content.len() as u64 > MAX_FILE || content.contains('\0') {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "expected text up to 1 MiB",
            ));
        }
        let parent = match path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            Some(parent) => {
                self.dir.create_dir_all(parent)?;
                self.dir.open_dir(parent)?
            }
            None => self.dir.try_clone()?,
        };
        let mut file = TempFile::new(&parent)?;
        match parent.symlink_metadata(name) {
            Ok(meta) if meta.is_file() && !meta.permissions().readonly() => {
                file.as_file().set_permissions(meta.permissions())?;
            }
            Ok(_) => {
                return Err(Error::new(
                    ErrorKind::PermissionDenied,
                    "expected a writable file",
                ));
            }
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            Err(_) => {}
        }
        file.write_all(content.as_bytes())?;
        file.replace(name)?;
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
        self.check(root)?;
        let lower = query.to_lowercase();
        let mut stack = vec![root.to_owned()];
        let mut matches = Vec::new();
        let mut visited = 0;
        let mut bytes = 0;
        let mut truncated = false;
        'scan: while let Some(dir) = stack.pop() {
            for entry in self.dir.read_dir(&dir)? {
                visited += 1;
                if visited > 10_000 || bytes >= 32 * 1024 * 1024 {
                    truncated = true;
                    break 'scan;
                }
                let entry = entry?;
                let name = entry.file_name();
                if excluded(Path::new(&name))
                    || matches!(name.to_str(), Some("target" | "node_modules"))
                {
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
                            matches.push(SearchMatch {
                                path: path.to_string_lossy().into_owned(),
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

fn excluded(name: &Path) -> bool {
    let name = name.to_string_lossy();
    // .ahx 里是项目提示词：模型改它就能影响下一次会话。
    matches!(name.as_ref(), ".git" | ".pi" | ".ahx" | ".env") || name.starts_with(".env.")
}
