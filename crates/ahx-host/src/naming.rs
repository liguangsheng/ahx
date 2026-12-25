//! 起名要知道的别处的事：会话正在用哪个模型，哪些插件消息其实是用户说的。

use crate::{
    SavedModel,
    config::Config,
    models::{self, Catalog},
};
use ahx_core::{CustomMessage, Model};
use ahx_rename::{Rules, Surroundings, Using};
use std::sync::Arc;

pub(crate) struct Around {
    pub(crate) catalog: Arc<Catalog>,
    pub(crate) config: Arc<Config>,
}

impl Surroundings for Around {
    fn connect(&self, using: Option<&Using>) -> Result<Box<dyn Model>, String> {
        let index = using.and_then(|using| {
            self.catalog.locate(&SavedModel {
                provider: using.provider.clone(),
                id: using.id.clone(),
                alias: using.alias.clone(),
                api: using.api.clone(),
            })
        });
        let model = match index {
            Some(index) => self.catalog.connect(index).map(|switch| switch.model),
            // 命令行给的模型不在目录里。
            None => models::connect(&self.config),
        };
        match model {
            Ok(model) => Ok(Box::new(model)),
            Err(error) => Err(format!("{error:#}")),
        }
    }

    fn said_by_user<'a>(&self, message: &'a CustomMessage) -> Option<&'a str> {
        crate::said_by_user(message)
    }
}

/// 没有界面时不自动起。
pub(crate) fn rules(config: &Config, interactive: bool) -> Rules {
    let auto_name = &config.auto_name;
    Rules {
        auto: interactive && auto_name.enabled,
        language: auto_name.language.clone(),
        max_length: auto_name.max_length,
    }
}
