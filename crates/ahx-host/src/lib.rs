mod config;
mod fuzzy;
pub use config::InterfaceSettings;
pub use fuzzy::scores as fuzzy_scores;
mod goal;
mod json;
mod json_file;
mod last_model;
mod models;
mod naming;
mod prompt;
mod roles;
mod session;
mod skills;
mod strict;
mod subagents;
pub use session::{
    CANCELLED, DONE, FAILED, LoadedSession, STOPPED, SavedBranch, SavedModel, SessionLog,
    SessionStore, SessionSummary, local_timestamp, local_timestamp_at, record_ending,
};
mod tools;
mod trust;
mod web;

use ahx_agent::AgentPlugin;
use ahx_background::BackgroundPlugin;
use ahx_core::{AgentConfig, ToolRegistry};
use ahx_crew::Crew;
use ahx_goal::Goal;
use ahx_memory::Memory;
use ahx_rename::Rename;
use ahx_strict::Strict;
use ahx_tools::{CommandRules, FileRules, FileTools, jobs::Jobs};
use ahx_web::Web;
use anyhow::{Context, Result, bail};
use config::{Overrides, Reference, Settings};
use models::{Catalog, Tuning};
use prompt::Sources;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use strict::Exempt;
use subagents::Kit;
use tools::Choice;
use trust::{Decision, TrustStore};
use web::Librarian;

pub use ahx_core::{
    Agent, AgentEvent, AgentQueue, AssistantMessage, BashExecutionMessage, CancellationToken,
    ContentBlock, ContextUsage, CustomMessage, DEFAULT_CONTEXT_WINDOW, ImageContent, Message,
    QueueSnapshot, ReplyUsage, SessionId, StopReason, ThinkingLevel, ToolResultMessage,
    TurnEndReason, TurnResult, Usage, async_trait,
};
pub use ahx_question::{Answer, Question, QuestionOption, Questions, Reply};
pub use ahx_tools::{BashRun, Shell, format_size};
pub use ahx_view as view;
pub use json::{JsonEventEncoder, agent_end, agent_start, message_value, session_header};
pub use last_model::LastModel;
pub use models::{ConnectedModel, Entry as ModelEntry, Switch as ModelSwitch};
pub use prompt::PromptSource;
pub use subagents::{Moment, Subagents, Watch};
pub use trust::TrustChoice;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// 子代理的情况，见 [`Subagents`]。
pub mod crew {
    pub use ahx_crew::{Call, Ending, Progress, Report, Stopper};
}

/// 在后台跑的命令。
pub mod jobs {
    pub use ahx_tools::jobs::{Ending, Follow, Job, Jobs, Launch, Report, Stopper};
}

/// 用户设下的目标。
pub mod goals {
    pub use ahx_goal::{Command, Goal, Outcome, Status};
}

/// 会话名。
pub mod names {
    pub use ahx_rename::{News, Rename};
}

/// 持久记忆。
pub mod memories {
    pub use ahx_memory::{Entry, Memory};
}

#[derive(Clone, Debug, Default)]
pub struct StartupOptions {
    /// 全局配置目录；没写时取 AHX_HOME，再没有就是 ~/.ahx。
    pub home: Option<PathBuf>,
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

    /// 哪里都没有指明模型时，用配置里第一个能用的；一个都没配时返回 None，用内置的默认模型。
    fn fallback(&self, settings: &Settings) -> Option<Reference> {
        // 命令行给的地址和密钥是给内置默认模型用的，不能落到配置里的某个模型上。
        let bare = self.base_url.is_some() || self.api_key.is_some() || self.api_key_env.is_some();
        if bare || self.model.is_some() || settings.names_model() {
            return None;
        }
        let provider = self.provider.as_deref().or(settings.named_provider());
        let catalog = Catalog::new(settings.clone(), Tuning::default());
        let index = catalog.first_usable(provider)?;
        Some(catalog.entries()[index].reference.clone())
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
    pub subagents: Subagents,
    /// 在后台跑的命令；没启用时一直是空的。
    pub jobs: Jobs,
    /// `/goal` 设下的目标。
    pub goal: Goal,
    /// 这个项目的持久记忆；没打开时为 None。
    pub memory: Option<Memory>,
    /// 给新会话起名，和 `/rename`。
    pub rename: Rename,
    pub workspace: PathBuf,
    pub catalog: ModelCatalog,
    pub current_model: Option<usize>,
    /// 用户切换模型后记在这里，下次启动沿用；settings 写了默认模型或用了 --config 时为 None。
    pub last_model: Option<LastModel>,
    /// 上次切换的模型不能用了，附带原因。
    pub model_warnings: Vec<String>,
    pub thinking_warning: Option<String>,
    /// 载入的技能名。
    pub skills: Vec<String>,
    /// 从角色文件载入的角色。
    pub roles: Vec<String>,
    /// 技能、角色和记忆文件里的问题。
    pub file_warnings: Vec<String>,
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
    /// 会话的全部条目；`agent` 里只有上下文用得到的。
    pub session_log: SessionLog,
    pub session_store: SessionStore,
    pub session_name: Option<String>,
    pub session_name_override: Option<String>,
    pub resume_on_start: bool,
    /// 会话里已有的回复用了多少。
    pub replies: Vec<ReplyUsage>,
}

pub type ModelCatalog = Arc<Catalog>;

/// 解析设置、信任提示词、注册工具与插件并建立 Agent；仅在需要交互信任决定时调用 decider。
pub async fn prepare(
    options: StartupOptions,
    decider: &mut impl TrustDecider,
) -> Result<Option<PreparedHost>> {
    let home = options.home.clone().or_else(Settings::home);
    let home = home.context("无法确定 ahx 配置目录；请设置 AHX_HOME")?;
    let settings_path = options.config_path.clone();
    let settings_path = settings_path.unwrap_or_else(|| home.join("settings.json"));
    let settings = Settings::load(&settings_path, options.config_path.is_some())?;

    // 只补 settings 的空缺。用 --config 另指文件时也不用：那份配置里未必有同一个模型。
    let last_model = (options.config_path.is_none() && !settings.has_default_model())
        .then(|| LastModel::new(&home));
    let mut unusable = None;
    // 命令行或环境变量指定了模型、地址或密钥时，以它们为准。
    let remembered = last_model
        .as_ref()
        .filter(|_| !options.selects_endpoint())
        .and_then(|last_model| {
            last_model.load(&settings).unwrap_or_else(|error| {
                unusable = Some(error);
                None
            })
        });
    let selected = remembered.or_else(|| options.fallback(&settings));
    let (provider, model) = match selected {
        Some(Reference { provider, model }) => (provider, Some(model)),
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
    let mut model_warnings = Vec::new();
    if let Some(error) = unusable {
        let (provider, model) = (&config.provider, &config.model);
        model_warnings.push(format!(
            "无法沿用上次的模型：{error:#}；改用 {provider}/{model}，可用 /model 重新选择"
        ));
    }

    let session_lookup = SessionStore::new(
        home.clone(),
        config.workspace.clone(),
        options.session_dir.clone(),
    );
    let mut loaded_session: Option<LoadedSession> = None;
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
            let source_cwd = session_lookup.cwd_of(&source_path)?;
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
        && let Some(loaded) = &loaded_session
    {
        config.workspace = loaded
            .cwd
            .canonicalize()
            .unwrap_or_else(|_| loaded.cwd.clone());
    }
    let config = Arc::new(config);
    let session_store = SessionStore::new(
        home.clone(),
        config.workspace.clone(),
        options.session_dir.clone(),
    )
    .read_only(options.no_session);

    let tuning = Tuning {
        max_tool_rounds: options.max_tool_rounds,
        timeout_seconds: options.timeout_seconds,
        temperature: options.temperature,
        thinking_level: options.thinking_level.unwrap_or(config.thinking_level),
    };
    let catalog = Arc::new(Catalog::new(settings, tuning));
    let mut current_model = catalog.of(&config);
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
    let mut toolset = toolset(&config, &home, &catalog, &choice, options.interactive)?;
    let workspace = toolset.files.root().to_path_buf();
    let shell = shell(&config);

    let saved_branch = loaded_session
        .as_ref()
        .map(|loaded| loaded.branch(&toolset.plugin_marks()))
        .transpose()?;
    // 命令行另外指定了模型时，不用会话里记着的。
    let chosen = options.model.is_some() || options.provider.is_some();
    let recorded = saved_branch
        .as_ref()
        .and_then(|saved| saved.model.as_ref())
        .filter(|_| !chosen);
    let located = recorded.and_then(|recorded| catalog.locate(recorded));
    match (recorded, located) {
        // 会话自己记着模型，用不到上次切换的，也就不必说那个为什么不能用。
        (Some(recorded), Some(index)) => {
            model_warnings = catalog.moved(recorded, index).into_iter().collect();
        }
        (Some(recorded), None) => {
            let (provider, model) = (&config.provider, &config.model);
            model_warnings.push(format!(
                "会话使用的模型 {recorded} 不在配置里，改用 {provider}/{model}"
            ));
        }
        (None, _) => {}
    }
    let model = match located {
        Some(index) => {
            let switch = catalog.connect(index)?;
            current_model = Some(index);
            runtime_temperature = switch.temperature;
            runtime_max_tool_rounds = switch.max_tool_rounds;
            switch.model
        }
        None => models::connect(&config)?,
    };
    if let Some(saved) = &saved_branch
        && (located.is_some() || saved.model.is_none())
    {
        runtime_thinking = options
            .thinking_level
            .or(saved.entries.thinking_level)
            .unwrap_or(runtime_thinking);
    }

    let project = workspace.join(prompt::PROJECT_DIR);
    let sources = Sources {
        system: options.system_prompt.as_deref(),
        append: &options.append_system_prompt,
        project: &project,
        global: &home,
        workspace: &workspace,
        no_context_files: options.no_context_files,
        exempt: Exempt::load(&config, &home),
    };
    let skill_sources = skills::Sources::new(
        &home,
        &workspace,
        dirs::home_dir().as_deref(),
        &config.skills,
        &options.skills,
        options.no_skills,
    );
    let project = (!sources.project_is_global()).then_some(project.as_path());
    let role_sources = toolset
        .has(ahx_agent::TOOL_NAME)
        .then(|| roles::Sources::new(&home, project));
    let store = TrustStore::new(&home);
    let mut project_files = sources.project_files();
    project_files.extend(skill_sources.project_files());
    let role_files = role_sources.iter().flat_map(roles::Sources::project_files);
    let role_files: Vec<_> = role_files.collect();
    project_files.extend(role_files.iter().cloned());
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
    let mut prompt = sources.assemble(trusted)?;
    if let Some(strict) = &prompt.strict
        && strict.exempt.binds(ahx_core::Model::model_id(&model))
    {
        let files = strict.files.iter().map(|file| file.path.clone());
        prompt.sources.extend(files.map(PromptSource::File));
    }
    let mut skipped_prompt_files = prompt.skipped.clone();
    skipped_prompt_files.extend(skill_sources.skipped(trusted));
    skipped_prompt_files.extend(role_files.into_iter().filter(|_| !trusted));
    let loaded_skills = skill_sources.load(trusted);
    let mut file_warnings = loaded_skills.warnings;

    let subagent_tools = toolset.for_subagents();
    let offer = roles::Offer {
        tools: &subagent_tools,
        catalog: &catalog,
    };
    let loaded_roles = role_sources.map(|sources| sources.load(trusted, &offer));
    let loaded_roles = loaded_roles.unwrap_or_default();
    file_warnings.extend(loaded_roles.warnings);
    let roles = loaded_roles.roles.iter().map(|role| role.name.clone());
    let roles = roles.collect();
    toolset.complete(ahx_agent::Options {
        background: options.interactive,
        roles: loaded_roles.roles,
        models: catalog.choices(),
    })?;
    let detaches = toolset.has(ahx_background::TOOL_NAME);
    let online = [ahx_web::SEARCH_TOOL, ahx_web::FETCH_TOOL];
    let online = online.iter().any(|name| toolset.has(name));
    let web_problem = online.then(|| toolset.web.librarian.problem()).flatten();
    let Toolset {
        registry,
        files,
        questions,
        live_views,
        crew,
        jobs,
        goal,
        rename,
        memory,
        strict,
        web,
        ..
    } = toolset;
    file_warnings.extend(memory.as_ref().and_then(Memory::problem));
    file_warnings.extend(strict::problem(&config, &home));
    file_warnings.extend(web_problem);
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
        retry: config.retry.clone(),
        compaction: config.compaction,
    };
    let mut resumed_name = None;
    let mut replies = Vec::new();
    let fresh = loaded_session.is_none();
    let resume_on_start = !options.no_session && options.resume_session && fresh;
    let (mut agent, session_header, session_log) = match loaded_session.zip(saved_branch) {
        Some((loaded, saved)) => {
            replies = loaded.replies();
            resumed_name = loaded.name;
            let mut agent = Agent::restore_with_session(
                loaded.id,
                model,
                registry,
                agent_config,
                saved.entries,
            );
            // 先接上记录：换档位会记一条，之后的条目都接在它后面。
            agent.set_log(loaded.log.clone());
            if let Some(level) = options.thinking_level {
                agent.set_thinking_level(level);
            }
            (agent, loaded.header, loaded.log)
        }
        None => {
            let mut agent = Agent::new(model, registry, agent_config);
            let (header, log) = session_store.create(agent.session_id());
            agent.set_log(log.clone());
            agent.begin_session();
            if let Some(index) = current_model {
                catalog.entries()[index].record(&mut agent);
            } else {
                agent.record_model_change(&config.provider, &config.model, None);
            }
            agent.record_thinking_level();
            (agent, header, log)
        }
    };
    agent.set_system_prompt_renderer(move |model| prompt_template.render(Some(model)));

    if options.interactive {
        crew.report_to(agent.queue_handle());
    }
    if detaches {
        jobs.report_to(agent.queue_handle(), ahx_background::WORDING);
    }
    goal.report_to(agent.queue_handle());
    rename.report_to(agent.queue_handle());
    if opened_as_fork {
        goal.leave_behind();
    }
    let subagents = Subagents::new(
        crew,
        Kit {
            config: Arc::clone(&config),
            catalog: Arc::clone(&catalog),
            prompt: prompt.clone(),
            workspace: workspace.clone(),
            files,
            shell: guarded(shell.clone(), strict.map(|strict| strict.for_subagents())),
            tools: subagent_tools,
            goal: goal.clone(),
            memory: memory.clone(),
            web,
        },
        session_log.clone(),
    );
    if let Some(name) = &options.session_name {
        resumed_name = agent.record_session_name(Some(name.clone()));
    }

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
        subagents,
        jobs,
        goal,
        memory,
        rename,
        workspace,
        catalog,
        current_model,
        last_model,
        model_warnings,
        thinking_warning,
        skills: loaded_skills
            .skills
            .iter()
            .map(|skill| skill.name.clone())
            .collect(),
        roles,
        file_warnings,
        no_motion: config.no_motion,
        auto_compact: config.compaction.enabled,
        interface: config.interface.clone(),
        themes_dir: home.join("themes"),
        prompt_sources: prompt.sources,
        skipped_prompt_files,
        shell,
        session_header,
        session_log,
        session_store,
        session_name: resumed_name,
        session_name_override: resume_on_start
            .then(|| options.session_name.clone())
            .flatten(),
        resume_on_start,
        replies,
    }))
}

/// 插件自己规定的工具在对话流里怎么显示；没启用的插件也算，旧会话里有它们的调用。
pub fn tool_view(name: &str) -> Option<view::ToolView> {
    match name {
        ahx_todo::TOOL_NAME => Some(ahx_todo::record),
        ahx_ask::TOOL_NAME => Some(ahx_ask::record),
        ahx_goal::KIND => Some(ahx_goal::record),
        name => ahx_agent::tool_view(name)
            .or_else(|| ahx_background::tool_view(name))
            .or_else(|| ahx_web::tool_view(name)),
    }
}

/// 会话里的这条插件消息其实是用户说的，例如直接对子代理说的话、用 `/goal` 设下的目标：返回原话。
pub fn said_by_user(message: &CustomMessage) -> Option<&str> {
    ahx_agent::said_by_user(message).or_else(|| ahx_goal::said_by_user(message))
}

/// 会话里的这条插件消息为得出结论另发过哪些请求。
pub fn asked(message: &CustomMessage) -> Vec<ReplyUsage> {
    ahx_goal::asked(message)
}

/// 选好的工具，以及插件和界面之间的连线。
struct Toolset {
    registry: ToolRegistry,
    /// 要启用的，按给模型看的顺序。
    selected: Vec<String>,
    files: FileTools,
    questions: Questions,
    live_views: Vec<view::LiveView>,
    crew: Crew,
    jobs: Jobs,
    goal: Goal,
    rename: Rename,
    memory: Option<Memory>,
    /// 启用了严格约束时才有。
    strict: Option<Strict>,
    web: Online,
}

/// 联网的插件，主会话和每个子代理各建一个：抓来的网页共用，问哪个模型看是谁在用。
#[derive(Clone)]
struct Online {
    pages: Web,
    librarian: Arc<Librarian>,
}

impl Online {
    fn plugin(&self) -> ahx_web::WebPlugin {
        let month = session::local_time(ahx_core::now_unix_ms(), "[month repr:long] [year]");
        let helper = Arc::<Librarian>::clone(&self.librarian);
        self.pages.plugin(month, helper)
    }
}

/// 登记并选好工具。派活的插件还没登记：有哪些角色要等决定信不信任项目之后才知道，
/// 之后由 [`Toolset::complete`] 补上。
fn toolset(
    config: &Arc<config::Config>,
    home: &Path,
    catalog: &ModelCatalog,
    choice: &Choice<'_>,
    interactive: bool,
) -> Result<Toolset> {
    let memory = config.memory;
    let memory = memory.then(|| Memory::new(&home.join("memory"), &config.workspace));
    let rules = memory
        .clone()
        .map(|memory| Arc::new(memory) as Arc<dyn FileRules>);
    let files = FileTools::new(&config.workspace, rules)?;
    let questions = Questions::default();
    let jobs = Jobs::default();
    let crew = Crew::default();
    let around = goal::Around {
        catalog: Arc::clone(catalog),
        questions: questions.clone(),
        crew: crew.clone(),
        jobs: jobs.clone(),
    };
    let goal = Goal::new(Arc::new(around), crew.clone());
    let around = naming::Around {
        catalog: Arc::clone(catalog),
        config: Arc::clone(config),
    };
    let rename = Rename::new(naming::rules(config, interactive), Arc::new(around));
    let strict = Exempt::load(config, home).map(|exempt| {
        let binds = move |model: Option<&str>| exempt.binds(model);
        Strict::new(binds, interactive.then(|| questions.clone()))
    });
    let shell = guarded(shell(config).with_jobs(jobs.clone()), strict.clone());
    let todo = ahx_todo::TodoPlugin::default();
    let mut registry = ToolRegistry::new();
    registry.register_tools(files.tools())?;
    registry.register_tools(shell.tools())?;
    registry.register_plugin(todo.clone())?;
    registry.register_plugin(ahx_ask::AskPlugin::new(questions.clone()))?;
    registry.register_plugin(BackgroundPlugin::new(jobs.clone(), shell))?;
    registry.register_plugin(goal.clone())?;
    registry.register_plugin(rename.clone())?;
    if let Some(memory) = &memory {
        registry.register_plugin(memory.plugin())?;
    }
    if let Some(strict) = &strict {
        registry.register_plugin(strict.clone())?;
    }
    let web = Online {
        pages: Web::default(),
        librarian: Arc::new(Librarian::new(Arc::clone(catalog), Arc::clone(config))),
    };
    registry.register_plugin(web.plugin())?;

    let mut names = registry.names().to_vec();
    names.extend(ahx_agent::TOOLS.map(String::from));
    let mut selected = tools::select(&names, &tools::DEFAULT_TOOLS, choice)?;
    if !interactive {
        // 没有界面就没有人回答，也没有人接收后台的结果。工具照常登记，设置里写了不会被当成未知工具。
        let useless = [ahx_ask::TOOL_NAME, ahx_background::TOOL_NAME];
        selected.retain(|name| !useless.contains(&name.as_str()));
    }
    // 这两个插件的另外几个工具只在用过第一个之后有用，选了第一个就带上，单独写了不算。
    for (tools, companions) in [
        (&ahx_agent::TOOLS[..], ahx_agent::companions(interactive)),
        (&ahx_background::TOOLS, &ahx_background::TOOLS[1..]),
    ] {
        selected.retain(|name| !tools[1..].contains(&name.as_str()));
        if let Some(at) = selected.iter().position(|name| name == tools[0]) {
            let companions = companions.iter().filter(|name| !choice.excludes(name));
            let companions = companions.map(|name| (*name).to_owned());
            selected.splice(at + 1..at + 1, companions);
        }
    }

    let mut live_views: Vec<view::LiveView> = Vec::new();
    if selected.iter().any(|name| name == ahx_todo::TOOL_NAME) {
        live_views.push(Arc::new(move || todo.view()));
    }
    Ok(Toolset {
        registry,
        selected,
        files,
        questions,
        live_views,
        crew,
        jobs,
        goal,
        rename,
        memory,
        strict,
        web,
    })
}

impl Toolset {
    /// 选中了这个工具。
    fn has(&self, name: &str) -> bool {
        self.selected.iter().any(|selected| selected == name)
    }

    /// 插件恢复状态要看的条目，见 [`ToolRegistry::plugin_marks`]。
    fn plugin_marks(&self) -> Vec<String> {
        let mut marks = self.registry.plugin_marks();
        marks.extend(ahx_agent::TOOLS.map(String::from));
        marks
    }

    /// 选中的工具里，子代理也能用的：它不再往下派，不能问用户，也没有自己的计划面板；
    /// 它停下来就算做完，没有人接着等后台的命令。
    fn for_subagents(&self) -> Vec<String> {
        let own = [ahx_ask::TOOL_NAME, ahx_todo::TOOL_NAME];
        let own = [&own[..], &ahx_agent::TOOLS, &ahx_background::TOOLS].concat();
        let names = self.selected.iter();
        names
            .filter(|name| !own.contains(&name.as_str()))
            .cloned()
            .collect()
    }

    /// 登记派活的插件，只留下选中的工具。
    fn complete(&mut self, options: ahx_agent::Options) -> Result<()> {
        let agent = AgentPlugin::new(self.crew.clone(), options);
        self.registry.register_plugin(agent)?;
        self.registry.retain_ordered(&self.selected);
        Ok(())
    }
}

fn shell(config: &config::Config) -> Shell {
    Shell::new(
        config.shell_path.clone(),
        config.shell_command_prefix.clone(),
    )
}

/// 模型执行命令之前先过 `strict` 这一道；用户自己用 `!` 执行的不过。
fn guarded(shell: Shell, strict: Option<Strict>) -> Shell {
    shell.with_rules(strict.map(|strict| Arc::new(strict) as Arc<dyn CommandRules>))
}

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
