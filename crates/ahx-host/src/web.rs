//! 联网工具要另问模型时：问哪一个，怎么问，出错了怎么办。

use crate::{
    SavedModel,
    config::Config,
    models::{self, Catalog, ConnectedModel},
};
use ahx_core::{
    AssistantMessage, CompletionRequest, DeltaSink, Message, Model, ModelError, StopReason,
    TextSink, ThinkingLevel, ToolContext, UserMessage, ask_aside, async_trait,
};
use ahx_search::{Domains, Hit};
use ahx_web::{Answer, Helper, Question};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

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
                "webModel：没有叫 {name} 的模型，联网时用会话的模型；写法同 /model，例如 provider/模型"
            ));
        };
        match self.catalog.connect(index) {
            Err(error) => Some(format!("webModel：{name} 用不了：{error:#}")),
            Ok(switch) => (!switch.model.searches()).then(|| {
                format!(
                    "webModel：{name} 的接口没有自带搜索，web_search 用不了；换成 Claude、GPT（Responses）或 Gemini 的模型"
                )
            }),
        }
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
    async fn ask(&self, question: Question<'_>, context: &ToolContext) -> Result<Answer, String> {
        let model = self.model(context).map_err(|error| format!("{error:#}"))?;
        if question.search.is_some() && !model.searches() {
            return Err(format!(
                "{} is used through {}, which has no web search of its own. Claude (anthropic-messages), GPT (openai-responses) and Gemini (google-generative-ai) have one. Ask the user to set \"webModel\" in settings.json to such a model",
                model.name(),
                model.api().unwrap_or("an unknown API"),
            ));
        }
        let messages = [Message::User(UserMessage {
            content: question.message,
        })];
        let mut pauses = PAUSES.into_iter();
        loop {
            let asked = ask(&model, question.system, &messages, question.search, context);
            let error = match asked.await {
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
    domains: Option<&Domains>,
    context: &ToolContext,
) -> Result<Answer, ModelError> {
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
    let count = |used| context.count(used);
    let (reply, hits) = match domains {
        None => (ask_aside(model, request, count).await?, Vec::new()),
        Some(domains) => {
            let searching = Searching {
                model,
                domains,
                hits: Mutex::default(),
            };
            let reply = ask_aside(&searching, request, count).await?;
            (reply, searching.hits.into_inner().expect("hits poisoned"))
        }
    };
    if reply.stop_reason == StopReason::Error {
        let message = reply.error_message.unwrap_or_default();
        return Err(ModelError::Api(message));
    }
    Ok(Answer {
        text: reply.text(),
        hits,
    })
}

/// 同一个模型，只是请求时带上自带的搜索；搜到的网页留在 `hits` 里。
/// 这样搜索和别的请求一样经 [`ask_aside`] 记账。
struct Searching<'a> {
    model: &'a ConnectedModel,
    domains: &'a Domains,
    hits: Mutex<Vec<Hit>>,
}

#[async_trait]
impl Model for Searching<'_> {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn api(&self) -> Option<&str> {
        self.model.api()
    }

    fn provider(&self) -> Option<&str> {
        self.model.provider()
    }

    fn model_id(&self) -> Option<&str> {
        self.model.model_id()
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        self.complete_with_deltas(request, &mut |_| {}).await
    }

    async fn complete_with_deltas(
        &self,
        request: CompletionRequest<'_>,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        let found = self.model.search(request, self.domains, on_delta).await?;
        *self.hits.lock().expect("hits poisoned") = found.hits;
        Ok(found.reply)
    }
}
