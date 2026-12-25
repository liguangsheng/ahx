//! 读长网页时另问模型：问哪一个，怎么问，出错了怎么办。

use crate::{
    SavedModel,
    config::Config,
    models::{self, Catalog, ConnectedModel},
};
use ahx_core::{
    CompletionRequest, Message, Model, ModelError, StopReason, ThinkingLevel, ToolContext,
    UserMessage, ask_aside, async_trait,
};
use ahx_web::{Helper, Question};
use std::{sync::Arc, time::Duration};

/// 没连上、限流、服务端出错时，隔这么久再问。真实记录里约五分之一的请求会这样。
const PAUSES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(8)];

pub(crate) struct Librarian {
    catalog: Arc<Catalog>,
    config: Arc<Config>,
    /// 设置里 `webModel` 指定的；没有时用会话正在用的模型。
    chosen: Option<usize>,
}

impl Librarian {
    pub(crate) fn new(catalog: Arc<Catalog>, config: Arc<Config>) -> Self {
        let chosen = config.web_model.as_deref();
        let chosen = chosen.and_then(|name| catalog.exact(name));
        Self {
            catalog,
            config,
            chosen,
        }
    }

    /// 设置里写的模型用不了时，说明原因。
    pub(crate) fn problem(&self) -> Option<String> {
        let name = self.config.web_model.as_deref()?;
        let Some(index) = self.chosen else {
            return Some(format!(
                "webModel：没有叫 {name} 的模型，读长网页时用会话的模型；写法同 /model，例如 provider/模型"
            ));
        };
        let error = self.catalog.connect(index).err()?;
        Some(format!("webModel：{name} 用不了：{error:#}"))
    }

    /// 指定的，没有时是正在用工具的那个。
    fn model(&self, context: &ToolContext) -> anyhow::Result<ConnectedModel> {
        let using = || {
            let using = &context.model;
            self.catalog.locate(&SavedModel {
                provider: using.provider.clone()?,
                id: using.model.clone()?,
                alias: None,
                api: using.api.clone(),
            })
        };
        match self.chosen.or_else(using) {
            Some(index) => Ok(self.catalog.connect(index)?.model),
            // 命令行给的模型不在目录里。
            None => models::connect(&self.config),
        }
    }
}

#[async_trait]
impl Helper for Librarian {
    async fn ask(&self, question: Question<'_>, context: &ToolContext) -> Result<String, String> {
        let model = self.model(context).map_err(|error| format!("{error:#}"))?;
        let messages = [Message::User(UserMessage {
            content: question.message,
        })];
        let mut pauses = PAUSES.into_iter();
        loop {
            let error = match ask(&model, question.system, &messages, context).await {
                Ok(answer) => return Ok(answer),
                Err(error) => error,
            };
            match pauses.next().filter(|_| error.retry_info().is_some()) {
                Some(pause) => tokio::time::sleep(pause).await,
                None => return Err(error.to_string()),
            }
        }
    }
}

async fn ask(
    model: &ConnectedModel,
    system: &str,
    messages: &[Message],
    context: &ToolContext,
) -> Result<String, ModelError> {
    let request = CompletionRequest {
        system_prompt: system,
        messages,
        tools: &[],
        temperature: None,
        // 有的网关不许关掉思考，所以开到最低，不是关掉。
        thinking_level: model.thinking_settings().clamp(ThinkingLevel::Low),
        max_output_tokens: None,
        session_id: None,
    };
    let reply = ask_aside(model, request, |used| context.count(used)).await?;
    if reply.stop_reason == StopReason::Error {
        let message = reply.error_message.unwrap_or_default();
        return Err(ModelError::Api(message));
    }
    Ok(reply.text())
}

#[cfg(test)]
mod tests;
