//! 对话流里的各种内容，以及各自的画法。

use super::{
    Env,
    block::{Block, EXPAND_KEY, label},
    shell::ShellRun,
    tool::{ToolCall, ToolStatus, duration},
};
use crate::{
    text::{Format, Markdown, plain},
    theme::Token,
};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::time::Duration;

pub(crate) enum Item {
    Header(Header),
    User(String),
    Thinking(String),
    Reply(String),
    Tool(Box<ToolCall>),
    Shell(ShellRun),
    /// 压缩后的摘要。
    Compaction {
        summary: String,
        tokens: u64,
    },
    /// 压缩后放在最前面，说明更早的消息去了哪里。
    Compacted {
        tokens: u64,
    },
    /// 插件写进会话的消息。
    Plugin {
        label: String,
        text: String,
    },
    Turn(TurnSummary),
    /// `/session` 之类命令的结果。
    Facts(Vec<Fact>),
    Notice {
        kind: NoticeKind,
        text: String,
    },
}

/// 启动头：版本、常用键和载入了哪些内容。
#[derive(Clone, Debug, Default)]
pub(crate) struct Header {
    pub(crate) context: Vec<String>,
    pub(crate) skills: Vec<String>,
    /// 模型能用的工具，和启用的插件，例如 "todo v0.1.0"。
    pub(crate) tools: Vec<String>,
    pub(crate) plugins: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fact {
    Heading(String),
    /// 名称、内容和暗色的附注。
    Pair(String, String, String),
    Text(String),
    Gap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    /// 操作的结果，例如 `Thinking level: high`；连续的几条只留最后一条。
    Status,
    Warning,
    Error,
}

/// 一轮结束时的状态，例如 `● Done · ended 2026-12-22 14:03:05 +08:00 · 4.5s · 42k tokens · 4 rounds`。
#[derive(Clone, Debug)]
pub(crate) struct TurnSummary {
    pub(crate) outcome: String,
    pub(crate) ended_at: String,
    pub(crate) duration_ms: u64,
    pub(crate) total_tokens: u64,
    pub(crate) rounds: usize,
}

impl Item {
    pub(crate) fn error(text: impl std::fmt::Display) -> Self {
        Self::failure(format!("Error: {text}"))
    }

    /// 红色文字，不加 `Error:`。
    pub(crate) fn failure(text: impl Into<String>) -> Self {
        Self::Notice {
            kind: NoticeKind::Error,
            text: text.into(),
        }
    }

    pub(crate) fn warning(text: impl std::fmt::Display) -> Self {
        Self::Notice {
            kind: NoticeKind::Warning,
            text: format!("Warning: {text}"),
        }
    }
}

/// 会让一项的排版变化的条件；没变就沿用上次的结果。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Key {
    width: usize,
    expanded: bool,
    hide_thinking: bool,
    clock: u64,
}

impl Item {
    /// 折叠和展开的样子是否不同。
    pub(super) fn folds(&self) -> bool {
        matches!(
            self,
            Self::Header(_) | Self::Tool(_) | Self::Shell(_) | Self::Compaction { .. }
        )
    }

    /// 大致会占多少行，不求准确。
    pub(super) fn estimated_rows(&self, width: usize) -> usize {
        let text = match self {
            Self::User(text)
            | Self::Thinking(text)
            | Self::Reply(text)
            | Self::Notice { text, .. }
            | Self::Plugin { text, .. } => text,
            Self::Tool(_) => return 9,
            Self::Shell(_) => return 12,
            _ => return 5,
        };
        let width = width.max(1);
        1 + text
            .split('\n')
            .map(|line| line.len() / width + 1)
            .sum::<usize>()
    }

    pub(super) fn key(&self, env: &Env<'_>) -> Key {
        Key {
            width: env.width,
            expanded: env.expanded && self.folds(),
            hide_thinking: env.hide_thinking && matches!(self, Self::Thinking(_)),
            clock: match self {
                Self::Tool(call) if call.ticking() => call
                    .started
                    .map_or(0, |started| started.elapsed().as_secs() + 1),
                Self::Shell(run) if run.running() => env.frame + 1,
                _ => 0,
            },
        }
    }

    /// 排成行，不含与上一项之间的空行；不显示的内容返回空。
    pub(super) fn render(&self, env: &Env<'_>, markdown: &mut Markdown) -> Vec<Line<'static>> {
        let theme = env.theme;
        let expanded = env.expanded;
        let mut block = Block::new(theme, env.width);
        let width = block.width();
        match self {
            Self::User(text) => {
                let format = Format {
                    text: theme.fg(Token::UserMessageText),
                    verbatim: true,
                };
                block.rows(markdown.render(&plain(text), width, format, theme));
                block.filled(Token::UserMessageBg)
            }
            Self::Reply(text) => {
                block.rows(markdown.render(plain(text).trim(), width, Format::default(), theme));
                block.plain()
            }
            Self::Thinking(text) => {
                let style = theme.fg(Token::ThinkingText).add_modifier(Modifier::ITALIC);
                let text = plain(text);
                let text = text.trim();
                if env.hide_thinking && !text.is_empty() {
                    block.line(vec![Span::styled("Thinking...", style)]);
                } else {
                    let format = Format {
                        text: style,
                        verbatim: false,
                    };
                    block.rows(markdown.render(text, width, format, theme));
                }
                block.plain()
            }
            Self::Header(header) => header.render(env),
            Self::Tool(call) => call.render(env),
            Self::Shell(run) => run.render(env),
            Self::Compaction { summary, tokens } => {
                let tokens = grouped(*tokens);
                block.line(vec![label(theme, "compaction")]).gap();
                if expanded {
                    let text = format!("**Compacted from {tokens} tokens**\n\n{summary}");
                    custom_text(&mut block, &text, markdown);
                } else {
                    let text = theme.fg(Token::CustomMessageText);
                    block.line(vec![
                        Span::styled(format!("Compacted from {tokens} tokens ("), text),
                        Span::styled(EXPAND_KEY, theme.fg(Token::Dim)),
                        Span::styled(" to expand)", text),
                    ]);
                }
                block.filled(Token::CustomMessageBg)
            }
            Self::Compacted { tokens } => {
                block
                    .line(vec![label(theme, "earlier messages compacted")])
                    .gap()
                    .line(vec![
                        Span::styled(
                            format!(
                                "Messages before this point ({} tokens) were compacted into the summary below. ",
                                grouped(*tokens)
                            ),
                            theme.fg(Token::CustomMessageText),
                        ),
                        Span::styled("/tree shows the full history.", theme.fg(Token::Dim)),
                    ]);
                block.filled(Token::CustomMessageBg)
            }
            Self::Plugin { label: name, text } => {
                block.line(vec![label(theme, name)]).gap();
                custom_text(&mut block, text, markdown);
                block.filled(Token::CustomMessageBg)
            }
            Self::Turn(summary) => {
                block.line(summary.spans(env));
                block.plain()
            }
            Self::Facts(facts) => {
                let bold = Style::new().add_modifier(Modifier::BOLD);
                let text = theme.fg(Token::Text);
                for fact in facts {
                    match fact {
                        Fact::Heading(name) => {
                            block.line(vec![Span::styled(name.clone(), text.patch(bold))]);
                        }
                        Fact::Pair(name, value, note) => {
                            let dim = theme.fg(Token::Dim);
                            block.line(vec![
                                Span::styled(format!("{name} "), dim),
                                Span::styled(plain(value), text),
                                Span::styled(note.clone(), dim),
                            ]);
                        }
                        Fact::Text(value) => {
                            block.text(&plain(value), Token::Text);
                        }
                        Fact::Gap => {
                            block.gap();
                        }
                    }
                }
                block.plain()
            }
            Self::Notice { kind, text } => {
                let token = match kind {
                    NoticeKind::Status => Token::Dim,
                    NoticeKind::Warning => Token::Warning,
                    NoticeKind::Error => Token::Error,
                };
                block.text(plain(text).trim_end(), token);
                block.plain()
            }
        }
    }
}

fn custom_text(block: &mut Block<'_>, text: &str, markdown: &mut Markdown) {
    let format = Format {
        text: block.theme.fg(Token::CustomMessageText),
        verbatim: false,
    };
    let rows = markdown.render(&plain(text), block.width(), format, block.theme);
    block.rows(rows);
}

impl TurnSummary {
    fn spans(&self, env: &Env<'_>) -> Vec<Span<'static>> {
        let token = match self.outcome.as_str() {
            "Done" => Token::Success,
            "Cancelled" => Token::Warning,
            "Failed" => Token::Error,
            _ => Token::Muted,
        };
        let mut rest = String::new();
        if !self.ended_at.is_empty() {
            rest.push_str(&format!(" · ended {}", self.ended_at));
        }
        if self.duration_ms > 0 {
            let time = duration(Duration::from_millis(self.duration_ms));
            rest.push_str(&format!(" · {time}"));
        }
        if self.total_tokens > 0 {
            let tokens = crate::ui::format_tokens(self.total_tokens);
            rest.push_str(&format!(" · {tokens} tokens"));
        }
        if self.rounds > 0 {
            let unit = if self.rounds == 1 { "round" } else { "rounds" };
            rest.push_str(&format!(" · {} {unit}", self.rounds));
        }
        vec![
            Span::styled("● ", env.theme.fg(token)),
            Span::styled(self.outcome.clone(), env.theme.bold(token)),
            Span::styled(rest, env.theme.fg(Token::Dim)),
        ]
    }
}

/// 折叠时显示在一行里的键，和展开后逐行列出的键。
const KEYS: [(&str, &str); 5] = [
    ("escape", "interrupt"),
    ("ctrl+c/ctrl+d", "clear/exit"),
    ("/", "commands"),
    ("!", "bash"),
    (EXPAND_KEY, "more"),
];
const ALL_KEYS: [(&str, &str); 18] = [
    ("escape", "to interrupt"),
    ("escape twice", "to open session tree"),
    ("ctrl+c", "to clear"),
    ("ctrl+c twice", "to exit"),
    ("ctrl+z", "to suspend"),
    ("shift+tab", "to cycle thinking level"),
    ("ctrl+p/shift+ctrl+p", "to cycle models"),
    ("ctrl+l", "to select model"),
    (EXPAND_KEY, "to expand tools"),
    ("ctrl+t", "to toggle thinking"),
    ("ctrl+g", "for external editor"),
    ("ctrl+x", "to copy last reply"),
    ("ctrl+v", "to paste image or text"),
    ("/", "for commands"),
    ("!", "to run bash"),
    ("!!", "to run bash (no context)"),
    ("alt+enter", "to queue follow-up"),
    ("alt+up", "to edit all queued messages"),
];

impl Header {
    fn render(&self, env: &Env<'_>) -> Vec<Line<'static>> {
        let theme = env.theme;
        let mut block = Block::new(theme, env.width);
        block.line(vec![
            Span::styled("ahx", theme.bold(Token::Accent)),
            Span::styled(
                format!(" v{}", env!("CARGO_PKG_VERSION")),
                theme.fg(Token::Dim),
            ),
        ]);
        let hint = |(key, action): (&str, &str)| {
            [
                Span::styled(key.to_owned(), theme.fg(Token::Dim)),
                Span::styled(format!(" {action}"), theme.fg(Token::Muted)),
            ]
        };
        if env.expanded {
            for key in ALL_KEYS {
                block.line(hint(key).to_vec());
            }
        } else {
            let mut line = Vec::new();
            for key in KEYS {
                if !line.is_empty() {
                    line.push(Span::styled(" · ", theme.fg(Token::Muted)));
                }
                line.extend(hint(key));
            }
            block.line(line);
        }
        let mut rows = block.plain();
        for (name, items) in [
            ("Context", &self.context),
            ("Skills", &self.skills),
            ("Tools", &self.tools),
            ("Plugins", &self.plugins),
        ] {
            if items.is_empty() {
                continue;
            }
            let separator = if env.expanded { "\n" } else { ", " };
            let mut section = Block::new(theme, env.width);
            section
                .line(vec![Span::styled(
                    format!("[{name}]"),
                    theme.fg(Token::MdHeading),
                )])
                .text(&plain(&items.join(separator)), Token::Dim);
            let mut lines = section.into_rows().into_iter();
            rows.push(Line::default());
            rows.extend(lines.next());
            rows.extend(lines.map(|mut line| {
                line.spans.insert(0, Span::raw("  "));
                line
            }));
        }
        rows
    }
}

/// 三位一组，例如 `12,345`。
pub(crate) fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut output = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            output.push(',');
        }
        output.push(digit);
    }
    output
}

impl ToolCall {
    pub(crate) fn fail(&mut self, reason: &str) {
        self.status = ToolStatus::Failed;
        self.output = Some(super::tool::ToolOutput {
            text: reason.to_owned(),
            details: serde_json::Value::Null,
        });
    }
}
