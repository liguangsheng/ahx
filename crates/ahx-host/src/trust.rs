//! 项目信任：与 Pi 的 trust.json 同格式，最近的祖先目录决定生效。

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

/// 没有命令行参数和已保存决定时的策略，对应 Pi 的 defaultProjectTrust。
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DefaultTrust {
    #[default]
    Ask,
    Always,
    Never,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Trusted,
    Untrusted,
    Ask,
}

/// 判定顺序与 Pi 相同：命令行 > 已保存决定 > 默认策略。
pub(crate) fn decide(flag: Option<bool>, saved: Option<bool>, default: DefaultTrust) -> Decision {
    match flag.or(saved) {
        Some(true) => Decision::Trusted,
        Some(false) => Decision::Untrusted,
        None => match default {
            DefaultTrust::Ask => Decision::Ask,
            DefaultTrust::Always => Decision::Trusted,
            DefaultTrust::Never => Decision::Untrusted,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustChoice {
    TrustWorkspace,
    TrustParent,
    TrustOnce,
    RejectWorkspace,
    RejectOnce,
}

impl TrustChoice {
    pub(crate) fn trusted(self) -> bool {
        matches!(
            self,
            Self::TrustWorkspace | Self::TrustParent | Self::TrustOnce
        )
    }

    pub(crate) fn updates(self, dir: &Path) -> Vec<(PathBuf, Option<bool>)> {
        match self {
            Self::TrustWorkspace => vec![(dir.to_owned(), Some(true))],
            Self::TrustParent => dir.parent().map_or_else(Vec::new, |parent| {
                vec![(parent.to_owned(), Some(true)), (dir.to_owned(), None)]
            }),
            Self::TrustOnce | Self::RejectOnce => Vec::new(),
            Self::RejectWorkspace => vec![(dir.to_owned(), Some(false))],
        }
    }
}

/// 可用选择不含文案；界面负责将选择映射为显示文字。
pub(crate) fn choices(dir: &Path) -> Vec<TrustChoice> {
    let mut list = vec![TrustChoice::TrustWorkspace];
    if dir.parent().is_some() {
        list.push(TrustChoice::TrustParent);
    }
    list.extend([
        TrustChoice::TrustOnce,
        TrustChoice::RejectWorkspace,
        TrustChoice::RejectOnce,
    ]);
    list
}

pub(crate) struct TrustStore {
    path: PathBuf,
}

impl TrustStore {
    pub(crate) fn new(home: &Path) -> Self {
        Self {
            path: home.join("trust.json"),
        }
    }

    /// dir 须为规范路径。从 dir 向上找第一条布尔决定；非布尔值视为没有决定。
    pub(crate) fn nearest(&self, dir: &Path) -> Result<Option<bool>> {
        let entries = self.read()?;
        Ok(dir
            .ancestors()
            .find_map(|ancestor| entries.get(&key(ancestor))?.as_bool()))
    }

    /// 先写同目录临时文件再替换：中途失败不会留下半个 trust.json。权限为 0600。
    pub(crate) fn save(&self, updates: &[(PathBuf, Option<bool>)]) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut entries = self.read()?;
        for (path, decision) in updates {
            match decision {
                Some(value) => {
                    entries.insert(key(path), Value::Bool(*value));
                }
                None => {
                    entries.remove(&key(path));
                }
            }
        }
        let parent = self.path.parent().context("trust.json 没有上级目录")?;
        fs::create_dir_all(parent).with_context(|| format!("创建 {} 失败", parent.display()))?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, &entries)?;
        file.write_all(b"\n")?;
        file.persist(&self.path)
            .map_err(|error| error.error)
            .with_context(|| format!("写入 {} 失败", self.path.display()))?;
        Ok(())
    }

    fn read(&self) -> Result<Map<String, Value>> {
        match fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("解析 {} 失败", self.path.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Map::new()),
            Err(error) => Err(error).with_context(|| format!("读取 {} 失败", self.path.display())),
        }
    }
}

fn key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn flag_beats_saved_decision_which_beats_default() {
        assert_eq!(
            decide(Some(false), Some(true), DefaultTrust::Always),
            Decision::Untrusted
        );
        assert_eq!(
            decide(None, Some(true), DefaultTrust::Never),
            Decision::Trusted
        );
        assert_eq!(decide(None, None, DefaultTrust::Ask), Decision::Ask);
        assert_eq!(decide(None, None, DefaultTrust::Always), Decision::Trusted);
        assert_eq!(decide(None, None, DefaultTrust::Never), Decision::Untrusted);
    }

    #[test]
    fn nearest_ancestor_decision_applies_and_non_bool_is_skipped() {
        let home = tempdir().unwrap();
        let store = TrustStore::new(home.path());
        fs::write(
            home.path().join("trust.json"),
            r#"{"/work": true, "/work/repo/vendor": false, "/work/repo": null}"#,
        )
        .unwrap();
        assert_eq!(
            store.nearest(Path::new("/work/repo/src")).unwrap(),
            Some(true)
        );
        assert_eq!(
            store.nearest(Path::new("/work/repo/vendor/lib")).unwrap(),
            Some(false)
        );
        assert_eq!(store.nearest(Path::new("/other")).unwrap(), None);
    }

    #[test]
    fn trusting_parent_removes_child_entry_and_writes_private_file() {
        let home = tempdir().unwrap();
        let store = TrustStore::new(home.path());
        let child = Path::new("/work/repo");
        store.save(&[(child.to_owned(), Some(false))]).unwrap();
        let parent = choices(child).remove(1);
        assert_eq!(parent, TrustChoice::TrustParent);
        store.save(&parent.updates(child)).unwrap();

        assert_eq!(store.nearest(child).unwrap(), Some(true));
        let saved: Map<String, Value> =
            serde_json::from_str(&fs::read_to_string(home.path().join("trust.json")).unwrap())
                .unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved["/work"], Value::Bool(true));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(home.path().join("trust.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn session_only_choices_do_not_persist_and_root_has_no_parent_option() {
        let home = tempdir().unwrap();
        let store = TrustStore::new(home.path());
        for choice in [TrustChoice::TrustOnce, TrustChoice::RejectOnce] {
            store
                .save(&choice.updates(Path::new("/work/repo")))
                .unwrap();
        }
        assert!(!home.path().join("trust.json").exists());
        assert_eq!(choices(Path::new("/")).len(), 4);
    }

    #[test]
    fn malformed_trust_file_is_an_error() {
        let home = tempdir().unwrap();
        fs::write(home.path().join("trust.json"), "[1, 2]").unwrap();
        assert!(
            TrustStore::new(home.path())
                .nearest(Path::new("/x"))
                .is_err()
        );
    }
}
