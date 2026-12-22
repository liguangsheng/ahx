//! 工作区文件清单，供 `@` 和 Tab 补全路径。路径用 `/` 分隔，目录以 `/` 结尾。

use ignore::WalkBuilder;
use std::{
    cmp::Reverse,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

/// 一次最多列出的候选。
const MAX_RESULTS: usize = 20;
/// 清单的上限，超大目录只收录前面这些。
const MAX_FILES: usize = 100_000;
/// 清单用这么久之后重新扫描。
const FRESH: Duration = Duration::from_secs(5);

/// 后台扫描得到的清单。
pub(crate) struct Listing {
    workspace: PathBuf,
    paths: Vec<String>,
    scanned: Option<Instant>,
    task: Option<JoinHandle<Vec<String>>>,
}

impl Listing {
    pub(crate) fn new(workspace: PathBuf) -> Self {
        Self {
            workspace,
            paths: Vec::new(),
            scanned: None,
            task: None,
        }
    }

    /// 匹配的路径，最合适的在前。清单过期时在后台重新扫描，先用旧的。
    pub(crate) fn search(&mut self, query: &str) -> Vec<String> {
        let stale = self.scanned.is_none_or(|at| at.elapsed() > FRESH);
        if stale && self.task.is_none() {
            let workspace = self.workspace.clone();
            self.task = Some(tokio::task::spawn_blocking(move || scan(&workspace)));
        }
        search(&self.paths, query)
    }

    pub(crate) fn scanning(&self) -> bool {
        self.task.is_some()
    }

    /// 收取扫描结果，有新结果时返回 true。
    pub(crate) async fn poll(&mut self) -> bool {
        let Some(task) = self.task.take_if(|task| task.is_finished()) else {
            return false;
        };
        self.scanned = Some(Instant::now());
        match task.await {
            Ok(paths) => {
                let changed = paths != self.paths;
                self.paths = paths;
                changed
            }
            Err(_) => false,
        }
    }
}

/// 遵守 .gitignore，包含隐藏文件，不含 `.git`。
fn scan(workspace: &Path) -> Vec<String> {
    WalkBuilder::new(workspace)
        .hidden(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path().strip_prefix(workspace).ok()?.to_str()?;
            let slash = if entry.file_type()?.is_dir() { "/" } else { "" };
            (!path.is_empty()).then(|| format!("{path}{slash}"))
        })
        .take(MAX_FILES)
        .collect()
}

fn search(paths: &[String], query: &str) -> Vec<String> {
    let query = query.to_lowercase();
    // `src/ma` 先看 src/ 下面有没有匹配 ma 的，没有这个目录时按整条路径找。
    let (scope, name) = match query.rfind('/') {
        Some(at)
            if paths
                .iter()
                .any(|path| path.eq_ignore_ascii_case(&query[..=at])) =>
        {
            query.split_at(at + 1)
        }
        _ => ("", query.as_str()),
    };
    let mut found: Vec<(Reverse<u32>, usize, usize, &str)> = paths
        .iter()
        .filter_map(|path| {
            let inner = path
                .get(..scope.len())
                .filter(|start| start.eq_ignore_ascii_case(scope))
                .map(|_| &path[scope.len()..])
                .filter(|inner| !inner.is_empty())?;
            let score = score(inner, name)?;
            let depth = path.trim_end_matches('/').matches('/').count();
            Some((Reverse(score), depth, path.len(), path.as_str()))
        })
        .collect();
    found.sort_unstable();
    found
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(.., path)| path.to_owned())
        .collect()
}

/// 文件名完全相同、开头相同、包含、路径包含，依次降低；目录略微优先。
fn score(path: &str, query: &str) -> Option<u32> {
    if query.is_empty() {
        return Some(1);
    }
    let directory = path.ends_with('/');
    let path = path.trim_end_matches('/').to_lowercase();
    let name = path.rsplit('/').next().unwrap_or(&path);
    let score = if name == query {
        100
    } else if name.starts_with(query) {
        80
    } else if name.contains(query) {
        50
    } else if path.contains(query) {
        30
    } else {
        return None;
    };
    Some(score + if directory { 10 } else { 0 })
}

/// 直接列出 `typed` 所在目录里开头匹配的条目，用于 Tab 和工作区以外的路径。
/// 例如 `~/Pro` 得到 `~/Projects/`。
pub(crate) fn browse(workspace: &Path, home: Option<&Path>, typed: &str) -> Vec<String> {
    let (directory, prefix) = typed
        .rsplit_once('/')
        .map_or(("", typed), |(directory, name)| {
            (&typed[..=directory.len()], name)
        });
    let base = match (directory.strip_prefix('~'), home) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
        _ => workspace.join(directory),
    };
    let prefix = prefix.to_lowercase();
    let mut found: Vec<(bool, String)> = fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let hidden = name.starts_with('.') && !prefix.starts_with('.');
            if hidden || !name.to_lowercase().starts_with(&prefix) {
                return None;
            }
            // 指向目录的符号链接也当作目录。
            let is_directory = entry.path().is_dir();
            let slash = if is_directory { "/" } else { "" };
            Some((!is_directory, format!("{directory}{name}{slash}")))
        })
        .collect();
    found.sort_unstable();
    found
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, path)| path)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn ranks_file_names_above_paths() {
        let paths = paths(&[
            "docs/config.md",
            "src/",
            "src/config/",
            "src/config/load.rs",
            "src/main.rs",
            "tests/reconfig.rs",
        ]);
        assert_eq!(
            search(&paths, "config"),
            [
                "src/config/",
                "docs/config.md",
                "tests/reconfig.rs",
                "src/config/load.rs",
            ]
        );
        assert_eq!(search(&paths, "src/ma"), ["src/main.rs"]);
        assert_eq!(
            search(&paths, "SRC/"),
            ["src/config/", "src/main.rs", "src/config/load.rs"]
        );
        assert_eq!(search(&paths, "nosuch/ma"), [""; 0]);
        assert_eq!(search(&paths, "")[0], "src/");
    }

    #[test]
    fn scans_and_browses_real_directories() {
        let root = tempfile::tempdir().unwrap();
        for directory in [".git", "src", "target"] {
            fs::create_dir(root.path().join(directory)).unwrap();
        }
        for file in [
            ".git/HEAD",
            "src/main.rs",
            "target/out",
            ".env",
            "README.md",
        ] {
            fs::write(root.path().join(file), "").unwrap();
        }
        fs::write(root.path().join(".gitignore"), "target\n").unwrap();
        let mut found = scan(root.path());
        found.sort();
        assert_eq!(
            found,
            [".env", ".gitignore", "README.md", "src/", "src/main.rs"]
        );
        assert_eq!(browse(root.path(), None, "s"), ["src/"]);
        assert_eq!(browse(root.path(), None, "src/M"), ["src/main.rs"]);
        assert_eq!(browse(root.path(), None, ".e"), [".env"]);
        assert_eq!(
            browse(Path::new("/"), Some(root.path()), "~/R"),
            ["~/README.md"]
        );
        assert!(browse(root.path(), None, "none/").is_empty());
    }
}
