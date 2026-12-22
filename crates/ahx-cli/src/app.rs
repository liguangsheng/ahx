mod complete;
mod events;
mod keys;
mod model;
mod queue;
#[cfg(test)]
mod queue_tests;
mod sessions;
#[cfg(test)]
mod tests;
pub(crate) mod tree;
#[cfg(test)]
mod tree_tests;

use crate::motion::Motion;
use ahx_host::{
    Agent, AgentEvent, AgentQueue, BashExecutionMessage, CancellationToken, ContextUsage,
    ImageContent, Message, ModelCatalog, PluginView, Plugins, QueueSnapshot, SessionStore,
    SessionSummary, StopReason, ThinkingLevel, TurnEndReason,
};
use ratatui_textarea::{TextArea, WrapMode};
use std::{collections::VecDeque, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, mpsc},
    task::JoinHandle,
};

/// 上一轮的结局，用于生成会话流状态消息。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Outcome {
    #[default]
    Done,
    Cancelled,
    Failed,
}

// 流式回复被打断时的内部标记；界面只用它给色条上色，不显示文字。
pub(crate) const CANCELLED: &str = "cancelled";
pub(crate) const FAILED: &str = "failed";
const INPUT_HISTORY_LIMIT: usize = 100;

#[derive(Debug)]
pub(crate) struct InitialPrompt {
    pub(crate) content: String,
    pub(crate) images: Vec<ImageContent>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineKind {
    User,
    Assistant,
    Tool,
    Bash,
    System,
    Compaction,
    Thinking,
    Error,
    TurnStatus,
}

enum BashEvent {
    Chunk(String),
    Done(Result<ahx_shell::BashRun, String>),
}

/// `!` / `!!` 命令卡片的状态。
#[derive(Clone, Copy, Debug)]
pub(crate) struct BashInfo {
    pub(crate) exit_code: Option<i32>,
    pub(crate) cancelled: bool,
    pub(crate) truncated: bool,
    pub(crate) failed: bool,
    pub(crate) duration_ms: u128,
}

pub(crate) struct RenderCache {
    pub(crate) width: u16,
    pub(crate) expanded: bool,
    pub(crate) text: ratatui::text::Text<'static>,
    pub(crate) height: usize,
}

pub(crate) struct UiLine {
    pub(crate) kind: LineKind,
    pub(crate) label: String,
    pub(crate) text: String,
    pub(crate) arrived: Duration,
    pub(crate) tool_id: Option<String>,
    /// 工具调用原始参数；与结果分开保存，展开时同时展示调用和输出。
    pub(crate) call_arguments: Option<serde_json::Value>,
    /// 工具结果的结构化数据；expand 时用它显示带颜色的 diff。
    pub(crate) details: Option<serde_json::Value>,
    pub(crate) bash: Option<BashInfo>,
    pub(crate) rendered: Option<RenderCache>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolStatus {
    Running,
    Done,
    Failed,
    Cancelled,
}

pub(crate) struct ToolState {
    pub(crate) id: String,
    pub(crate) status: ToolStatus,
    pub(crate) duration_ms: u128,
    pub(crate) latest_progress: Option<String>,
    pub(crate) read_start_line: Option<usize>,
    pub(crate) write_bytes: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Scroll {
    pub(crate) offset: Option<usize>,
    pub(crate) max: usize,
    pub(crate) viewport: usize,
}

impl Scroll {
    pub(crate) fn update(&mut self, total: usize, viewport: usize) {
        self.viewport = viewport;
        self.max = total.saturating_sub(viewport);
        if let Some(offset) = self.offset {
            self.offset = Some(offset.min(self.max));
        }
    }

    pub(crate) fn position(&self) -> usize {
        self.offset.unwrap_or(self.max)
    }

    pub(crate) fn up(&mut self, amount: usize) {
        self.offset = Some(self.position().saturating_sub(amount));
    }

    pub(crate) fn down(&mut self, amount: usize) {
        let next = self.position().saturating_add(amount).min(self.max);
        self.offset = (next < self.max).then_some(next);
    }
}

/// 补全菜单一次显示的行数，同 Pi 的 autocompleteMaxVisible；翻页也按这个步长。
pub(crate) const COMPLETION_ROWS: usize = 5;

/// 输入框下方的补全菜单，同 Pi：输入 /命令 或 /model 参数时实时模糊筛选。
pub(crate) struct Completion {
    pub(crate) items: Vec<Suggestion>,
    pub(crate) selected: usize,
    /// 采纳后光标前的文本变成 keep + value，例如 "/model " + "compat/glm-5.4"。
    keep: String,
    /// 命令名菜单：Enter 补全后直接执行；参数菜单只补全。
    pub(crate) command: bool,
}

pub(crate) struct Suggestion {
    /// 写进输入框的文本。
    pub(crate) value: String,
    pub(crate) label: String,
    pub(crate) detail: String,
    pub(crate) current: bool,
    pub(crate) usable: bool,
}

/// /model 打开的选择器。matches 是目录下标，已按显示顺序排好。
pub(crate) struct Picker {
    pub(crate) query: String,
    pub(crate) matches: Vec<usize>,
    pub(crate) selected: usize,
}

pub(crate) struct ThinkingPicker {
    pub(crate) levels: Vec<ThinkingLevel>,
    pub(crate) selected: usize,
}

pub(crate) struct SessionPicker {
    pub(crate) sessions: Vec<SessionSummary>,
    pub(crate) filter: String,
    pub(crate) selected: usize,
    pub(crate) startup: bool,
}

pub(crate) struct App {
    agent: Arc<Mutex<Agent>>,
    event_tx: mpsc::UnboundedSender<AgentEvent>,
    pub(crate) event_rx: mpsc::UnboundedReceiver<AgentEvent>,
    turn_task: Option<JoinHandle<()>>,
    pending_prompts: VecDeque<InitialPrompt>,
    cancel_token: Option<CancellationToken>,
    pub(crate) lines: Vec<UiLine>,
    pub(crate) tool_states: Vec<ToolState>,
    pub(crate) input: TextArea<'static>,
    pub(crate) input_history: Vec<String>,
    pub(crate) input_history_index: Option<usize>,
    pub(crate) input_history_draft: Option<String>,
    pub(crate) busy: bool,
    pub(crate) outcome: Outcome,
    pub(crate) should_quit: bool,
    pub(crate) show_help: bool,
    pub(crate) expand_tools: bool,
    pub(crate) show_thinking: bool,
    pub(crate) thinking_level: ThinkingLevel,
    pub(crate) thinking_picker: Option<ThinkingPicker>,
    pub(crate) scroll: Scroll,
    pub(crate) model: String,
    pub(crate) workspace: PathBuf,
    pub(crate) plugins: Vec<String>,
    plugin_source: Plugins,
    /// 各插件的状态栏标签和面板，每次 tick 刷新。
    pub(crate) plugin_views: Vec<PluginView>,
    /// 实际生效的提示词来源，例如 "SYSTEM.md · 项目"；空表示内置。
    pub(crate) prompt_sources: Vec<String>,
    /// /model 可选的模型；当前模型不在目录里时 current_model 为 None。
    pub(crate) catalog: ModelCatalog,
    pub(crate) current_model: Option<usize>,
    pub(crate) picker: Option<Picker>,
    pub(crate) completion: Option<Completion>,
    pub(crate) motion: Motion,
    pub(crate) help_opened: Duration,
    /// 上一次空编辑器 Esc，用于 Pi 风格的双击 Esc 快捷键。
    last_escape_at: Option<std::time::Instant>,
    pub(crate) turn_started: Option<Duration>,
    pub(crate) context_usage: ContextUsage,
    pub(crate) toast: Option<(String, Duration)>,
    pub(crate) shell_path: Option<PathBuf>,
    pub(crate) shell_command_prefix: Option<String>,
    pub(crate) session_store: Option<SessionStore>,
    pub(crate) session_path: Option<PathBuf>,
    pub(crate) session_name: Option<String>,
    pub(crate) session_name_override: Option<String>,
    pub(crate) session_enabled: bool,
    pub(crate) resume_on_start: bool,
    pub(crate) session_picker: Option<SessionPicker>,
    pub(crate) tree_picker: Option<tree::TreePicker>,
    pub(crate) compacting: bool,
    pub(super) run_active: bool,
    pub(crate) agent_queue: AgentQueue,
    pub(crate) queued_messages: QueueSnapshot,
    pub(crate) bash_line: Option<usize>,
    bash_task: Option<JoinHandle<()>>,
    bash_cancel: Option<CancellationToken>,
    bash_events: Option<mpsc::UnboundedReceiver<BashEvent>>,
    bash_started: Option<std::time::Instant>,
    bash_command: Option<String>,
    bash_excluded: bool,
    pending_bash: Vec<BashExecutionMessage>,
    streaming_line: Option<usize>,
    streaming_thinking_line: Option<usize>,
    streaming_started: bool,
}

impl App {
    pub(crate) fn new(agent: Agent, workspace: PathBuf, reduced_motion: bool) -> Self {
        let model = agent.model_name().to_owned();
        let thinking_level = agent.thinking_level();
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
            plugin_views: agent.plugins().views(),
            plugin_source: agent.plugins(),
            queued_messages: QueueSnapshot::default(),
            agent: Arc::new(Mutex::new(agent)),
            event_tx,
            event_rx,
            turn_task: None,
            pending_prompts: VecDeque::new(),
            cancel_token: None,
            lines: Vec::new(),
            tool_states: Vec::new(),
            input: editor(),
            input_history: Vec::new(),
            input_history_index: None,
            input_history_draft: None,
            busy: false,
            outcome: Outcome::Done,
            should_quit: false,
            show_help: false,
            expand_tools: false,
            show_thinking: true,
            thinking_level,
            thinking_picker: None,
            scroll: Scroll::default(),
            model,
            workspace,
            plugins,
            prompt_sources: Vec::new(),
            catalog: ModelCatalog::default(),
            current_model: None,
            picker: None,
            completion: None,
            motion: Motion::new(reduced_motion),
            help_opened: Duration::ZERO,
            last_escape_at: None,
            turn_started: None,
            context_usage,
            toast: None,
            shell_path: None,
            shell_command_prefix: None,
            session_store: None,
            session_path: None,
            session_name: None,
            session_name_override: None,
            session_enabled: true,
            resume_on_start: false,
            session_picker: None,
            tree_picker: None,
            compacting: false,
            run_active: false,
            bash_line: None,
            bash_task: None,
            bash_cancel: None,
            bash_events: None,
            bash_started: None,
            bash_command: None,
            bash_excluded: false,
            pending_bash: Vec::new(),
            streaming_line: None,
            streaming_thinking_line: None,
            streaming_started: false,
        }
    }

    pub(crate) fn set_initial_prompts(&mut self, prompts: Vec<InitialPrompt>) {
        self.pending_prompts.extend(prompts);
    }

    pub(crate) fn start_next_initial_prompt(&mut self) -> bool {
        if self.busy || self.turn_task.is_some() || self.session_picker.is_some() {
            return false;
        }
        if self.start_queued_turn() {
            return true;
        }
        let Some(prompt) = self.pending_prompts.pop_front() else {
            return false;
        };
        self.start_turn_with_images(prompt.content, prompt.images);
        true
    }

    pub(crate) fn tick(&mut self) {
        self.queued_messages = self.agent_queue.snapshot();
        self.motion.tick();
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, until)| self.motion.now >= *until)
        {
            self.toast = None;
        }
    }

    /// 刷新插件状态；有变化时返回 true，空闲时据此重绘。
    pub(crate) fn poll_plugins(&mut self) -> bool {
        let views = self.plugin_source.views();
        let changed = views != self.plugin_views;
        self.plugin_views = views;
        changed
    }

    pub(crate) fn animating(&self) -> bool {
        !self.motion.reduced
            && (self.busy
                || self.bash_task.is_some()
                || self.motion.now < Duration::from_millis(650)
                || self.lines.last().is_some_and(|m| {
                    self.motion.now.saturating_sub(m.arrived) < Duration::from_millis(400)
                })
                || (self.show_help
                    && self.motion.now.saturating_sub(self.help_opened)
                        < Duration::from_millis(180)))
    }

    pub(crate) fn is_streaming(&self, index: usize) -> bool {
        self.streaming_line == Some(index)
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.turn_started.map_or(Duration::ZERO, |started| {
            self.motion.now.saturating_sub(started)
        })
    }

    pub(crate) fn notify(&mut self, message: impl Into<String>) {
        self.toast = Some((message.into(), self.motion.now + Duration::from_secs(3)));
    }

    pub(crate) fn push_turn_status_line(
        &mut self,
        outcome: String,
        ended_at: String,
        duration_ms: u64,
        total_tokens: u64,
        rounds: usize,
    ) -> usize {
        let index = self.push(LineKind::TurnStatus, outcome, ended_at);
        self.lines[index].details = Some(serde_json::json!({
            "durationMs": duration_ms,
            "totalTokens": total_tokens,
            "rounds": rounds,
        }));
        index
    }

    fn push(&mut self, kind: LineKind, label: impl Into<String>, text: String) -> usize {
        let index = self.lines.len();
        self.lines.push(UiLine {
            kind,
            label: label.into(),
            text,
            arrived: self.motion.now,
            tool_id: None,
            call_arguments: None,
            details: None,
            bash: None,
            rendered: None,
        });
        index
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
        if self
            .turn_task
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            let result = self.turn_task.take().expect("finished task").await;
            self.drain_events();
            if let Err(error) = result {
                let duration = self.elapsed();
                self.finish();
                self.outcome = Outcome::Failed;
                self.push(LineKind::Error, "ERROR", format!("请求任务异常：{error}"));
                let entry = self.agent.lock().await.record_turn_status(
                    "Failed".into(),
                    events::local_timestamp(),
                    duration.as_millis() as u64,
                    0,
                    0,
                );
                self.apply_event(AgentEvent::EntryAppended { entry });
            } else if self.busy && self.agent_queue.has_items() {
                self.finish();
                self.start_queued_turn();
            } else if self.busy {
                self.finish();
            }
            self.flush_pending_bash().await;
            return true;
        }
        false
    }

    pub(crate) async fn shutdown(&mut self) {
        if let Some(cancellation) = &self.cancel_token {
            cancellation.cancel();
        }
        self.cancel_bash();
        if let Some(task) = self.turn_task.take() {
            let _ = task.await;
        }
        if let Some(task) = self.bash_task.take() {
            let _ = task.await;
        }
    }
}

fn editor() -> TextArea<'static> {
    let mut input = TextArea::default();
    input.set_wrap_mode(WrapMode::WordOrGlyph);
    input.set_max_histories(100);
    input
}
