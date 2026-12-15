mod app;
mod config;
mod fuzzy;
mod models;
mod motion;
mod prompt;
mod startup;
mod terminal;
#[cfg(test)]
mod test_support;
mod tools;
mod trust;
mod ui;

use ahx_core::{Agent, AgentConfig, ToolRegistry};
use ahx_workspace::WorkspacePlugin;
use anyhow::{Context, Result};
use app::App;
use clap::{CommandFactory, FromArgMatches, Parser, parser::ValueSource};
use config::{Overrides, Settings};
use crossterm::event::EventStream;
use futures::StreamExt;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};
use terminal::Session;
use tokio::time::{Instant, sleep_until};
use trust::TrustStore;

#[derive(Debug, Parser)]
#[command(
    name = "ahx",
    version,
    about = "A modern fullscreen Rust agent workspace"
)]
struct Args {
    #[arg(long, env = "AHX_PROVIDER")]
    provider: Option<String>,
    #[arg(long, env = "AHX_MODEL")]
    model: Option<String>,
    #[arg(long, env = "AHX_BASE_URL")]
    base_url: Option<String>,
    #[arg(long, env = "AHX_API_KEY", hide_env_values = true)]
    api_key: Option<String>,
    #[arg(long, env = "AHX_API_KEY_ENV")]
    api_key_env: Option<String>,
    #[arg(long, env = "AHX_WORKSPACE")]
    workspace: Option<PathBuf>,
    #[arg(long, env = "AHX_MAX_TOOL_ROUNDS")]
    max_tool_rounds: Option<usize>,
    #[arg(
        long,
        env = "AHX_TIMEOUT_SECONDS",
        help = "Idle timeout: max seconds to wait for response headers or between streamed chunks (default 300)"
    )]
    timeout_seconds: Option<u64>,
    #[arg(
        long,
        alias = "system",
        value_name = "TEXT|PATH",
        help = "Replace the system prompt with text or an existing file"
    )]
    system_prompt: Option<String>,
    #[arg(
        long,
        value_name = "TEXT|PATH",
        help = "Append text or an existing file to the system prompt (repeatable)"
    )]
    append_system_prompt: Vec<String>,
    #[arg(
        short = 'a',
        long,
        conflicts_with = "no_approve",
        help = "Trust project .ahx prompt files for this run"
    )]
    approve: bool,
    #[arg(long, help = "Ignore project .ahx prompt files for this run")]
    no_approve: bool,
    #[arg(long)]
    temperature: Option<f32>,
    #[arg(long, env = "AHX_ALLOW_WRITE", action = clap::ArgAction::SetTrue, help = "Enable the workspace write tool")]
    allow_write: bool,
    #[arg(
        short = 't',
        long,
        value_name = "LIST",
        allow_hyphen_values = true,
        overrides_with = "tools",
        help = "Comma-separated tool names or * patterns replacing the defaults; a list of only +name/-name entries edits them"
    )]
    tools: Option<String>,
    #[arg(
        long,
        value_name = "LIST",
        allow_hyphen_values = true,
        overrides_with = "exclude_tools",
        help = "Comma-separated tool names or * patterns removed after all other selection"
    )]
    exclude_tools: Option<String>,
    #[arg(
        long,
        help = "Start from an empty default tool selection; --tools still applies"
    )]
    no_tools: bool,
    #[arg(long, env = "AHX_NO_MOTION", action = clap::ArgAction::SetTrue, help = "Disable decorative motion")]
    no_motion: bool,
    #[arg(long, env = "AHX_CONFIG", help = "Use a specific settings.toml")]
    config: Option<PathBuf>,
}

/// 出错时只打印报错和原因链，例如 "解析设置文件 … 失败: TOML parse error …"，退出码 1。
/// 运行时用 Debug 格式打印返回的错误，开了 RUST_BACKTRACE 会附上栈回溯；回溯只留给 panic。
/// run 返回时终端会话已经恢复，报错打印在普通屏幕上。
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn run() -> Result<()> {
    let matches = Args::command().get_matches();
    let args = Args::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let (allow_write, write_by_default) =
        write_layers(args.allow_write, matches.value_source("allow_write"));
    let home = Settings::home().context("无法确定 ahx 配置目录；请设置 AHX_HOME")?;
    let settings_path = args.config.clone().or_else(Settings::default_path);
    let settings = Settings::load(settings_path.as_deref(), args.config.is_some())?;
    let config = settings.resolve(Overrides {
        provider: args.provider,
        model: args.model,
        base_url: args.base_url,
        api_key: args.api_key,
        api_key_env: args.api_key_env,
        workspace: args.workspace,
        max_tool_rounds: args.max_tool_rounds,
        timeout_seconds: args.timeout_seconds,
        temperature: args.temperature,
        allow_write: write_by_default,
        no_motion: args.no_motion.then_some(true),
    })?;
    // /model 目录只含 settings 里的别名；切换时只带上与端点无关的调优参数。
    let tuning = models::Tuning {
        max_tool_rounds: args.max_tool_rounds,
        timeout_seconds: args.timeout_seconds,
        temperature: args.temperature,
    };
    let catalog = models::Catalog::new(settings, tuning);
    let current_model = catalog.position(&config.provider, &config.model);

    // 工具选择在进入全屏前完成，写错的名字直接报错退出。
    let selection = args.tools.as_deref().map(tools::split);
    let excluded = args
        .exclude_tools
        .as_deref()
        .map(tools::split)
        .unwrap_or_default();
    let choice = tools::Choice {
        default_tools: config.default_tools.as_deref(),
        tools: selection.as_deref(),
        exclude: &excluded,
        no_tools: args.no_tools,
        write_by_default: config.allow_write,
        allow_write,
    };
    let (registry, workspace) = registry(&config.workspace, &choice)?;

    let model = models::connect(&config)?;

    let project_dir = workspace.join(prompt::PROJECT_DIR);
    let sources = prompt::Sources {
        system: args.system_prompt.as_deref(),
        append: &args.append_system_prompt,
        project: &project_dir,
        global: &home,
    };
    let store = TrustStore::new(&home);
    let flag = match (args.approve, args.no_approve) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    };
    let trust = startup::Trust {
        flag,
        default: config.project_trust,
        store: &store,
        workspace: &workspace,
    };

    // 信任对话框需要全屏终端，所以先进会话，再装配提示词、创建 agent。
    let mut session = Session::enter()?;
    let mut input = EventStream::new();
    let Some(prompt) = startup::prepare(&mut session, &mut input, &sources, &trust).await? else {
        return Ok(());
    };
    let agent_config = AgentConfig {
        system_prompt: prompt.system,
        append_system_prompt: prompt.append,
        working_dir: workspace.clone(),
        max_tool_rounds: config.max_tool_rounds,
        temperature: config.temperature,
    };
    let mut app = App::new(
        Agent::new(model, registry, agent_config),
        workspace,
        config.no_motion,
    );
    app.prompt_sources = prompt.labels;
    app.catalog = catalog;
    app.current_model = current_model;
    if !prompt.skipped.is_empty() {
        let names: Vec<_> = prompt
            .skipped
            .iter()
            .filter_map(|path| path.file_name())
            .map(|name| name.to_string_lossy())
            .collect();
        app.notify(format!("未信任：已跳过 .ahx/{}", names.join("、")));
    }
    let result = run_loop(&mut session, &mut app, &mut input).await;
    app.shutdown().await;
    result
}

/// `--allow-write` 的层次取决于来源，返回（命令行显式给出，常驻覆盖）。
/// 写在命令行上时在 `--tools` 之后生效；来自 `AHX_ALLOW_WRITE` 时与设置里的 `allow_write`
/// 同层，只改默认选择，并按“环境变量 > settings”覆盖设置。
fn write_layers(flag: bool, source: Option<ValueSource>) -> (bool, Option<bool>) {
    let explicit = flag && source == Some(ValueSource::CommandLine);
    (explicit, (flag && !explicit).then_some(true))
}

/// 插件注册全部工具，再按 Pi 的规则选择；未选中的模型看不到，调用也按未知工具处理。
/// 返回注册表和规范化后的工作区根目录。
fn registry(workspace: &Path, choice: &tools::Choice) -> Result<(ToolRegistry, PathBuf)> {
    let plugin = WorkspacePlugin::new(workspace)?;
    let root = plugin.root().to_path_buf();
    let mut registry = ToolRegistry::new();
    registry.register_plugin(plugin)?;
    let selected = tools::select(registry.names(), &tools::DEFAULT_TOOLS, choice)?;
    registry.retain(|name| selected.iter().any(|keep| keep == name));
    Ok((registry, root))
}

async fn run_loop(session: &mut Session, app: &mut App, input: &mut EventStream) -> Result<()> {
    let mut next_frame = Instant::now();
    let mut dirty = true;
    while !app.should_quit {
        tokio::select! {
            incoming = input.next() => {
                let Some(event) = incoming else { break };
                app.handle_event(event?).await;
                dirty = true;
            }
            Some(event) = app.event_rx.recv() => {
                app.apply_event(event);
                app.drain_events();
                dirty = true;
            }
            _ = sleep_until(next_frame) => {
                let was_animating = app.animating();
                let had_toast = app.toast.is_some();
                app.tick();
                dirty |= app.reap_task().await;
                if dirty || was_animating || app.animating() || app.busy
                    || had_toast != app.toast.is_some()
                {
                    session.terminal.draw(|frame| ui::draw(frame, app))?;
                }
                dirty = false;
                next_frame = Instant::now() + Duration::from_millis(if app.animating() { 33 } else { 200 });
            }
        }
        if dirty {
            next_frame = next_frame.min(Instant::now() + Duration::from_millis(33));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Args, registry, tools::Choice, write_layers};
    use clap::{CommandFactory, parser::ValueSource};

    fn declared(choice: &Choice) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let (registry, _) = registry(dir.path(), choice).unwrap();
        let mut names: Vec<_> = registry
            .definitions()
            .iter()
            .map(|def| def.name.clone())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn default_registry_declares_read_ls_grep_only() {
        assert_eq!(declared(&Choice::default()), ["grep", "ls", "read"]);
        let dir = tempfile::tempdir().unwrap();
        let (read_only, _) = registry(dir.path(), &Choice::default()).unwrap();
        assert!(read_only.get("write").is_none());
        // 插件仍注册了 write，只是没选中。
        assert_eq!(read_only.names(), ["ls", "read", "grep", "write"]);
    }

    #[test]
    fn allow_write_and_tools_flags_reach_the_registry() {
        let writable = Choice {
            allow_write: true,
            ..Choice::default()
        };
        assert_eq!(declared(&writable), ["grep", "ls", "read", "write"]);

        let only = vec!["read".to_owned()];
        let read = Choice {
            tools: Some(&only),
            ..Choice::default()
        };
        assert_eq!(declared(&read), ["read"]);

        let dir = tempfile::tempdir().unwrap();
        let typo = vec!["nope".to_owned()];
        let error = registry(
            dir.path(),
            &Choice {
                tools: Some(&typo),
                ..Choice::default()
            },
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("'nope'"), "{error}");

        // 常驻写权限在白名单前让位。
        let persistent = Choice {
            tools: Some(&only),
            write_by_default: true,
            ..Choice::default()
        };
        assert_eq!(declared(&persistent), ["read"]);
    }

    #[test]
    fn allow_write_layer_follows_its_source() {
        assert_eq!(
            write_layers(true, Some(ValueSource::CommandLine)),
            (true, None)
        );
        assert_eq!(
            write_layers(true, Some(ValueSource::EnvVariable)),
            (false, Some(true))
        );
        assert_eq!(
            write_layers(false, Some(ValueSource::DefaultValue)),
            (false, None)
        );
        // 命令行上的 --allow-write 解析出来的来源是 CommandLine，与环境变量是否设置无关。
        let matches = Args::command()
            .try_get_matches_from(["ahx", "--allow-write"])
            .unwrap();
        assert_eq!(
            matches.value_source("allow_write"),
            Some(ValueSource::CommandLine)
        );
    }
}
