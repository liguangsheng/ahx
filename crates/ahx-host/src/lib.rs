mod config;
mod fuzzy;
pub use fuzzy::scores as fuzzy_scores;
mod json;
mod models;
mod prompt;
mod session;
mod tools;
mod trust;

use ahx_core::{AgentConfig, ToolRegistry};
use anyhow::{Context, Result, bail};
use config::{Overrides, Settings};
use models::{Catalog, Tuning};
use prompt::Sources;
use serde_json::Value;
use std::path::PathBuf;
use tools::Choice;
use trust::{Decision, TrustStore};

pub use ahx_core::{
    Agent, AgentEvent, AssistantMessage, BashExecutionMessage, CancellationToken, ContentBlock,
    ContextUsage, DEFAULT_CONTEXT_WINDOW, Message, SessionId, StopReason, ThinkingLevel,
    ToolResultMessage, TurnEndReason, TurnResult, Usage, async_trait,
};
pub use json::{JsonEventEncoder, agent_end, agent_start, message_value, session_header};
pub use models::{ConnectedModel, Entry as ModelEntry, Switch as ModelSwitch};
pub use prompt::{PromptOrigin as PromptSourceKind, PromptSource};
pub use trust::TrustChoice;

#[derive(Clone, Debug, Default)]
pub struct StartupOptions {
    pub config_path: Option<PathBuf>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub api_key_env: Option<String>,
    pub workspace: Option<PathBuf>,
    pub max_tool_rounds: Option<usize>,
    pub timeout_seconds: Option<u64>,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Vec<String>,
    pub trust_project_files: Option<bool>,
    pub temperature: Option<f32>,
    pub thinking_level: Option<ahx_core::ThinkingLevel>,
    pub tools: Option<String>,
    pub exclude_tools: Option<String>,
    pub no_tools: bool,
    pub no_motion: Option<bool>,
    pub no_context_files: bool,
    pub no_session: bool,
    pub session_dir: Option<PathBuf>,
}

pub struct TrustPrompt {
    pub workspace: PathBuf,
    pub files: Vec<PathBuf>,
    pub choices: Vec<TrustChoice>,
}

pub enum TrustDecision {
    Choice(TrustChoice),
    Skip,
    Cancel,
}

#[async_trait]
pub trait TrustDecider {
    async fn decide(&mut self, prompt: TrustPrompt) -> Result<TrustDecision>;
}

pub struct PreparedHost {
    pub agent: Agent,
    pub workspace: PathBuf,
    pub catalog: ModelCatalog,
    pub current_model: Option<usize>,
    pub thinking_warning: Option<String>,
    pub no_motion: bool,
    pub prompt_sources: Vec<PromptSource>,
    pub skipped_prompt_files: Vec<PathBuf>,
    /// `!` / `!!` 直接执行命令时使用同一套 shell 设置。
    pub shell_path: Option<PathBuf>,
    pub shell_command_prefix: Option<String>,
    /// JSON 模式首行与文件 header 共用这个值。
    pub session_header: Value,
    pub session_path: Option<PathBuf>,
}

pub type ModelCatalog = Catalog;

/// 解析设置、信任提示词、注册插件并建立 Agent；仅在需要交互信任决定时调用 decider。
pub async fn prepare(
    options: StartupOptions,
    decider: &mut impl TrustDecider,
) -> Result<Option<PreparedHost>> {
    let home = Settings::home().context("无法确定 ahx 配置目录；请设置 AHX_HOME")?;
    let settings_path = options.config_path.clone().or_else(Settings::default_path);
    let settings = Settings::load(settings_path.as_deref(), options.config_path.is_some())?;
    let thinking_selection_explicit =
        options.thinking_level.is_some() || settings.default_thinking_level.is_some();
    let config = settings.resolve(Overrides {
        provider: options.provider,
        model: options.model,
        base_url: options.base_url,
        api_key: options.api_key,
        api_key_env: options.api_key_env,
        workspace: options.workspace,
        max_tool_rounds: options.max_tool_rounds,
        timeout_seconds: options.timeout_seconds,
        temperature: options.temperature,
        thinking_level: options.thinking_level,
        no_motion: options.no_motion,
    })?;
    let tuning = Tuning {
        max_tool_rounds: options.max_tool_rounds,
        timeout_seconds: options.timeout_seconds,
        temperature: options.temperature,
        thinking_level: options.thinking_level.unwrap_or(config.thinking_level),
    };
    let catalog = Catalog::new(settings, tuning);
    let current_model = catalog.position(&config.provider, &config.model);

    let selected_tools = options.tools.as_deref().map(tools::split);
    let excluded_tools = options
        .exclude_tools
        .as_deref()
        .map(tools::split)
        .unwrap_or_default();
    let choice = Choice {
        default_tools: config.default_tools.as_deref(),
        tools: selected_tools.as_deref(),
        exclude: &excluded_tools,
        no_tools: options.no_tools,
    };
    let (registry, workspace) = registry(&config, &choice)?;

    let model = models::connect(&config)?;
    let project = workspace.join(prompt::PROJECT_DIR);
    let sources = Sources {
        system: options.system_prompt.as_deref(),
        append: &options.append_system_prompt,
        project: &project,
        global: &home,
        workspace: &workspace,
        no_context_files: options.no_context_files,
    };
    let store = TrustStore::new(&home);
    let project_files = sources.project_files();
    let trusted = if project_files.is_empty() {
        false
    } else {
        let saved = store.nearest(&workspace)?;
        match trust::decide(options.trust_project_files, saved, config.project_trust) {
            Decision::Trusted => true,
            Decision::Untrusted => false,
            Decision::Ask => {
                let choices = trust::choices(&workspace);
                match decider
                    .decide(TrustPrompt {
                        workspace: workspace.clone(),
                        files: project_files,
                        choices: choices.clone(),
                    })
                    .await?
                {
                    TrustDecision::Cancel => return Ok(None),
                    TrustDecision::Skip => false,
                    TrustDecision::Choice(answer) => {
                        if !choices.contains(&answer) {
                            bail!("信任决定返回了当前请求不可用的选项");
                        }
                        store.save(&answer.updates(&workspace))?;
                        answer.trusted()
                    }
                }
            }
        }
    };
    let prompt = sources.assemble(trusted)?;
    let skipped_prompt_files = prompt.skipped.clone();
    let system_prompt = prompt::render(&prompt, &registry, &workspace);
    let requested_thinking_level = config.thinking_level;
    let mut agent = Agent::new(
        model,
        registry,
        AgentConfig {
            system_prompt,
            append_system_prompt: None,
            working_dir: workspace.clone(),
            max_tool_rounds: config.max_tool_rounds,
            temperature: config.temperature,
            thinking_level: config.thinking_level,
            retry: config.retry,
        },
    );
    let session_header = json::session_header(agent.session_id(), &workspace.display().to_string());
    let session_path = if options.no_session {
        None
    } else {
        let recorder = session::start(
            &workspace,
            &home,
            options.session_dir.as_deref(),
            &session_header,
        )?;
        let path = recorder.path().to_path_buf();
        agent.set_entry_sink(move |entry| recorder.append(entry));
        Some(path)
    };
    agent.begin_session();

    let thinking_warning = (thinking_selection_explicit
        && agent.thinking_level() != requested_thinking_level)
        .then(|| {
            format!(
                "模型不支持 {requested_thinking_level}，已切换到 {}",
                agent.thinking_level()
            )
        });
    Ok(Some(PreparedHost {
        agent,
        workspace,
        catalog,
        current_model,
        thinking_warning,
        no_motion: config.no_motion,
        prompt_sources: prompt.sources,
        skipped_prompt_files,
        shell_path: config.shell_path.clone(),
        shell_command_prefix: config.shell_command_prefix.clone(),
        session_header,
        session_path,
    }))
}

fn registry(config: &config::Config, choice: &Choice<'_>) -> Result<(ToolRegistry, PathBuf)> {
    let plugin = ahx_workspace::WorkspacePlugin::new(&config.workspace)?;
    let root = plugin.root().to_path_buf();
    let mut registry = ToolRegistry::new();
    registry.register_plugin(plugin)?;
    registry.register_plugin(ahx_shell::ShellPlugin::new(
        config.shell_path.clone(),
        config.shell_command_prefix.clone(),
    ))?;
    let selected = tools::select(registry.names(), &tools::DEFAULT_TOOLS, choice)?;
    registry.retain_ordered(&selected);
    Ok((registry, root))
}

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
