//! 启动时的提问：信任目录、会话目录不一致。此时还没有载入设置，用 system 主题。

use super::dialogs::rule;
use crate::{
    text::{plain, wrap},
    theme::{Theme, Token},
};
use ratatui::{
    Frame,
    text::{Line, Span},
};

pub(crate) struct Question {
    pub(crate) title: String,
    /// 标题下面的说明，一项一行。
    pub(crate) details: Vec<String>,
    pub(crate) choices: Vec<String>,
}

pub(crate) fn draw(frame: &mut Frame, question: &Question, selected: usize, theme: &Theme) {
    let screen = frame.area();
    let width = usize::from(screen.width);
    let accent = theme.fg(Token::Accent);
    let mut lines = vec![
        rule(width, theme.fg(Token::Border)),
        Line::default(),
        Line::styled(format!(" {}", question.title), theme.bold(Token::Accent)),
        Line::default(),
    ];
    for detail in &question.details {
        let line = Line::from(Span::styled(plain(detail), theme.fg(Token::Muted)));
        lines.extend(
            wrap(&line, width.saturating_sub(2))
                .into_iter()
                .map(|mut line| {
                    line.spans.insert(0, Span::raw(" "));
                    line
                }),
        );
    }
    lines.push(Line::default());
    for (index, choice) in question.choices.iter().enumerate() {
        let (arrow, style) = if index == selected {
            ("→ ", accent)
        } else {
            ("  ", theme.fg(Token::Text))
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" {arrow}"), accent),
            Span::styled(plain(choice), style),
        ]));
    }
    lines.extend([Line::default(), rule(width, theme.fg(Token::Border))]);
    // 放不下时优先保证能看到选项。
    let skip = lines.len().saturating_sub(usize::from(screen.height));
    super::draw_lines(frame, screen, lines.split_off(skip));
}
