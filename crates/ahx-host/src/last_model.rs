//! 上次切换到的模型，存在配置目录的 state.json。
//!
//! settings.json 只由用户编辑，ahx 自己要记的东西写在这里；文件坏了也只丢这一条记录。
//! 例如 `{"lastModel": {"provider": "gateway", "model": "coder"}}`。

use crate::{
    config::{Overrides, Reference, Settings},
    json_file,
    models::{self, Catalog, Entry, Tuning},
    session::SavedModel,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    last_model: Option<Saved>,
}

#[derive(Deserialize, Serialize)]
struct Saved {
    #[serde(flatten)]
    reference: Reference,
    /// 模型 ID，和别名不同才写。
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

impl Saved {
    /// 原来的地方没有它了，例如 provider 改过名、并进了别的：按模型 ID 找现在的位置。
    fn moved(&self, settings: &Settings) -> Option<Reference> {
        let Reference { provider, model } = &self.reference;
        let catalog = Catalog::new(settings.clone(), Tuning::default());
        let index = catalog.locate(&SavedModel {
            provider: provider.clone().unwrap_or_default(),
            id: self.id.as_ref().unwrap_or(model).clone(),
            alias: Some(model.clone()),
            api: None,
        })?;
        Some(catalog.entries()[index].reference.clone())
    }
}

pub struct LastModel {
    path: PathBuf,
}

impl LastModel {
    pub fn new(home: &Path) -> Self {
        Self {
            path: home.join("state.json"),
        }
    }

    /// 用户切换模型后调用。
    pub fn save(&self, entry: &Entry) -> Result<()> {
        let last_model = Some(Saved {
            reference: entry.reference.clone(),
            id: (entry.model != entry.reference.model).then(|| entry.model.clone()),
        });
        json_file::write(&self.path, &State { last_model })
    }

    /// 没有记录时返回 None。读不出来、已从配置里删掉或连接不上都算错误：
    /// 在这里查清楚，不能用的记录就不会挡住启动。
    pub(crate) fn load(&self, settings: &Settings) -> Result<Option<Reference>> {
        let state: State = json_file::read(&self.path)?;
        let Some(saved) = state.last_model else {
            return Ok(None);
        };

        let reference = if settings.has_model(&saved.reference) {
            saved.reference
        } else {
            let moved = saved.moved(settings);
            moved.with_context(|| format!("{} 已不在配置里", saved.reference))?
        };
        let config = settings.resolve(Overrides {
            provider: reference.provider.clone(),
            model: Some(reference.model.clone()),
            ..Overrides::default()
        })?;
        models::connect(&config)?;
        Ok(Some(reference))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Catalog, Tuning};
    use std::fs;
    use tempfile::tempdir;

    /// 两个 provider 都有 `coder`；`coder` 和 `careful` 又是同一个模型 ID。
    const MODELS: &str = r#"{
        "providers": {
            "first": {
                "baseUrl": "http://first.invalid/v1",
                "models": {
                    "coder": {"model": "shared-id"},
                    "careful": {"model": "shared-id", "temperature": 0.1}
                }
            },
            "second": {
                "baseUrl": "http://second.invalid/v1",
                "models": {"coder": {"model": "shared-id"}}
            }
        },
        "models": {"legacy": {"provider": "first", "model": "legacy-id"}}
    }"#;

    fn settings(text: &str) -> Settings {
        serde_json::from_str(text).unwrap()
    }

    fn catalog() -> Catalog {
        Catalog::new(settings(MODELS), Tuning::default())
    }

    #[test]
    fn repeated_aliases_and_model_ids_are_told_apart() {
        let home = tempdir().unwrap();
        let last_model = LastModel::new(home.path());
        let catalog = catalog();
        let entries = catalog.entries();
        assert_eq!(entries.len(), 4);
        for entry in entries {
            last_model.save(entry).unwrap();
            let saved = last_model.load(&settings(MODELS)).unwrap().unwrap();
            let matches = entries.iter().filter(|entry| entry.reference == saved);
            let matches: Vec<_> = matches.collect();
            assert_eq!(matches.len(), 1, "{saved}");
            assert_eq!(matches[0].alias, entry.alias);
        }
    }

    #[test]
    fn a_model_is_found_by_id_after_its_provider_is_renamed() {
        const RENAMED: &str = r#"{
            "providers": {
                "merged": {
                    "baseUrl": "http://merged.invalid/v1",
                    "models": {
                        "alone": {"model": "other-id"},
                        "careful": {"model": "shared-id"},
                        "coder": {"model": "shared-id"},
                        "legacy-id": {}
                    }
                }
            }
        }"#;
        let home = tempdir().unwrap();
        let last_model = LastModel::new(home.path());
        let now = || {
            let found = last_model.load(&settings(RENAMED)).unwrap();
            found.unwrap().to_string()
        };
        let catalog = catalog();
        for (alias, expected) in [
            ("first/coder", "merged/coder"),
            ("careful", "merged/careful"),
            ("legacy", "merged/legacy-id"),
        ] {
            let index = catalog.exact(alias).unwrap();
            last_model.save(&catalog.entries()[index]).unwrap();
            assert_eq!(now(), expected);
        }

        // 早先没有记模型 ID，别名就是 ID 时也认得出来。
        let old = r#"{"lastModel": {"provider": "gone", "model": "other-id"}}"#;
        fs::write(home.path().join("state.json"), old).unwrap();
        assert_eq!(now(), "merged/alone");
    }

    #[test]
    fn a_broken_file_is_reported_and_replaced_by_the_next_switch() {
        let home = tempdir().unwrap();
        let last_model = LastModel::new(home.path());
        assert!(last_model.load(&settings(MODELS)).unwrap().is_none());

        fs::write(home.path().join("state.json"), "{").unwrap();
        let error = last_model.load(&settings(MODELS)).err().unwrap();
        assert!(format!("{error:#}").contains("state.json"), "{error:#}");

        last_model.save(&catalog().entries()[0]).unwrap();
        assert!(last_model.load(&settings(MODELS)).unwrap().is_some());
    }

    #[test]
    fn a_model_that_no_longer_works_is_reported_with_the_reason() {
        let home = tempdir().unwrap();
        let last_model = LastModel::new(home.path());
        let catalog = catalog();
        for (alias, now, reason) in [
            ("legacy", "{}", "legacy 已不在配置里"),
            (
                "second/coder",
                r#"{"providers": {"first": {"models": {"coder": {}}}}}"#,
                "second/coder 已不在配置里",
            ),
            (
                "legacy",
                r#"{"models": {"legacy": {"api": "unknown-api"}}}"#,
                "unknown-api 协议未支持",
            ),
            (
                "legacy",
                r#"{"models": {"legacy": {"baseUrl": "nonsense"}}}"#,
                "invalid API base URL",
            ),
        ] {
            let index = catalog.exact(alias).unwrap();
            last_model.save(&catalog.entries()[index]).unwrap();
            let error = last_model.load(&settings(now)).err().unwrap();
            assert!(format!("{error:#}").contains(reason), "{error:#}");
        }
    }
}
