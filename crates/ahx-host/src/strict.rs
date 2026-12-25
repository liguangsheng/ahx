//! 严格约束对哪些模型生效。受约束的多读一份 `AGENTS.strict.md`（见 `prompt`），
//! 命令由插件 `ahx-strict` 把关。

use crate::{config::Config, tools::matches};
use std::path::Path;

pub(crate) const FILE: &str = "AGENTS.strict.md";

/// 不受约束的模型。
#[derive(Clone, Debug)]
pub(crate) struct Exempt(Vec<String>);

impl Exempt {
    /// 全局配置目录里有约定文件才算启用。
    pub(crate) fn load(config: &Config, home: &Path) -> Option<Self> {
        let written = config.agents_strict.clone().unwrap_or_default();
        home.join(FILE).is_file().then_some(Self(written.exempt))
    }

    /// 没有列出来的都受约束，认不出是哪个模型时也一样。
    pub(crate) fn binds(&self, model: Option<&str>) -> bool {
        let id = model.unwrap_or_default().to_lowercase();
        let mut exempt = self.0.iter().map(|pattern| pattern.to_lowercase());
        !exempt.any(|pattern| matches(&pattern, &id))
    }
}

/// 写了名单，却没有约定文件：说清楚没有启用。
pub(crate) fn problem(config: &Config, home: &Path) -> Option<String> {
    let path = home.join(FILE);
    let idle = config.agents_strict.is_some() && !path.is_file();
    idle.then(|| {
        let path = path.display();
        format!("agentsStrict：没有 {path}，严格约束没有启用；把约定写在这个文件里")
    })
}
