//! 对话流里的各种内容，以及各自的画法。

use super::{
    Env, Fold, Gap, Place,
    block::{Block, GUTTER, Gutter},
    header::Header,
    job::{Command, Exit, Output},
    shell::ShellRun,
    tool::{SLOW, ToolCall, duration, ticking, with_time},
    turn::{TurnSummary, Work},
};
use crate::{
    text::{Format, Markdown, line_width, plain, truncate},
    theme::{Theme, Token},
};
use ahx_host::view::Inside;
use ratatui::{
    style::Modifier,
    text::{Line, Span},
};
use std::{
    ops::Range,
    time::{Duration, Instant},
};

pub(crate) enum Item {
    Header(Header),
    User(String),
    /// 派活的一方对子代理说的，例如交代的任务。
    Told(String),
    Thinking(Thought),
    Reply(String),
    Tool(Box<ToolCall>),
    /// 一段零碎的步骤并成的一行。
    Work(Work),
    Shell(ShellRun),
    /// 进到一条后台命令里时，它自己、一段输出和怎么结束的。
    Command(Command),
    Output(Output),
    Exit(Exit),
    /// 压缩后的摘要。
    Compaction {
        summary: String,
        tokens: u64,
    },
    /// 压缩后放在最前面，说明更早的消息去了哪里。
    Compacted {
        tokens: u64,
        /// 能用 `/tree` 翻到它们。
        browsable: bool,
    },
    /// 插件写进会话的消息。
    Plugin {
        label: String,
        text: String,
    },
    Turn(TurnSummary),
    /// `/session` 之类命令的结果。
    Facts(Vec<Fact>),
    /// 界面自己的一段 Markdown，例如快捷键列表。
    Document(&'static str),
    Notice {
        kind: NoticeKind,
        text: String,
    },
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Thought {
    pub(crate) text: String,
    /// 从记录里还原的没有计时。
    pub(crate) started: Option<Instant>,
    pub(crate) took: Option<Duration>,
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
    /// 操作的结果，例如 `Model: glm-5.4`；连续的几条只留最后一条。
    Status,
    Warning,
    Error,
}

/// 排好的一项。
#[derive(Default)]
pub(super) struct Drawn {
    pub(super) rows: Vec<Line<'static>>,
    /// 光扫过第一行内容的哪几列。
    pub(super) lit: Range<usize>,
    /// 内容的第几行起比标题多缩进一层。
    pub(super) nested_from: Option<usize>,
    /// 点前几行能展开或收起；没有可展开的内容时为 0。
    pub(super) handle: usize,
    /// 内容的第几行写着省略了多少，点它列出全部。
    pub(super) more: Option<usize>,
    /// 点内容的第几行，进到哪里去看。
    pub(super) inside: Option<(usize, Inside)>,
    /// 内容的哪几行是从上一行折过来的，和断开处的空格，复制时接回去。只有看命令时才记。
    pub(super) continued: Vec<(usize, String)>,
}

impl Item {
    pub(crate) fn error(text: impl std::fmt::Display) -> Self {
        Self::Notice {
            kind: NoticeKind::Error,
            text: text.to_string(),
        }
    }

    pub(crate) fn warning(text: impl std::fmt::Display) -> Self {
        Self::Notice {
            kind: NoticeKind::Warning,
            text: text.to_string(),
        }
    }
}

/// 会让一项的排版变化的条件；没变就沿用上次的结果。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Key {
    pub(super) width: usize,
    fold: Fold,
    hide_thinking: bool,
    clock: u64,
    place: Place,
}

impl Key {
    /// 与上一项之间的空行之后，内容从第几行开始。
    pub(super) fn first_row(&self) -> usize {
        usize::from(self.place.gap != Gap::None)
    }
}

// 性质
impl Item {
    pub(super) fn has_content(&self) -> bool {
        match self {
            Self::Thinking(thought) => !thought.text.trim().is_empty(),
            Self::Reply(text) => !text.trim().is_empty(),
            Self::Work(work) => !work.is_empty(),
            Self::Tool(call) => call.has_content(),
            Self::Output(output) => output.has_content(),
            _ => true,
        }
    }

    /// 旁人对前面这些事说的话，和回答一样单独成段。
    pub(super) fn remarks(&self) -> bool {
        matches!(self, Self::Tool(call) if call.remarks())
    }

    /// 和步骤画在一起，但一直显示：改动、向用户提的问题、插件的消息。
    pub(super) fn stays(&self) -> bool {
        match self {
            Self::Tool(call) => call.stays(),
            Self::Plugin { .. } => true,
            _ => false,
        }
    }

    /// 折叠和展开的样子是否不同；thinking 由单独的开关管。
    pub(super) fn folds(&self) -> bool {
        match self {
            Self::Tool(call) => !call.wrote_nothing(),
            _ => matches!(
                self,
                Self::Header(_)
                    | Self::Work(_)
                    | Self::Shell(_)
                    | Self::Command(_)
                    | Self::Compaction { .. }
                    | Self::Notice { .. }
            ),
        }
    }

    /// 平时就列出内容，点一下标题才收起。
    pub(super) fn starts_open(&self) -> bool {
        matches!(self, Self::Tool(call) if call.starts_open())
    }

    /// 紧挨着上下的步骤，不空行。改动下面列着内容，和前后隔开才分得清；
    /// 收起后也隔着，标题才停在原处。
    pub(super) fn is_tight(&self) -> bool {
        match self {
            Self::Tool(call) => !call.edits(),
            _ => matches!(
                self,
                Self::Thinking(_) | Self::Work(_) | Self::Notice { .. }
            ),
        }
    }

    /// 正在执行，左边画转圈。
    pub(super) fn running(&self) -> bool {
        match self {
            Self::Thinking(thought) => thought.started.is_some() && thought.took.is_none(),
            Self::Tool(call) => call.running(),
            Self::Shell(run) => run.running(),
            _ => false,
        }
    }

    /// 大致会占多少行，不求准确。
    pub(super) fn estimated_rows(&self, width: usize) -> usize {
        let text = match self {
            Self::User(text)
            | Self::Told(text)
            | Self::Thinking(Thought { text, .. })
            | Self::Reply(text)
            | Self::Notice { text, .. }
            | Self::Plugin { text, .. } => text,
            Self::Tool(call) => return call.estimated_rows(),
            Self::Shell(_) => return 12,
            Self::Output(output) => return output.estimated_rows(width),
            _ => return 2,
        };
        let width = width.max(1);
        1 + text
            .split('\n')
            .map(|line| line.len() / width + 1)
            .sum::<usize>()
    }

    pub(super) fn key(&self, env: &Env<'_>, place: Place) -> Key {
        // 执行中的步骤写着已经多久，每秒重排一次。
        let clock = match self {
            Self::Tool(call) if self.running() => call.started,
            Self::Thinking(thought) if self.running() => thought.started,
            _ => None,
        };
        Key {
            width: env.width,
            fold: env.fold,
            hide_thinking: env.hide_thinking && matches!(self, Self::Thinking(_)),
            clock: clock.map_or(0, |started| started.elapsed().as_secs() + 1),
            place,
        }
    }
}

// 画法
impl Item {
    /// 排成行，开头包含与上一项之间的空行。
    pub(super) fn render(&self, env: &Env<'_>, place: Place, markdown: &mut Markdown) -> Drawn {
        let mut drawn = self.draw(env, place, markdown);
        if !drawn.rows.is_empty() {
            match place.gap {
                Gap::None => {}
                Gap::Blank => drawn.rows.insert(0, Line::default()),
                Gap::Railed => {
                    let rail = Span::styled("│", env.theme.rule());
                    drawn.rows.insert(0, Line::from(vec![Span::raw(" "), rail]));
                }
            }
        }
        drawn
    }

    fn draw(&self, env: &Env<'_>, place: Place, markdown: &mut Markdown) -> Drawn {
        let theme = env.theme;
        let mut block = Block::new(theme, env.width);
        let width = block.width();
        let gutter = if place.railed {
            Gutter::rail(theme.rule())
        } else {
            Gutter::blank()
        };
        match self {
            Self::Header(header) => Drawn {
                handle: 1,
                ..header.render(env).into()
            },
            Self::User(text) | Self::Told(text) => {
                let (words, bar) = match self {
                    Self::User(_) => (Token::UserMessageText, theme.fg(Token::Accent)),
                    _ => (Token::Muted, theme.rule()),
                };
                let format = Format {
                    text: theme.fg(words),
                    ..Format::LITERAL
                };
                block.rows(markdown.render(&plain(text), width, format, theme));
                block.band(Token::UserMessageBg, bar).into()
            }
            Self::Reply(text) => {
                let format = Format::default();
                block.rows(markdown.render(plain(text).trim(), width, format, theme));
                block.finish(&gutter).into()
            }
            Self::Thinking(thought) => thought.draw(env, &mut block, markdown).over(block, &gutter),
            Self::Tool(call) => call.draw(env, place),
            Self::Shell(run) => run.draw(env),
            Self::Command(command) => command.draw(env),
            Self::Output(output) => output.draw(env),
            Self::Exit(exit) => exit.draw(env),
            Self::Work(work) => {
                let line = work.line(env, width);
                let lit = lit(&line);
                block.rows([line]);
                lit.over(block, &chevron(theme, env.open()))
            }
            Self::Compaction { summary, tokens } => {
                let title = format!("Compacted from {} tokens", grouped(*tokens));
                block.text(&title, Token::Muted);
                let handle = block.len();
                if env.open() {
                    let format = colored(theme, Token::CustomMessageText);
                    block.gap();
                    block.rows(markdown.render(plain(summary).trim(), width, format, theme));
                }
                Drawn {
                    handle,
                    ..block.finish(&chevron(theme, env.open())).into()
                }
            }
            Self::Compacted { tokens, browsable } => {
                let mut note = format!(" · {} tokens", grouped(*tokens));
                if *browsable {
                    note.push_str(" · /tree shows the full history");
                }
                block.line(vec![
                    Span::styled("Earlier messages compacted", theme.fg(Token::Muted)),
                    Span::styled(note, theme.fg(Token::Dim)),
                ]);
                block
                    .finish(&Gutter::mark("◇", theme.fg(Token::Dim)))
                    .into()
            }
            Self::Plugin { label, text } => {
                block.line(vec![Span::styled(plain(label), theme.bold(Token::Muted))]);
                block.nested(|inner| {
                    let format = colored(theme, Token::CustomMessageText);
                    let width = inner.width();
                    inner.rows(markdown.render(plain(text).trim(), width, format, theme));
                });
                Lit(0..0).over(block, &gutter)
            }
            Self::Turn(summary) => {
                let line = summary.line(env, width);
                let lit = lit(&line);
                block.rows([line]);
                lit.over(block, &Gutter::mark("●", theme.fg(summary.token())))
            }
            Self::Facts(facts) => {
                for fact in facts {
                    fact.draw(&mut block);
                }
                block.finish(&gutter).into()
            }
            Self::Document(text) => {
                block.rows(markdown.render(text.trim(), width, Format::default(), theme));
                block.finish(&gutter).into()
            }
            Self::Notice { kind, text } => {
                let (symbol, token) = match kind {
                    NoticeKind::Status => (" ", Token::Dim),
                    NoticeKind::Warning => ("!", Token::Warning),
                    NoticeKind::Error => ("×", Token::Error),
                };
                let text = plain(text);
                let text = text.trim_end();
                // 算作一步的提示也只占一行，写不下的展开后写全。
                let line = Line::styled(text.replace('\n', " "), theme.fg(token));
                let cut = place.railed && (text.contains('\n') || line_width(&line) > width);
                if cut && !env.open() {
                    block.rows([truncate(&line, width, "…")]);
                } else {
                    block.text(text, token);
                }
                let handle = if cut { block.len() } else { 0 };
                let gutter = match kind {
                    NoticeKind::Status => gutter,
                    _ if place.railed => Gutter::rail(theme.fg(token)),
                    _ => Gutter::mark(symbol, theme.fg(token)),
                };
                Drawn {
                    handle,
                    ..block.finish(&gutter).into()
                }
            }
        }
    }
}

impl From<Vec<Line<'static>>> for Drawn {
    fn from(rows: Vec<Line<'static>>) -> Self {
        Self {
            rows,
            ..Self::default()
        }
    }
}

/// 光扫过的列，等正文排好窄栏之后再合成 [`Drawn`]。
pub(super) struct Lit(Range<usize>);

impl Lit {
    pub(super) fn over(self, block: Block<'_>, gutter: &Gutter) -> Drawn {
        Drawn {
            nested_from: block.nested_from(),
            handle: block.nested_from().unwrap_or(block.len()),
            rows: block.finish(gutter),
            lit: self.0,
            ..Drawn::default()
        }
    }
}

/// 一行标题的文字占对话区的哪几列。
pub(super) fn lit(line: &Line<'_>) -> Lit {
    Lit(GUTTER..GUTTER + line_width(line))
}

/// 点一下能展开或收起的标题。
fn chevron(theme: &Theme, open: bool) -> Gutter {
    Gutter::mark(if open { "▾" } else { "▸" }, theme.fg(Token::Dim))
}

fn colored(theme: &Theme, token: Token) -> Format {
    Format {
        text: theme.fg(token),
        ..Format::default()
    }
}

impl Thought {
    /// 已经想完，而且没想多久；从记录里还原的不知道多久，也算。
    pub(super) fn brief(&self) -> bool {
        let running = self.started.is_some() && self.took.is_none();
        !running && self.took.is_none_or(|took| took < SLOW)
    }

    /// `Thought for 1.2s`，没有隐藏时下面是全文。
    fn draw(&self, env: &Env<'_>, block: &mut Block<'_>, markdown: &mut Markdown) -> Lit {
        let theme = env.theme;
        let title = match (self.started, self.took) {
            (Some(_), None) => "Thinking".to_owned(),
            (_, Some(took)) if took >= SLOW => format!("Thought for {}", duration(took)),
            _ => "Thought".to_owned(),
        };
        let title = Line::styled(title, theme.fg(Token::Dim));
        let lit = lit(&title);
        let elapsed = self.started.filter(|_| self.took.is_none());
        let time = elapsed.and_then(|started| ticking(started.elapsed()));
        block.rows([with_time(title, time, block.width(), theme)]);
        if !env.hide_thinking {
            let format = Format {
                text: theme.fg(Token::ThinkingText).add_modifier(Modifier::ITALIC),
                ..Format::default()
            };
            block.nested(|inner| {
                let text = plain(&self.text);
                let width = inner.width();
                inner.rows(markdown.render(text.trim(), width, format, theme));
            });
        }
        lit
    }
}

impl Fact {
    fn draw(&self, block: &mut Block<'_>) {
        let theme = block.theme;
        let text = theme.fg(Token::Text);
        match self {
            Self::Heading(name) => {
                let bold = text.add_modifier(Modifier::BOLD);
                block.line(vec![Span::styled(name.clone(), bold)]);
            }
            Self::Pair(name, value, note) => {
                let dim = theme.fg(Token::Dim);
                block.line(vec![
                    Span::styled(format!("{name} "), dim),
                    Span::styled(plain(value), text),
                    Span::styled(note.clone(), dim),
                ]);
            }
            Self::Text(value) => {
                block.text(&plain(value), Token::Text);
            }
            Self::Gap => {
                block.gap();
            }
        }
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
