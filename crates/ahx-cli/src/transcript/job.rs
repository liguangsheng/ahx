//! 进到一条后台命令里看到的：命令钉在最上面，下面是它的输出，最后写怎么结束的。
//!
//! ```text
//! ▌  $ cargo test --workspace
//! ▌    started 18:08:28 · stops after 15m · /tmp/ahx-bash-3fa9c1.log
//!
//!    test config::reads_the_file ... ok
//!    test net::retry::backs_off ... FAILED
//!
//!  ● Exit 101 after 2m 10s · 18:10:38 · 3.4KB
//! ```

use super::{
    Env, Fold, GUTTER, Item, Position, Role, Target, Transcript, View,
    block::{Block, Gutter},
    item::Drawn,
    tool::duration,
};
use crate::{
    text::{plain, truncate, width, wrap, wrap_anywhere},
    theme::Token,
};
use ahx_host::{
    format_size,
    jobs::{Ending, Past},
};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

/// 命令平时最多列出几行。
const COMMAND_LINES: usize = 3;

/// 输出分段放，来了新的只重排最后一段；一段最多这么多行、大约这么多字节。
const BLOCK_LINES: usize = 200;
const BLOCK_BYTES: usize = 16 * 1024;

/// 命令本身和它的几件事。
pub(crate) struct Command {
    pub(crate) text: String,
    /// 几点启动的；很早以前的会话里没有记。
    pub(crate) started: Option<String>,
    /// 跑多久就要停下；没有时限，或者已经结束了，就不写。
    pub(crate) limit: Option<String>,
    /// 输出写在哪个文件；没能写时为 None。
    pub(crate) file: Option<String>,
}

/// 一段输出，写成终端上看到的样子：`\r` 之后的字盖掉这一行原来的，例如进度条。
#[derive(Default)]
pub(crate) struct Output {
    /// 在它前面有多少字节没有列出来。
    skipped: u64,
    /// 还没有输出过。
    waiting: bool,
    text: String,
    lines: usize,
    /// 最后一行从哪里开始。
    line: usize,
    /// 刚来过 `\r`，再有字就从头写过这一行。
    returned: bool,
}

/// 怎么结束的。
pub(crate) struct Exit {
    title: String,
    token: Token,
    notes: Vec<String>,
}

impl Command {
    pub(super) fn draw(&self, env: &Env<'_>) -> Drawn {
        let theme = env.theme;
        let style = theme.fg(Token::UserMessageText);
        let text = plain(&self.text);
        let lines = text.trim_matches('\n').split('\n');

        let mut block = Block::new(theme, env.width);
        let (mut folds, mut more) = (false, None);
        let mut continued = Vec::new();
        let sign = Span::styled("$ ", theme.fg(Token::Dim));
        block.signed(sign, |inner| {
            let rows;
            (rows, continued) = folded(lines, style, |line| wrap(line, inner.width()));
            if env.open() {
                folds = rows.len() > COMMAND_LINES + 1;
                inner.rows(rows);
            } else {
                folds = inner.head(&rows, rows.len(), COMMAND_LINES);
                more = folds.then(|| inner.len() - 1);
            }
            // 收起的和下面几件事都不是从命令折过来的。
            let shown = more.unwrap_or(inner.len());
            continued.retain(|(row, _)| *row < shown);
            for line in self.facts(inner.width()) {
                inner.text(&line, Token::Dim);
            }
        });
        let nested_from = block.nested_from();
        let mut rows = block.band(Token::UserMessageBg, theme.rule());
        rows.push(Line::default());
        Drawn {
            handle: usize::from(folds),
            more,
            nested_from,
            continued,
            ..rows.into()
        }
    }

    /// 几件事接成一行，放不下时从整件事的开头换行，路径才完整。
    fn facts(&self, room: usize) -> Vec<String> {
        let started = self.started.iter().map(|at| format!("started {at}"));
        let limit = self
            .limit
            .iter()
            .map(|limit| format!("stops after {limit}"));
        let file = self.file.iter().map(|file| plain(file));
        let mut lines: Vec<String> = Vec::new();
        for fact in started.chain(limit).chain(file) {
            match lines.last_mut() {
                Some(last) if width(last) + width(&fact) + 3 <= room => {
                    last.push_str(" · ");
                    last.push_str(&fact);
                }
                _ => lines.push(fact),
            }
        }
        lines
    }
}

impl Output {
    pub(super) fn has_content(&self) -> bool {
        self.waiting || self.skipped > 0 || !self.text.is_empty()
    }

    /// 放满了，之后的另起一段。平时断在一行的末尾，只有很长的一行才从中间断开。
    fn full(&self) -> bool {
        let line_done = self.line == self.text.len();
        let long = self.text.len() >= BLOCK_BYTES;
        line_done && (long || self.lines >= BLOCK_LINES) || self.text.len() >= 2 * BLOCK_BYTES
    }

    /// 接上新的输出，返回放不下的部分。
    fn print<'t>(&mut self, mut text: &'t str) -> &'t str {
        self.waiting = false;
        while !text.is_empty() && !self.full() {
            let words = text.find(['\n', '\r']).unwrap_or(text.len());
            if words > 0 {
                if std::mem::take(&mut self.returned) {
                    self.text.truncate(self.line);
                }
                // 很长的一行也不会超出一段的大小太多。
                let mut words = words.min(2 * BLOCK_BYTES - self.text.len());
                while !text.is_char_boundary(words) {
                    words += 1;
                }
                self.text.push_str(&text[..words]);
                text = &text[words..];
                continue;
            }
            if text.starts_with('\n') {
                self.text.push('\n');
                self.line = self.text.len();
                self.lines += 1;
            }
            self.returned = text.starts_with('\r');
            text = &text[1..];
        }
        text
    }

    /// 到这一段末尾为止，比上一段多了多少字节。
    fn passed(&self) -> u64 {
        self.skipped + self.text.len() as u64
    }

    pub(super) fn estimated_rows(&self, width: usize) -> usize {
        let room = width.saturating_sub(GUTTER + 1).max(1);
        let lines = self.text.split_terminator('\n');
        lines.map(|line| line.len().div_ceil(room).max(1)).sum()
    }

    pub(super) fn draw(&self, env: &Env<'_>) -> Drawn {
        let mut block = Block::new(env.theme, env.width);
        if self.waiting {
            block.text("No output yet", Token::Dim);
        }
        if self.skipped > 0 {
            let size = format_size(usize::try_from(self.skipped).unwrap_or(usize::MAX));
            block.text(&format!("… {size} of earlier output"), Token::Dim);
        }
        let text = plain(&self.text);
        let style = env.theme.fg(Token::ToolOutput);
        // 折得和终端一样。
        let fold = |line: &Line<'_>| wrap_anywhere(line, block.width());
        let (rows, mut continued) = folded(text.split_terminator('\n'), style, fold);
        for (row, _) in &mut continued {
            *row += block.len();
        }
        block.rows(rows);
        Drawn {
            continued,
            ..block.finish(&Gutter::blank()).into()
        }
    }
}

/// 用 `fold` 折行。另外返回哪几行是从上一行折过来的，和断开处的空格，见 [`Drawn::continued`]。
fn folded<'t>(
    lines: impl Iterator<Item = &'t str>,
    style: Style,
    fold: impl Fn(&Line<'_>) -> Vec<Line<'static>>,
) -> (Vec<Line<'static>>, Vec<(usize, String)>) {
    let mut rows = Vec::new();
    let mut continued = Vec::new();
    for line in lines {
        // 折到了 `line` 的哪里。
        let mut at = 0;
        for (index, row) in fold(&Line::styled(line, style)).into_iter().enumerate() {
            let text = row.to_string();
            // 按词折行时丢掉了断开处的空格，从原文里找回来。
            if let Some(gap) = line[at..].find(&text) {
                let before = line[..at].trim_end().len();
                at += gap;
                if index > 0 {
                    continued.push((rows.len(), line[before..at].to_owned()));
                }
                at += text.len();
            }
            rows.push(row);
        }
    }
    (rows, continued)
}

impl Exit {
    /// `at` 是几点结束的，写成给人看的样子。
    pub(crate) fn new(past: &Past, at: Option<String>) -> Self {
        let mut notes = Vec::new();
        // 没有用时的，是跟着 ahx 停下、没有等到结果的。
        let (title, token) = match (&past.ending, past.took.map(duration)) {
            (None, _) | (_, None) => ("Stopped with ahx".into(), Token::Warning),
            (Some(ending), Some(took)) => match ending {
                Ending::Exited(0) => (format!("Completed in {took}"), Token::Success),
                Ending::Exited(code) => (format!("Exit {code} after {took}"), Token::Error),
                Ending::TimedOut(_) => (format!("Timed out after {took}"), Token::Error),
                Ending::Stopped(_) => (format!("Stopped after {took}"), Token::Warning),
                Ending::Flooded => {
                    notes.push("too much output".into());
                    (format!("Stopped after {took}"), Token::Error)
                }
                Ending::Failed(why) => {
                    let why = plain(why).replace('\n', " ");
                    (format!("Failed after {took}: {why}"), Token::Error)
                }
            },
        };
        notes.extend(at);
        notes.extend(past.size.map(|size| match size {
            0 => "no output".into(),
            size => format_size(size),
        }));
        Self {
            title,
            token,
            notes,
        }
    }

    /// 只占一行，放不下时从后往前去掉。
    pub(super) fn draw(&self, env: &Env<'_>) -> Drawn {
        let theme = env.theme;
        let mut block = Block::new(theme, env.width);
        let mut line = Line::styled(self.title.clone(), theme.fg(Token::Muted));
        for note in &self.notes {
            let note = Span::styled(format!(" · {note}"), theme.fg(Token::Dim));
            if line.width() + note.width() > block.width() {
                break;
            }
            line.push_span(note);
        }
        let line = truncate(&line, block.width(), "…");
        block.rows([line]);
        block
            .finish(&Gutter::mark("●", theme.fg(self.token)))
            .into()
    }
}

// 一条命令的输出
impl Transcript {
    /// 命令钉在最上面，输出从下面接着写。
    pub(crate) fn of_command(command: Command) -> Self {
        let mut transcript = Self {
            headed: true,
            ..Self::default()
        };
        transcript.add(Item::Command(command), Role::Plain);
        let waiting = Output {
            waiting: true,
            ..Output::default()
        };
        transcript.add(Item::Output(waiting), Role::Plain);
        transcript
    }

    /// 接在输出的末尾。
    pub(crate) fn print(&mut self, mut text: &str) {
        while !text.is_empty() {
            if let Some(last) = self.entries.last_mut()
                && let Item::Output(output) = &mut last.item
                && !output.full()
            {
                text = output.print(text);
                last.changed();
            } else {
                self.add(Item::Output(Output::default()), Role::Plain);
            }
        }
    }

    /// 列着多少字节的输出。
    pub(crate) fn output_size(&self) -> usize {
        let outputs = self.items().filter_map(|item| match item {
            Item::Output(output) => Some(output.text.len()),
            _ => None,
        });
        outputs.sum()
    }

    /// 去掉前面的输出，留下末尾大约 `keep` 字节，视口回到末尾。
    pub(crate) fn trim_output(&mut self, keep: usize) {
        let mut held = self.output_size();
        let mut skipped = 0;
        let mut gone = 0;
        for entry in &self.entries[1..] {
            let Item::Output(output) = &entry.item else {
                break;
            };
            held -= output.text.len();
            if held < keep {
                break;
            }
            skipped += output.passed();
            gone += 1;
        }
        self.entries.drain(1..=gone);
        if let Some(first) = self.entries.get_mut(1)
            && let Item::Output(output) = &mut first.item
        {
            output.skipped += skipped;
            first.changed();
        }
        self.back_to_end();
    }

    /// 接下来的输出和前面的隔着 `bytes` 字节没有读：前面的都去掉，只写一共省略了多少。
    pub(crate) fn skip_output(&mut self, bytes: u64) {
        let outputs = self.items().filter_map(|item| match item {
            Item::Output(output) => Some(output.passed()),
            _ => None,
        });
        let output = Output {
            skipped: outputs.sum::<u64>() + bytes,
            ..Output::default()
        };
        self.entries.truncate(1);
        self.add(Item::Output(output), Role::Plain);
        self.back_to_end();
    }

    fn back_to_end(&mut self) {
        self.view = View::End;
        self.top = Position::default();
        self.before_opening = None;
    }

    /// 结束了，不会再有输出。
    pub(crate) fn conclude(&mut self, exit: Exit) {
        for entry in &mut self.entries {
            match &mut entry.item {
                Item::Command(command) => command.limit = None,
                Item::Output(output) if output.waiting => output.waiting = false,
                _ => continue,
            }
            entry.changed();
        }
        self.add(Item::Exit(exit), Role::Plain);
    }

    /// 点开钉住的命令之后它和输出一起滚动，所以从头看起；收起时回到原来看的地方。
    pub(super) fn turn_to_head(&mut self, target: Target, before: View) {
        if !self.headed || !matches!(target, Target::Title(0) | Target::More(0)) {
            return;
        }
        self.view = if self.entries[0].fold == Fold::Open {
            self.before_opening = Some(before);
            View::At(Position::default())
        } else {
            self.before_opening.take().unwrap_or_default()
        };
    }

    /// 命令在最上面钉住几行，不超过一半。点开之后可能占满一屏，就不钉了。
    pub(super) fn head_rows(&mut self, env: &Env<'_>, height: usize) -> usize {
        if !self.headed {
            return 0;
        }
        let place = self.place(0);
        let head = &mut self.entries[0];
        let rows = head.rows(env, place).len();
        let handle = head.rendered.as_ref().map_or(0, |(_, drawn)| drawn.handle);
        if head.opened() && handle > 0 {
            return 0;
        }
        rows.min(height / 2)
    }
}
