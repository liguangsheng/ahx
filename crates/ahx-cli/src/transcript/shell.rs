//! `!` 命令：命令和用户消息一样铺色带，输出接在下面。

use super::{
    Env,
    block::{Block, Gutter},
    item::Drawn,
};
use crate::{text::plain, theme::Token};
use ratatui::text::{Line, Span};

/// 折叠时显示的输出行数。
const PREVIEW_LINES: usize = 20;
/// 运行中最多留多少输出，与最终截断的上限一致；更早的不会再显示。
const LIVE_BYTES: usize = 50 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellStatus {
    Running,
    Finished(Option<i32>),
    Cancelled,
}

#[derive(Clone, Debug)]
pub(crate) struct ShellRun {
    pub(crate) command: String,
    pub(crate) output: String,
    /// `!!` 命令，输出不给模型看。
    pub(crate) excluded: bool,
    pub(crate) status: ShellStatus,
    /// 输出被截断时，完整输出在哪里。
    pub(crate) truncated: Option<String>,
}

impl ShellRun {
    pub(crate) fn new(command: String, excluded: bool) -> Self {
        Self {
            command,
            output: String::new(),
            excluded,
            status: ShellStatus::Running,
            truncated: None,
        }
    }

    pub(super) fn running(&self) -> bool {
        self.status == ShellStatus::Running
    }

    pub(crate) fn append(&mut self, chunk: &str) {
        self.output.push_str(chunk);
        // 攒到两倍再裁，免得每来一块都搬动整段。
        if self.output.len() > LIVE_BYTES * 2 {
            let from = self.output.len() - LIVE_BYTES;
            let cut = self.output.as_bytes()[from..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(self.output.len(), |offset| from + offset + 1);
            self.output.drain(..cut);
        }
    }

    pub(super) fn draw(&self, env: &Env<'_>) -> Drawn {
        let theme = env.theme;
        let (sign, token) = if self.excluded {
            ("!! ", Token::Dim)
        } else {
            ("! ", Token::BashMode)
        };
        let mut title = Block::new(theme, env.width);
        for (index, line) in plain(&self.command).split('\n').enumerate() {
            let lead = if index == 0 {
                Span::styled(sign, theme.bold(token))
            } else {
                Span::raw(" ".repeat(sign.len()))
            };
            let line = Span::styled(line.to_owned(), theme.fg(Token::UserMessageText));
            title.line(vec![lead, line]);
        }
        let mut rows = title.band(Token::UserMessageBg, theme.fg(token));

        let mut body = Block::new(theme, env.width);
        let output = plain(&self.output);
        let output = output.trim_end_matches('\n');
        if !output.is_empty() {
            let style = theme.fg(Token::ToolOutput);
            let lines = output.split('\n');
            let lines = lines.map(|line| Line::styled(line.to_owned(), style));
            let limit = (!env.expanded).then_some(PREVIEW_LINES);
            body.tail(lines.collect(), limit);
        }
        // 输出长到收起时要省略的才能点：点命令，或者下面那句 `… 5 earlier lines`。
        let handle = match body.len() > PREVIEW_LINES {
            true => rows.len() + usize::from(!env.expanded),
            false => 0,
        };
        match self.status {
            ShellStatus::Cancelled => {
                body.text("cancelled", Token::Warning);
            }
            ShellStatus::Finished(Some(code)) if code != 0 => {
                body.text(&format!("exit {code}"), Token::Error);
            }
            _ => {}
        }
        if let Some(note) = &self.truncated {
            body.text(&plain(note), Token::Warning);
        }
        rows.extend(body.finish(&Gutter::blank()));
        Drawn {
            handle,
            ..rows.into()
        }
    }
}
