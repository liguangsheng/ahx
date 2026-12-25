use crate::{
    app::{App, Conversation},
    transcript::{Item, NoticeKind},
};
use ahx_core::{
    Agent, AgentConfig, AssistantMessage, CompletionRequest, ContentBlock, Entry, EntryPayload,
    Message, Model, ModelError, StopReason, TextSink, ToolRegistry, ToolResultMessage, Usage,
    UserMessage, async_trait,
};
use ahx_host::{
    ModelCatalog, SessionStore, StartupOptions, TrustDecider, TrustDecision, TrustPrompt,
    jobs::{Ending, Launch, Report},
    prepare,
    view::question::Questions,
};
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::{Buffer, Cell},
};
use std::{fs, sync::Arc, time::Duration};
use tempfile::tempdir;
use unicode_width::UnicodeWidthStr;

struct IdleModel;

#[async_trait]
impl Model for IdleModel {
    fn name(&self) -> &str {
        "test-model"
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<ahx_host::AssistantMessage, ModelError> {
        std::future::pending().await
    }
}

struct NoTrust;

#[async_trait]
impl TrustDecider for NoTrust {
    async fn decide(&mut self, _: TrustPrompt) -> Result<TrustDecision> {
        panic!("test catalog has no project prompt files")
    }
}

pub(crate) fn app() -> App {
    app_and_questions().0
}

/// 界面，以及工具向它提问的通道。
pub(crate) fn app_and_questions() -> (App, Questions) {
    let mut agent = Agent::new(IdleModel, ToolRegistry::new(), AgentConfig::default());
    let store = SessionStore::new("/home", "/workspace/ahx", None).read_only(true);
    let (_, log) = store.create(agent.session_id());
    agent.set_log(log.clone());
    let mut app = App::new(agent, log, "/workspace/ahx".into(), true);
    app.motion.now = Duration::from_secs(1);
    let questions = app.questions.clone();
    (app, questions)
}

pub(crate) async fn catalog() -> ModelCatalog {
    catalog_from_settings(
        r#"{
    "defaultModel": "glm",
    "providers": {
        "compat": {
            "api": "openai-completions",
            "baseUrl": "http://compat.invalid/v1",
            "apiKeyEnv": "AHX_TEST_KEY_THAT_IS_NEVER_SET"
        },
        "messages": {
            "api": "anthropic-messages",
            "baseUrl": "http://messages.invalid"
        }
    },
    "models": {
        "glm": {
            "name": "GLM-5.4",
            "provider": "compat",
            "model": "glm-5.4"
        },
        "flash": {
            "name": "GLM 5.3 Flash",
            "provider": "compat",
            "model": "glm-5.3-flash",
            "temperature": 0.3
        },
        "opus": {
            "name": "Claude Opus 5.5",
            "provider": "messages",
            "model": "claude-opus-5-5"
        }
    }
}"#,
    )
    .await
}

pub(crate) async fn catalog_from_settings(contents: &str) -> ModelCatalog {
    let root = tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let config = root.path().join("settings.json");
    fs::write(&config, contents).unwrap();
    let mut decider = NoTrust;
    prepare(
        StartupOptions {
            config_path: Some(config),
            workspace: Some(workspace),
            system_prompt: Some("test-system-prompt".into()),
            append_system_prompt: vec!["test-append-prompt".into()],
            no_skills: true,
            ..StartupOptions::default()
        },
        &mut decider,
    )
    .await
    .unwrap()
    .unwrap()
    .catalog
}

pub(crate) async fn press(app: &mut App, code: KeyCode) {
    chord(app, KeyModifiers::NONE, code).await;
}

pub(crate) async fn chord(app: &mut App, modifiers: KeyModifiers, code: KeyCode) {
    app.handle_event(Event::Key(KeyEvent::new(code, modifiers)))
        .await;
}

pub(crate) async fn ctrl(app: &mut App, key: char) {
    chord(app, KeyModifiers::CONTROL, KeyCode::Char(key)).await;
}

pub(crate) async fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c)).await;
    }
}

/// 输入一段文字并按 Enter；直接写进输入框，不触发补全菜单。
pub(crate) async fn submit(app: &mut App, text: &str) {
    app.here_mut().editor.set_text(text);
    press(app, KeyCode::Enter).await;
}

pub(crate) fn text(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.into(),
        text_signature: None,
    }
}

pub(crate) fn thought(thinking: &str) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: thinking.into(),
        thinking_signature: None,
        redacted: false,
    }
}

pub(crate) fn assistant(content: Vec<ContentBlock>, stop_reason: StopReason) -> AssistantMessage {
    AssistantMessage {
        api: None,
        provider: None,
        model: None,
        content,
        usage: Usage::default(),
        stop_reason,
        error_message: None,
    }
}

pub(crate) fn reply(content: &str) -> Message {
    Message::Assistant(assistant(vec![text(content)], StopReason::Stop))
}

pub(crate) fn user(content: &str) -> Message {
    Message::User(UserMessage {
        content: content.into(),
    })
}

pub(crate) fn tool_result(id: &str, name: &str, content: &str, is_error: bool) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: name.into(),
        content: content.into(),
        details: None,
        is_error,
        asked: Vec::new(),
    })
}

/// 一条后台命令跑了两分十秒，输出了 `size` 字节。
pub(crate) fn ended_job(ending: Ending, size: usize) -> Report {
    Report {
        id: "3fa9c1d2".into(),
        label: "Full test suite".into(),
        launch: Arc::new(Launch {
            command: "make test".into(),
            at_ms: 0,
            timeout: None,
        }),
        ending,
        output: String::new(),
        size,
        file: Ok("/tmp/ahx-bash-1.log".into()),
        took: Duration::from_secs(130),
        ended_ms: 130_000,
    }
}

pub(crate) fn entry(id: &str, parent: Option<&str>, payload: EntryPayload) -> Entry {
    Entry {
        id: id.into(),
        parent_id: parent.map(str::to_owned),
        timestamp: "2026-01-01T00:00:00.000Z".into(),
        timestamp_ms: 1,
        payload,
    }
}

/// 一条接一条的消息记录，编号是 `00000001`、`00000002`……
pub(crate) fn chain(messages: impl IntoIterator<Item = Message>) -> Vec<Entry> {
    let id = |index: usize| format!("{index:08}");
    messages
        .into_iter()
        .enumerate()
        .map(|(index, message)| {
            let parent = (index > 0).then(|| id(index));
            entry(
                &id(index + 1),
                parent.as_deref(),
                EntryPayload::Message(message),
            )
        })
        .collect()
}

/// 对话流的内容，一项一行，不含启动头和步骤并成的那一行。
/// 例如 `user: 你好`、`read Done: 文件内容`、`· 提示`、`! 警告`、`✗ 错误`。
pub(crate) fn outline(app: &App) -> Vec<String> {
    outline_of(&app.main)
}

pub(crate) fn outline_of(conversation: &Conversation) -> Vec<String> {
    conversation
        .transcript
        .items()
        .filter_map(|item| {
            Some(match item {
                Item::Header(_) | Item::Work(_) => return None,
                Item::Command(_) | Item::Output(_) | Item::Exit(_) => return None,
                Item::User(text) => format!("user: {text}"),
                Item::Told(text) => format!("told: {text}"),
                Item::Thinking(thought) => format!("thinking: {}", thought.text.trim()),
                Item::Reply(text) => format!("reply: {}", text.trim()),
                Item::Tool(call) => {
                    let output = call.output.as_ref().map_or("", |output| &output.text);
                    format!("{} {:?}: {output}", call.name, call.status)
                }
                Item::Shell(run) => format!("$ {}: {}", run.command, run.output),
                Item::Compaction { summary, .. } => format!("compaction: {summary}"),
                Item::Compacted { .. } => "compacted".into(),
                Item::Plugin { label, text } => format!("[{label}] {text}"),
                Item::Turn(turn) => format!("turn: {}", turn.outcome),
                Item::Facts(_) => "facts".into(),
                Item::Document(_) => "document".into(),
                Item::Notice { kind, text } => match kind {
                    NoticeKind::Status => format!("· {text}"),
                    NoticeKind::Warning => format!("! {text}"),
                    NoticeKind::Error => format!("✗ {text}"),
                },
            })
        })
        .collect()
}

/// 最近一条提示、警告或错误。
pub(crate) fn last_notice(app: &App) -> String {
    let notices = app.main.transcript.items().rev();
    notices
        .filter_map(|item| match item {
            Item::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
        .next()
        .unwrap_or_default()
}

/// 画出来的一屏。
pub(crate) struct Screen(Buffer);

impl Screen {
    pub(crate) fn of(app: &mut App, width: u16, height: u16) -> Self {
        Self::draw(width, height, |frame| crate::ui::draw(frame, app))
    }

    pub(crate) fn draw(
        width: u16,
        height: u16,
        render: impl FnOnce(&mut ratatui::Frame<'_>),
    ) -> Self {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(render).unwrap();
        Self(terminal.backend().buffer().clone())
    }

    /// 每行的文字，不含行尾空格；汉字后面的占位格不算。
    pub(crate) fn rows(&self) -> Vec<String> {
        self.0.area.rows().map(|row| self.row(row.y)).collect()
    }

    fn row(&self, y: u16) -> String {
        let mut text = String::new();
        let mut x = 0;
        while x < self.0.area.width {
            let symbol = self.0[(x, y)].symbol();
            text.push_str(symbol);
            x += (symbol.width() as u16).max(1);
        }
        text.trim_end().to_owned()
    }

    pub(crate) fn text(&self) -> String {
        self.rows().join("\n")
    }

    pub(crate) fn contains(&self, needle: &str) -> bool {
        self.rows().iter().any(|row| row.contains(needle))
    }

    /// 第一处出现 `needle` 的列和行。
    pub(crate) fn find(&self, needle: &str) -> (u16, u16) {
        for (y, row) in self.rows().iter().enumerate() {
            if let Some(at) = row.find(needle) {
                return (row[..at].width() as u16, y as u16);
            }
        }
        panic!("画面里没有 {needle:?}：\n{}", self.text());
    }

    pub(crate) fn at(&self, column: u16, row: u16) -> &Cell {
        &self.0[(column, row)]
    }

    /// `needle` 第一个字所在的格子。
    pub(crate) fn cell(&self, needle: &str) -> &Cell {
        &self.0[self.find(needle)]
    }
}

/// 一行里样式相同的一段：文字，以及 `mdCode/userMessageBg|bi` 形式的样式，写法见 `pi_ui_fixtures.mjs`。
pub(crate) type Run = (String, String);

/// 把一行写成对照样本的形式；要配合 [`crate::theme::Theme::markers`] 使用。
pub(crate) fn describe(line: &ratatui::text::Line<'_>) -> Vec<Run> {
    let runs = line.spans.iter().map(|span| {
        let style = line.style.patch(span.style);
        (span.content.to_string(), describe_style(style))
    });
    tidy(runs)
}

/// 读出样本里的若干行。
pub(crate) fn fixture_lines(lines: &serde_json::Value) -> Vec<Vec<Run>> {
    let text = |value: &serde_json::Value| value.as_str().unwrap().to_owned();
    lines
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            let runs = line.as_array().unwrap().iter();
            tidy(runs.map(|run| (text(&run[0]), text(&run[1]))))
        })
        .collect()
}

fn describe_style(style: ratatui::style::Style) -> String {
    use crate::theme::Token;
    use ratatui::style::{Color, Modifier};

    let name = |color: Option<Color>| match color {
        Some(Color::Indexed(index)) => Token::ALL[usize::from(index) - 16].name(),
        _ => "",
    };
    let background = match name(style.bg) {
        "" => String::new(),
        name => format!("/{name}"),
    };
    let flags: String = [
        (Modifier::BOLD, 'b'),
        (Modifier::DIM, 'd'),
        (Modifier::ITALIC, 'i'),
        (Modifier::REVERSED, 'r'),
        (Modifier::CROSSED_OUT, 's'),
        (Modifier::UNDERLINED, 'u'),
    ]
    .into_iter()
    .filter(|(modifier, _)| style.add_modifier.contains(*modifier))
    .map(|(_, flag)| flag)
    .collect();
    let colors = format!("{}{background}", name(style.fg));
    if flags.is_empty() {
        colors
    } else {
        format!("{colors}|{flags}")
    }
}

/// 去掉没有底色的行尾空格；空格看不出前景色和粗细，只留底色和线条；合并相邻的同样式段。
fn tidy(runs: impl Iterator<Item = Run>) -> Vec<Run> {
    let mut result: Vec<Run> = Vec::new();
    for (text, style) in runs {
        let (colors, flags) = style.split_once('|').unwrap_or((&style, ""));
        let blank = match colors.split_once('/') {
            _ if flags.contains(['r', 's', 'u']) => style.clone(),
            Some((_, background)) => format!("/{background}"),
            None => String::new(),
        };
        for c in text.chars() {
            let style = if c == ' ' { &blank } else { &style };
            match result.last_mut() {
                Some((last, same)) if same == style => last.push(c),
                _ => result.push((c.to_string(), style.clone())),
            }
        }
    }
    while let Some((text, style)) = result.last_mut()
        && style.is_empty()
        && text.ends_with(' ')
    {
        text.truncate(text.trim_end().len());
        if text.is_empty() {
            result.pop();
        }
    }
    result
}
