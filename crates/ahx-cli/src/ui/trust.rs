use super::theme::*;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use std::path::Path;

/// 启动时的项目信任对话框：目录、会加载的文件、选项。与 Pi 一样，决定之前不加载项目提示词。
pub(crate) fn draw(
    frame: &mut Frame,
    dir: &Path,
    files: &[String],
    choices: &[&str],
    selected: usize,
) {
    let screen = frame.area();
    frame.render_widget(Block::default().style(style(TEXT).bg(BG)), screen);
    // 边框两行，目录与两处空行三行。
    let height = (5 + files.len() + choices.len()) as u16;
    let width = screen.width.saturating_sub(4).min(76);
    let area = Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 2,
        width,
        height.min(screen.height),
    );
    frame.render_widget(Clear, area);
    let card = panel()
        .border_style(style(AMBER))
        .title_top(Line::styled(" 信任此目录？ ", bold(AMBER)));
    let inside = card.inner(area);
    frame.render_widget(card, area);

    let mut lines = vec![
        Line::styled(fit(&dir.to_string_lossy(), inside.width), bold(TEXT)),
        Line::from(""),
    ];
    for file in files {
        lines.push(Line::from(vec![
            Span::styled("• ", style(AMBER)),
            Span::styled(fit(file, inside.width.saturating_sub(2)), style(MUTED)),
        ]));
    }
    lines.push(Line::from(""));
    for (index, label) in choices.iter().enumerate() {
        let active = index == selected;
        let text = format!("{} {}. {label}", if active { "›" } else { " " }, index + 1);
        lines.push(Line::styled(
            fit(&text, inside.width),
            if active { bold(MINT) } else { style(MUTED) },
        ));
    }
    frame.render_widget(Paragraph::new(lines), inside);
}

pub(crate) fn draw_session_choice(
    frame: &mut Frame,
    prompt: &ahx_host::SessionStartupPrompt,
    choices: &[&str],
    selected: usize,
) {
    let screen = frame.area();
    frame.render_widget(Block::default().style(style(TEXT).bg(BG)), screen);
    let height = 11u16
        .saturating_add(choices.len() as u16)
        .min(screen.height);
    let width = screen.width.saturating_sub(4).min(76);
    let area = Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let title = if prompt.missing_cwd {
        " 会话工作目录不存在 "
    } else {
        " 会话位于其他目录 "
    };
    let card = panel()
        .border_style(style(AMBER))
        .title_top(Line::styled(title, bold(AMBER)));
    let inside = card.inner(area);
    frame.render_widget(card, area);
    let mut lines = vec![
        Line::styled("会话文件", style(MUTED)),
        Line::styled(
            fit(&prompt.session_path.to_string_lossy(), inside.width),
            style(TEXT),
        ),
        Line::from(""),
        Line::styled("记录目录", style(MUTED)),
        Line::styled(
            fit(&prompt.session_cwd.to_string_lossy(), inside.width),
            style(TEXT),
        ),
        Line::from(""),
        Line::styled("当前目录", style(MUTED)),
        Line::styled(
            fit(&prompt.current_cwd.to_string_lossy(), inside.width),
            style(TEXT),
        ),
        Line::from(""),
    ];
    for (index, label) in choices.iter().enumerate() {
        let active = index == selected;
        let text = format!("{} {}. {label}", if active { "›" } else { " " }, index + 1);
        lines.push(Line::styled(
            fit(&text, inside.width),
            if active { bold(MINT) } else { style(MUTED) },
        ));
    }
    frame.render_widget(Paragraph::new(lines), inside);
}
