use super::theme::*;
use crate::app::App;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

// 按键与动作；动作只用几个字。
const KEYS: [(&str, &str); 13] = [
    ("Enter", "发送 / 引导消息"),
    ("Shift-Enter", "换行"),
    ("Alt-Enter / Tab（忙时）", "后续消息"),
    ("Alt-Up", "取回排队消息"),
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

pub(super) fn sessions(frame: &mut Frame, picker: &crate::app::SessionPicker) {
    let screen = frame.area();
    let width = screen.width.saturating_sub(8).min(88);
    let visible = picker.visible();
    let height = (visible.len().min(12) as u16 + 5).min(screen.height.saturating_sub(2));
    let area = Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 3,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let title = if picker.startup {
        " Resume session "
    } else {
        " Sessions "
    };
    let card = panel()
        .border_style(style(BLUE))
        .title_top(Line::styled(title, bold(BLUE)));
    let inside = card.inner(area);
    frame.render_widget(card, area);

    let mut lines = vec![Line::styled(
        format!("Filter: {}", picker.filter),
        style(MUTED),
    )];
    let row_count = height.saturating_sub(4) as usize;
    let start = picker.selected.saturating_sub(row_count.saturating_sub(1));
    for (index, session) in visible.iter().enumerate().skip(start).take(row_count) {
        let selected = index == picker.selected;
        let label = session
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&session.first_message);
        let age = session.modified.elapsed().unwrap_or_default();
        let time = if age.as_secs() < 60 {
            format!("{}s", age.as_secs())
        } else if age.as_secs() < 3600 {
            format!("{}m", age.as_secs() / 60)
        } else if age.as_secs() < 86_400 {
            format!("{}h", age.as_secs() / 3600)
        } else {
            format!("{}d", age.as_secs() / 86_400)
        };
        let text = fit(
            &format!(
                "{} {}  {}  {} messages",
                if selected { "›" } else { " " },
                label,
                time,
                session.message_count
            ),
            inside.width,
        );
        lines.push(Line::styled(
            text,
            if selected { bold(MINT) } else { style(TEXT) },
        ));
    }
    if visible.is_empty() {
        lines.push(Line::styled("No sessions found", style(DIM)));
    }
    lines.push(Line::styled(
        "↑↓ select  Enter resume  Esc close",
        style(DIM),
    ));
    frame.render_widget(Paragraph::new(lines), inside);
}

pub(super) fn tree(frame: &mut Frame, picker: &crate::app::tree::TreePicker) {
    use crate::app::tree::{TreePickerMode, entry_kind, entry_text};
    let screen = frame.area();
    let width = screen.width.saturating_sub(8).min(92);
    let visible = picker.visible();
    let height = (visible.len().min(14) as u16 + 6).min(screen.height.saturating_sub(2));
    let area = Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 3,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let title = if picker.mode == TreePickerMode::Fork {
        " Fork from message "
    } else {
        " Session Tree "
    };
    let card = panel()
        .border_style(style(BLUE))
        .title_top(Line::styled(title, bold(BLUE)));
    let inside = card.inner(area);
    frame.render_widget(card, area);
    let mut lines = vec![Line::styled(
        format!("Filter: {}", picker.filter),
        style(MUTED),
    )];
    let row_count = height.saturating_sub(5) as usize;
    let start = picker.selected.saturating_sub(row_count.saturating_sub(1));
    for (index, entry) in visible.iter().enumerate().skip(start).take(row_count) {
        let selected = index == picker.selected;
        let depth = entry_depth(&picker.entries, entry);
        let row = format!(
            "{}{}{}: {}",
            "  ".repeat(depth.min(8)),
            if selected { "› " } else { "  " },
            entry_kind(entry),
            entry_text(entry).replace(['\n', '\r'], " ")
        );
        lines.push(Line::styled(
            fit(&row, inside.width),
            if selected { bold(MINT) } else { style(TEXT) },
        ));
    }
    if visible.is_empty() {
        lines.push(Line::styled("No matching entries", style(DIM)));
    }
    lines.push(Line::styled(
        "↑↓ select  Enter choose  Esc close",
        style(DIM),
    ));
    frame.render_widget(Paragraph::new(lines), inside);
}

fn entry_depth(entries: &[ahx_core::Entry], entry: &ahx_core::Entry) -> usize {
    let by_id: std::collections::HashMap<_, _> = entries
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect();
    let mut depth = 0;
    let mut parent = entry.parent_id.as_deref();
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = parent {
        if !seen.insert(id) {
            break;
        }
        let Some(entry) = by_id.get(id) else {
            break;
        };
        depth += 1;
        parent = entry.parent_id.as_deref();
    }
    depth
}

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
    let command_lines = [
        "/model /thinking /compact /resume /tree /fork",
        "/new /session /name /plugins /motion /quit",
    ];
    let height =
        (KEYS.len() as u16 + command_lines.len() as u16 + 3).min(screen.height.saturating_sub(2));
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
    lines.push(Line::from(""));
    lines.extend(
        command_lines
            .into_iter()
            .map(|line| Line::styled(line, style(DIM))),
    );
    frame.render_widget(Paragraph::new(lines), inside);
}
