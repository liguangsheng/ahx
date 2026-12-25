mod ask;
#[cfg(test)]
mod ask_tests;
mod commands;
mod complete;
#[cfg(test)]
mod complete_tests;
mod conversation;
mod dialog;
mod events;
mod goal;
#[cfg(test)]
mod goal_tests;
#[cfg(test)]
mod job_tests;
mod job_view;
mod keys;
mod memory;
mod model;
#[cfg(test)]
mod model_tests;
mod mouse;
#[cfg(test)]
mod mouse_tests;
mod naming;
mod queue;
#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod session_tests;
mod sessions;
mod shell;
mod strict;
#[cfg(test)]
mod subagent_tests;
mod subagents;
#[cfg(test)]
mod tests;
pub(crate) mod tree;
#[cfg(test)]
mod tree_tests;
mod visit;
#[cfg(test)]
mod visit_tests;

pub(crate) use ask::AskDialog;
pub(crate) use complete::Completion;
pub(crate) use conversation::Conversation;
pub(crate) use dialog::{Dialog, ModelPicker, PAGE, ThinkingPicker, window};
pub(crate) use goal::GoalLine;
pub(crate) use job_view::JobView;
pub(crate) use mouse::Spot;
pub(crate) use sessions::SessionPicker;
pub(crate) use subagents::{Member, MemberKind, MemberState};
pub(crate) use visit::Visit;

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
    ImageContent, LastModel, Message, ModelCatalog, QueueSnapshot, SessionLog, SessionStore, Shell,
    Subagents, ThinkingLevel, TurnEndReason, Usage,
    goals::{self, Goal},
    jobs::Jobs,
    memories::Memory,
    names::Rename,
    view::{LiveView, PluginView, question::Questions},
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
    /// 后台的名单。
    pub(crate) roster: Rect,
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

    /// 主会话。
    pub(crate) main: Conversation,
    /// 正在看的子代理。
    pub(crate) visit: Option<Visit>,
    visits: visit::Visits,
    /// 正在看的后台命令，和 `visit` 不会同时有。
    pub(crate) viewed: Option<JobView>,
    pub(crate) theme: Theme,
    pub(crate) motion: Motion,
    pub(crate) completion: Option<Completion>,
    pub(crate) selection: Option<Selection>,
    /// 按住左键拖动的是什么。
    drag: Option<mouse::Drag>,
    last_click: Option<mouse::Click>,
    /// 按下左键时点到了名单里的什么，松开时才做。
    pressed: Option<Spot>,
    wheel: mouse::Wheel,
    pub(crate) regions: Regions,
    /// 上一帧名单里点了有反应的地方。
    pub(crate) spots: Vec<(Rect, Spot)>,
    /// 上一帧对话区里的行，从上到下。
    pub(crate) visible: Vec<Position>,
    /// 上一帧对话区下面各行的文字，供鼠标选择。
    pub(crate) dock: Vec<Line<'static>>,
    /// 输入位置，画完后把终端光标放过去，输入法的候选框跟着它走。
    pub(crate) cursor: Option<(u16, u16)>,
    /// 右上角短暂显示的一句话。
    pub(crate) flash: Option<(String, Duration)>,
    scrolled_at: Option<Duration>,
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
    /// 当前模型支持的档位。
    thinking_levels: Vec<ThinkingLevel>,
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
    pub(crate) spending: Spending,
    pub(crate) plugins: Vec<String>,
    live_views: Vec<LiveView>,
    /// 各插件的状态栏标签和面板，每次 tick 刷新。
    pub(crate) plugin_views: Vec<PluginView>,

    /// 本轮开始前已经累计等了用户多久，算用时要去掉之后等的部分。
    waited_before: Duration,
    agent_queue: AgentQueue,
    /// 插件向用户提的问题。
    pub(crate) questions: Questions,
    subagents: Option<Subagents>,
    /// 在后台跑的命令。
    pub(crate) jobs: Jobs,
    /// 子代理和命令的名单。
    pub(crate) roster: Vec<Member>,
    /// `/goal` 设下的目标。
    pub(crate) goal: Option<Goal>,
    /// 名单上面写着目标的那一行。
    pub(crate) goal_line: Option<GoalLine>,
    /// 这个项目的持久记忆；没打开时为 None。
    pub(crate) memory: Option<Memory>,
    /// `/strict` 要放进对话的约定，不一定存在。
    pub(crate) strict_rules: PathBuf,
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
    /// 给新会话起名，和 `/rename`。
    pub(crate) rename: Option<Rename>,
    pub(crate) resume_on_start: bool,
}

impl App {
    pub(crate) fn new(
        agent: Agent,
        log: SessionLog,
        workspace: PathBuf,
        reduced_motion: bool,
    ) -> Self {
        let mut main = Conversation::new(
            agent.model_name().to_owned(),
            agent.thinking_level(),
            agent.context_usage(),
        );
        main.header = Some(Header::default());
        let thinking_levels = agent.thinking_settings().supported_levels();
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
            jobs: Jobs::default(),
            roster: Vec::new(),
            goal: None,
            goal_line: None,
            memory: None,
            strict_rules: PathBuf::new(),
            quiet: false,
            live_views: Vec::new(),
            plugin_views: Vec::new(),
            agent: Arc::new(Mutex::new(agent)),
            event_tx,
            event_rx,
            turn_task: None,
            pending_prompts: VecDeque::new(),
            cancel_token: None,
            main,
            visit: None,
            visits: visit::Visits::default(),
            viewed: None,
            theme: Theme::system(&Display::default()),
            motion: Motion::new(reduced_motion),
            completion: None,
            selection: None,
            drag: None,
            last_click: None,
            pressed: None,
            wheel: mouse::Wheel::default(),
            regions: Regions::default(),
            spots: Vec::new(),
            visible: Vec::new(),
            dock: Vec::new(),
            cursor: None,
            flash: None,
            scrolled_at: None,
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
            thinking_levels,
            catalog: ModelCatalog::default(),
            current_model: None,
            last_model: None,
            git: GitWatch::new(workspace.clone()),
            listing: Listing::new(workspace.clone()),
            awaiting_files: false,
            workspace,
            home: dirs::home_dir(),
            auto_compact: true,
            spending: Spending::default(),
            plugins,
            waited_before: Duration::ZERO,
            shell: Shell::default(),
            shell_run: None,
            pending_bash: Vec::new(),
            session_store: None,
            log,
            session_name: None,
            session_name_override: None,
            rename: None,
            resume_on_start: false,
        }
    }

    pub(crate) fn set_initial_prompts(&mut self, prompts: Vec<InitialPrompt>) {
        self.pending_prompts.extend(prompts);
    }

    pub(crate) fn set_external_editor(&mut self, command: Option<String>) {
        self.external_editor = command;
    }

    pub(crate) async fn start_next_initial_prompt(&mut self) -> bool {
        let choosing = matches!(self.main.dialog, Some(Dialog::Sessions(_)));
        if self.main.busy || self.turn_task.is_some() || choosing {
            return false;
        }
        if self.start_queued_turn() {
            return true;
        }
        let Some(prompt) = self.pending_prompts.pop_front() else {
            return false;
        };
        match goals::Command::read(&prompt.content) {
            Some(command) => self.goal_command(command).await,
            None => self.start_turn(prompt.content, prompt.images),
        }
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

    /// 正在看的那一段对话：主会话，或者进去看的子代理。看后台命令时还是主会话，
    /// 对话区里画的另见 [`App::page`]。
    pub(crate) fn here(&self) -> &Conversation {
        match &self.visit {
            Some(visit) => &visit.conversation,
            None => &self.main,
        }
    }

    pub(crate) fn here_mut(&mut self) -> &mut Conversation {
        match &mut self.visit {
            Some(visit) => &mut visit.conversation,
            None => &mut self.main,
        }
    }

    /// 正在看的这一段，本轮用了多久。
    pub(crate) fn elapsed(&self) -> Duration {
        match &self.visit {
            Some(visit) => visit.conversation.elapsed(self.motion.now),
            None => self.main_elapsed(),
        }
    }

    /// 主会话本轮用了多久，等用户回答提问的时间不算。
    pub(crate) fn main_elapsed(&self) -> Duration {
        let waited = self.questions.waited().saturating_sub(self.waited_before);
        self.main.elapsed(self.motion.now).saturating_sub(waited)
    }

    /// 终端光标：主输入框里和提示符同色，别处用终端自己的颜色。
    pub(crate) fn caret(&self) -> Option<Caret> {
        let here = self.here();
        let color = match self.theme.color(here.tone()) {
            Color::Rgb(r, g, b) if here.dialog.is_none() => Some(Rgb { r, g, b }),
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

    /// 需要持续重画：有东西在转，或者有短暂显示的内容还没消失。
    pub(crate) fn animating(&self) -> bool {
        let here = self.here();
        // 提问对话框盖住了转圈的那一行，等上几小时也不用一直重画。
        let asking = matches!(here.dialog, Some(Dialog::Ask(_)));
        (here.busy && (!asking || here.transcript.ticking()))
            // 名单第一行写着主会话用了多久。
            || self.visit.is_some() && self.main.busy
            || self.shell_run.is_some()
            || self.flash.is_some()
            || self.settling().is_some()
            || self.just_scrolled()
            || here.meter.moving(self.motion.now)
            || matches!(self.drag, Some(mouse::Drag::Select { .. }))
    }

    /// 有光在走，或者刻度尺在滑，要画得比转圈密一些。
    pub(crate) fn glowing(&self) -> bool {
        let here = self.here();
        !self.motion.reduced
            && (self.settling().is_some()
                || here.transcript.running()
                || self.flowing()
                || here.meter.moving(self.motion.now))
    }

    /// 输入框的边线上有光流过：正在做事，而且没有选择器盖住它。等着重试时不算。
    pub(crate) fn flowing(&self) -> bool {
        let here = self.here();
        let working = matches!(
            here.activity(),
            Some(Activity::Working | Activity::Compacting(_))
        );
        working && here.dialog.is_none() && !self.motion.reduced
    }

    /// 一轮刚结束，结尾那一行上还有光在扫：扫了多久。
    pub(crate) fn settling(&self) -> Option<Duration> {
        let elapsed = self.here().since_settled(self.motion.now)?;
        (elapsed < light::ONCE && !self.motion.reduced).then_some(elapsed)
    }

    pub(crate) fn tick(&mut self) {
        self.main.queued_messages = self.agent_queue.snapshot();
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
        if self.listing.poll().await && self.awaiting_files && self.here().dialog.is_none() {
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
        self.page_mut().scroll_by(rows);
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
            let duration = self.main_elapsed();
            self.finish();
            self.main
                .transcript
                .push(Item::error(format!("请求任务异常：{error}")));
            let entry = self.agent.lock().await.record_turn_status(
                ahx_host::FAILED.into(),
                ahx_host::local_timestamp(),
                duration.as_millis() as u64,
                0,
                0,
            );
            self.apply_event(AgentEvent::EntryAppended { entry });
        } else if self.main.busy {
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
        if let Some(rename) = &self.rename {
            rename.leave().await;
        }
        // 不急着送的先记下来，例如刚去掉了目标：不记的话，续接时它又回来了。
        self.agent.lock().await.settle_notices(|_| {});
        let subagents = async {
            if let Some(subagents) = &self.subagents {
                subagents.shutdown().await;
            }
        };
        tokio::join!(subagents, self.jobs.shutdown());
        if let Some(running) = self.shell_run.take() {
            running.finish().await;
        }
    }
}
