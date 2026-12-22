mod config;
mod fuzzy;
pub use config::InterfaceSettings;
pub use fuzzy::scores as fuzzy_scores;
mod json;
mod json_file;
mod last_model;
mod models;
mod prompt;
mod session;
mod skills;
pub use session::{LoadedSession, SessionStore, SessionSummary, SessionWriter};
mod tools;
mod trust;

use ahx_core::{AgentConfig, ToolRegistry};
use anyhow::{Context, Result, bail};
use config::{Overrides, Settings};
use models::{Catalog, Tuning};
use prompt::Sources;
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};
use tools::Choice;
use trust::{Decision, TrustStore};

pub use ahx_core::{
    Agent, AgentEvent, AgentQueue, AssistantMessage, BashExecutionMessage, CancellationToken,
    ContentBlock, ContextUsage, CustomMessage, DEFAULT_CONTEXT_WINDOW, ImageContent, Message,
    QueueSnapshot, SessionId, StopReason, ThinkingLevel, ToolResultMessage, TurnEndReason,
    TurnResult, Usage, async_trait,
};
pub use ahx_question::{Answer, Question, QuestionOption, Questions, Reply};
pub use ahx_tools::{BashRun, Shell};
pub use ahx_view as view;
pub use json::{JsonEventEncoder, agent_end, agent_start, message_value, session_header};
pub use last_model::LastModel;
pub use models::{ConnectedModel, Entry as ModelEntry, Switch as ModelSwitch};
pub use prompt::PromptSource;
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
    pub skills: Vec<PathBuf>,
    pub no_skills: bool,
    pub no_session: bool,
    pub session_dir: Option<PathBuf>,
    pub continue_session: bool,
    pub resume_session: bool,
    pub session: Option<String>,
    pub fork_session: Option<String>,
    pub session_name: Option<String>,
    pub interactive: bool,
}

impl StartupOptions {
    /// 命令行或环境变量指定了模型、地址或密钥。
    fn selects_endpoint(&self) -> bool {
        self.provider.is_some()
            || self.model.is_some()
            || self.base_url.is_some()
            || self.api_key.is_some()
            || self.api_key_env.is_some()
    }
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionStartupChoice {
    Continue,
    Fork,
    Cancel,
}

#[derive(Clone, Debug)]
pub struct SessionStartupPrompt {
    pub session_path: PathBuf,
    pub session_cwd: PathBuf,
    pub current_cwd: PathBuf,
    pub missing_cwd: bool,
}

#[async_trait]
pub trait TrustDecider: Send {
    async fn choose_session(&mut self, _: SessionStartupPrompt) -> Result<SessionStartupChoice> {
        Ok(SessionStartupChoice::Cancel)
    }

    async fn decide(&mut self, prompt: TrustPrompt) -> Result<TrustDecision>;
}

pub struct PreparedHost {
    pub agent: Agent,
    /// 插件向用户提的问题，由界面取走并交回答案。
    pub questions: Questions,
    /// 启用的插件一直显示的内容。
    pub live_views: Vec<view::LiveView>,
    pub workspace: PathBuf,
    pub catalog: ModelCatalog,
    pub current_model: Option<usize>,
    /// 用户切换模型后记在这里，下次启动沿用；settings 写了默认模型或用了 --config 时为 None。
    pub last_model: Option<LastModel>,
    /// 上次切换的模型不能用了，附带原因。
    pub model_warning: Option<String>,
    pub thinking_warning: Option<String>,
    /// 载入的技能名。
    pub skills: Vec<String>,
    pub skill_warnings: Vec<String>,
    pub no_motion: bool,
    /// 上下文快满时会自动压缩。
    pub auto_compact: bool,
    pub interface: InterfaceSettings,
    /// 自定义主题所在目录，不一定存在。
    pub themes_dir: PathBuf,
    pub prompt_sources: Vec<PromptSource>,
    pub skipped_prompt_files: Vec<PathBuf>,
    /// 执行用户的 `!` / `!!` 命令，与 `bash` 工具设置相同。
    pub shell: Shell,
    /// JSON 模式首行与文件 header 共用这个值。
    pub session_header: Value,
    pub session_path: Option<PathBuf>,
    pub session_store: SessionStore,
    pub session_name: Option<String>,
    pub session_name_override: Option<String>,
    pub resume_on_start: bool,
    pub session_enabled: bool,
    /// 启动时用于重建对话和输入历史的活动分支。完整会话树保留在 `agent.entries()` 中。
    pub session_entries: Vec<ahx_core::Entry>,
}

pub type ModelCatalog = Catalog;

/// 解析设置、信任提示词、注册工具与插件并建立 Agent；仅在需要交互信任决定时调用 decider。
pub async fn prepare(
    options: StartupOptions,
    decider: &mut impl TrustDecider,
) -> Result<Option<PreparedHost>> {
    let home = Settings::home().context("无法确定 ahx 配置目录；请设置 AHX_HOME")?;
    let settings_path = options.config_path.clone().or_else(Settings::default_path);
    let settings = Settings::load(settings_path.as_deref(), options.config_path.is_some())?;

    // 只补 settings 的空缺。用 --config 另指文件时也不用：那份配置里未必有同一个模型。
    let last_model = (options.config_path.is_none() && !settings.has_default_model())
        .then(|| LastModel::new(&home));
    let mut model_warning = None;
    // 命令行或环境变量指定了模型、地址或密钥时，以它们为准。
    let remembered = last_model
        .as_ref()
        .filter(|_| !options.selects_endpoint())
        .and_then(|last_model| {
            last_model.load(&settings).unwrap_or_else(|error| {
                model_warning = Some(format!(
                    "无法沿用上次的模型：{error:#}；可用 /model 重新选择"
                ));
                None
            })
        });
    let (provider, model) = match &remembered {
        Some(last) => (last.provider.clone(), Some(last.model.clone())),
        None => (options.provider.clone(), options.model.clone()),
    };

    let thinking_selection_explicit =
        options.thinking_level.is_some() || settings.default_thinking_level.is_some();
    let mut config = settings.resolve(Overrides {
        provider,
        model,
        base_url: options.base_url.clone(),
        api_key: options.api_key.clone(),
        api_key_env: options.api_key_env.clone(),
        workspace: options.workspace.clone(),
        max_tool_rounds: options.max_tool_rounds,
        timeout_seconds: options.timeout_seconds,
        temperature: options.temperature,
        thinking_level: options.thinking_level,
        no_motion: options.no_motion,
    })?;
    config.workspace = config.workspace.canonicalize()?;

    let session_lookup = SessionStore::new(
        home.clone(),
        config.workspace.clone(),
        options.session_dir.clone(),
    );
    let mut loaded_session: Option<(LoadedSession, SessionWriter)> = None;
    let mut opened_as_fork = false;
    let mut continue_in_current_directory = false;
    if !options.no_session {
        if let Some(source) = &options.fork_session {
            let source_path = session_lookup.resolve(source)?;
            loaded_session = Some(session_lookup.fork(&source_path)?);
            opened_as_fork = true;
        } else if let Some(source) = &options.session {
            let source_path = session_lookup.resolve(source)?;
            let is_path =
                source.contains('/') || source.contains('\\') || source.ends_with(".jsonl");
            let source_cwd = session_lookup.load(&source_path)?.cwd;
            let source_cwd_exists = source_cwd.is_dir();
            let same_cwd = source_cwd
                .canonicalize()
                .unwrap_or_else(|_| source_cwd.clone())
                == config
                    .workspace
                    .canonicalize()
                    .unwrap_or_else(|_| config.workspace.clone());
            if !source_cwd_exists {
                if !options.interactive {
                    bail!(
                        "会话工作目录不存在：{}；请在交互终端中继续，或使用 --fork",
                        source_cwd.display()
                    );
                }
                let choice = decider
                    .choose_session(SessionStartupPrompt {
                        session_path: source_path.clone(),
                        session_cwd: source_cwd,
                        current_cwd: config.workspace.clone(),
                        missing_cwd: true,
                    })
                    .await?;
                match choice {
                    SessionStartupChoice::Continue => {
                        loaded_session = Some(session_lookup.open(&source_path)?);
                        continue_in_current_directory = true;
                    }
                    SessionStartupChoice::Fork => {
                        loaded_session = Some(session_lookup.fork(&source_path)?);
                        opened_as_fork = true;
                    }
                    SessionStartupChoice::Cancel => return Ok(None),
                }
            } else if !is_path && !same_cwd {
                if !options.interactive {
                    bail!(
                        "会话位于其他工作目录：{}；如需复制到当前目录，请使用 --fork",
                        source_cwd.display()
                    );
                }
                let choice = decider
                    .choose_session(SessionStartupPrompt {
                        session_path: source_path.clone(),
                        session_cwd: source_cwd,
                        current_cwd: config.workspace.clone(),
                        missing_cwd: false,
                    })
                    .await?;
                match choice {
                    SessionStartupChoice::Fork => {
                        loaded_session = Some(session_lookup.fork(&source_path)?);
                        opened_as_fork = true;
                    }
                    SessionStartupChoice::Continue => {
                        loaded_session = Some(session_lookup.open(&source_path)?);
                    }
                    SessionStartupChoice::Cancel => return Ok(None),
                }
            } else {
                loaded_session = Some(session_lookup.open(&source_path)?);
            }
        } else if options.resume_session {
            // Session selection happens after the terminal UI starts.
        } else if options.continue_session
            && let Some(recent) = session_lookup.list_current().first()
        {
            loaded_session = Some(session_lookup.open(&recent.path)?);
        }
    }
    if !opened_as_fork
        && !continue_in_current_directory
        && let Some((loaded, _)) = &loaded_session
    {
        config.workspace = loaded
            .cwd
            .canonicalize()
            .unwrap_or_else(|_| loaded.cwd.clone());
    }
    let session_store = SessionStore::new(
        home.clone(),
        config.workspace.clone(),
        options.session_dir.clone(),
    );

    let tuning = Tuning {
        max_tool_rounds: options.max_tool_rounds,
        timeout_seconds: options.timeout_seconds,
        temperature: options.temperature,
        thinking_level: options.thinking_level.unwrap_or(config.thinking_level),
    };
    let catalog = Catalog::new(settings, tuning);
    let mut current_model = match &remembered {
        Some(last) => catalog.entries().iter().position(|entry| last.is(entry)),
        None => catalog.position(&config.provider, &config.model),
    };
    let mut runtime_thinking = config.thinking_level;
    let mut runtime_temperature = config.temperature;
    let mut runtime_max_tool_rounds = config.max_tool_rounds;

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
    let Toolset {
        registry,
        workspace,
        questions,
        live_views,
    } = toolset(&config, &choice, options.interactive)?;
    let shell = shell(&config);

    let model = if let Some((loaded, _)) = &loaded_session {
        let saved_position = (options.model.is_none() && options.provider.is_none())
            .then(|| {
                loaded
                    .provider
                    .as_deref()
                    .zip(loaded.model_id.as_deref())
                    .and_then(|(provider, model)| catalog.position(provider, model))
            })
            .flatten();
        if let Some(index) = saved_position {
            let switch = catalog.connect(index)?;
            current_model = Some(index);
            // 会话自己记着模型，用不到上次切换的。
            model_warning = None;
            runtime_temperature = switch.temperature;
            runtime_max_tool_rounds = switch.max_tool_rounds;
            runtime_thinking = if options.thinking_level.is_none() {
                loaded.thinking_level.unwrap_or(runtime_thinking)
            } else {
                options.thinking_level.unwrap_or(runtime_thinking)
            };
            switch.model
        } else {
            models::connect(&config)?
        }
    } else {
        models::connect(&config)?
    };
    if let Some((loaded, _)) = &loaded_session
        && loaded.provider.is_none()
        && loaded.model_id.is_none()
    {
        runtime_thinking = if options.thinking_level.is_none() {
            loaded.thinking_level.unwrap_or(runtime_thinking)
        } else {
            options.thinking_level.unwrap_or(runtime_thinking)
        };
    }

    let project = workspace.join(prompt::PROJECT_DIR);
    let sources = Sources {
        system: options.system_prompt.as_deref(),
        append: &options.append_system_prompt,
        project: &project,
        global: &home,
        workspace: &workspace,
        no_context_files: options.no_context_files,
    };
    let skill_sources = skills::Sources::new(
        &home,
        &workspace,
        dirs::home_dir().as_deref(),
        &config.skills,
        &options.skills,
        options.no_skills,
    );
    let store = TrustStore::new(&home);
    let mut project_files = sources.project_files();
    project_files.extend(skill_sources.project_files());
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
    let mut skipped_prompt_files = prompt.skipped.clone();
    skipped_prompt_files.extend(skill_sources.skipped(trusted));
    let loaded_skills = skill_sources.load(trusted);
    let prompt_template = prompt::render(&prompt, &registry, &workspace, &loaded_skills.skills);
    let system_prompt = prompt_template.render(Some(&model));
    let requested_thinking_level = runtime_thinking;
    let agent_config = AgentConfig {
        system_prompt,
        append_system_prompt: None,
        working_dir: workspace.clone(),
        max_tool_rounds: runtime_max_tool_rounds,
        temperature: runtime_temperature,
        thinking_level: runtime_thinking,
        retry: config.retry,
        compaction: config.compaction,
    };
    let mut resumed_name = None;
    let resume_on_start = !options.no_session && options.resume_session && loaded_session.is_none();
    let (mut agent, session_header, session_path) = match loaded_session {
        Some((loaded, writer)) => {
            resumed_name = loaded.name.clone();
            let mut agent = Agent::restore_with_session(
                loaded.id,
                model,
                registry,
                agent_config,
                loaded.entries,
            );
            if let Some(level) = options.thinking_level {
                agent.set_thinking_level(level);
            }
            let path = writer.path().to_path_buf();
            agent.set_entry_sink(move |entry| writer.append(entry));
            (agent, loaded.header, Some(path))
        }
        None => {
            let mut agent = Agent::new(model, registry, agent_config);
            let (header, path) = if options.no_session || options.resume_session {
                (
                    json::session_header(agent.session_id(), &workspace.display().to_string()),
                    None,
                )
            } else {
                let (header, writer) = session_store.start_for_session(agent.session_id())?;
                let path = writer.path().to_path_buf();
                agent.set_entry_sink(move |entry| writer.append(entry));
                (header, Some(path))
            };
            agent.begin_session();
            if let Some(index) = current_model {
                let entry = &catalog.entries()[index];
                agent.record_model_change(&entry.provider, &entry.model);
            } else {
                agent.record_model_change(&config.provider, &config.model);
            }
            agent.record_thinking_level();
            (agent, header, path)
        }
    };
    agent.set_system_prompt_renderer(move |model| prompt_template.render(Some(model)));
    if let Some(name) = &options.session_name {
        resumed_name = agent.record_session_name(Some(name.clone()));
    }

    let session_entries = agent.active_entries();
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
        questions,
        live_views,
        workspace,
        catalog,
        current_model,
        last_model,
        model_warning,
        thinking_warning,
        skills: loaded_skills
            .skills
            .iter()
            .map(|skill| skill.name.clone())
            .collect(),
        skill_warnings: loaded_skills.warnings,
        no_motion: config.no_motion,
        auto_compact: config.compaction.enabled,
        interface: config.interface,
        themes_dir: home.join("themes"),
        prompt_sources: prompt.sources,
        skipped_prompt_files,
        shell,
        session_header,
        session_path,
        session_store,
        session_name: resumed_name,
        session_name_override: resume_on_start
            .then(|| options.session_name.clone())
            .flatten(),
        resume_on_start,
        session_enabled: !options.no_session,
        session_entries,
    }))
}

/// 插件自己规定的工具在对话流里怎么显示；没启用的插件也算，旧会话里有它们的调用。
pub fn tool_view(name: &str) -> Option<view::ToolView> {
    match name {
        ahx_todo::TOOL_NAME => Some(ahx_todo::record),
        ahx_ask::TOOL_NAME => Some(ahx_ask::record),
        _ => None,
    }
}

/// 选好的工具，以及插件和界面之间的连线。
struct Toolset {
    registry: ToolRegistry,
    workspace: PathBuf,
    questions: Questions,
    live_views: Vec<view::LiveView>,
}

fn toolset(config: &config::Config, choice: &Choice<'_>, interactive: bool) -> Result<Toolset> {
    let files = ahx_tools::FileTools::new(&config.workspace)?;
    let workspace = files.root().to_path_buf();
    let questions = Questions::default();
    let todo = ahx_todo::TodoPlugin::default();
    let mut registry = ToolRegistry::new();
    registry.register_tools(files.tools())?;
    registry.register_tools(shell(config).tools())?;
    registry.register_plugin(todo.clone())?;
    registry.register_plugin(ahx_ask::AskPlugin::new(questions.clone()))?;
    let mut selected = tools::select(registry.names(), &tools::DEFAULT_TOOLS, choice)?;
    if !interactive {
        // 没有界面就没有人回答。工具照常登记，设置里写了它不会被当成未知工具。
        selected.retain(|name| name != ahx_ask::TOOL_NAME);
    }
    registry.retain_ordered(&selected);

    let mut live_views: Vec<view::LiveView> = Vec::new();
    if registry.get(ahx_todo::TOOL_NAME).is_some() {
        live_views.push(Arc::new(move || todo.view()));
    }
    Ok(Toolset {
        registry,
        workspace,
        questions,
        live_views,
    })
}

fn shell(config: &config::Config) -> Shell {
    Shell::new(
        config.shell_path.clone(),
        config.shell_command_prefix.clone(),
    )
}

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
