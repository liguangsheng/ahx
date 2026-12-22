//! 工作区的 git 状态：分支和改动数量，在后台读取，供页脚显示。

use std::{
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{process::Command, task::JoinHandle, time::timeout};

/// 大仓库可能很慢，等不到就当作没有结果，下次再读。
const TIMEOUT: Duration = Duration::from_secs(2);
const MIN_INTERVAL: Duration = Duration::from_secs(1);
/// 用户在操作时，结果放这么久就算旧了。
const FRESH: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GitStatus {
    /// 分支名，游离时是 `a1b2c3d (detached)`；不在仓库里时为 None。
    pub(crate) branch: Option<String>,
    pub(crate) staged: usize,
    pub(crate) unstaged: usize,
    pub(crate) untracked: usize,
}

pub(crate) struct GitWatch {
    workspace: PathBuf,
    status: GitStatus,
    stale: bool,
    checked: Option<Instant>,
    task: Option<JoinHandle<Option<GitStatus>>>,
}

impl GitWatch {
    pub(crate) fn new(workspace: PathBuf) -> Self {
        Self {
            workspace,
            status: GitStatus::default(),
            stale: true,
            checked: None,
            task: None,
        }
    }

    pub(crate) fn status(&self) -> &GitStatus {
        &self.status
    }

    /// 文件可能改过了，下次 `poll` 时重新读取。
    pub(crate) fn invalidate(&mut self) {
        self.stale = true;
    }

    /// 用户按了键：别的程序也可能改过文件，结果旧了就重新读取。空闲时不会反复读。
    pub(crate) fn touch(&mut self) {
        self.stale |= self
            .checked
            .is_some_and(|checked| checked.elapsed() >= FRESH);
    }

    /// 需要时启动读取并收取结果；显示内容有变化时返回 true。
    pub(crate) async fn poll(&mut self) -> bool {
        if let Some(task) = self.task.take_if(|task| task.is_finished())
            && let Ok(Some(status)) = task.await
            && status != self.status
        {
            self.status = status;
            return true;
        }
        let rested = self
            .checked
            .is_none_or(|checked| checked.elapsed() >= MIN_INTERVAL);
        if self.stale && rested && self.task.is_none() {
            self.stale = false;
            self.checked = Some(Instant::now());
            self.task = Some(tokio::spawn(read(self.workspace.clone())));
        }
        false
    }
}

async fn read(workspace: PathBuf) -> Option<GitStatus> {
    let output = Command::new("git")
        .args(["status", "--porcelain=v2", "--branch"])
        .current_dir(workspace)
        // 不刷新索引，免得和用户同时执行的 git 命令抢锁。
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(TIMEOUT, output).await.ok()?.ok()?;
    if output.status.success() {
        Some(parse(&String::from_utf8_lossy(&output.stdout)))
    } else {
        Some(GitStatus::default())
    }
}

fn parse(output: &str) -> GitStatus {
    let mut status = GitStatus::default();
    let mut commit = "";
    for line in output.lines() {
        if let Some(id) = line.strip_prefix("# branch.oid ") {
            commit = id;
        } else if let Some(head) = line.strip_prefix("# branch.head ") {
            status.branch = Some(if head == "(detached)" {
                format!("{} (detached)", commit.get(..7).unwrap_or(commit))
            } else {
                head.to_owned()
            });
        } else if line.starts_with("? ") {
            status.untracked += 1;
        } else if let ["1" | "2" | "u", changes, ..] =
            line.split(' ').collect::<Vec<_>>().as_slice()
        {
            // 两个字母依次是暂存区和工作区的状态，`.` 表示没有改动。
            let mut changes = changes.chars();
            status.staged += usize::from(changes.next().is_some_and(|c| c != '.'));
            status.unstaged += usize::from(changes.next().is_some_and(|c| c != '.'));
        }
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_changes_and_names_the_branch() {
        let status = parse(
            "# branch.oid 1234567890abcdef\n# branch.head main\n# branch.upstream origin/main\n\
             1 M. N... 100644 100644 100644 a b src/a.rs\n\
             1 .M N... 100644 100644 100644 a b src/b.rs\n\
             1 MM N... 100644 100644 100644 a b src/c.rs\n\
             2 R. N... 100644 100644 100644 a b R100 new\told\n\
             u UU N... 1 2 3 4 a b c conflict\n\
             ? notes.md\n? dir/\n",
        );
        assert_eq!(
            status,
            GitStatus {
                branch: Some("main".into()),
                staged: 4,
                unstaged: 3,
                untracked: 2,
            }
        );
        let detached = parse("# branch.oid 1234567890abcdef\n# branch.head (detached)\n");
        assert_eq!(detached.branch.as_deref(), Some("1234567 (detached)"));
    }

    #[tokio::test]
    async fn outside_a_repository_there_is_no_branch() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            read(directory.path().to_owned()).await,
            Some(GitStatus::default())
        );
    }
}
