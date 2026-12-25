mod app;
mod clipboard;
mod editor;
mod files;
mod git;
mod listing;
mod meter;
mod motion;
mod selection;
mod signals;
mod startup;
mod terminal;
#[cfg(test)]
mod test_support;
mod text;
mod theme;
mod transcript;
mod ui;

use ahx_host::{
    Agent, AgentEvent, CancellationToken, JsonEventEncoder, Message, PromptSource, StartupOptions,
    TrustDecider, TrustDecision, TrustPrompt, TurnEndReason,
    goals::{self, Goal},
    prepare,
};
use anyhow::{Context, Result, bail};
use app::{App, Detour, InitialPrompt};
use clap::{CommandFactory, FromArgMatches, Parser, ValueEnum};
use crossterm::event::EventStream;
use futures::StreamExt;
use serde_json::Value;
use signals::{ExitSignals, HANGUP};
use std::{
    io::{self, BufWriter, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};
use terminal::Session;
use theme::Theme;
use tokio::time::{Instant, sleep_until};
use transcript::{Header, Item};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum OutputMode {
    #[default]
    Text,
    Json,
}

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
    #[arg(long, help = "Disable AGENTS.md and CLAUDE.md discovery")]
    no_context_files: bool,
    #[arg(
        long = "skill",
        value_name = "PATH",
        help = "Load a skill file or directory (repeatable)"
    )]
    skills: Vec<PathBuf>,
    #[arg(
        long,
        help = "Disable discovered skills; explicit --skill paths still load"
    )]
    no_skills: bool,
    #[arg(
        long,
        conflicts_with = "fork_session",
        help = "Use an in-memory session that is not persisted"
    )]
    no_session: bool,
    #[arg(
        short = 'c',
        long = "continue",
        conflicts_with = "fork_session",
        help = "Continue the most recent session for this directory"
    )]
    continue_session: bool,
    #[arg(
        short = 'r',
        long = "resume",
        conflicts_with = "fork_session",
        help = "Open the session selector"
    )]
    resume_session: bool,
    #[arg(
        long,
        value_name = "PATH|ID",
        help = "Open a session by path or ID prefix"
    )]
    session: Option<String>,
    #[arg(
        long = "fork",
        conflicts_with_all = ["continue_session", "resume_session", "session", "no_session"],
        value_name = "PATH|ID",
        help = "Fork a session by path or ID prefix"
    )]
    fork_session: Option<String>,
    #[arg(
        short = 'n',
        long = "name",
        value_name = "NAME",
        help = "Set the session display name"
    )]
    session_name: Option<String>,
    #[arg(long, value_name = "DIR", help = "Override session storage directory")]
    session_dir: Option<PathBuf>,
    #[arg(long)]
    temperature: Option<f32>,
    #[arg(long, value_parser = parse_thinking_level)]
    thinking: Option<ahx_host::ThinkingLevel>,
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
    #[arg(long, env = "AHX_CONFIG", help = "Use a specific settings.json")]
    config: Option<PathBuf>,
    #[arg(short = 'p', long, help = "Print the final assistant reply and exit")]
    print: bool,
    #[arg(long, value_enum, default_value = "text", value_name = "MODE")]
    mode: OutputMode,
    #[arg(value_name = "MESSAGE", num_args = 0..)]
    messages: Vec<String>,
}

fn parse_thinking_level(value: &str) -> Result<ahx_host::ThinkingLevel, String> {
    value.parse()
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn run() -> Result<ExitCode> {
    let matches = Args::command().get_matches();
    let args = Args::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let stdin = io::stdin();
    let stdin_is_terminal = stdin.is_terminal();
    let mode = choose_mode(
        args.print,
        args.mode,
        stdin_is_terminal,
        io::stdout().is_terminal(),
    );
    let piped_input = if stdin_is_terminal {
        None
    } else {
        let mut input = String::new();
        (&stdin)
            .read_to_string(&mut input)
            .context("读取 stdin 失败")?;
        (!input.is_empty()).then_some(input)
    };
    let messages = files::prepare_initial_prompts(
        piped_input,
        args.messages,
        &args.workspace.clone().unwrap_or(std::env::current_dir()?),
    )?;
    if args
        .session_name
        .as_deref()
        .is_some_and(|name| name.trim().is_empty())
    {
        bail!("--name requires a non-empty value");
    }
    if mode != InterfaceMode::Tui && args.resume_session {
        bail!("--resume 需要全屏交互终端；打印/JSON 模式请用 --continue 或 --session");
    }
    if mode != InterfaceMode::Tui && messages.is_empty() {
        bail!("打印和 JSON 模式需要消息参数或 stdin 输入");
    }
    let options = StartupOptions {
        home: None,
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
        no_context_files: args.no_context_files,
        skills: args.skills,
        no_skills: args.no_skills,
        no_session: args.no_session,
        session_dir: args.session_dir,
        continue_session: args.continue_session,
        resume_session: args.resume_session,
        session: args.session,
        fork_session: args.fork_session,
        session_name: args.session_name,
        interactive: mode == InterfaceMode::Tui,
        temperature: args.temperature,
        thinking_level: args.thinking,
        tools: args.tools,
        exclude_tools: args.exclude_tools,
        no_tools: args.no_tools,
        no_motion: args.no_motion.then_some(true),
    };
    match mode {
        InterfaceMode::Tui => run_tui(options, messages).await,
        InterfaceMode::Print => run_print(options, messages).await,
        InterfaceMode::Json => run_json(options, messages).await,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterfaceMode {
    Tui,
    Print,
    Json,
}

fn choose_mode(
    print: bool,
    mode: OutputMode,
    stdin_is_terminal: bool,
    stdout_is_terminal: bool,
) -> InterfaceMode {
    if mode == OutputMode::Json {
        InterfaceMode::Json
    } else if print || !stdin_is_terminal || !stdout_is_terminal {
        InterfaceMode::Print
    } else {
        InterfaceMode::Tui
    }
}

struct NonInteractiveTrust;

#[ahx_host::async_trait]
impl TrustDecider for NonInteractiveTrust {
    async fn decide(&mut self, _: TrustPrompt) -> Result<TrustDecision> {
        Ok(TrustDecision::Skip)
    }
}

async fn prepare_noninteractive(options: StartupOptions) -> Result<Option<ahx_host::PreparedHost>> {
    let mut trust = NonInteractiveTrust;
    prepare(options, &mut trust).await
}

async fn run_tui(options: StartupOptions, messages: Vec<InitialPrompt>) -> Result<ExitCode> {
    let mut trust_dialog = startup::TrustDialog::default();
    let Some(prepared) = prepare(options, &mut trust_dialog).await? else {
        return Ok(ExitCode::SUCCESS);
    };
    let (mut session, mut input) = trust_dialog.into_session()?;
    let header = Header {
        context: prepared
            .prompt_sources
            .iter()
            .map(|source| prompt_source_label(source, &prepared.workspace))
            .collect(),
        skills: prepared.skills,
        roles: prepared.roles,
        tools: prepared
            .agent
            .tools()
            .definitions()
            .iter()
            .map(|tool| tool.name.clone())
            .collect(),
        plugins: prepared
            .agent
            .plugins()
            .manifests()
            .into_iter()
            .map(|plugin| format!("{} v{}", plugin.name, plugin.version))
            .collect(),
    };
    let mut app = App::new(
        prepared.agent,
        prepared.session_log,
        prepared.workspace,
        prepared.no_motion,
    );
    let interface = prepared.interface;
    let (theme, theme_problem) = Theme::load(
        interface.theme.as_deref(),
        &session.display,
        &prepared.themes_dir,
    );
    app.theme = theme;
    app.hide_thinking = interface.hide_thinking_block;
    app.set_external_editor(interface.external_editor);
    app.main.header = Some(header);
    app.questions = prepared.questions;
    app.set_live_views(prepared.live_views);
    app.set_subagents(prepared.subagents);
    app.jobs = prepared.jobs;
    app.goal = Some(prepared.goal);
    app.memory = prepared.memory;
    app.rename = Some(prepared.rename);
    app.strict_rules = prepared.strict_rules;
    app.auto_compact = prepared.auto_compact;
    app.shell = prepared.shell;
    app.session_store = Some(prepared.session_store);
    app.session_name = prepared.session_name;
    app.session_name_override = prepared.session_name_override;
    app.resume_on_start = prepared.resume_on_start;
    app.current_model = prepared.current_model;
    app.last_model = prepared.last_model;
    app.catalog = prepared.catalog;
    app.show_session().await;
    app.total_usage(&prepared.replies);

    let mut warnings: Vec<String> = theme_problem.into_iter().collect();
    warnings.extend(prepared.model_warnings);
    warnings.extend(prepared.thinking_warning);
    if !prepared.skipped_prompt_files.is_empty() {
        warnings.push(skipped_prompt_message(&prepared.skipped_prompt_files));
    }
    warnings.extend(prepared.file_warnings);
    for warning in warnings {
        app.main.transcript.push(Item::warning(warning));
    }
    app.main.editor.set_text(&session.typed);
    app.set_initial_prompts(messages);
    if prepared.resume_on_start {
        app.open_resume_picker();
    } else {
        app.start_next_initial_prompt().await;
    }
    // 第一段代码出现时再载入语法会卡一下，提前在后台做。
    tokio::task::spawn_blocking(text::warm_up);
    let mut signals = ExitSignals::listen().context("监听退出信号失败")?;
    let result = run_loop(&mut session, &mut app, &mut input, &mut signals).await;
    app.shutdown().await;
    // 先离开全屏，下面的话才会留在屏幕上。
    drop(session);
    let signal = match result {
        // 终端关掉时，可能先画不上去，再收到信号。
        Err(_) if terminal::gone() => Some(HANGUP),
        result => result?,
    };
    if signal.is_none()
        && let Some(command) = app.resume_command()
    {
        // 命令单独占一行，方便三击选中。
        println!("\x1b[2mTo resume this session:\x1b[0m\n{command}");
    }
    Ok(signal.map_or(ExitCode::SUCCESS, ExitCode::from))
}

async fn run_print(options: StartupOptions, messages: Vec<InitialPrompt>) -> Result<ExitCode> {
    let Some(prepared) = prepare_noninteractive(options).await? else {
        return Ok(ExitCode::SUCCESS);
    };
    warn_skipped_prompts(&prepared.skipped_prompt_files);
    for warning in &prepared.file_warnings {
        eprintln!("Warning: {warning}");
    }
    for warning in prepared
        .model_warnings
        .iter()
        .chain(&prepared.thinking_warning)
    {
        eprintln!("Warning: {warning}");
    }
    let mut agent = prepared.agent;
    let goal = prepared.goal;
    let mut signals = ExitSignals::listen().context("监听退出信号失败")?;
    let mut final_text = String::new();
    let mut end_reason = TurnEndReason::Completed;
    let mut interrupted = None;
    let mut unmet = None;
    for prompt in messages {
        let answer = |text: &str| writeln!(io::stdout(), "{text}");
        let Some(input) = read_input(prompt, &goal, &mut agent, answer)? else {
            continue;
        };
        let mut assistant_text = String::new();
        let (result, signal) = run_turn_with_signals(&mut agent, &input, &mut signals, |event| {
            match &event {
                AgentEvent::RetryStarted {
                    attempt,
                    max_attempts,
                    delay_ms,
                    error_message,
                } => eprintln!(
                    "重试 {attempt}/{max_attempts}：{delay_ms} ms 后重试：{error_message}"
                ),
                AgentEvent::RetryFinished {
                    success: false,
                    final_error: Some(error),
                    ..
                } => eprintln!("重试结束：{error}"),
                _ => {}
            }
            if let AgentEvent::MessageAdded {
                message: Message::Assistant(message),
            } = event
            {
                assistant_text = message.text();
            }
        })
        .await;
        final_text = assistant_text;
        end_reason = result.end_reason;
        unmet = match goal.outcome() {
            Some(goals::Outcome::Unmet(reason)) => Some(reason),
            _ => None,
        };
        if signal.is_some() {
            interrupted = signal;
            end_reason = TurnEndReason::Interrupted;
            break;
        }
    }
    if !final_text.is_empty()
        && matches!(
            end_reason,
            TurnEndReason::Completed | TurnEndReason::Length | TurnEndReason::ToolRoundLimit
        )
    {
        let mut stdout = io::stdout().lock();
        stdout.write_all(final_text.as_bytes())?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
    }
    Ok(print_exit_code(&end_reason, interrupted, unmet))
}

/// 打印和 JSON 模式里要跑的一轮。
enum Input {
    Prompt(InitialPrompt),
    /// 要说的已经排着，例如刚设下的目标。
    Queued,
}

/// 认出 `/goal`，别的都是对模型说的。不用问模型的当场用 `answer` 回答，返回 None。
fn read_input(
    prompt: InitialPrompt,
    goal: &Goal,
    agent: &mut Agent,
    answer: impl FnOnce(&str) -> io::Result<()>,
) -> Result<Option<Input>> {
    let Some(command) = goals::Command::read(&prompt.content) else {
        return Ok(Some(Input::Prompt(prompt)));
    };
    let text = match command.map_err(anyhow::Error::msg)? {
        goals::Command::Set(condition) => {
            goal.set(&condition);
            return Ok(Some(Input::Queued));
        }
        goals::Command::Show => goal.status().map(|status| status.to_string()),
        goals::Command::Clear => {
            let removed = goal.clear();
            agent.settle_notices(|_| {});
            removed.map(|goal| format!("已去掉目标：{goal}"))
        }
    };
    answer(text.as_deref().unwrap_or("没有目标"))?;
    Ok(None)
}

async fn run_json(options: StartupOptions, messages: Vec<InitialPrompt>) -> Result<ExitCode> {
    let Some(prepared) = prepare_noninteractive(options).await? else {
        return Ok(ExitCode::SUCCESS);
    };
    warn_skipped_prompts(&prepared.skipped_prompt_files);
    for warning in &prepared.file_warnings {
        eprintln!("Warning: {warning}");
    }
    for warning in prepared
        .model_warnings
        .iter()
        .chain(&prepared.thinking_warning)
    {
        eprintln!("Warning: {warning}");
    }
    let mut agent = prepared.agent;
    let goal = prepared.goal;
    let mut stdout = BufWriter::new(io::stdout());
    write_json_line(&mut stdout, &prepared.session_header)?;

    let mut encoder = JsonEventEncoder::default();
    let mut signals = ExitSignals::listen().context("监听退出信号失败")?;
    let mut interrupted = None;
    for prompt in messages {
        let answer = |text: &str| writeln!(io::stderr(), "{text}");
        let Some(input) = read_input(prompt, &goal, &mut agent, answer)? else {
            continue;
        };
        let mut output_error = None;
        let (_result, signal) = run_turn_with_signals(&mut agent, &input, &mut signals, |event| {
            if output_error.is_some() {
                return;
            }
            for record in encoder.event(&event) {
                if let Err(error) = write_json_line(&mut stdout, &record) {
                    output_error = Some(error);
                    break;
                }
            }
        })
        .await;
        if let Some(error) = output_error {
            return Err(error);
        }
        if signal.is_some() {
            interrupted = signal;
            break;
        }
    }
    stdout.flush()?;
    Ok(interrupted.map_or(ExitCode::SUCCESS, ExitCode::from))
}

/// 运行一轮；收到退出信号时取消并等它收尾，同时返回对应的退出码。
async fn run_turn_with_signals(
    agent: &mut Agent,
    input: &Input,
    signals: &mut ExitSignals,
    emit: impl FnMut(AgentEvent) + Send,
) -> (ahx_host::TurnResult, Option<u8>) {
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let turn = async move {
        match input {
            Input::Prompt(InitialPrompt { content, images }) => {
                let images = images.clone();
                agent
                    .run_turn_with_images(content, images, token, emit)
                    .await
            }
            Input::Queued => {
                let turn = agent.run_queued(token, emit).await;
                turn.expect("刚排进去")
            }
        }
    };
    tokio::pin!(turn);
    tokio::select! {
        biased;
        code = signals.recv() => {
            cancellation.cancel();
            (turn.await, Some(code))
        }
        result = &mut turn => (result, None),
    }
}

/// `unmet`：设了目标，最后没有达成，附带原因。也算失败，脚本才分得出来。
fn print_exit_code(
    reason: &TurnEndReason,
    interrupted: Option<u8>,
    unmet: Option<String>,
) -> ExitCode {
    if let Some(code) = interrupted {
        // 可能就是终端关掉了，写不出去也照样用约定的退出码。
        let _ = writeln!(io::stderr(), "已中断");
        return ExitCode::from(code);
    }
    match reason {
        TurnEndReason::Completed => match unmet {
            Some(reason) => {
                eprintln!("目标没有达成：{reason}");
                ExitCode::FAILURE
            }
            None => ExitCode::SUCCESS,
        },
        TurnEndReason::Error { message } => {
            eprintln!("Error: {message}");
            ExitCode::FAILURE
        }
        TurnEndReason::Length => {
            eprintln!("Warning: 回复达到长度上限，输出为部分内容");
            ExitCode::FAILURE
        }
        TurnEndReason::ToolRoundLimit => {
            eprintln!("Warning: 达到工具轮数上限，本轮未完成");
            ExitCode::FAILURE
        }
        TurnEndReason::Interrupted => {
            eprintln!("已中断");
            ExitCode::from(130)
        }
    }
}

fn warn_skipped_prompts(files: &[PathBuf]) {
    if !files.is_empty() {
        eprintln!("Warning: {}", skipped_prompt_message(files));
    }
}

fn skipped_prompt_message(files: &[PathBuf]) -> String {
    let names: Vec<_> = files
        .iter()
        .map(|path| {
            if path.file_name().is_some_and(|name| name == "skills") {
                path.display().to_string()
            } else {
                format!(
                    ".ahx/{}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )
            }
        })
        .collect();
    format!("未信任：已跳过 {}", names.join("、"))
}

fn write_json_line(writer: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *writer, value).context("写入 JSON 事件失败")?;
    writer.write_all(b"\n").context("写入 JSONL 换行失败")?;
    writer.flush().context("刷新 JSONL 输出失败")?;
    Ok(())
}

/// 工作区里的文件写相对路径，其余写完整路径，例如 `AGENTS.md`、`~/.ahx/AGENTS.md`。
fn prompt_source_label(source: &PromptSource, workspace: &Path) -> String {
    match source {
        PromptSource::File(path) => match path.strip_prefix(workspace) {
            Ok(relative) => relative.display().to_string(),
            Err(_) => ui::home_path(path),
        },
        PromptSource::Argument(flag) => flag.clone(),
    }
}

/// 有内容更新时两帧之间的最短间隔；没有更新时，有光在扫、只有转圈和完全空闲时的间隔。
/// 看着在跑的命令时也按转圈的间隔去读它的输出，读到了才重画。
const FRAME: Duration = Duration::from_millis(33);
const LIGHT: Duration = Duration::from_millis(50);
const ANIMATION: Duration = Duration::from_millis(80);
const IDLE: Duration = Duration::from_millis(200);

/// 收到退出信号时返回对应的退出码，用户主动退出时返回 None。
async fn run_loop(
    session: &mut Session,
    app: &mut App,
    input: &mut EventStream,
    signals: &mut ExitSignals,
) -> Result<Option<u8>> {
    let mut next_frame = Instant::now();
    let mut dirty = true;
    let mut title = String::new();
    while !app.should_quit {
        tokio::select! {
            code = signals.recv() => return Ok(Some(code)),
            incoming = input.next() => {
                let Some(event) = incoming else { break };
                dirty |= app.handle_event(event?).await;
            }
            Some(event) = app.event_rx.recv() => {
                app.apply_event(event);
                app.drain_events();
                dirty = true;
            }
            _ = sleep_until(next_frame) => {
                if terminal::gone() {
                    return Ok(Some(HANGUP));
                }
                let was_animating = app.animating();
                app.tick();
                dirty |= app.poll_plugins();
                dirty |= app.poll_goal();
                dirty |= app.poll_name();
                dirty |= app.poll_subagents().await;
                dirty |= app.poll_questions();
                if std::mem::take(&mut app.bell) {
                    session.ring();
                }
                dirty |= app.poll_shell().await;
                dirty |= app.poll_background().await;
                dirty |= app.reap_task().await;
                dirty |= app.start_next_initial_prompt().await;
                dirty |= app.settle_notices().await;
                if dirty || was_animating || app.animating() {
                    session.draw(|frame| {
                        ui::draw(frame, app);
                        app.caret()
                    })?;
                }
                if app.title() != title {
                    title = app.title();
                    session.set_title(&title);
                }
                dirty = false;
                next_frame = Instant::now()
                    + match app.animating() {
                        true if app.glowing() => LIGHT,
                        true => ANIMATION,
                        false if app.watching_output() => ANIMATION,
                        false => IDLE,
                    };
            }
        }
        if let Some(detour) = app.detour.take() {
            // 读键盘的线程要先停下，否则会和外部程序抢输入。
            drop(std::mem::replace(input, EventStream::new()));
            match detour {
                Detour::Suspend => session.suspend()?,
                Detour::Editor(command) => {
                    session.pause()?;
                    println!("Launching external editor: {command}");
                    println!("ahx will resume when the editor exits.");
                    let draft = app.here_mut().editing().expanded();
                    let edited = signals.lend(files::edit(&command, &draft)).await;
                    session.resume()?;
                    match edited {
                        Ok(text) => app.here_mut().editing().set_text(&text),
                        Err(error) => app.here_mut().transcript.status(error.to_string()),
                    }
                }
            }
            dirty = true;
        }
        if dirty {
            next_frame = next_frame.min(Instant::now() + FRAME);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::Args;
    use clap::Parser;

    #[test]
    fn removed_allow_write_flag_is_rejected() {
        let error = Args::try_parse_from(["ahx", "--allow-write"])
            .expect_err("removed flag is not accepted");
        assert!(error.to_string().contains("unexpected argument"));
    }
}
