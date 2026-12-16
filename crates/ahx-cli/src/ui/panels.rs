use super::theme::*;
use crate::app::App;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

// 按键与动作；动作只用几个字。
const KEYS: [(&str, &str); 11] = [
    ("Enter", "发送"),
    ("Shift/Alt-Enter", "换行"),
    ("Esc", "取消请求"),
    ("PgUp / PgDn", "滚动"),
    ("Ctrl-End", "回到最新"),
    ("Ctrl-L", "选择模型"),
    ("Ctrl-P / Shift-Ctrl-P", "下一个 / 上一个模型"),
    ("Ctrl-T", "thinking 显示"),
    ("Ctrl-O", "工具详情"),
    ("Shift-Tab", "切换 thinking 档位"),
    ("Ctrl-C", "退出"),
];

const COMMANDS: &str = "/model /thinking /clear /plugins /motion /quit";

pub(super) fn thinking(frame: &mut Frame, app: &App) {
    let Some(picker) = &app.thinking_picker else {
        return;
    };
    let screen = frame.area();
    let width = 34.min(screen.width.saturating_sub(4));
    let height = (picker.levels.len() as u16 + 4).min(screen.height.saturating_sub(2));
    let area = Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 3,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let card = panel()
        .border_style(style(BLUE))
        .title_top(Line::styled(" Thinking ", bold(BLUE)));
    let inside = card.inner(area);
    frame.render_widget(card, area);
    let lines: Vec<Line> = picker
        .levels
        .iter()
        .enumerate()
        .map(|(index, level)| {
            let selected = index == picker.selected;
            let current = *level == app.thinking_level;
            Line::from(vec![
                Span::styled(if selected { "› " } else { "  " }, bold(MINT)),
                Span::styled(if current { "✓ " } else { "  " }, style(MINT)),
                Span::styled(
                    level.to_string(),
                    if selected { bold(MINT) } else { style(TEXT) },
                ),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inside);
}

/// F1：按键表和命令列表，没有说明文字。
pub(super) fn help(frame: &mut Frame, app: &App) {
    let screen = frame.area();
    // 边框两行、空行、命令行。
    let height = (KEYS.len() as u16 + 4).min(screen.height.saturating_sub(2));
    let width = screen.width.saturating_sub(4).min(50);
    let area = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let fade = app.motion.reveal(app.help_opened, 0.16);
    let card = panel()
        .border_style(style(mix(BORDER, MINT, fade)))
        .title_top(Line::styled(" 快捷键 ", bold(MINT)));
    let inside = card.inner(area);
    frame.render_widget(card, area);
    let mut lines: Vec<Line> = KEYS
        .iter()
        .map(|(key, action)| {
            Line::from(vec![
                Span::styled(format!("{key:<23}"), style(BLUE)),
                Span::styled(*action, style(MUTED)),
            ])
        })
        .collect();
    lines.extend([Line::from(""), Line::styled(COMMANDS, style(DIM))]);
    frame.render_widget(Paragraph::new(lines), inside);
}
