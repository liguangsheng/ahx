mod ask;
#[cfg(test)]
mod ask_tests;
mod commands;
mod complete;
#[cfg(test)]
mod complete_tests;
mod dialog;
mod events;
mod keys;
mod model;
#[cfg(test)]
mod model_tests;
mod mouse;
#[cfg(test)]
mod mouse_tests;
mod queue;
#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod session_tests;
mod sessions;
mod shell;
#[cfg(test)]
mod subagent_tests;
mod subagents;
#[cfg(test)]
mod tests;
pub(crate) mod tree;
#[cfg(test)]
mod tree_tests;

pub(crate) use ask::AskDialog;
pub(crate) use complete::Completion;
pub(crate) use dialog::{Dialog, ModelPicker, PAGE, ThinkingPicker, window};
pub(crate) use sessions::SessionPicker;

use crate::{
    editor::Editor,
    git::GitWatch,
    listing::Listing,
    meter::Meter,
    motion::Motion,
    selection::Selection,
    terminal::{Caret, Look},
    theme::{Display, Rgb, Theme, Token, thinking_token},
    transcript::{Header, Item, Position, Transcript},
    ui::light,
};
use ahx_host::{
    Agent, AgentEvent, AgentQueue, BashExecutionMessage, CancellationToken, ContextUsage,
    ImageContent, LastModel, Message, ModelCatalog, Questions, QueueSnapshot, SessionLog,
    SessionStore, Shell, Subagents, ThinkingLevel, TurnEndReason, Usage,
    view::{LiveView, PluginView},
};
use ratatui::{layout::Rect, style::Color, text::Line};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Mutex, mpsc},
    task::JoinHandle,
};

/// 滚动后滚动条再显示多久；“已复制”也显示这么久。
const TRANSIENT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(crate) struct InitialPrompt {
    pub(crate) content: String,
    pub(crate) images: Vec<ImageContent>,
}

/// 正在做什么，显示在输入框上边线。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Activity {
    Working,
    /// 压缩上下文，附带说明。
    Compacting(String),
    /// 请求失败，等一会儿重试。
    Retrying {
        attempt: usize,
        max_attempts: usize,
        seconds: u64,
    },
}

struct Retry {
    attempt: usize,
    max_attempts: usize,
    until: Instant,
}

/// 本会话累计的用量，显示在状态栏。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Spending {
    pub(crate) input: u64,
    pub(crate) output: u64,
    pub(crate) cache_read: u64,
    pub(crate) cache_write: u64,
    /// 美元；模型没有配置价格时不计。
    pub(crate) cost: f64,
}

/// 上一帧里各部分的位置，用来判断鼠标点在哪里。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Regions {
    pub(crate) chat: Rect,
    pub(crate) editor: Rect,
    pub(crate) menu: Rect,
    pub(crate) jump: Rect,
    pub(crate) scrollbar: Rect,
    /// 输入框第一行开头有几个字画成了提示符，不在 `editor` 里，例如 `!ls` 的 `!`。
    pub(crate) sign: usize,
}

/// 退出全屏去做的事，由主循环执行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Detour {
    /// 挂起到后台，`fg` 回来。
    Suspend,
    /// 用外部编辑器改输入框里的文字。
    Editor(String),
}

pub(crate) struct App {
    agent: Arc<Mutex<Agent>>,
    event_tx: mpsc::UnboundedSender<AgentEvent>,
    pub(crate) event_rx: mpsc::UnboundedReceiver<AgentEvent>,
    turn_task: Option<JoinHandle<()>>,
    pending_prompts: VecDeque<InitialPrompt>,
    cancel_token: Option<CancellationToken>,

    pub(crate) theme: Theme,
    pub(crate) motion: Motion,
    pub(crate) meter: Meter,
    pub(crate) transcript: Transcript,
    pub(crate) header: Header,
    pub(crate) editor: Editor,
    pub(crate) completion: Option<Completion>,
    pub(crate) dialog: Option<Dialog>,
    pub(crate) selection: Option<Selection>,
    /// 按住左键拖动的是什么。
    drag: Option<mouse::Drag>,
    last_click: Option<mouse::Click>,
    wheel: mouse::Wheel,
    pub(crate) regions: Regions,
    /// 上一帧对话区里的行，从上到下。
    pub(crate) visible: Vec<Position>,
    /// 上一帧对话区下面各行的文字，供鼠标选择。
    pub(crate) dock: Vec<Line<'static>>,
    /// 输入位置，画完后把终端光标放过去，输入法的候选框跟着它走。
    pub(crate) cursor: Option<(u16, u16)>,
    /// 右上角短暂显示的一句话。
    pub(crate) flash: Option<(String, Duration)>,
    scrolled_at: Option<Duration>,
    /// 最近一轮结束的时间，结尾那一行上有光扫过一次。
    settled_at: Option<Duration>,
    /// 指针停在对话区右边缘。
    hovering: bool,
    /// 指针在哪里；开始打字后不再理会。
    pointer: Option<(u16, u16)>,
    pub(crate) detour: Option<Detour>,
    /// 要响一声铃，由主循环执行。
    pub(crate) bell: bool,
    pub(crate) should_quit: bool,
    /// 上一次按 Ctrl-C 和 Esc 的时间，用来识别连按两次。
    last_interrupt: Option<Instant>,
    last_escape: Option<Instant>,
    /// 上一次在输入框里打字的时间。
    last_typed: Option<Instant>,

    pub(crate) expand_tools: bool,
    pub(crate) hide_thinking: bool,
    external_editor: Option<String>,
    pub(crate) thinking_level: ThinkingLevel,
    /// 当前模型支持的档位。
    thinking_levels: Vec<ThinkingLevel>,
    pub(crate) model: String,
    /// /model 可选的模型；当前模型不在目录里时 current_model 为 None。
    pub(crate) catalog: ModelCatalog,
    pub(crate) current_model: Option<usize>,
    /// 切换模型后记在这里，下次启动沿用；不需要记时为 None。
    pub(crate) last_model: Option<LastModel>,
    pub(crate) workspace: PathBuf,
    pub(crate) home: Option<PathBuf>,
    pub(crate) git: GitWatch,
    listing: Listing,
    /// 正在等文件清单，扫描完要补上 `@` 菜单。
    awaiting_files: bool,
    pub(crate) auto_compact: bool,
    pub(crate) context_usage: ContextUsage,
    pub(crate) spending: Spending,
    pub(crate) plugins: Vec<String>,
    live_views: Vec<LiveView>,
    /// 各插件的状态栏标签和面板，每次 tick 刷新。
    pub(crate) plugin_views: Vec<PluginView>,

    pub(crate) busy: bool,
    run_active: bool,
    turn_started: Option<Duration>,
    /// 本轮开始前已经累计等了用户多久，算用时要去掉之后等的部分。
    waited_before: Duration,
    compacting: Option<String>,
    retrying: Option<Retry>,
    /// 当前这条回复已经流式显示过内容，收到完整消息时不再重复。
    streamed: bool,
    agent_queue: AgentQueue,
    pub(crate) queued_messages: QueueSnapshot,
    /// 插件向用户提的问题。
    pub(crate) questions: Questions,
    subagents: Option<Subagents>,
    /// 用户刚中断过，后台送来的结果先留着，等他说话时一起送达。
    quiet: bool,

    pub(crate) shell: Shell,
    /// 正在执行的 `!` 命令。
    shell_run: Option<shell::Running>,
    pending_bash: Vec<BashExecutionMessage>,

    pub(crate) session_store: Option<SessionStore>,
    /// 会话的全部条目，和 `agent` 写的是同一份；`agent` 自己只留上下文用得到的。
    pub(crate) log: SessionLog,
    pub(crate) session_name: Option<String>,
    pub(crate) session_name_override: Option<String>,
    pub(crate) resume_on_start: bool,
}

impl App {
    pub(crate) fn new(
        agent: Agent,
        log: SessionLog,
        workspace: PathBuf,
        reduced_motion: bool,
    ) -> Self {
        let model = agent.model_name().to_owned();
        let thinking_level = agent.thinking_level();
        let thinking_levels = agent.thinking_settings().supported_levels();
        let context_usage = agent.context_usage();
        let plugins = agent
            .tools()
            .manifests()
            .iter()
            .map(|p| format!("{} · {}", p.name, p.version))
            .collect();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        Self {
            agent_queue: agent.queue_handle(),
            questions: Questions::default(),
            subagents: None,
            quiet: false,
            live_views: Vec::new(),
            plugin_views: Vec::new(),
            queued_messages: QueueSnapshot::default(),
            agent: Arc::new(Mutex::new(agent)),
            event_tx,
            event_rx,
            turn_task: None,
            pending_prompts: VecDeque::new(),
            cancel_token: None,
            theme: Theme::system(&Display::default()),
            motion: Motion::new(reduced_motion),
            meter: Meter::default(),
            transcript: Transcript::default(),
            header: Header::default(),
            editor: Editor::default(),
            completion: None,
            dialog: None,
            selection: None,
            drag: None,
            last_click: None,
            wheel: mouse::Wheel::default(),
            regions: Regions::default(),
            visible: Vec::new(),
            dock: Vec::new(),
            cursor: None,
            flash: None,
            scrolled_at: None,
            settled_at: None,
            hovering: false,
            pointer: None,
            detour: None,
            bell: false,
            should_quit: false,
            last_interrupt: None,
            last_escape: None,
            last_typed: None,
            expand_tools: false,
            hide_thinking: false,
            external_editor: None,
            thinking_level,
            thinking_levels,
            model,
            catalog: ModelCatalog::default(),
            current_model: None,
            last_model: None,
            git: GitWatch::new(workspace.clone()),
            listing: Listing::new(workspace.clone()),
            awaiting_files: false,
            workspace,
            home: dirs::home_dir(),
            auto_compact: true,
            context_usage,
            spending: Spending::default(),
            plugins,
            busy: false,
            run_active: false,
            turn_started: None,
            waited_before: Duration::ZERO,
            compacting: None,
            retrying: None,
            streamed: false,
            shell: Shell::default(),
            shell_run: None,
            pending_bash: Vec::new(),
            session_store: None,
            log,
            session_name: None,
            session_name_override: None,
            resume_on_start: false,
        }
    }

    pub(crate) fn set_initial_prompts(&mut self, prompts: Vec<InitialPrompt>) {
        self.pending_prompts.extend(prompts);
    }

    pub(crate) fn set_external_editor(&mut self, command: Option<String>) {
        self.external_editor = command;
    }

    pub(crate) fn start_next_initial_prompt(&mut self) -> bool {
        if self.busy || self.turn_task.is_some() || matches!(self.dialog, Some(Dialog::Sessions(_)))
        {
            return false;
        }
        if self.start_queued_turn() {
            return true;
        }
        let Some(prompt) = self.pending_prompts.pop_front() else {
            return false;
        };
        self.start_turn(prompt.content, prompt.images);
        true
    }

    /// 终端标题：会话名（有的话）和目录名。
    pub(crate) fn title(&self) -> String {
        let directory = self.workspace.file_name().unwrap_or_default();
        let directory = directory.to_string_lossy();
        match &self.session_name {
            Some(name) => format!("ahx - {name} - {directory}"),
            None => format!("ahx - {directory}"),
        }
    }

    /// 正在做什么；空闲时为 None。`!` 命令的进度显示在它自己的块里。
    pub(crate) fn activity(&self) -> Option<Activity> {
        if let Some(reason) = &self.compacting {
            return Some(Activity::Compacting(reason.clone()));
        }
        if let Some(retry) = &self.retrying {
            let left = retry.until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                return Some(Activity::Retrying {
                    attempt: retry.attempt,
                    max_attempts: retry.max_attempts,
                    seconds: left.as_secs() + u64::from(left.subsec_nanos() > 0),
                });
            }
        }
        self.busy.then_some(Activity::Working)
    }

    /// 本轮用了多久，等用户回答提问的时间不算。
    pub(crate) fn elapsed(&self) -> Duration {
        let Some(started) = self.turn_started else {
            return Duration::ZERO;
        };
        let waited = self.questions.waited().saturating_sub(self.waited_before);
        self.motion
            .now
            .saturating_sub(started)
            .saturating_sub(waited)
    }

    /// 输入框现在的颜色：跟着思考档位，写 `!` 命令时另用一种。不思考时没有自己的颜色。
    pub(crate) fn tone(&self) -> Token {
        match self.thinking_level {
            _ if self.editor.is_shell_command() => Token::BashMode,
            ThinkingLevel::Off => Token::Muted,
            level => thinking_token(level),
        }
    }

    /// 终端光标：主输入框里和提示符同色，别处用终端自己的颜色。
    pub(crate) fn caret(&self) -> Option<Caret> {
        let color = match self.theme.color(self.tone()) {
            Color::Rgb(r, g, b) if self.dialog.is_none() => Some(Rgb { r, g, b }),
            _ => None,
        };
        self.cursor.map(|at| Caret {
            at: at.into(),
            look: Look {
                color,
                blinks: !self.motion.reduced,
            },
        })
    }

    /// 正在编辑的输入框：主输入框，或者提问对话框里自己写的回答。
    pub(crate) fn editing(&mut self) -> &mut Editor {
        match &mut self.dialog {
            Some(Dialog::Ask(ask)) => &mut ask.own,
            _ => &mut self.editor,
        }
    }

    /// 需要持续重画：有东西在转，或者有短暂显示的内容还没消失。
    pub(crate) fn animating(&self) -> bool {
        // 提问对话框盖住了转圈的那一行，等上几小时也不用一直重画。
        let asking = matches!(self.dialog, Some(Dialog::Ask(_)));
        (self.busy && (!asking || self.transcript.ticking()))
            || self.shell_run.is_some()
            || self.flash.is_some()
            || self.settling().is_some()
            || self.just_scrolled()
            || self.meter.moving(self.motion.now)
            || matches!(self.drag, Some(mouse::Drag::Select { .. }))
    }

    /// 有光在走，或者刻度尺在滑，要画得比转圈密一些。
    pub(crate) fn glowing(&self) -> bool {
        !self.motion.reduced
            && (self.settling().is_some()
                || self.transcript.running()
                || self.flowing()
                || self.meter.moving(self.motion.now))
    }

    /// 输入框的边线上有光流过：正在做事，而且没有选择器盖住它。等着重试时不算。
    pub(crate) fn flowing(&self) -> bool {
        let working = matches!(
            self.activity(),
            Some(Activity::Working | Activity::Compacting(_))
        );
        working && self.dialog.is_none() && !self.motion.reduced
    }

    /// 一轮刚结束，结尾那一行上还有光在扫：扫了多久。
    pub(crate) fn settling(&self) -> Option<Duration> {
        let elapsed = self.motion.now.saturating_sub(self.settled_at?);
        (elapsed < light::ONCE && !self.motion.reduced).then_some(elapsed)
    }

    pub(crate) fn tick(&mut self) {
        self.queued_messages = self.agent_queue.snapshot();
        self.motion.tick();
        if self
            .flash
            .as_ref()
            .is_some_and(|(_, until)| self.motion.now >= *until)
        {
            self.flash = None;
        }
    }

    /// 接上插件一直显示的内容。
    pub(crate) fn set_live_views(&mut self, views: Vec<LiveView>) {
        self.live_views = views;
        self.poll_plugins();
    }

    /// 刷新插件显示的内容；有变化时返回 true，空闲时据此重绘。
    pub(crate) fn poll_plugins(&mut self) -> bool {
        let views: Vec<_> = self.live_views.iter().map(|view| view()).collect();
        let changed = views != self.plugin_views;
        self.plugin_views = views;
        changed
    }

    /// 收取后台任务的结果：git 状态和文件清单。返回是否需要重画。
    pub(crate) async fn poll_background(&mut self) -> bool {
        let mut changed = self.git.poll().await;
        if self.listing.poll().await && self.awaiting_files && self.dialog.is_none() {
            // 第一次输入 `@` 时清单还没好，到了再打开菜单。
            self.refresh_completion();
            changed = true;
        }
        changed
    }

    fn show_flash(&mut self, text: impl Into<String>) {
        self.flash = Some((text.into(), self.motion.now + TRANSIENT));
    }

    /// 刚滚动过，过一会儿就收起滚动条。
    fn just_scrolled(&self) -> bool {
        self.scrolled_at
            .is_some_and(|at| self.motion.now.saturating_sub(at) < TRANSIENT)
    }

    pub(crate) fn scrollbar_visible(&self) -> bool {
        self.just_scrolled() || self.scrollbar_active()
    }

    /// 指针在滚动条上，或者正拖着它。
    pub(crate) fn scrollbar_active(&self) -> bool {
        self.hovering || matches!(self.drag, Some(mouse::Drag::Scrollbar { .. }))
    }

    fn scroll(&mut self, rows: isize) {
        self.transcript.scroll_by(rows);
        self.scrolled_at = Some(self.motion.now);
    }

    pub(crate) fn drain_events(&mut self) {
        for _ in 0..256 {
            let Ok(event) = self.event_rx.try_recv() else {
                break;
            };
            self.apply_event(event);
        }
    }

    pub(crate) async fn reap_task(&mut self) -> bool {
        let Some(task) = self.turn_task.take_if(|task| task.is_finished()) else {
            return false;
        };
        let result = task.await;
        self.drain_events();
        if let Err(error) = result {
            let duration = self.elapsed();
            self.finish();
            self.transcript
                .push(Item::error(format!("请求任务异常：{error}")));
            let entry = self.agent.lock().await.record_turn_status(
                ahx_host::FAILED.into(),
                ahx_host::local_timestamp(),
                duration.as_millis() as u64,
                0,
                0,
            );
            self.apply_event(AgentEvent::EntryAppended { entry });
        } else if self.busy {
            self.finish();
            self.start_queued_turn();
        }
        self.flush_pending_bash().await;
        true
    }

    pub(crate) async fn shutdown(&mut self) {
        if let Some(cancellation) = &self.cancel_token {
            cancellation.cancel();
        }
        self.cancel_shell();
        if let Some(task) = self.turn_task.take() {
            let _ = task.await;
        }
        if let Some(subagents) = &self.subagents {
            subagents.shutdown().await;
        }
        if let Some(running) = self.shell_run.take() {
            running.finish().await;
        }
    }
}
