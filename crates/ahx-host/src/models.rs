//! 模型目录：settings 里的模型别名列成可切换的条目，并负责建立连接。

use crate::{
    config::{Config, Cost, Overrides, Settings},
    fuzzy,
};
use ahx_agent::ModelChoice;
use ahx_anthropic::{Anthropic, AnthropicConfig};
use ahx_core::{
    AssistantMessage, CompletionRequest, DEFAULT_CONTEXT_WINDOW, DeltaSink, Model, ModelError,
    TextSink, ThinkingLevel, ThinkingSettings, async_trait,
};
use ahx_google::{Google, GoogleConfig};
use ahx_openai::{OpenAiCompatible, OpenAiConfig, OpenAiResponses};
use anyhow::{Context, Result, bail};
use std::{cmp::Reverse, time::Duration};

pub struct Entry {
    /// /model 接受的名称；同名模型会带 provider 前缀。
    pub alias: String,
    model_ref: String,
    provider_scope: Option<String>,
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
    /// 在 settings 里的位置：所在的 provider 和别名。
    /// 不用模型 ID：同一个 ID 可以配成参数不同的几个别名。
    pub(crate) fn reference(&self) -> (Option<&str>, &str) {
        (self.provider_scope.as_deref(), &self.model_ref)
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
    fn select(self, model_ref: &str, provider: Option<&str>) -> Overrides {
        Overrides {
            provider: provider.map(str::to_owned),
            model: Some(model_ref.to_owned()),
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
    model: Box<dyn Model>,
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

/// 启动和切换共用同一条连接路径，两边行为一致；adapter 类型保持在宿主内部。
pub(crate) fn connect(config: &Config) -> Result<ConnectedModel> {
    config.ensure_supported_api()?;
    let model: Box<dyn Model> = match config.api.as_str() {
        "openai-completions" => Box::new(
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
        ),
        "openai-responses" => Box::new(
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
        ),
        "google-generative-ai" => Box::new(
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
        ),
        "anthropic-messages" => Box::new(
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
        ),
        _ => bail!("{} 协议未支持", config.api),
    };
    Ok(ConnectedModel {
        model,
        api: config.api.clone(),
        provider: config.provider.clone(),
        model_id: config.model.clone(),
        supports_images: config.supports_images,
    })
}

impl Catalog {
    pub(crate) fn new(settings: Settings, tuning: Tuning) -> Self {
        let mut candidates: Vec<(String, String, Option<String>)> = settings
            .models
            .keys()
            .map(|alias| (alias.clone(), alias.clone(), None))
            .collect();
        for (provider, provider_settings) in &settings.providers {
            candidates.extend(
                provider_settings
                    .models
                    .keys()
                    .map(|alias| (alias.clone(), alias.clone(), Some(provider.clone()))),
            );
        }
        let mut alias_counts = std::collections::BTreeMap::new();
        for (_, alias, _) in &candidates {
            *alias_counts.entry(alias.clone()).or_insert(0usize) += 1;
        }

        let mut entries: Vec<Entry> = candidates
            .into_iter()
            .map(|(model_ref, alias, provider_scope)| {
                let display_alias = if alias_counts[&alias] > 1 {
                    provider_scope
                        .as_deref()
                        .map(|provider| format!("{provider}/{alias}"))
                        .unwrap_or_else(|| alias.clone())
                } else {
                    alias
                };
                entry(&settings, tuning, &model_ref, display_alias, provider_scope)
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
        let default = settings
            .resolve(Overrides::default())
            .ok()
            .and_then(|config| {
                entries.iter().position(|entry| {
                    entry.provider == config.provider && entry.model == config.model
                })
            });
        Self {
            settings,
            tuning,
            entries,
            default,
        }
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

    pub fn position(&self, provider: &str, model: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.provider == provider && entry.model == model)
    }

    /// 一次请求的费用（美元）；模型没有配置 `cost` 时返回 None。
    pub fn price(&self, provider: &str, model: &str, usage: &ahx_core::Usage) -> Option<f64> {
        let entry = &self.entries[self.position(provider, model)?];
        entry.cost.as_ref().map(|cost| cost.of(usage))
    }

    /// 精确引用，同 Pi：别名、provider/模型 ID，或唯一的模型 ID；不区分大小写。
    pub fn exact(&self, term: &str) -> Option<usize> {
        let term = term.trim();
        let same = |text: &str| text.eq_ignore_ascii_case(term);
        self.unique(|entry| same(&entry.alias))
            .or_else(|| self.unique(|entry| same(&format!("{}/{}", entry.provider, entry.model))))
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
        let config = self.settings.resolve(
            self.tuning
                .select(&entry.model_ref, entry.provider_scope.as_deref()),
        )?;
        let model = connect(&config)?;
        // 与连接时同一套取值规则：配置了 api_key_env，却取不到 key。
        let missing_key = config
            .api_key_env
            .clone()
            .filter(|_| config.resolve_api_key().is_none());
        Ok(Switch {
            model,
            name: config.model_name,
            temperature: config.temperature,
            max_tool_rounds: config.max_tool_rounds,
            thinking: config.thinking,
            missing_key,
        })
    }

    fn unique(&self, matches: impl Fn(&Entry) -> bool) -> Option<usize> {
        let mut hits = (0..self.entries.len()).filter(|index| matches(&self.entries[*index]));
        let first = hits.next()?;
        hits.next().is_none().then_some(first)
    }
}

fn entry(
    settings: &Settings,
    tuning: Tuning,
    model_ref: &str,
    alias: String,
    provider_scope: Option<String>,
) -> Entry {
    match settings.resolve(tuning.select(model_ref, provider_scope.as_deref())) {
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
            model_ref: model_ref.to_owned(),
            provider_scope,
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
            model_ref: model_ref.to_owned(),
            provider_scope,
            name: alias.clone(),
            model: alias,
            provider: String::new(),
            provider_name: String::new(),
            api: String::new(),
            problem: Some(format!("{error:#}")),
            reads_images: false,
            context_window: DEFAULT_CONTEXT_WINDOW,
            cost: None,
            search: model_ref.to_owned(),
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
