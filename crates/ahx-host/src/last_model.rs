//! 上次切换到的模型，存在配置目录的 state.json。
//!
//! settings.json 只由用户编辑，ahx 自己要记的东西写在这里；文件坏了也只丢这一条记录。
//! 例如 `{"lastModel": {"provider": "gateway", "model": "coder"}}`。

use crate::{
    config::{Overrides, Settings},
    json_file,
    models::{self, Entry},
};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct State {
    last_model: Option<Reference>,
}

/// 模型在 settings 里的位置：所在的 provider 和别名。旧格式顶层 `models` 里的模型没有 provider。
#[derive(Deserialize, Serialize)]
pub(crate) struct Reference {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provider: Option<String>,
    pub(crate) model: String,
}

impl Reference {
    pub(crate) fn is(&self, entry: &Entry) -> bool {
        entry.reference() == (self.provider.as_deref(), self.model.as_str())
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(provider) = &self.provider {
            write!(f, "{provider}/")?;
        }
        f.write_str(&self.model)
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
        let (provider, model) = entry.reference();
        let last_model = Some(Reference {
            provider: provider.map(str::to_owned),
            model: model.to_owned(),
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

        if !settings.has_model(saved.provider.as_deref(), &saved.model) {
            bail!("{saved} 已不在配置里");
        }
        let config = settings.resolve(Overrides {
            provider: saved.provider.clone(),
            model: Some(saved.model.clone()),
            ..Overrides::default()
        })?;
        models::connect(&config)?;
        Ok(Some(saved))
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
            let matches: Vec<_> = entries.iter().filter(|entry| saved.is(entry)).collect();
            assert_eq!(matches.len(), 1, "{saved}");
            assert_eq!(matches[0].alias, entry.alias);
        }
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
