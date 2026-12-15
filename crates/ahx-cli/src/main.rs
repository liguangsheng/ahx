mod app;
mod fuzzy;
mod motion;
mod startup;
mod terminal;
#[cfg(test)]
mod test_support;
mod ui;

use ahx_host::{PromptSource, PromptSourceKind, StartupOptions, prepare};
use anyhow::Result;
use app::App;
use clap::{CommandFactory, FromArgMatches, Parser, parser::ValueSource};
use crossterm::event::EventStream;
use futures::StreamExt;
use std::{path::PathBuf, process::ExitCode, time::Duration};
use terminal::Session;
use tokio::time::{Instant, sleep_until};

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
    let (allow_write, allow_write_by_default) =
        write_layers(args.allow_write, matches.value_source("allow_write"));
    let options = StartupOptions {
        config_path: args.config,
        provider: args.provider,
        model: args.model,
        base_url: args.base_url,
        api_key: args.api_key,
        api_key_env: args.api_key_env,
        workspace: args.workspace,
        max_tool_rounds: args.max_tool_rounds,
        timeout_seconds: args.timeout_seconds,
        system_prompt: args.system_prompt,
        append_system_prompt: args.append_system_prompt,
        trust_project_files: match (args.approve, args.no_approve) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        },
        temperature: args.temperature,
        allow_write_by_default,
        allow_write,
        tools: args.tools,
        exclude_tools: args.exclude_tools,
        no_tools: args.no_tools,
        no_motion: args.no_motion.then_some(true),
    };
    let mut trust_dialog = startup::TrustDialog::default();
    let Some(prepared) = prepare(options, &mut trust_dialog).await? else {
        return Ok(());
    };
    let (mut session, mut input) = trust_dialog.into_session()?;
    let mut app = App::new(prepared.agent, prepared.workspace, prepared.no_motion);
    app.prompt_sources = prepared
        .prompt_sources
        .iter()
        .map(prompt_source_label)
        .collect();
    app.catalog = prepared.catalog;
    app.current_model = prepared.current_model;
    if !prepared.skipped_prompt_files.is_empty() {
        let names: Vec<_> = prepared
            .skipped_prompt_files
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

fn prompt_source_label(source: &PromptSource) -> String {
    match source.origin {
        PromptSourceKind::CommandLine => match (source.argument.as_deref(), source.name.is_empty())
        {
            (Some(argument), true) => argument.to_owned(),
            (Some(argument), false) => format!("{argument} · {}", source.name),
            (None, _) => source.name.clone(),
        },
        PromptSourceKind::Project => format!("{} · 项目", source.name),
        PromptSourceKind::Global => format!("{} · 全局", source.name),
    }
}

/// `--allow-write` 的层次取决于来源，返回（命令行显式给出，常驻覆盖）。
/// 写在命令行上时在 `--tools` 之后生效；来自 `AHX_ALLOW_WRITE` 时与设置里的 `allow_write`
/// 同层，只改默认选择，并按“环境变量 > settings”覆盖设置。
fn write_layers(flag: bool, source: Option<ValueSource>) -> (bool, Option<bool>) {
    let explicit = flag && source == Some(ValueSource::CommandLine);
    (explicit, (flag && !explicit).then_some(true))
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
    use super::{Args, write_layers};
    use clap::{CommandFactory, parser::ValueSource};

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
