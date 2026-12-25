use crate::trust::DefaultTrust;
use ahx_core::{
    DEFAULT_CONTEXT_WINDOW, RetryConfig, ThinkingFormat, ThinkingLevel, ThinkingSettings,
};
use anyhow::{Context, Result, bail};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize, de};
use std::{
    collections::BTreeMap,
    env, fmt, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const DEFAULT_MODEL: &str = "gpt-4o-mini";
const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const DEFAULT_GOOGLE_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
const OPENAI_API: &str = "openai-completions";
const ANTHROPIC_API: &str = "anthropic-messages";
const OPENAI_RESPONSES_API: &str = "openai-responses";
const GOOGLE_API: &str = "google-generative-ai";

/// 全屏界面的设置，键名同 Pi。宿主只负责读取，由界面解释。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InterfaceSettings {
    /// 主题名，或 `浅色/深色` 一对；不写时用 system。
    pub theme: Option<String>,
    pub hide_thinking_block: bool,
    /// Ctrl-G 打开的编辑器命令；不写时取 $VISUAL、$EDITOR。
    pub external_editor: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Settings {
    pub(crate) default_provider: Option<String>,
    pub(crate) default_model: Option<String>,
    pub(crate) default_thinking_level: Option<String>,
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) base_url: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) api_key_env: Option<String>,
    #[serde(deserialize_with = "deserialize_headers")]
    pub(crate) headers: HeaderMap,
    pub(crate) providers: BTreeMap<String, ProviderSettings>,
    /// 兼容旧配置；新配置应把模型写在 providers.<name>.models 下。
    pub(crate) models: BTreeMap<String, ModelSettings>,
    pub(crate) workspace: Option<PathBuf>,
    pub(crate) max_tool_rounds: Option<usize>,
    pub(crate) timeout_seconds: Option<u64>,
    /// 旧键，只用来报错。系统提示词已移到 SYSTEM.md，忽略它会让旧配置惄悄失效。
    #[serde(alias = "systemPrompt")]
    pub(crate) system: Option<serde_json::Value>,
    /// 对应 Pi 的 defaultProjectTrust：ask、always 或 never。
    pub(crate) default_project_trust: Option<DefaultTrust>,
    pub(crate) temperature: Option<f32>,
    /// 对应 Pi 的 defaultTools：普通名字取代内置默认，+名字 / -名字 按顺序增删；空列表全部禁用。
    pub(crate) default_tools: Option<Vec<String>>,
    /// 对应 Pi 的 shellPath：覆盖 bash 可执行文件。
    pub(crate) shell_path: Option<PathBuf>,
    /// 对应 Pi 的 shellCommandPrefix：每条命令前先跑这段。
    pub(crate) shell_command_prefix: Option<String>,
    pub(crate) no_motion: Option<bool>,
    #[serde(flatten)]
    pub(crate) interface: InterfaceSettings,
    pub(crate) skills: Vec<PathBuf>,
    /// 打开持久记忆，放在配置目录的 `memory` 下面。
    pub(crate) memory: bool,
    pub(crate) auto_name: AutoName,
    /// 弱一些的模型的严格约束。
    pub(crate) agents_strict: Option<AgentsStrict>,
    /// 联网时由哪个模型来搜、来读长页，写法同 `/model`；没写时是会话正在用的。
    pub(crate) web_model: Option<String>,
    pub(crate) retry: RetrySettings,
    pub(crate) compaction: CompactionSettingsConfig,
}

/// 新会话自动起名，语言和长度 `/rename` 也照着。写错的键会报错，不然名字不合要求时看不出原因。
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AutoName {
    pub(crate) enabled: bool,
    /// 用什么语言起，原样写给模型看，例如 `English`、`中文`。
    pub(crate) language: String,
    /// 最多多少个字符，汉字、字母和空格都各算一个。
    pub(crate) max_length: usize,
}

/// 对哪些模型不加严格约束。写错的键会报错，不然该约束的没约束，或者反过来，都看不出原因。
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct AgentsStrict {
    /// 按模型 ID 匹配，不分大小写，`*` 代表任意字符，例如 `claude-opus-*`。
    pub(crate) exempt: Vec<String>,
}

impl Default for AutoName {
    fn default() -> Self {
        Self {
            enabled: true,
            language: "English".into(),
            max_length: 60,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct CompactionSettingsConfig {
    pub(crate) enabled: bool,
    pub(crate) reserve_tokens: u64,
    pub(crate) keep_recent_tokens: u64,
}

impl Default for CompactionSettingsConfig {
    fn default() -> Self {
        let settings = ahx_core::CompactionSettings::default();
        Self {
            enabled: settings.enabled,
            reserve_tokens: settings.reserve_tokens,
            keep_recent_tokens: settings.keep_recent_tokens,
        }
    }
}

impl From<CompactionSettingsConfig> for ahx_core::CompactionSettings {
    fn from(settings: CompactionSettingsConfig) -> Self {
        Self {
            enabled: settings.enabled,
            reserve_tokens: settings.reserve_tokens,
            keep_recent_tokens: settings.keep_recent_tokens,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RetryStrategySetting {
    All,
    None,
    Partial,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct RetrySettings {
    strategy: Option<RetryStrategySetting>,
    /// Legacy switch; replaced by `strategy`.
    enabled: Option<bool>,
    max_retries: Option<usize>,
    interval_seconds: Option<u64>,
    /// Legacy delay fields retained for existing settings files.
    base_delay_ms: Option<u64>,
    max_delay_ms: Option<u64>,
}

impl RetrySettings {
    fn resolve(&self) -> Result<RetryConfig> {
        let defaults = RetryConfig::default();
        let strategy = self
            .strategy
            .map(|strategy| match strategy {
                RetryStrategySetting::All => ahx_core::RetryStrategy::All,
                RetryStrategySetting::None => ahx_core::RetryStrategy::None,
                RetryStrategySetting::Partial => ahx_core::RetryStrategy::Partial,
            })
            .unwrap_or_else(|| match self.enabled {
                Some(false) => ahx_core::RetryStrategy::None,
                Some(true) | None => defaults.strategy,
            });
        let (base_delay_ms, exponential_backoff) = if let Some(seconds) = self.interval_seconds {
            let Some(milliseconds) = seconds.checked_mul(1_000) else {
                bail!("settings: retry.intervalSeconds 超出范围");
            };
            (milliseconds, false)
        } else {
            (self.base_delay_ms.unwrap_or(defaults.base_delay_ms), true)
        };
        let mut max_delay_ms = self.max_delay_ms.unwrap_or(defaults.max_delay_ms);
        if (self.max_delay_ms.is_some() || self.interval_seconds.is_none())
            && max_delay_ms != 0
            && base_delay_ms > max_delay_ms
        {
            bail!("settings: retry.baseDelayMs/intervalSeconds 不能超过 retry.maxDelayMs");
        }
        if self.interval_seconds.is_some() && self.max_delay_ms.is_none() {
            max_delay_ms = max_delay_ms.max(base_delay_ms);
        }
        Ok(RetryConfig {
            strategy,
            max_retries: self.max_retries.unwrap_or(defaults.max_retries),
            base_delay_ms,
            max_delay_ms,
            exponential_backoff,
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ProviderSettings {
    pub(crate) name: Option<String>,
    pub(crate) api: Option<String>,
    pub(crate) stream: Option<bool>,
    pub(crate) base_url: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) api_key_env: Option<String>,
    pub(crate) timeout_seconds: Option<u64>,
    #[serde(deserialize_with = "deserialize_headers")]
    pub(crate) headers: HeaderMap,
    pub(crate) compat: CompatSettings,
    pub(crate) models: BTreeMap<String, ModelSettings>,
}

/// 模型登记在 settings 的哪里：所在的 provider 和别名。旧格式顶层 `models` 里的模型没有 provider。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Reference {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provider: Option<String>,
    pub(crate) model: String,
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(provider) = &self.provider {
            write!(f, "{provider}/")?;
        }
        f.write_str(&self.model)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct CompatSettings {
    pub(crate) thinking_format: Option<String>,
    pub(crate) force_adaptive_thinking: Option<bool>,
    pub(crate) supports_developer_role: Option<bool>,
    pub(crate) supports_reasoning_effort: Option<bool>,
    pub(crate) requires_reasoning_content_on_assistant_messages: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum ThinkingMapValue {
    Value(String),
    Hidden(bool),
}

/// 模型价格，键名同 Pi。
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Cost {
    #[serde(flatten)]
    rates: Rates,
    tiers: Vec<Tier>,
}

/// 每百万 token 多少美元。
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
struct Rates {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
}

/// 输入超过这么多 token 时，整个请求按这一档计价。
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Tier {
    input_tokens_above: u64,
    #[serde(flatten)]
    rates: Rates,
}

impl Cost {
    /// 一次请求花了多少美元。
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn of(&self, usage: &ahx_core::Usage) -> f64 {
        let prompt = usage.input + usage.cache_read + usage.cache_write;
        let rates = self
            .tiers
            .iter()
            .filter(|tier| prompt > tier.input_tokens_above)
            .max_by_key(|tier| tier.input_tokens_above)
            .map_or(self.rates, |tier| tier.rates);
        let millions = |tokens: u64| tokens as f64 / 1_000_000.0;
        millions(usage.input) * rates.input
            + millions(usage.output) * rates.output
            + millions(usage.cache_read) * rates.cache_read
            + millions(usage.cache_write) * rates.cache_write
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct ModelSettings {
    pub(crate) name: Option<String>,
    pub(crate) api: Option<String>,
    pub(crate) stream: Option<bool>,
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) base_url: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) api_key_env: Option<String>,
    pub(crate) timeout_seconds: Option<u64>,
    pub(crate) max_tool_rounds: Option<usize>,
    pub(crate) temperature: Option<f32>,
    pub(crate) context_window: Option<u64>,
    pub(crate) max_tokens: Option<u64>,
    /// Accepted input modalities, for example ["text", "image"] (same convention as Pi models.json).
    pub(crate) input: Vec<String>,
    pub(crate) cost: Option<Cost>,
    pub(crate) reasoning: bool,
    pub(crate) thinking_level_map: Option<BTreeMap<String, ThinkingMapValue>>,
    #[serde(deserialize_with = "deserialize_headers")]
    pub(crate) headers: HeaderMap,
    pub(crate) compat: CompatSettings,
}

#[derive(Debug, Default)]
pub(crate) struct Overrides {
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) base_url: Option<String>,
    pub(crate) api_key: Option<String>,
    pub(crate) api_key_env: Option<String>,
    pub(crate) workspace: Option<PathBuf>,
    pub(crate) max_tool_rounds: Option<usize>,
    pub(crate) timeout_seconds: Option<u64>,
    pub(crate) temperature: Option<f32>,
    pub(crate) thinking_level: Option<ThinkingLevel>,
    pub(crate) no_motion: Option<bool>,
}

#[derive(Debug)]
pub(crate) struct Config {
    /// 用的是登记过的哪个模型；没有登记过、直接写模型 ID 时为 None。
    pub(crate) reference: Option<Reference>,
    pub(crate) provider: String,
    pub(crate) provider_name: String,
    pub(crate) api: String,
    pub(crate) stream: bool,
    pub(crate) model: String,
    pub(crate) model_name: String,
    pub(crate) base_url: String,
    pub(crate) api_key: Option<String>,
    pub(crate) api_key_env: Option<String>,
    pub(crate) headers: HeaderMap,
    pub(crate) workspace: PathBuf,
    pub(crate) max_tool_rounds: Option<usize>,
    pub(crate) timeout_seconds: u64,
    pub(crate) context_window: u64,
    pub(crate) max_tokens: u64,
    pub(crate) supports_images: bool,
    pub(crate) cost: Option<Cost>,
    pub(crate) project_trust: DefaultTrust,
    pub(crate) temperature: Option<f32>,
    pub(crate) thinking_level: ThinkingLevel,
    pub(crate) thinking: ThinkingSettings,
    pub(crate) supports_developer_role: Option<bool>,
    pub(crate) thinking_problem: Option<String>,
    pub(crate) default_tools: Option<Vec<String>>,
    pub(crate) shell_path: Option<PathBuf>,
    pub(crate) shell_command_prefix: Option<String>,
    pub(crate) no_motion: bool,
    pub(crate) interface: InterfaceSettings,
    pub(crate) skills: Vec<PathBuf>,
    pub(crate) memory: bool,
    pub(crate) auto_name: AutoName,
    pub(crate) agents_strict: Option<AgentsStrict>,
    pub(crate) web_model: Option<String>,
    pub(crate) retry: RetryConfig,
    pub(crate) compaction: ahx_core::CompactionSettings,
}

impl Settings {
    /// 全局配置目录：AHX_HOME，否则 ~/.ahx。settings、SYSTEM.md、trust.json、state.json 都在这里。
    pub(crate) fn home() -> Option<PathBuf> {
        env::var_os("AHX_HOME")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".ahx")))
    }

    pub(crate) fn load(path: &Path, required: bool) -> Result<Self> {
        reject_removed_write_env(env::var_os("AHX_ALLOW_WRITE"))?;
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound && !required => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("读取设置文件 {} 失败", path.display()));
            }
        };
        let value: serde_json::Value = serde_json::from_str(&contents)
            .with_context(|| format!("解析设置文件 {} 失败", path.display()))?;
        if value.get("allow_write").is_some() || value.get("allowWrite").is_some() {
            bail!(
                "settings: allowWrite 已移除；请使用 defaultTools: [\"+write\"]，或命令行 --tools read,write"
            );
        }
        if let Some(enabled) = value.get("autoName").and_then(|value| value.as_bool()) {
            bail!(
                "settings: autoName 改成了一组设置；请写成 \"autoName\": {{\"enabled\": {enabled}}}"
            );
        }
        serde_json::from_value(value)
            .with_context(|| format!("解析设置文件 {} 失败", path.display()))
    }

    /// 写了默认模型或 provider。
    pub(crate) fn has_default_model(&self) -> bool {
        self.names_model() || self.named_provider().is_some()
    }

    /// 写了默认模型，包括旧键 model。
    pub(crate) fn names_model(&self) -> bool {
        self.default_model.is_some() || self.model.is_some()
    }

    /// 写了默认 provider，包括旧键 provider。
    pub(crate) fn named_provider(&self) -> Option<&str> {
        self.provider
            .as_deref()
            .or(self.default_provider.as_deref())
    }

    pub(crate) fn has_model(&self, reference: &Reference) -> bool {
        let models = match &reference.provider {
            Some(provider) => self.providers.get(provider).map(|found| &found.models),
            None => Some(&self.models),
        };
        models.is_some_and(|models| models.contains_key(&reference.model))
    }

    pub(crate) fn resolve(&self, overrides: Overrides) -> Result<Config> {
        let model_ref = overrides
            .model
            .clone()
            .or_else(|| self.model.clone())
            .or_else(|| self.default_model.clone())
            .unwrap_or_else(|| DEFAULT_MODEL.into());
        let provider_hint = overrides.provider.as_deref().or(self.named_provider());
        let (reference, model_settings) = match self.find_model(&model_ref, provider_hint)? {
            Some((reference, settings)) => (Some(reference), settings.clone()),
            None => (None, ModelSettings::default()),
        };

        let provider = overrides
            .provider
            .clone()
            .or_else(|| reference.as_ref()?.provider.clone())
            .or_else(|| model_settings.provider.clone())
            .or_else(|| self.provider.clone())
            .or_else(|| self.default_provider.clone())
            .unwrap_or_else(|| "default".into());
        let provider_settings = self.providers.get(&provider).cloned().unwrap_or_default();
        let provider_name = provider_settings
            .name
            .clone()
            .unwrap_or_else(|| provider.clone());
        let provider_configured = provider == "default"
            || self.providers.contains_key(&provider)
            || model_settings.base_url.is_some()
            || self.base_url.is_some()
            || overrides.base_url.is_some();

        let model_fallback = match &reference {
            Some(reference) => &reference.model,
            None => model_ref
                .strip_prefix(&format!("{provider}/"))
                .unwrap_or(&model_ref),
        };
        let model = model_settings
            .model
            .clone()
            .unwrap_or_else(|| model_fallback.to_owned());
        let model_name = model_settings
            .name
            .clone()
            .unwrap_or_else(|| model_fallback.to_owned());
        let api = model_settings
            .api
            .clone()
            .or(provider_settings.api.clone())
            .unwrap_or_else(|| OPENAI_API.into());
        let stream = model_settings
            .stream
            .or(provider_settings.stream)
            .unwrap_or(true);
        let base_url = overrides
            .base_url
            .or(model_settings.base_url.clone())
            .or(provider_settings.base_url.clone())
            .or_else(|| self.base_url.clone())
            .unwrap_or_else(|| match api.as_str() {
                ANTHROPIC_API => DEFAULT_ANTHROPIC_BASE_URL.into(),
                GOOGLE_API => DEFAULT_GOOGLE_BASE_URL.into(),
                _ => DEFAULT_BASE_URL.into(),
            });
        let api_key_env = overrides
            .api_key_env
            .or(model_settings.api_key_env.clone())
            .or(provider_settings.api_key_env.clone())
            .or_else(|| self.api_key_env.clone());
        let api_key = overrides
            .api_key
            .or(model_settings.api_key.clone())
            .or(provider_settings.api_key.clone())
            .or_else(|| self.api_key.clone());
        let mut headers = self.headers.clone();
        headers.extend(provider_settings.headers.clone());
        headers.extend(model_settings.headers.clone());
        let workspace = overrides
            .workspace
            .or_else(|| self.workspace.clone())
            .unwrap_or_else(|| PathBuf::from("."));
        let max_tool_rounds = overrides
            .max_tool_rounds
            .or(model_settings.max_tool_rounds)
            .or(self.max_tool_rounds);
        let timeout_seconds = overrides
            .timeout_seconds
            .or(model_settings.timeout_seconds)
            .or(provider_settings.timeout_seconds)
            .or(self.timeout_seconds)
            // 空闲超时，不是总时限；默认同 Pi 的 httpIdleTimeoutMs（300000）。
            .unwrap_or(300);
        let temperature = overrides
            .temperature
            .or(model_settings.temperature)
            .or(self.temperature);
        let context_window = model_settings
            .context_window
            .unwrap_or(DEFAULT_CONTEXT_WINDOW);
        let max_tokens = model_settings.max_tokens.unwrap_or(16_384);
        let supports_images = model_settings
            .input
            .iter()
            .any(|modality| modality == "image");
        let configured_thinking_level = self
            .default_thinking_level
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|error| anyhow::anyhow!("settings: defaultThinkingLevel 无效：{error}"))?;
        let thinking_level = overrides
            .thinking_level
            .or(configured_thinking_level)
            .unwrap_or_default();
        let (thinking, thinking_problem) =
            resolve_thinking(&provider_settings, &model_settings, &api)?;
        let no_motion = overrides.no_motion.or(self.no_motion).unwrap_or(false);
        let retry = self.retry.resolve()?;

        if self.system.is_some() {
            bail!(
                "settings: system 已改为 SYSTEM.md；请把内容移到配置目录下的 SYSTEM.md（默认 ~/.ahx/SYSTEM.md），并删除该键"
            );
        }
        if model.trim().is_empty() {
            bail!("settings: model 不能为空");
        }
        if provider.trim().is_empty() {
            bail!("settings: provider 不能为空");
        }
        if !provider_configured {
            bail!("settings: provider '{provider}' 未定义；请在 providers.{provider} 中配置它");
        }
        if base_url.trim().is_empty() {
            bail!("settings: baseUrl 不能为空");
        }
        if timeout_seconds == 0 || timeout_seconds > 3600 {
            bail!("settings: timeoutSeconds 必须在 1..=3600 内");
        }
        if context_window == 0 {
            bail!("settings: model.contextWindow 必须大于 0");
        }

        if max_tokens == 0 {
            bail!("settings: model.maxTokens 必须大于 0");
        }
        if self.auto_name.language.trim().is_empty() {
            bail!("settings: autoName.language 不能为空，例如 \"English\"、\"中文\"");
        }
        if self.auto_name.max_length == 0 {
            bail!("settings: autoName.maxLength 必须大于 0；不要自动起名时写 \"enabled\": false");
        }

        Ok(Config {
            reference,
            provider,
            provider_name,
            api,
            stream,
            model,
            model_name,
            base_url,
            api_key,
            api_key_env,
            headers,
            workspace: expand_tilde(workspace),
            max_tool_rounds,
            timeout_seconds,
            context_window,
            max_tokens,
            supports_images,
            cost: model_settings.cost,
            project_trust: self.default_project_trust.unwrap_or_default(),
            temperature,
            thinking_level,
            thinking,
            supports_developer_role: model_settings
                .compat
                .supports_developer_role
                .or(provider_settings.compat.supports_developer_role),
            thinking_problem,
            default_tools: self.default_tools.clone(),
            shell_path: self
                .shell_path
                .as_ref()
                .map(|path| expand_tilde(path.clone())),
            shell_command_prefix: self.shell_command_prefix.clone(),
            no_motion,
            interface: self.interface.clone(),
            skills: self.skills.clone(),
            memory: self.memory,
            auto_name: self.auto_name.clone(),
            agents_strict: self.agents_strict.clone(),
            web_model: self.web_model.clone(),
            retry,
            compaction: self.compaction.clone().into(),
        })
    }

    /// `model_ref` 指的是登记过的哪个模型；没有登记过时返回 None，它就是模型 ID。
    fn find_model(
        &self,
        model_ref: &str,
        provider_hint: Option<&str>,
    ) -> Result<Option<(Reference, &ModelSettings)>> {
        let nested = |provider: &str, alias: &str| {
            let settings = self.providers.get(provider)?.models.get(alias)?;
            let provider = Some(provider.to_owned());
            let model = alias.to_owned();
            Some((Reference { provider, model }, settings))
        };

        // 顶层 models 是旧格式，保持其原有行为。
        if let Some(settings) = self.models.get(model_ref) {
            let model = model_ref.to_owned();
            let provider = None;
            return Ok(Some((Reference { provider, model }, settings)));
        }

        if let Some(found) = provider_hint.and_then(|provider| nested(provider, model_ref)) {
            return Ok(Some(found));
        }

        // provider/alias 是嵌套模型的明确引用。
        let qualified = |provider: &str| model_ref.strip_prefix(provider)?.strip_prefix('/');
        let mut providers = self.providers.keys();
        if let Some(found) = providers.find_map(|name| nested(name, qualified(name)?)) {
            return Ok(Some(found));
        }

        let mut matches = self
            .providers
            .keys()
            .filter_map(|provider| nested(provider, model_ref));
        if let Some(found) = matches.next() {
            if matches.next().is_some() {
                bail!(
                    "settings: 模型别名 '{model_ref}' 在多个 provider 中重复；请指定 defaultProvider 或使用 provider/{model_ref}"
                );
            }
            return Ok(Some(found));
        }

        // 指明了 provider 时也认模型 ID：协议可能写在模型上，找不到它就不知道该用哪一种。
        let by_id = |provider: &str, id: &str| {
            let mut models = self.providers.get(provider)?.models.iter();
            let (alias, _) = models.find(|(_, model)| model.model.as_deref() == Some(id))?;
            nested(provider, alias)
        };
        let hinted = provider_hint.and_then(|provider| by_id(provider, model_ref));
        let mut providers = self.providers.keys();
        Ok(hinted.or_else(|| providers.find_map(|name| by_id(name, qualified(name)?))))
    }
}

impl Config {
    // 登记与运行分开：清单可以完整对齐 Pi，但协议不匹配时不能把请求发到错误端点。
    pub(crate) fn ensure_supported_api(&self) -> Result<()> {
        if let Some(problem) = &self.thinking_problem {
            bail!("模型 {} 的 thinking 设置不可用：{problem}", self.model_name);
        }
        if !matches!(
            self.api.as_str(),
            OPENAI_API | ANTHROPIC_API | OPENAI_RESPONSES_API | GOOGLE_API
        ) {
            bail!("{} 协议未支持", self.api);
        }
        Ok(())
    }

    /// 配置了 `apiKeyEnv` 却取不到密钥时，那个环境变量的名字。
    pub(crate) fn missing_key(&self) -> Option<String> {
        let name = self.api_key_env.clone();
        name.filter(|_| self.resolve_api_key().is_none())
    }

    pub(crate) fn resolve_api_key(&self) -> Option<String> {
        self.resolve_api_key_with(|name| env::var(name).ok())
    }

    fn resolve_api_key_with(&self, lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
        self.api_key
            .clone()
            .or_else(|| self.api_key_env.as_deref().and_then(lookup))
    }
}

fn resolve_thinking(
    provider: &ProviderSettings,
    model: &ModelSettings,
    api: &str,
) -> Result<(ThinkingSettings, Option<String>)> {
    let format = model
        .compat
        .thinking_format
        .as_deref()
        .or(provider.compat.thinking_format.as_deref())
        .unwrap_or("openai");
    let (format, problem) = match format {
        "openai" => (ThinkingFormat::OpenAi, None),
        "zai" => (ThinkingFormat::Zai, None),
        other => (
            ThinkingFormat::OpenAi,
            Some(format!(
                "不支持 thinking_format '{other}'，仅支持 openai 和 zai"
            )),
        ),
    };
    let mut level_map = BTreeMap::new();
    if let Some(map) = &model.thinking_level_map {
        for (name, value) in map {
            let level: ThinkingLevel = name.parse().map_err(|error: String| {
                anyhow::anyhow!("settings: thinkingLevelMap 键无效：{error}")
            })?;
            let value = match value {
                ThinkingMapValue::Value(value) => Some(value.clone()),
                ThinkingMapValue::Hidden(false) => None,
                ThinkingMapValue::Hidden(true) => {
                    bail!("settings: thinkingLevelMap 的 false 表示隐藏档位；不接受 true")
                }
            };
            level_map.insert(level, value);
        }
    }
    let thinking = ThinkingSettings {
        reasoning: model.reasoning,
        level_map,
        adaptive: model
            .compat
            .force_adaptive_thinking
            .or(provider.compat.force_adaptive_thinking)
            .unwrap_or(false),
        format,
        supports_reasoning_effort: model
            .compat
            .supports_reasoning_effort
            .or(provider.compat.supports_reasoning_effort)
            .unwrap_or(true),
        requires_reasoning_content_on_assistant_messages: model
            .compat
            .requires_reasoning_content_on_assistant_messages
            .or(provider
                .compat
                .requires_reasoning_content_on_assistant_messages)
            .unwrap_or(false),
    };
    let problem = problem.or_else(|| {
        let claude = api == ANTHROPIC_API;
        claude.then(|| missing_budget(&thinking)).flatten()
    });
    Ok((thinking, problem))
}

/// 按 token 预算思考的 Claude 模型，映射值要写数字。写成 "max" 这样的名字发不出去，
/// 不提示的话，界面显示 max，实际和 high 一样。
fn missing_budget(thinking: &ThinkingSettings) -> Option<String> {
    if !thinking.reasoning || thinking.adaptive {
        return None;
    }
    thinking.level_map.iter().find_map(|(level, value)| {
        let value = value.as_deref()?;
        // off 不用预算；minimal 到 high 写自己的名字时用内置的预算。
        let usable = *level == ThinkingLevel::Off
            || value.parse::<u64>().is_ok()
            || (*level <= ThinkingLevel::High && value == level.as_str());
        (!usable).then(|| {
            format!(
                "thinkingLevelMap.{level} 是 \"{value}\"，按 token 预算思考时要写数字；模型按 effort 思考时（Claude 4.6 及以后），在 compat 里加 \"forceAdaptiveThinking\": true"
            )
        })
    })
}

fn reject_removed_write_env(value: Option<std::ffi::OsString>) -> Result<()> {
    if value.is_some() {
        bail!(
            "环境变量 AHX_ALLOW_WRITE 已移除；请在 settings.json 使用 defaultTools: [\"+write\"]，或用 --tools read,write"
        );
    }
    Ok(())
}

fn deserialize_headers<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<HeaderMap, D::Error> {
    let entries = BTreeMap::<String, String>::deserialize(deserializer)?;
    let mut headers = HeaderMap::new();
    for (name, value) in entries {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| de::Error::custom(format!("settings: 无效的 Header 名称 '{name}'")))?;
        let mut value = HeaderValue::from_str(&value)
            .map_err(|_| de::Error::custom(format!("settings: Header '{name}' 的值无效")))?;
        value.set_sensitive(true);
        if headers.insert(name.clone(), value).is_some() {
            return Err(de::Error::custom(format!(
                "settings: Header '{name}' 重复，名称不区分大小写"
            )));
        }
    }
    Ok(headers)
}

fn expand_tilde(path: PathBuf) -> PathBuf {
    let value = path.to_string_lossy();
    let Some(home) = dirs::home_dir() else {
        return path;
    };
    if value == "~" {
        return home;
    }
    if let Some(relative) = value.strip_prefix("~/") {
        return home.join(relative);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn compaction_settings_match_pi_defaults_and_nested_overrides() {
        let defaults = Settings::default().resolve(Overrides::default()).unwrap();
        assert_eq!(defaults.compaction, ahx_core::CompactionSettings::default());

        let settings: Settings = serde_json::from_str(
            r#"{
    "compaction": {
        "enabled": false,
        "reserveTokens": 123,
        "keepRecentTokens": 456
    }
}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(
            config.compaction,
            ahx_core::CompactionSettings {
                enabled: false,
                reserve_tokens: 123,
                keep_recent_tokens: 456,
            }
        );
    }

    #[test]
    fn auto_name_settings_have_defaults_and_say_what_is_wrong() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("settings.json");
        let resolve = |settings: &str| {
            fs::write(&path, settings).unwrap();
            let config = Settings::load(&path, true)?.resolve(Overrides::default())?;
            anyhow::Ok(config.auto_name)
        };
        let written = |enabled, language: &str, max_length| AutoName {
            enabled,
            language: language.into(),
            max_length,
        };
        for (settings, expected) in [
            ("{}", written(true, "English", 60)),
            (
                r#"{"autoName": {"language": "中文", "maxLength": 10}}"#,
                written(true, "中文", 10),
            ),
            (
                r#"{"autoName": {"enabled": false}}"#,
                written(false, "English", 60),
            ),
        ] {
            assert_eq!(resolve(settings).unwrap(), expected, "{settings}");
        }
        for (settings, reason) in [
            (
                r#"{"autoName": false}"#,
                r#"请写成 "autoName": {"enabled": false}"#,
            ),
            (r#"{"autoName": {"language": " "}}"#, "autoName.language"),
            (r#"{"autoName": {"maxLength": 0}}"#, "autoName.maxLength"),
            (r#"{"autoName": {"lang": "中文"}}"#, "unknown field `lang`"),
        ] {
            let error = format!("{:#}", resolve(settings).unwrap_err());
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn agents_strict_settings_say_what_is_wrong() {
        let written = |settings: &str| {
            let settings: Settings = serde_json::from_str(settings)?;
            anyhow::Ok(settings.resolve(Overrides::default())?.agents_strict)
        };
        assert_eq!(written("{}").unwrap(), None);
        let exempt = written(r#"{"agentsStrict": {"exempt": ["good-*"]}}"#).unwrap();
        assert_eq!(exempt.unwrap().exempt, ["good-*"]);
        for (settings, reason) in [
            (
                r#"{"agentsStrict": {"except": []}}"#,
                "unknown field `except`",
            ),
            (
                r#"{"agentsStrict": {"exempt": "good-*"}}"#,
                "expected a sequence",
            ),
        ] {
            let error = format!("{:#}", written(settings).unwrap_err());
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn summary_max_tokens_are_per_model_and_positive() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "models": {
        "compact": {
            "maxTokens": 2048
        }
    }
}"#,
        )
        .unwrap();
        let config = settings
            .resolve(Overrides {
                model: Some("compact".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(config.max_tokens, 2048);
        let defaults = Settings::default().resolve(Overrides::default()).unwrap();
        assert_eq!(defaults.max_tokens, 16_384);
        let invalid: Settings = serde_json::from_str(
            r#"{
    "models": {
        "invalid": {
            "maxTokens": 0
        }
    }
}"#,
        )
        .unwrap();
        assert!(
            invalid
                .resolve(Overrides {
                    model: Some("invalid".into()),
                    ..Overrides::default()
                })
                .unwrap_err()
                .to_string()
                .contains("maxTokens")
        );
    }

    #[test]
    fn home_is_the_ahx_directory() {
        assert!(Settings::home().unwrap().ends_with(".ahx"));
    }
    #[test]
    fn missing_default_file_is_optional() {
        let directory = tempdir().unwrap();
        let settings = Settings::load(&directory.path().join("settings.json"), false).unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(config.model, DEFAULT_MODEL);
        assert_eq!(config.max_tool_rounds, None);
        assert_eq!(config.context_window, DEFAULT_CONTEXT_WINDOW);
        assert!(config.headers.is_empty());
    }

    #[test]
    fn model_input_modalities_gate_image_support() {
        let settings: Settings = serde_json::from_str(
            r#"{"providers":{"mock":{"api":"openai-completions","baseUrl":"http://localhost/v1","models":{"text":{"model":"text-model","input":["text"]},"vision":{"model":"vision-model","input":["text","image"]}}}}}"#,
        )
        .unwrap();
        let text = settings
            .resolve(Overrides {
                model: Some("mock/text".into()),
                ..Overrides::default()
            })
            .unwrap();
        let vision = settings
            .resolve(Overrides {
                model: Some("mock/vision".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert!(!text.supports_images);
        assert!(vision.supports_images);
    }
    #[test]
    fn shell_settings_expand_tilde_and_keep_command_prefix() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "shellPath": "~/bin/bash",
    "shellCommandPrefix": "set -e"
}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        let home = dirs::home_dir().unwrap();
        assert_eq!(config.shell_path, Some(home.join("bin/bash")));
        assert_eq!(config.shell_command_prefix.as_deref(), Some("set -e"));

        let settings: Settings = serde_json::from_str(r#"{}"#).unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert!(config.shell_path.is_none());
        assert!(config.shell_command_prefix.is_none());
    }

    #[test]
    fn json_values_are_overridden_by_explicit_values() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(
            &path,
            r#"{"model":"from-file","maxToolRounds":128,"workspace":"~/project"}"#,
        )
        .unwrap();
        let settings = Settings::load(&path, true).unwrap();
        let config = settings
            .resolve(Overrides {
                model: Some("from-cli".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(config.model, "from-cli");
        assert_eq!(config.max_tool_rounds, Some(128));
        assert!(config.workspace.ends_with("project"));
    }

    #[test]
    fn removed_allow_write_setting_explains_tool_selection() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("settings.json");
        fs::write(&path, r#"{"allowWrite":true}"#).unwrap();
        let error = Settings::load(&path, true).unwrap_err().to_string();
        assert!(error.contains("allowWrite 已移除"), "{error}");
        assert!(error.contains("defaultTools"), "{error}");
        assert!(error.contains("--tools"), "{error}");
    }

    #[test]
    fn removed_allow_write_environment_explains_tool_selection() {
        let error = reject_removed_write_env(Some("true".into()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("AHX_ALLOW_WRITE 已移除"), "{error}");
        assert!(error.contains("defaultTools"), "{error}");
        assert!(error.contains("--tools"), "{error}");
    }

    #[test]
    fn developer_role_compat_inherits_provider_and_model_overrides() {
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "defaultProvider": "gateway",
            "providers": {
                "gateway": {
                    "compat": {"supportsDeveloperRole": false},
                    "models": {
                        "inherited": {"model": "first"},
                        "overridden": {"model": "second", "compat": {"supportsDeveloperRole": true}}
                    }
                }
            }
        }))
        .unwrap();
        for (alias, expected) in [("inherited", Some(false)), ("overridden", Some(true))] {
            let config = settings
                .resolve(Overrides {
                    model: Some(alias.into()),
                    ..Overrides::default()
                })
                .unwrap();
            assert_eq!(config.supports_developer_role, expected);
        }
        let defaults = Settings::default().resolve(Overrides::default()).unwrap();
        assert_eq!(defaults.supports_developer_role, None);
    }

    #[test]
    fn headers_reject_invalid_entries_at_every_scope() {
        for headers in [
            serde_json::json!({"Bad Header": "value"}),
            serde_json::json!({"X-Test": "fixture-secret\r\nInjected: true"}),
            serde_json::json!({"X-Test": 123}),
            serde_json::json!({"X-Test": "first", "x-test": "second"}),
        ] {
            for settings in [
                serde_json::json!({"headers": headers}),
                serde_json::json!({"providers": {"test": {"headers": headers}}}),
                serde_json::json!({"providers": {"test": {"models": {
                    "test": {"headers": headers}
                }}}}),
                serde_json::json!({"models": {"test": {"headers": headers}}}),
            ] {
                let error = serde_json::from_value::<Settings>(settings)
                    .unwrap_err()
                    .to_string();
                assert!(!error.contains("fixture-secret"), "{error}");
            }
        }
    }

    #[test]
    fn configured_headers_are_redacted_in_debug_output() {
        let settings: Settings = serde_json::from_str(
            r#"{"headers":{"Authorization":"Bearer fixture-secret","X-Token":"private-token"}}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(config.headers["authorization"], "Bearer fixture-secret");
        assert_eq!(config.headers["x-token"], "private-token");
        let debug = format!("{settings:?} {config:?}");
        assert!(!debug.contains("fixture-secret"));
        assert!(!debug.contains("private-token"));
    }

    #[test]
    fn provider_and_model_alias_resolve_api_key_environment_name() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "local",
    "defaultModel": "coding",
    "providers": {
        "local": {
            "name": "Local Gateway",
            "api": "openai-completions",
            "baseUrl": "http://local/v1",
            "apiKeyEnv": "LOCAL_KEY",
            "timeoutSeconds": 600
        }
    },
    "models": {
        "coding": {
            "name": "Coding Large",
            "provider": "local",
            "model": "vendor/coding",
            "contextWindow": 200000
        }
    }
}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(config.api, "openai-completions");
        assert_eq!(config.provider, "local");
        assert_eq!(config.provider_name, "Local Gateway");
        assert_eq!(config.model_name, "Coding Large");
        assert_eq!(config.model, "vendor/coding");
        assert_eq!(config.base_url, "http://local/v1");
        assert_eq!(config.api_key_env.as_deref(), Some("LOCAL_KEY"));
        assert_eq!(config.timeout_seconds, 600);
        assert_eq!(config.context_window, 200_000);
    }

    #[test]
    fn nested_models_inherit_their_provider_and_default_alias() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "hosted",
    "defaultModel": "coder",
    "providers": {
        "hosted": {
            "api": "openai-responses",
            "baseUrl": "http://hosted/v1",
            "apiKeyEnv": "HOSTED_KEY",
            "timeoutSeconds": 600,
            "models": {
                "coder": {
                    "name": "Coder",
                    "model": "vendor/coder",
                    "contextWindow": 200000
                }
            }
        }
    }
}"#,
        )
        .unwrap();

        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(config.provider, "hosted");
        assert_eq!(config.api, "openai-responses");
        assert_eq!(config.model, "vendor/coder");
        assert_eq!(config.model_name, "Coder");
        assert_eq!(config.base_url, "http://hosted/v1");
        assert_eq!(config.api_key_env.as_deref(), Some("HOSTED_KEY"));
        assert_eq!(config.timeout_seconds, 600);
        assert_eq!(config.context_window, 200_000);

        let qualified = settings
            .resolve(Overrides {
                model: Some("hosted/coder".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(qualified.provider, "hosted");
        assert_eq!(qualified.model, "vendor/coder");
    }

    #[test]
    fn duplicate_nested_alias_requires_provider_scope_without_a_default() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "providers": {
        "first": {"models": {"coder": {"model": "first-model"}}},
        "second": {"models": {"coder": {"model": "second-model"}}}
    }
}"#,
        )
        .unwrap();
        assert!(
            settings
                .resolve(Overrides {
                    model: Some("coder".into()),
                    ..Overrides::default()
                })
                .unwrap_err()
                .to_string()
                .contains("多个 provider")
        );

        let selected = settings
            .resolve(Overrides {
                model: Some("second/coder".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(selected.provider, "second");
        assert_eq!(selected.model, "second-model");
    }

    #[test]
    fn zero_context_window_is_rejected() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "providers": {
        "local": {
            "baseUrl": "http://local/v1"
        }
    },
    "models": {
        "small": {
            "provider": "local",
            "contextWindow": 0
        }
    }
}"#,
        )
        .unwrap();
        assert!(
            settings
                .resolve(Overrides {
                    model: Some("small".into()),
                    ..Overrides::default()
                })
                .unwrap_err()
                .to_string()
                .contains("contextWindow")
        );
    }

    #[test]
    fn cli_provider_selects_provider_while_model_alias_selects_model_id() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "primary",
    "defaultModel": "coder",
    "providers": {
        "primary": {
            "baseUrl": "https://primary.example/v1",
            "apiKeyEnv": "PRIMARY_KEY"
        },
        "secondary": {
            "baseUrl": "http://secondary/v1",
            "apiKeyEnv": "SECONDARY_KEY"
        }
    },
    "models": {
        "coder": {
            "provider": "primary",
            "model": "vendor/coder-large",
            "apiKeyEnv": "CODER_KEY"
        }
    }
}"#,
        )
        .unwrap();

        let default = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(default.provider, "primary");
        assert_eq!(default.model, "vendor/coder-large");
        assert_eq!(default.api_key_env.as_deref(), Some("CODER_KEY"));

        let selected = settings
            .resolve(Overrides {
                provider: Some("secondary".into()),
                model: Some("coder".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(selected.provider, "secondary");
        assert_eq!(selected.model, "vendor/coder-large");
        assert_eq!(selected.base_url, "http://secondary/v1");
        assert_eq!(selected.api_key_env.as_deref(), Some("CODER_KEY"));

        let key_override = settings
            .resolve(Overrides {
                provider: Some("secondary".into()),
                model: Some("coder".into()),
                api_key_env: Some("CLI_KEY".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(key_override.api_key_env.as_deref(), Some("CLI_KEY"));
    }

    #[test]
    fn api_key_env_is_resolved_without_storing_secret_in_config() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "apiKeyEnv": "GLOBAL_KEY",
    "providers": {
        "remote": {
            "baseUrl": "https://remote.example/v1"
        }
    },
    "models": {
        "secure": {
            "provider": "remote",
            "model": "secure-model",
            "apiKeyEnv": "MODEL_KEY"
        }
    }
}"#,
        )
        .unwrap();
        let config = settings
            .resolve(Overrides {
                model: Some("secure".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(config.api_key, None);
        assert_eq!(config.api_key_env.as_deref(), Some("MODEL_KEY"));
        assert_eq!(
            config
                .resolve_api_key_with(|name| Some(name.to_owned()))
                .as_deref(),
            Some("MODEL_KEY")
        );
        assert_eq!(config.resolve_api_key_with(|_| None), None);
    }

    #[test]
    fn thinking_config_merges_compat_and_preserves_hidden_and_opt_in_levels() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "gateway",
    "defaultModel": "reasoner",
    "defaultThinkingLevel": "high",
    "providers": {
        "gateway": {
            "baseUrl": "http://gateway/v1",
            "compat": {
                "thinkingFormat": "zai",
                "supportsReasoningEffort": true,
                "requiresReasoningContentOnAssistantMessages": true
            }
        }
    },
    "models": {
        "reasoner": {
            "reasoning": true,
            "thinkingLevelMap": {
                "minimal": false,
                "xhigh": "extended"
            },
            "compat": {
                "supportsReasoningEffort": false
            }
        }
    }
}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(config.thinking_level, ThinkingLevel::High);
        assert_eq!(config.thinking.format, ThinkingFormat::Zai);
        assert!(!config.thinking.supports_reasoning_effort);
        assert!(
            config
                .thinking
                .requires_reasoning_content_on_assistant_messages
        );
        assert_eq!(
            config.thinking.supported_levels(),
            [
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::XHigh,
            ]
        );
        assert_eq!(
            config
                .thinking
                .provider_value(ThinkingLevel::XHigh)
                .as_deref(),
            Some("extended")
        );
        let selected_level = settings
            .resolve(Overrides {
                thinking_level: Some(ThinkingLevel::Max),
                ..Overrides::default()
            })
            .unwrap();
        assert_eq!(selected_level.thinking_level, ThinkingLevel::Max);
        let model_override: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "gateway",
    "defaultModel": "reasoner",
    "providers": {
        "gateway": {
            "baseUrl": "http://gateway/v1",
            "compat": {
                "thinkingFormat": "openai"
            }
        }
    },
    "models": {
        "reasoner": {
            "reasoning": true,
            "compat": {
                "thinkingFormat": "zai"
            }
        }
    }
}"#,
        )
        .unwrap();
        assert_eq!(
            model_override
                .resolve(Overrides::default())
                .unwrap()
                .thinking
                .format,
            ThinkingFormat::Zai
        );
    }

    #[test]
    fn unsupported_thinking_format_is_reported_without_rejecting_model_listing() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "gateway",
    "defaultModel": "reasoner",
    "providers": {
        "gateway": {
            "baseUrl": "http://gateway/v1",
            "compat": {
                "thinkingFormat": "vendor"
            }
        }
    },
    "models": {
        "reasoner": {
            "reasoning": true
        }
    }
}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        let error = config.ensure_supported_api().unwrap_err().to_string();
        assert!(error.contains("thinking_format 'vendor'"));
    }

    #[test]
    fn claude_levels_are_either_token_budgets_or_efforts() {
        let resolve = |map: &str, compat: &str| {
            let model = format!(r#"{{ "reasoning": true, "thinkingLevelMap": {map} }}"#);
            let settings: Settings = serde_json::from_str(&format!(
                r#"{{
    "defaultProvider": "claude",
    "defaultModel": "reasoner",
    "providers": {{
        "claude": {{
            "api": "anthropic-messages",
            "baseUrl": "http://gateway",
            "compat": {compat},
            "models": {{ "reasoner": {model} }}
        }}
    }}
}}"#
            ))
            .unwrap();
            settings.resolve(Overrides::default()).unwrap()
        };
        let names = r#"{ "off": "none", "minimal": false, "low": "low", "max": "max" }"#;
        let error = resolve(names, "{}").ensure_supported_api().unwrap_err();
        let error = error.to_string();
        assert!(
            error.contains(r#"thinkingLevelMap.max 是 "max""#),
            "{error}"
        );
        assert!(error.contains("forceAdaptiveThinking"), "{error}");

        let adaptive = resolve(names, r#"{ "forceAdaptiveThinking": true }"#);
        assert!(adaptive.thinking.adaptive);
        adaptive.ensure_supported_api().unwrap();
        let budgets = resolve(r#"{ "high": "32000", "max": "64000" }"#, "{}");
        budgets.ensure_supported_api().unwrap();
    }

    #[test]
    fn unknown_named_provider_requires_a_definition_or_endpoint() {
        let settings = Settings {
            default_provider: Some("missing".into()),
            ..Settings::default()
        };
        assert!(settings.resolve(Overrides::default()).is_err());
    }
    #[test]
    fn model_can_override_provider_protocol_and_keep_it_visible() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "mixed",
    "defaultModel": "responses-model",
    "providers": {
        "mixed": {
            "api": "openai-completions",
            "baseUrl": "http://gateway/v1"
        }
    },
    "models": {
        "responses-model": {
            "api": "openai-responses",
            "model": "gpt-6.3-astra"
        }
    }
}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(config.api, "openai-responses");
        assert_eq!(config.model, "gpt-6.3-astra");
    }
    #[test]
    fn anthropic_models_default_to_the_official_messages_endpoint() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "anthropic",
    "defaultModel": "claude",
    "providers": {
        "anthropic": {
            "api": "anthropic-messages",
            "apiKey": "key"
        }
    },
    "models": {
        "claude": {
            "model": "claude-fixture"
        }
    }
}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(config.base_url, "https://api.anthropic.com");
        assert!(config.ensure_supported_api().is_ok());
    }

    #[test]
    fn anthropic_completions_and_responses_are_supported() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "messages",
    "defaultModel": "claude",
    "providers": {
        "messages": {
            "api": "anthropic-messages",
            "baseUrl": "http://gateway"
        },
        "compat": {
            "api": "openai-completions",
            "baseUrl": "http://gateway/v1"
        }
    },
    "models": {
        "claude": {
            "provider": "messages",
            "model": "claude-opus-5-5"
        }
    }
}"#,
        )
        .unwrap();
        let listed = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(listed.api, "anthropic-messages");
        assert!(listed.ensure_supported_api().is_ok());
        assert_eq!(listed.base_url, "http://gateway");

        let compat = settings
            .resolve(Overrides {
                provider: Some("compat".into()),
                model: Some("glm-5.4".into()),
                ..Overrides::default()
            })
            .unwrap();
        assert!(compat.ensure_supported_api().is_ok());
        let responses = settings
            .resolve(Overrides {
                provider: Some("compat".into()),
                model: Some("glm-5.4".into()),
                ..Overrides::default()
            })
            .unwrap();
        let mut responses = responses;
        responses.api = "openai-responses".into();
        assert!(responses.ensure_supported_api().is_ok());
        responses.api = "google-generative-ai".into();
        assert!(responses.ensure_supported_api().is_ok());
        let google: Settings = serde_json::from_str(
            r#"{
    "defaultProvider": "google",
    "defaultModel": "gemini",
    "providers": {
        "google": {
            "api": "google-generative-ai"
        }
    },
    "models": {
        "gemini": {
            "model": "gemini-3-flash-preview"
        }
    }
}"#,
        )
        .unwrap();
        let google = google.resolve(Overrides::default()).unwrap();
        assert_eq!(
            google.base_url,
            "https://generativelanguage.googleapis.com/v1beta"
        );
        assert!(google.ensure_supported_api().is_ok());
        assert!(
            Settings::default()
                .resolve(Overrides::default())
                .unwrap()
                .ensure_supported_api()
                .is_ok()
        );
    }

    #[test]
    fn legacy_system_key_is_rejected_with_migration_hint() {
        for key in ["system", "systemPrompt"] {
            let settings: Settings =
                serde_json::from_value(serde_json::json!({key: "old prompt"})).unwrap();
            let error = settings.resolve(Overrides::default()).unwrap_err();
            assert!(error.to_string().contains("SYSTEM.md"), "{error}");
        }
    }

    #[test]
    fn retry_settings_use_pi_defaults_and_parse_nested_table() {
        let defaults = Settings::default().resolve(Overrides::default()).unwrap();
        assert_eq!(defaults.retry, RetryConfig::default());
        let settings: Settings = serde_json::from_str(
            r#"{
    "retry": {
        "enabled": false,
        "maxRetries": 5,
        "baseDelayMs": 7,
        "maxDelayMs": 19
    }
}"#,
        )
        .unwrap();
        let config = settings.resolve(Overrides::default()).unwrap();
        assert_eq!(config.retry.strategy, ahx_core::RetryStrategy::None);
        assert_eq!(config.retry.max_retries, 5);
        assert_eq!(config.retry.base_delay_ms, 7);
        assert_eq!(config.retry.max_delay_ms, 19);
        assert!(config.retry.exponential_backoff);
    }

    #[test]
    fn retry_strategy_and_fixed_interval_settings_are_supported() {
        let settings: Settings = serde_json::from_str(
            r#"{
    "retry": {
        "strategy": "all",
        "maxRetries": 5,
        "intervalSeconds": 5
    }
}"#,
        )
        .unwrap();
        let retry = settings.resolve(Overrides::default()).unwrap().retry;
        assert_eq!(retry.strategy, ahx_core::RetryStrategy::All);
        assert_eq!(retry.max_retries, 5);
        assert_eq!(retry.base_delay_ms, 5_000);
        assert!(!retry.exponential_backoff);

        let long_interval: Settings =
            serde_json::from_str(r#"{"retry":{"intervalSeconds":90}}"#).unwrap();
        let retry = long_interval.resolve(Overrides::default()).unwrap().retry;
        assert_eq!(retry.max_delay_ms, 90_000);

        let no_retry: Settings = serde_json::from_str(r#"{"retry":{"strategy":"none"}}"#).unwrap();
        assert_eq!(
            no_retry
                .resolve(Overrides::default())
                .unwrap()
                .retry
                .strategy,
            ahx_core::RetryStrategy::None
        );
    }

    #[test]
    fn default_project_trust_follows_pi_values() {
        let ask = Settings::default().resolve(Overrides::default()).unwrap();
        assert_eq!(ask.project_trust, DefaultTrust::Ask);
        let always: Settings = serde_json::from_str(
            r#"{
    "defaultProjectTrust": "always"
}"#,
        )
        .unwrap();
        assert_eq!(
            always.resolve(Overrides::default()).unwrap().project_trust,
            DefaultTrust::Always
        );
        assert!(
            serde_json::from_str::<Settings>(
                r#"{
    "defaultProjectTrust": "sometimes"
}"#
            )
            .is_err()
        );
    }

    #[test]
    fn malformed_or_missing_explicit_file_is_rejected() {
        let directory = tempdir().unwrap();
        let missing = directory.path().join("missing.json");
        assert!(Settings::load(&missing, true).is_err());
        let invalid = directory.path().join("invalid.json");
        fs::write(&invalid, r#"{"model": [}"#).unwrap();
        let error = Settings::load(&invalid, true).unwrap_err().to_string();
        assert!(error.contains("解析设置文件"), "{error}");
    }

    /// 一个网关，几种协议。
    const GATEWAY: &str = r#"{
        "providers": {
            "gateway": {
                "baseUrl": "http://gateway/v1",
                "stream": false,
                "models": {
                    "opus": {"model": "claude", "api": "anthropic-messages"},
                    "sol": {"model": "gpt", "api": "openai-responses", "stream": true},
                    "neon": {"model": "gemini", "api": "google-generative-ai"},
                    "glm": {"model": "glm-5"}
                }
            }
        }
    }"#;

    fn chosen(settings: &str, model: &str, provider: Option<&str>) -> Result<Config> {
        let settings: Settings = serde_json::from_str(settings).unwrap();
        settings.resolve(Overrides {
            model: Some(model.into()),
            provider: provider.map(str::to_owned),
            ..Overrides::default()
        })
    }

    #[test]
    fn models_in_one_provider_choose_their_own_protocol_and_streaming() {
        for (model, api, stream) in [
            ("opus", ANTHROPIC_API, false),
            ("sol", OPENAI_RESPONSES_API, true),
            ("neon", GOOGLE_API, false),
            ("glm", OPENAI_API, false),
        ] {
            let config = chosen(GATEWAY, model, None).unwrap();
            assert_eq!(config.provider, "gateway");
            assert_eq!(config.base_url, "http://gateway/v1");
            assert_eq!(
                (config.api.as_str(), config.stream),
                (api, stream),
                "{model}"
            );
        }
        let streamed = chosen(r#"{"models": {"plain": {}}}"#, "plain", None).unwrap();
        assert!(streamed.stream, "不写就是流式");
    }

    #[test]
    fn a_model_id_finds_the_registered_model_when_the_provider_is_named() {
        let registered = |model: &str, provider: Option<&str>| {
            let config = chosen(GATEWAY, model, provider).unwrap();
            assert_eq!(config.model, "claude", "{model} {provider:?}");
            (config.reference.map(|found| found.model), config.api)
        };
        let opus = (Some("opus".to_owned()), ANTHROPIC_API.to_owned());
        assert_eq!(registered("claude", Some("gateway")), opus);
        assert_eq!(registered("gateway/claude", None), opus);
        assert_eq!(registered("gateway/opus", None), opus);

        // 没有指明 provider 时照旧：可能是配合 --base-url 直接写的。
        assert_eq!(registered("claude", None), (None, OPENAI_API.to_owned()));

        // 先认别名，例如这里的 `gpt` 不是 `sol` 的模型 ID。
        let settings = GATEWAY.replace("\"glm\"", "\"gpt\"");
        let config = chosen(&settings, "gpt", Some("gateway")).unwrap();
        assert_eq!(config.model, "glm-5");
    }
}
