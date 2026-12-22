use super::theme::*;
use crate::app::App;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

// 按键与动作；动作只用几个字。
const KEYS: [(&str, &str); 14] = [
    ("Enter", "发送 / 引导消息"),
    ("Shift-Enter", "换行"),
    ("Alt-Enter / Tab（忙时）", "后续消息"),
    ("Alt-Up", "取回排队消息"),
    ("Esc", "取消请求"),
    ("Esc Esc（空编辑器）", "打开会话树"),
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
    use crate::app::tree::{TreePickerMode, entry_text};
    let screen = frame.area();
    let width = (u32::from(screen.width) * 4).div_ceil(5) as u16;
    let height = (u32::from(screen.height) * 4).div_ceil(5) as u16;
    let visible = picker.visible();
    let area = Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 2,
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
        "↑↓ move · PgUp/PgDn page · Enter choose · Esc close",
        style(DIM),
    )];
    lines.push(Line::from(vec![
        Span::styled("Type to search: ", style(MUTED)),
        Span::styled(picker.filter.clone(), bold(BLUE)),
    ]));
    let row_count = height.saturating_sub(5) as usize;
    let start = picker
        .selected
        .saturating_sub(row_count / 2)
        .min(visible.len().saturating_sub(row_count));
    let end = start.saturating_add(row_count).min(visible.len());
    let range = if start < end {
        format!("{}–{}", start + 1, end)
    } else {
        "0–0".to_owned()
    };
    let by_id: std::collections::HashMap<_, _> = picker
        .entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let last_sibling_by_parent: std::collections::HashMap<_, _> = picker
        .entries
        .iter()
        .map(|entry| (entry.parent_id.as_deref(), entry.id.as_str()))
        .collect();
    let sibling_count_by_parent =
        picker
            .entries
            .iter()
            .fold(std::collections::HashMap::new(), |mut counts, entry| {
                *counts.entry(entry.parent_id.as_deref()).or_insert(0usize) += 1;
                counts
            });
    let active_path: std::collections::HashSet<_> =
        ahx_core::branch_entries(&picker.entries, picker.current_leaf_id.as_deref())
            .into_iter()
            .map(|entry| entry.id)
            .collect();
    for (index, entry) in visible.iter().enumerate().skip(start).take(row_count) {
        let selected = index == picker.selected;
        let guide = entry_tree_guide(
            entry,
            &by_id,
            &last_sibling_by_parent,
            &sibling_count_by_parent,
        );
        let (label, label_color) = tree_entry_label(entry);
        let mut content = entry_text(entry).replace(['\n', '\r'], " ");
        if content.is_empty()
            && matches!(
                &entry.payload,
                ahx_core::EntryPayload::Message(ahx_core::Message::Assistant(_))
            )
        {
            content = "(no content)".into();
        }
        let cursor = if selected { "› " } else { "  " };
        let is_active = active_path.contains(entry.id.as_str());
        let path_marker = if is_active { "• " } else { "  " };
        let fixed_width = UnicodeWidthStr::width(cursor)
            + UnicodeWidthStr::width(path_marker)
            + UnicodeWidthStr::width(label.as_str());
        let guide = fit(&guide, inside.width.saturating_sub(fixed_width as u16));
        let content_width = inside
            .width
            .saturating_sub((fixed_width + UnicodeWidthStr::width(guide.as_str())) as u16);
        let content = fit(&content, content_width);
        let used_width = fixed_width
            + UnicodeWidthStr::width(guide.as_str())
            + UnicodeWidthStr::width(content.as_str());
        let mut row = Line::from(vec![
            Span::styled(cursor, if selected { bold(BLUE) } else { style(DIM) }),
            Span::styled(guide, style(DIM)),
            Span::styled(path_marker, if is_active { bold(MINT) } else { style(DIM) }),
            Span::styled(label, style(label_color)),
            Span::styled(content, if selected { bold(TEXT) } else { style(TEXT) }),
            Span::raw(" ".repeat(inside.width.saturating_sub(used_width as u16) as usize)),
        ]);
        if selected {
            row = row.style(ratatui::style::Style::default().bg(RAISED));
        }
        lines.push(row);
    }
    if visible.is_empty() {
        lines.push(Line::styled("No matching entries", style(DIM)));
    }
    let footer = format!(
        "  ({}/{}) · entries {range} · Home/End first/last",
        if visible.is_empty() {
            0
        } else {
            picker.selected + 1
        },
        visible.len()
    );
    lines.push(Line::styled(fit(&footer, inside.width), style(MUTED)));
    frame.render_widget(Paragraph::new(lines), inside);
}

fn tree_entry_label(entry: &ahx_core::Entry) -> (String, ratatui::style::Color) {
    use ahx_core::{EntryPayload, Message};
    match &entry.payload {
        EntryPayload::Message(Message::User(_))
        | EntryPayload::Message(Message::UserWithImages { .. }) => ("user: ".into(), BLUE),
        EntryPayload::Message(Message::Assistant(_)) => ("assistant: ".into(), MINT),
        EntryPayload::Message(Message::ToolResult(result)) => {
            (format!("[{}]: ", result.tool_name), MUTED)
        }
        EntryPayload::Message(Message::ToolResultWithImages { result, .. }) => {
            (format!("[{}]: ", result.tool_name), MUTED)
        }
        EntryPayload::Message(Message::BashExecution(_)) => ("[bash]: ".into(), DIM),
        EntryPayload::Message(Message::System(_)) => ("[system]: ".into(), DIM),
        EntryPayload::Message(Message::Custom(custom)) => {
            (format!("[{}]: ", custom.custom_type), LILAC)
        }
        EntryPayload::Message(Message::CompactionSummary { .. }) | EntryPayload::Compaction(_) => {
            ("[compaction]: ".into(), LILAC)
        }
        EntryPayload::ModelChange { .. } => ("[model]: ".into(), BLUE),
        EntryPayload::ThinkingLevelChange { .. } => ("[thinking]: ".into(), AMBER),
        EntryPayload::SessionInfo { .. } => ("[session]: ".into(), DIM),
        EntryPayload::ContextOmission { .. } => ("[context edit]: ".into(), DIM),
        EntryPayload::CompactionFailure { .. } => ("[compaction failed]: ".into(), LILAC),
        EntryPayload::TurnStatus { .. } => ("[turn]: ".into(), DIM),
    }
}

fn entry_tree_guide<'a>(
    entry: &'a ahx_core::Entry,
    by_id: &std::collections::HashMap<&'a str, &'a ahx_core::Entry>,
    last_sibling_by_parent: &std::collections::HashMap<Option<&'a str>, &'a str>,
    sibling_count_by_parent: &std::collections::HashMap<Option<&'a str>, usize>,
) -> String {
    let mut path = vec![entry];
    let mut parent = entry.parent_id.as_deref();
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = parent {
        if !seen.insert(id) {
            break;
        }
        let Some(ancestor) = by_id.get(id) else {
            break;
        };
        path.push(*ancestor);
        parent = ancestor.parent_id.as_deref();
    }
    path.reverse();

    let mut guide = String::new();
    for (index, node) in path.iter().enumerate() {
        let is_branch_child = sibling_count_by_parent
            .get(&node.parent_id.as_deref())
            .is_some_and(|count| *count > 1);
        if !is_branch_child {
            continue;
        }
        let has_later_sibling = last_sibling_by_parent
            .get(&node.parent_id.as_deref())
            .is_some_and(|last_id| *last_id != node.id);
        if index + 1 == path.len() {
            guide.push_str(if has_later_sibling {
                "├─ "
            } else {
                "└─ "
            });
        } else {
            guide.push_str(if has_later_sibling { "│  " } else { "   " });
        }
    }
    guide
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
