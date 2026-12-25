//! 模型目录：settings 里的模型别名列成可切换的条目，并负责建立连接。

use crate::{
    config::{Config, Cost, Overrides, Reference, Settings},
    fuzzy,
    session::SavedModel,
};
use ahx_agent::ModelChoice;
use ahx_anthropic::{Anthropic, AnthropicConfig};
use ahx_core::{
    Agent, AssistantMessage, ChosenModel, CompletionRequest, DEFAULT_CONTEXT_WINDOW, DeltaSink,
    Model, ModelError, TextSink, ThinkingLevel, ThinkingSettings, async_trait,
};
use ahx_google::{Google, GoogleConfig};
use ahx_openai::{OpenAiCompatible, OpenAiConfig, OpenAiResponses};
use ahx_search::{Domains, Found, Search};
use anyhow::{Context, Result, bail};
use std::{cmp::Reverse, sync::Arc, time::Duration};

pub struct Entry {
    /// /model 接受的名称；同名模型会带 provider 前缀。
    pub alias: String,
    /// 登记在 settings 的哪里。不用模型 ID 代替：同一个 ID 可以配成参数不同的几个别名。
    pub(crate) reference: Reference,
    pub name: String,
    pub model: String,
    pub provider: String,
    pub provider_name: String,
    pub api: String,
    /// 不能切换的原因：协议没有 adapter，或配置无法解析。
    pub problem: Option<String>,
    reads_images: bool,
    pub(crate) context_window: u64,
    cost: Option<Cost>,
    search: String,
}

impl Entry {
    /// 在会话里记下从这里起用的是它。
    pub fn record(&self, agent: &mut Agent) {
        agent.record_model_change(&self.provider, &self.model, self.recorded_alias());
    }

    /// 用户选了它，`switch` 是连好的：交给 [`AgentQueue::choose_model`]，换上时同样记一笔。
    ///
    /// [`AgentQueue::choose_model`]: ahx_core::AgentQueue::choose_model
    pub fn choose(&self, switch: Switch) -> ChosenModel {
        ChosenModel {
            model: Box::new(switch.model),
            temperature: switch.temperature,
            max_tool_rounds: switch.max_tool_rounds,
            provider: self.provider.clone(),
            model_id: self.model.clone(),
            alias: self.recorded_alias().map(str::to_owned),
        }
    }

    /// 别名和模型 ID 不同时才写，平常的记录同 Pi。
    fn recorded_alias(&self) -> Option<&str> {
        let alias = &self.reference.model;
        (*alias != self.model).then_some(alias.as_str())
    }
}

/// 启动参数里与端点无关的调优项，切换后继续覆盖 settings，优先级不变。
/// --provider、--base-url、--api-key 等端点参数不在其中：带到别的 provider 会把密钥发往错误的地址。
#[derive(Clone, Copy, Default)]
pub(crate) struct Tuning {
    pub(crate) max_tool_rounds: Option<usize>,
    pub(crate) timeout_seconds: Option<u64>,
    pub(crate) temperature: Option<f32>,
    pub(crate) thinking_level: ThinkingLevel,
}

impl Tuning {
    fn select(self, reference: &Reference) -> Overrides {
        Overrides {
            provider: reference.provider.clone(),
            model: Some(reference.model.clone()),
            max_tool_rounds: self.max_tool_rounds,
            timeout_seconds: self.timeout_seconds,
            temperature: self.temperature,
            thinking_level: Some(self.thinking_level),
            ..Overrides::default()
        }
    }
}

#[derive(Default)]
pub struct Catalog {
    settings: Settings,
    tuning: Tuning,
    entries: Vec<Entry>,
    default: Option<usize>,
}

/// 切换所需的全部内容：已连接的模型，以及按该模型解析出的运行参数。
pub struct Switch {
    pub model: ConnectedModel,
    pub name: String,
    pub temperature: Option<f32>,
    pub max_tool_rounds: Option<usize>,
    pub thinking: ThinkingSettings,
    /// 配置了 api_key_env 但环境变量不存在。
    pub missing_key: Option<String>,
}

pub struct ConnectedModel {
    model: Arc<dyn Model>,
    /// 接口自带搜索的，同一个模型；没有的为 None。
    search: Option<Arc<dyn Search>>,
    api: String,
    provider: String,
    model_id: String,
    supports_images: bool,
}

#[async_trait]
impl Model for ConnectedModel {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn api(&self) -> Option<&str> {
        Some(&self.api)
    }

    fn provider(&self) -> Option<&str> {
        Some(&self.provider)
    }

    fn model_id(&self) -> Option<&str> {
        Some(&self.model_id)
    }

    fn supports_images(&self) -> bool {
        self.supports_images
    }

    fn normalize_tool_call_id(&self, id: &str, source: &AssistantMessage) -> String {
        self.model.normalize_tool_call_id(id, source)
    }

    async fn complete(
        &self,
        request: CompletionRequest<'_>,
        on_text: &mut TextSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        self.model.complete(request, on_text).await
    }

    fn thinking_settings(&self) -> ThinkingSettings {
        self.model.thinking_settings()
    }

    fn context_window(&self) -> u64 {
        self.model.context_window()
    }

    fn max_output_tokens(&self) -> u64 {
        self.model.max_output_tokens()
    }

    async fn complete_with_deltas(
        &self,
        request: CompletionRequest<'_>,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<AssistantMessage, ModelError> {
        self.model.complete_with_deltas(request, on_delta).await
    }
}

impl ConnectedModel {
    /// 接口自带联网搜索。
    pub(crate) fn searches(&self) -> bool {
        self.search.is_some()
    }

    /// 见 [`Search::search`]；先用 [`searches`](Self::searches) 看有没有。
    pub(crate) async fn search(
        &self,
        request: CompletionRequest<'_>,
        domains: &Domains,
        on_delta: &mut DeltaSink<'_>,
    ) -> Result<Found, ModelError> {
        match &self.search {
            Some(search) => search.search(request, domains, on_delta).await,
            None => Err(ModelError::Request("this API has no web search".into())),
        }
    }
}

/// 启动和切换共用同一条连接路径，两边行为一致；adapter 类型保持在宿主内部。
pub(crate) fn connect(config: &Config) -> Result<ConnectedModel> {
    config.ensure_supported_api()?;
    let (model, search): (Arc<dyn Model>, Option<Arc<dyn Search>>) = match config.api.as_str() {
        "openai-completions" => {
            let model = Arc::new(
                OpenAiCompatible::new(OpenAiConfig {
                    base_url: config.base_url.clone(),
                    api_key: config.resolve_api_key(),
                    headers: config.headers.clone(),
                    model: config.model.clone(),
                    provider: Some(config.provider.clone()),
                    display_name: Some(config.model_name.clone()),
                    thinking: config.thinking.clone(),
                    context_window: config.context_window,
                    max_tokens: config.max_tokens,
                    idle_timeout: Duration::from_secs(config.timeout_seconds),
                    supports_developer_role: config.supports_developer_role,
                    stream: config.stream,
                })
                .with_context(|| {
                    format!(
                        "初始化模型 {} / {} 失败",
                        config.provider_name, config.model_name
                    )
                })?,
            );
            (model, None)
        }
        "openai-responses" => {
            let model = Arc::new(
                OpenAiResponses::new(OpenAiConfig {
                    base_url: config.base_url.clone(),
                    api_key: config.resolve_api_key(),
                    headers: config.headers.clone(),
                    model: config.model.clone(),
                    provider: Some(config.provider.clone()),
                    display_name: Some(config.model_name.clone()),
                    thinking: config.thinking.clone(),
                    context_window: config.context_window,
                    max_tokens: config.max_tokens,
                    idle_timeout: Duration::from_secs(config.timeout_seconds),
                    supports_developer_role: config.supports_developer_role,
                    stream: config.stream,
                })
                .with_context(|| {
                    format!(
                        "初始化模型 {} / {} 失败",
                        config.provider_name, config.model_name
                    )
                })?,
            );
            (Arc::clone(&model) as _, Some(model as _))
        }
        "google-generative-ai" => {
            let model = Arc::new(
                Google::new(GoogleConfig {
                    base_url: config.base_url.clone(),
                    api_key: config.resolve_api_key(),
                    headers: config.headers.clone(),
                    provider: config.provider.clone(),
                    model: config.model.clone(),
                    display_name: Some(config.model_name.clone()),
                    context_window: config.context_window,
                    max_tokens: config.max_tokens,
                    idle_timeout: Duration::from_secs(config.timeout_seconds),
                    thinking: config.thinking.clone(),
                    stream: config.stream,
                })
                .with_context(|| {
                    format!(
                        "初始化模型 {} / {} 失败",
                        config.provider_name, config.model_name
                    )
                })?,
            );
            (Arc::clone(&model) as _, Some(model as _))
        }
        "anthropic-messages" => {
            let model = Arc::new(
                Anthropic::new(AnthropicConfig {
                    base_url: config.base_url.clone(),
                    api_key: config.resolve_api_key(),
                    headers: config.headers.clone(),
                    provider: config.provider.clone(),
                    model: config.model.clone(),
                    display_name: Some(config.model_name.clone()),
                    context_window: config.context_window,
                    max_tokens: config.max_tokens,
                    idle_timeout: Duration::from_secs(config.timeout_seconds),
                    thinking: config.thinking.clone(),
                    stream: config.stream,
                })
                .with_context(|| {
                    format!(
                        "初始化模型 {} / {} 失败",
                        config.provider_name, config.model_name
                    )
                })?,
            );
            (Arc::clone(&model) as _, Some(model as _))
        }
        _ => bail!("{} 协议未支持", config.api),
    };
    Ok(ConnectedModel {
        model,
        search,
        api: config.api.clone(),
        provider: config.provider.clone(),
        model_id: config.model.clone(),
        supports_images: config.supports_images,
    })
}

impl Catalog {
    pub(crate) fn new(settings: Settings, tuning: Tuning) -> Self {
        let legacy = settings.models.keys().map(|alias| (None, alias));
        let nested = settings.providers.iter().flat_map(|(provider, settings)| {
            let aliases = settings.models.keys();
            aliases.map(move |alias| (Some(provider), alias))
        });
        let candidates: Vec<_> = legacy
            .chain(nested)
            .map(|(provider, alias)| Reference {
                provider: provider.cloned(),
                model: alias.clone(),
            })
            .collect();
        let mut alias_counts = std::collections::BTreeMap::new();
        for reference in &candidates {
            *alias_counts
                .entry(reference.model.clone())
                .or_insert(0usize) += 1;
        }

        let mut entries: Vec<Entry> = candidates
            .into_iter()
            .map(|reference| {
                let alias = if alias_counts[&reference.model] > 1 {
                    reference.to_string()
                } else {
                    reference.model.clone()
                };
                entry(&settings, tuning, alias, reference)
            })
            .collect();
        // 可用的在前；其余与 Pi 一样按 provider 分组，组内按别名排序。
        // 例如 anthropic/gemini 的模型尚不能运行，不应挤在可用模型前面。
        entries.sort_by(|a, b| {
            (a.problem.is_some(), &a.provider, &a.alias).cmp(&(
                b.problem.is_some(),
                &b.provider,
                &b.alias,
            ))
        });
        let default = settings.resolve(Overrides::default());
        let mut catalog = Self {
            settings,
            tuning,
            entries,
            default: None,
        };
        catalog.default = default.ok().and_then(|config| catalog.of(&config));
        catalog
    }

    /// 这份配置用的是目录里的哪一个；没有登记过的模型返回 None。
    pub(crate) fn of(&self, config: &Config) -> Option<usize> {
        let reference = config.reference.as_ref()?;
        self.entries
            .iter()
            .position(|entry| entry.reference == *reference && entry.provider == config.provider)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// 能用的模型，写法同 [`exact`](Self::exact) 认的别名。
    pub(crate) fn choices(&self) -> Vec<ModelChoice> {
        let usable = self.entries.iter().filter(|entry| entry.problem.is_none());
        let choice = |entry: &Entry| ModelChoice {
            name: entry.alias.clone(),
            reads_images: entry.reads_images,
        };
        usable.map(choice).collect()
    }

    pub fn is_default(&self, index: usize) -> bool {
        self.default == Some(index)
    }

    /// 会话里记着的模型现在是哪一个。
    ///
    /// 原来的 provider 里没有它了，例如 provider 改过名、并进了别的，就在其余的里找同一个 ID。
    /// 同一个 ID 可以有几种配法，例如 `sol` 走 Responses，`sol-chat` 走 Chat Completions：
    /// 先认记下的别名，再看当时的协议。
    pub fn locate(&self, saved: &SavedModel) -> Option<usize> {
        let fits = |index: &usize| {
            let entry = &self.entries[*index];
            (
                saved.alias.as_ref() == Some(&entry.reference.model),
                saved.api.as_ref() == Some(&entry.api),
                entry.reference.model == entry.model,
                Reverse(*index),
            )
        };
        self.same_model(&saved.provider, &saved.id)
            .into_iter()
            .max_by_key(fits)
    }

    /// [`locate`](Self::locate) 在别的 provider 里找到时，要告诉用户的话。
    pub fn moved(&self, saved: &SavedModel, index: usize) -> Option<String> {
        let entry = &self.entries[index];
        (entry.provider != saved.provider).then(|| {
            let (provider, label) = (&entry.provider, self.label(index));
            format!("会话使用的模型 {saved} 不在配置里，改用 {provider}/{label}")
        })
    }

    /// 登记成这个 ID 的模型：先看这个 provider 里的，没有再看其余能用的。
    fn same_model(&self, provider: &str, id: &str) -> Vec<usize> {
        let (own, others): (Vec<_>, Vec<_>) = (0..self.entries.len())
            .filter(|&index| self.entries[index].model == id)
            .partition(|&index| self.entries[index].provider == provider);
        if own.is_empty() {
            let usable = |index: &usize| self.entries[*index].problem.is_none();
            others.into_iter().filter(usable).collect()
        } else {
            own
        }
    }

    /// 一次请求的费用（美元）；模型没有配置 `cost` 时返回 None。
    pub fn price(&self, provider: &str, model: &str, usage: &ahx_core::Usage) -> Option<f64> {
        let mut known = self.same_model(provider, model).into_iter();
        let cost = known.find_map(|index| self.entries[index].cost.as_ref())?;
        Some(cost.of(usage))
    }

    /// 列表里用来称呼它的名字：模型 ID；同一个 provider 里 ID 重复时用别名。
    pub fn label(&self, index: usize) -> &str {
        let entry = &self.entries[index];
        let repeated = self.entries.iter().enumerate().any(|(other, same)| {
            other != index && same.provider == entry.provider && same.model == entry.model
        });
        if repeated {
            &entry.reference.model
        } else {
            &entry.model
        }
    }

    /// 精确引用，同 Pi：别名、provider/模型 ID，或唯一的模型 ID；不区分大小写。
    /// ID 在 provider 里重复时写 provider/别名。
    pub fn exact(&self, term: &str) -> Option<usize> {
        let term = term.trim();
        let same = |text: &str| text.eq_ignore_ascii_case(term);
        let within = |entry: &Entry, name: &str| same(&format!("{}/{name}", entry.provider));
        self.unique(|entry| same(&entry.alias))
            .or_else(|| self.unique(|entry| within(entry, &entry.reference.model)))
            .or_else(|| self.unique(|entry| within(entry, &entry.model)))
            .or_else(|| self.unique(|entry| same(&entry.model)))
    }

    /// Ctrl-P / Shift-Ctrl-P 的目标，同 Pi：只在可用模型里按目录顺序循环。
    /// 当前模型不在其中时，下一个取第一个、上一个取最后一个；只有当前这一个时返回 None。
    pub fn cycle(&self, current: Option<usize>, forward: bool) -> Option<usize> {
        let usable: Vec<usize> = (0..self.entries.len())
            .filter(|&index| self.entries[index].problem.is_none())
            .collect();
        let Some(at) =
            current.and_then(|current| usable.iter().position(|&index| index == current))
        else {
            return if forward {
                usable.first()
            } else {
                usable.last()
            }
            .copied();
        };
        let len = usable.len();
        let next = (if forward { at + 1 } else { at + len - 1 }) % len;
        (len > 1).then(|| usable[next])
    }

    /// 空查询：当前模型、默认模型在前，其余保持目录顺序。
    /// 否则按空格或 / 拆词，每个词都要模糊命中；按分数排序，同分保持目录顺序。
    pub fn filter(&self, query: &str, current: Option<usize>) -> Vec<usize> {
        let query = query.replace('/', " ");
        let query = query.trim();
        if query.is_empty() {
            let lead: Vec<usize> = current
                .into_iter()
                .chain(self.default.filter(|index| Some(*index) != current))
                .collect();
            let rest = (0..self.entries.len()).filter(|index| !lead.contains(index));
            return lead.iter().copied().chain(rest).collect();
        }
        let mut scored = fuzzy::scores(
            query,
            self.entries.iter().map(|entry| entry.search.as_str()),
        );
        // 没有 adapter 的模型保留在列表底部，选中时不会发起切换。
        scored.sort_by_key(|&(index, score)| {
            (
                !matches!(
                    self.entries[index].api.as_str(),
                    "openai-completions"
                        | "openai-responses"
                        | "anthropic-messages"
                        | "google-generative-ai"
                ),
                Reverse(score),
            )
        });
        let mut order: Vec<usize> = scored.into_iter().map(|(index, _)| index).collect();
        // 输入 "default" 的前缀时默认模型置顶，同 Pi。
        if let Some(default) = self.default
            && "default".starts_with(&query.to_lowercase())
        {
            order.retain(|&index| index != default);
            order.insert(0, default);
        }
        order
    }

    /// 端点只取 settings 里该模型的配置；调优项仍按 CLI > 环境变量 > settings。
    pub fn connect(&self, index: usize) -> Result<Switch> {
        let entry = &self.entries[index];
        if let Some(problem) = &entry.problem {
            bail!("{problem}");
        }
        let config = self.config(index)?;
        let model = connect(&config)?;
        let missing_key = config.missing_key();
        Ok(Switch {
            model,
            name: config.model_name,
            temperature: config.temperature,
            max_tool_rounds: config.max_tool_rounds,
            thinking: config.thinking,
            missing_key,
        })
    }

    fn config(&self, index: usize) -> Result<Config> {
        let reference = &self.entries[index].reference;
        self.settings.resolve(self.tuning.select(reference))
    }

    /// 没有指明模型时用的：`provider` 里第一个能用的，没有指明 provider 时不限。
    /// 取不到密钥的往后放。
    pub(crate) fn first_usable(&self, provider: Option<&str>) -> Option<usize> {
        let usable: Vec<usize> = (0..self.entries.len())
            .filter(|&index| {
                let entry = &self.entries[index];
                entry.problem.is_none() && provider.is_none_or(|name| entry.provider == name)
            })
            .collect();
        let ready = usable.iter().copied().find(|&index| {
            let config = self.config(index);
            config.is_ok_and(|config| config.missing_key().is_none())
        });
        ready.or(usable.first().copied())
    }

    fn unique(&self, matches: impl Fn(&Entry) -> bool) -> Option<usize> {
        let mut hits = (0..self.entries.len()).filter(|index| matches(&self.entries[*index]));
        let first = hits.next()?;
        hits.next().is_none().then_some(first)
    }
}

fn entry(settings: &Settings, tuning: Tuning, alias: String, reference: Reference) -> Entry {
    match settings.resolve(tuning.select(&reference)) {
        Ok(config) => Entry {
            problem: config
                .ensure_supported_api()
                .err()
                .map(|error| format!("{error:#}")),
            search: format!(
                "{}/{} {} {alias}",
                config.provider, config.model, config.model_name
            ),
            alias,
            reference,
            name: config.model_name,
            model: config.model,
            provider: config.provider,
            provider_name: config.provider_name,
            api: config.api,
            reads_images: config.supports_images,
            context_window: config.context_window,
            cost: config.cost,
        },
        Err(error) => Entry {
            alias: alias.clone(),
            search: reference.model.clone(),
            reference,
            name: alias.clone(),
            model: alias,
            provider: String::new(),
            provider_name: String::new(),
            api: String::new(),
            problem: Some(format!("{error:#}")),
            reads_images: false,
            context_window: DEFAULT_CONTEXT_WINDOW,
            cost: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{catalog, settings};

    fn aliases(catalog: &Catalog, order: &[usize]) -> Vec<String> {
        order
            .iter()
            .map(|&index| catalog.entries()[index].alias.clone())
            .collect()
    }

    #[test]
    fn entries_are_grouped_by_provider_and_supported_adapters_are_runnable() {
        let catalog = catalog();
        let all: Vec<usize> = (0..catalog.entries().len()).collect();
        assert_eq!(aliases(&catalog, &all), ["flash", "glm", "opus"]);
        assert!(catalog.entries()[0].problem.is_none());
        let opus = &catalog.entries()[2];
        assert!(opus.problem.is_none());
        assert_eq!(opus.api, "anthropic-messages");
    }

    #[test]
    fn exact_reference_is_alias_provider_id_or_unique_model_id() {
        let catalog = catalog();
        let alias = |index: Option<usize>| index.map(|i| catalog.entries()[i].alias.as_str());
        assert_eq!(alias(catalog.exact("GLM")), Some("glm"));
        assert_eq!(alias(catalog.exact("compat/glm-5.3-flash")), Some("flash"));
        assert_eq!(alias(catalog.exact(" claude-opus-5-5 ")), Some("opus"));
        assert_eq!(catalog.exact("gl"), None);
    }

    #[test]
    fn empty_query_lists_current_then_default_then_the_rest() {
        let catalog = catalog();
        assert_eq!(
            aliases(&catalog, &catalog.filter("", Some(2))),
            ["opus", "glm", "flash"]
        );
        assert_eq!(
            aliases(&catalog, &catalog.filter(" ", None)),
            ["glm", "flash", "opus"]
        );
    }

    #[test]
    fn every_token_must_match_and_slash_splits_tokens() {
        let catalog = catalog();
        assert_eq!(
            aliases(&catalog, &catalog.filter("glm flash", None)),
            ["flash"]
        );
        assert_eq!(
            aliases(&catalog, &catalog.filter("compat/54", None)),
            ["glm"]
        );
        assert_eq!(aliases(&catalog, &catalog.filter("OPUS", None)), ["opus"]);
        assert_eq!(aliases(&catalog, &catalog.filter("glm", None)).len(), 2);
        assert!(catalog.filter("zzz", None).is_empty());
    }

    #[test]
    fn model_filter_keeps_supported_models_and_default_prefix_lifts_the_default() {
        let catalog = catalog();
        let all = catalog.filter("5", None);
        assert_eq!(all.len(), 3);
        assert!(
            all.iter()
                .all(|index| catalog.entries()[*index].problem.is_none())
        );
        assert_eq!(aliases(&catalog, &catalog.filter("DE", None))[0], "glm");
        assert!(catalog.is_default(1) && !catalog.is_default(0));
    }

    #[test]
    fn host_selects_openai_and_anthropic_adapters() {
        let catalog = catalog();
        let flash = catalog.connect(0).unwrap();
        assert_eq!(flash.name, "GLM 5.3 Flash");
        assert_eq!(flash.model.api(), Some("openai-completions"));
        assert_eq!(flash.model.provider(), Some("compat"));
        assert_eq!(flash.model.model_id(), Some("glm-5.3-flash"));
        assert_eq!(flash.temperature, Some(0.3));
        assert_eq!(
            flash.missing_key.as_deref(),
            Some("AHX_TEST_KEY_THAT_IS_NEVER_SET")
        );
        let opus = catalog.connect(2).unwrap();
        assert_eq!(opus.model.api(), Some("anthropic-messages"));
        assert_eq!(opus.model.provider(), Some("messages"));
        assert_eq!(opus.model.model_id(), Some("claude-opus-5-5"));
        assert!(Catalog::default().entries().is_empty());
    }

    #[test]
    fn host_selects_openai_responses_adapter() {
        let catalog = Catalog::new(
            serde_json::from_str(
                r#"{
    "defaultModel": "responses",
    "providers": {
        "openai": {
            "api": "openai-responses",
            "baseUrl": "http://127.0.0.1:1/v1"
        }
    },
    "models": {
        "responses": {
            "provider": "openai",
            "model": "gpt-fixture",
            "reasoning": true
        }
    }
}"#,
            )
            .unwrap(),
            Tuning::default(),
        );
        let entry = &catalog.entries()[0];
        assert!(entry.problem.is_none());
        let connected = catalog.connect(0).unwrap().model;
        assert_eq!(connected.api(), Some("openai-responses"));
        assert_eq!(connected.provider(), Some("openai"));
        assert_eq!(connected.model_id(), Some("gpt-fixture"));
        assert!(connected.thinking_settings().reasoning);
    }

    #[test]
    fn host_selects_google_generative_ai_adapter() {
        let catalog = Catalog::new(
            serde_json::from_str(
                r#"{
    "defaultModel": "gemini",
    "providers": {
        "google": {
            "api": "google-generative-ai"
        }
    },
    "models": {
        "gemini": {
            "provider": "google",
            "model": "gemini-3-flash-preview",
            "reasoning": true
        }
    }
}"#,
            )
            .unwrap(),
            Tuning::default(),
        );
        let entry = &catalog.entries()[0];
        assert!(entry.problem.is_none());
        let connected = catalog.connect(0).unwrap().model;
        assert_eq!(connected.api(), Some("google-generative-ai"));
        assert_eq!(connected.provider(), Some("google"));
        assert_eq!(connected.model_id(), Some("gemini-3-flash-preview"));
        assert!(connected.thinking_settings().reasoning);
        assert_eq!(
            connected
                .thinking_settings()
                .level_map
                .get(&ThinkingLevel::Off),
            Some(&None)
        );
        assert_eq!(
            connected
                .thinking_settings()
                .level_map
                .get(&ThinkingLevel::Minimal)
                .and_then(Option::as_deref),
            Some("minimal")
        );
    }

    #[test]
    fn nested_models_appear_in_the_catalog_and_duplicate_aliases_are_qualified() {
        let catalog = Catalog::new(
            serde_json::from_str(
                r#"{
    "defaultProvider": "first",
    "defaultModel": "coder",
    "providers": {
        "first": {
            "api": "openai-completions",
            "baseUrl": "http://first/v1",
            "models": {
                "coder": {"model": "first-coder"},
                "reasoner": {"model": "first-reasoner"}
            }
        },
        "second": {
            "api": "openai-completions",
            "baseUrl": "http://second/v1",
            "models": {
                "coder": {"model": "second-coder"}
            }
        }
    }
}"#,
            )
            .unwrap(),
            Tuning::default(),
        );
        let aliases: Vec<_> = catalog
            .entries()
            .iter()
            .map(|entry| entry.alias.as_str())
            .collect();
        assert_eq!(aliases, ["first/coder", "reasoner", "second/coder"]);
        assert!(catalog.is_default(0));
        assert_eq!(catalog.exact("first/coder"), Some(0));
        assert_eq!(catalog.exact("second/coder"), Some(2));

        let selected = catalog.connect(2).unwrap();
        assert_eq!(selected.model.provider(), Some("second"));
        assert_eq!(selected.model.model_id(), Some("second-coder"));
    }

    /// `sol` 和 `sol-chat` 是同一个模型 ID，走不同的协议；`sol-slow` 又和 `sol` 同协议。
    fn repeated() -> Catalog {
        let settings = r#"{
            "defaultModel": "gateway/sol-chat",
            "providers": {
                "gateway": {
                    "baseUrl": "http://gateway.invalid/v1",
                    "models": {
                        "gpt": {"model": "gpt", "api": "openai-responses"},
                        "sol-chat": {"model": "gpt", "cost": {"input": 2}},
                        "sol-slow": {"model": "gpt", "api": "openai-responses", "stream": false}
                    }
                },
                "spare": {
                    "baseUrl": "http://spare.invalid/v1",
                    "models": {
                        "gpt": {"model": "gpt", "api": "google-generative-ai"},
                        "opus": {"model": "claude", "api": "anthropic-messages"},
                        "broken": {"model": "gemini", "api": "unknown-api"}
                    }
                }
            }
        }"#;
        Catalog::new(serde_json::from_str(settings).unwrap(), Tuning::default())
    }

    fn saved(provider: &str, id: &str) -> SavedModel {
        SavedModel {
            provider: provider.into(),
            id: id.into(),
            ..SavedModel::default()
        }
    }

    #[test]
    fn models_sharing_an_id_are_named_by_alias() {
        let catalog = repeated();
        let position = |label: &str| {
            let entries = catalog.entries().iter();
            let found = entries.map(|entry| entry.reference.to_string());
            found.enumerate().find(|(_, name)| name == label).unwrap().0
        };
        for (reference, label) in [
            ("gateway/gpt", "gpt"),
            ("gateway/sol-chat", "sol-chat"),
            ("gateway/sol-slow", "sol-slow"),
            ("spare/gpt", "gpt"),
            ("spare/opus", "claude"),
        ] {
            let index = position(reference);
            assert_eq!(catalog.label(index), label);
            let spelled = format!("{}/{label}", catalog.entries()[index].provider);
            assert_eq!(catalog.exact(&spelled), Some(index), "{spelled}");
        }
        assert_eq!(catalog.exact("spare/opus"), Some(position("spare/opus")));
        assert_eq!(catalog.exact("gpt"), None, "两个 provider 都有");
        assert!(catalog.is_default(position("gateway/sol-chat")));
    }

    #[test]
    fn a_saved_model_is_found_by_alias_then_protocol_then_id() {
        let catalog = repeated();
        let found = |saved: &SavedModel| {
            let index = catalog.locate(saved)?;
            Some(catalog.entries()[index].reference.to_string())
        };
        let gpt = saved("gateway", "gpt");
        let alias = |alias: &str| SavedModel {
            alias: Some(alias.into()),
            api: Some("openai-responses".into()),
            ..gpt.clone()
        };
        let api = |api: &str| SavedModel {
            api: Some(api.into()),
            ..gpt.clone()
        };
        for (saved, expected) in [
            (gpt.clone(), "gateway/gpt"),
            (alias("sol-slow"), "gateway/sol-slow"),
            (alias("sol-chat"), "gateway/sol-chat"),
            (alias("renamed"), "gateway/gpt"),
            (api("openai-completions"), "gateway/sol-chat"),
            (api("openai-responses"), "gateway/gpt"),
        ] {
            assert_eq!(found(&saved).as_deref(), Some(expected), "{saved:?}");
        }
    }

    /// 例如 `gateway-chat`、`gateway-claude` 并成了 `gateway`。
    #[test]
    fn a_saved_model_is_found_after_its_provider_is_renamed() {
        let catalog = repeated();
        let moved = |saved: &SavedModel| {
            let index = catalog.locate(saved)?;
            catalog.moved(saved, index)
        };
        let mut chat = saved("gateway-chat", "gpt");
        chat.api = Some("openai-completions".into());
        assert_eq!(
            moved(&chat).as_deref(),
            Some("会话使用的模型 gateway-chat/gpt 不在配置里，改用 gateway/sol-chat")
        );
        assert_eq!(
            moved(&saved("old", "claude")).as_deref(),
            Some("会话使用的模型 old/claude 不在配置里，改用 spare/claude")
        );
        assert_eq!(moved(&saved("spare", "gpt")), None, "原来的还在");
        // 不能用的不算找到；原来就在那里的照旧报出它的问题。
        assert_eq!(catalog.locate(&saved("old", "gemini")), None);
        assert!(catalog.locate(&saved("spare", "gemini")).is_some());
        assert_eq!(catalog.locate(&saved("old", "nosuch")), None);

        // 旧会话的费用照样算得出来；同一个 ID 只要有一个写了价格就行。
        let usage = ahx_core::Usage {
            input: 1_000_000,
            ..ahx_core::Usage::default()
        };
        assert_eq!(catalog.price("gateway-chat", "gpt", &usage), Some(2.0));
        assert_eq!(catalog.price("gateway", "gpt", &usage), Some(2.0));
        assert_eq!(catalog.price("spare", "gpt", &usage), None);
    }

    #[test]
    fn prices_a_request_when_the_model_has_costs() {
        let catalog = Catalog::new(
            serde_json::from_str(
                r#"{
    "providers": {
        "main": {
            "models": {
                "priced": {
                    "model": "priced-id",
                    "cost": {"input": 3, "output": 15, "cacheRead": 0.3, "cacheWrite": 3.75}
                },
                "tiered": {
                    "model": "tiered-id",
                    "cost": {
                        "input": 8, "output": 40, "cacheRead": 0.4, "cacheWrite": 10,
                        "tiers": [{"inputTokensAbove": 272000, "input": 16, "output": 60, "cacheRead": 0.8, "cacheWrite": 20}]
                    }
                },
                "free": {"model": "free-id"}
            }
        }
    }
}"#,
            )
            .unwrap(),
            Tuning::default(),
        );
        let usage = ahx_core::Usage {
            input: 1_000_000,
            output: 100_000,
            cache_read: 2_000_000,
            cache_write: 0,
            total_tokens: 3_100_000,
        };
        let price = catalog.price("main", "priced-id", &usage).unwrap();
        assert!((price - 5.1).abs() < 1e-9, "{price}");
        // 缓存命中的也算输入长度；刚好到门槛时还按原价。
        for (cache_read, expected) in [(262_000, 0.5848), (262_001, 0.9696)] {
            let usage = ahx_core::Usage {
                input: 10_000,
                output: 10_000,
                cache_read,
                cache_write: 0,
                total_tokens: 0,
            };
            let price = catalog.price("main", "tiered-id", &usage).unwrap();
            assert!((price - expected).abs() < 1e-4, "{cache_read}: {price}");
        }
        assert_eq!(catalog.price("main", "free-id", &usage), None);
        assert_eq!(catalog.price("main", "nosuch", &usage), None);
    }

    #[test]
    fn cycling_wraps_over_usable_models_only() {
        let catalog = catalog();
        // 目录：flash(0)、glm(1)、opus(2)，均可运行。
        assert_eq!(catalog.cycle(Some(0), true), Some(1));
        assert_eq!(catalog.cycle(Some(1), true), Some(2));
        assert_eq!(catalog.cycle(Some(0), false), Some(2));
        assert_eq!(catalog.cycle(None, true), Some(0));
        assert_eq!(catalog.cycle(None, false), Some(2));

        let single = Catalog::new(
            serde_json::from_str(
                r#"{
    "models": {
        "only": {
            "model": "only-id"
        }
    }
}"#,
            )
            .unwrap(),
            Tuning::default(),
        );
        assert_eq!(single.cycle(None, true), Some(0));
        assert_eq!(single.cycle(Some(0), true), None);
        assert_eq!(Catalog::default().cycle(None, false), None);
    }

    #[test]
    fn startup_tuning_still_beats_model_settings_after_switch() {
        let tuned = Catalog::new(
            settings(),
            Tuning {
                max_tool_rounds: Some(20),
                timeout_seconds: Some(900),
                temperature: Some(0.9),
                ..Tuning::default()
            },
        );
        let flash = tuned.connect(0).unwrap();
        assert_eq!(flash.temperature, Some(0.9));
        assert_eq!(flash.max_tool_rounds, Some(20));

        let glm = catalog().connect(1).unwrap();
        assert_eq!(glm.temperature, None);
        assert_eq!(glm.max_tool_rounds, None);
    }
}
