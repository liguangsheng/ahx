//! `!` 命令块：上下两条横线之间是命令、输出和状态。

use super::{
    Env,
    block::{Block, EXPAND_KEY, expand_hint},
};
use crate::{
    text::plain,
    theme::{Theme, Token},
};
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

    pub(super) fn render(&self, env: &Env<'_>) -> Vec<Line<'static>> {
        let theme = env.theme;
        let expanded = env.expanded;
        let color = if self.excluded {
            Token::Dim
        } else {
            Token::BashMode
        };
        let mut block = Block::new(theme, env.width);
        for line in format!("$ {}", plain(&self.command)).split('\n') {
            block.line(vec![Span::styled(line.to_owned(), theme.bold(color))]);
        }

        let output = plain(&self.output);
        let lines: Vec<&str> = if output.is_empty() {
            Vec::new()
        } else {
            output.split('\n').collect()
        };
        let hidden = lines.len().saturating_sub(PREVIEW_LINES);
        if !lines.is_empty() {
            let shown = if expanded { 0 } else { hidden };
            let mut body = Block::new(theme, env.width);
            body.gap();
            for line in &lines[shown..] {
                body.text(line, Token::Muted);
            }
            let rows = body.into_rows();
            let skip = if expanded {
                0
            } else {
                rows.len().saturating_sub(PREVIEW_LINES)
            };
            block.rows(rows.into_iter().skip(skip));
        }

        if self.running() {
            block.gap().line(vec![
                Span::styled(env.spinner, theme.fg(color)),
                Span::styled(" Running... (escape to cancel)", theme.fg(Token::Muted)),
            ]);
        } else {
            let status = self.status_lines(theme, hidden, expanded);
            if !status.is_empty() {
                block.gap().lines(status);
            }
        }

        let border = Line::from(Span::styled("─".repeat(env.width), theme.fg(color)));
        let mut rows = vec![border.clone()];
        rows.extend(block.plain());
        rows.push(border);
        rows
    }

    fn status_lines(&self, theme: &Theme, hidden: usize, expanded: bool) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if hidden > 0 && expanded {
            lines.push(Line::from(vec![
                Span::styled("(", theme.fg(Token::Muted)),
                Span::styled(EXPAND_KEY, theme.fg(Token::Dim)),
                Span::styled(" to collapse)", theme.fg(Token::Muted)),
            ]));
        } else if hidden > 0 {
            let lead = format!("... {hidden} more lines (");
            lines.push(Line::from(expand_hint(theme, &lead)));
        }
        match self.status {
            ShellStatus::Cancelled => {
                lines.push(Line::from(Span::styled(
                    "(cancelled)",
                    theme.fg(Token::Warning),
                )));
            }
            ShellStatus::Finished(Some(code)) if code != 0 => {
                lines.push(Line::from(Span::styled(
                    format!("(exit {code})"),
                    theme.fg(Token::Error),
                )));
            }
            _ => {}
        }
        if let Some(note) = &self.truncated {
            lines.push(Line::from(Span::styled(
                plain(note),
                theme.fg(Token::Warning),
            )));
        }
        lines
    }
}
