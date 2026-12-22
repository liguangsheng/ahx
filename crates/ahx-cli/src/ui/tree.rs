//! 会话树：每个条目一行，分支处画连线，当前分支上的条目前面有圆点。

use super::{
    composer::with_cursor,
    dialogs::{Panel, rule},
    home_path,
};
use crate::{
    app::{
        tree::{TreeMode, TreePicker},
        window,
    },
    text::{plain, truncate},
    theme::{Theme, Token},
};
use ahx_core::{Entry, EntryPayload, Message, ToolCall};
use ratatui::{
    style::Modifier,
    text::{Line, Span},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

pub(super) fn panel(picker: &TreePicker, theme: &Theme, width: usize, height: usize) -> Panel {
    let border = theme.fg(Token::Border);
    let muted = theme.fg(Token::Muted);
    let dim = theme.fg(Token::Dim);
    let title = match picker.mode {
        TreeMode::Navigate => "  Session Tree",
        TreeMode::Fork => "  Fork from Message",
    };
    let mut lines = vec![
        rule(width, border),
        Line::styled(title, theme.bold(Token::Text)),
    ];
    if picker.mode == TreeMode::Navigate {
        lines.push(Line::styled(
            "  filter ctrl+d/t/u/a · ctrl+x copy · home/end",
            dim,
        ));
    }
    let label = Span::styled("  Type to search: ", muted);
    let column = label.width() + crate::text::width(&picker.search);
    let cursor = Some((lines.len(), column.min(width.saturating_sub(1))));
    let mut search = with_cursor(&picker.search, picker.search.len(), theme.fg(Token::Text));
    search.spans[0].style = theme.fg(Token::Accent);
    search.spans.insert(0, label);
    lines.extend([
        truncate(&search, width, ""),
        rule(width, border),
        Line::default(),
    ]);

    // 列表之后还有计数、空行和底边。
    let rows = height.saturating_sub(lines.len() + 3).max(1);
    let visible = picker.visible();
    let shape = Shape::new(&picker.entries, picker.current_leaf.as_deref());
    let shown = window(picker.selected, visible.len(), rows);
    for index in shown.clone() {
        let entry = visible[index];
        let selected = index == picker.selected;
        let mut line = Line::from(vec![
            Span::styled(if selected { "› " } else { "  " }, theme.fg(Token::Accent)),
            Span::styled(shape.guide(entry), dim),
        ]);
        if shape.active.contains(entry.id.as_str()) {
            line.push_span(Span::styled("• ", theme.fg(Token::Accent)));
        }
        line.spans.extend(shape.describe(entry, theme));
        line = truncate(&line, width, "");
        if selected {
            for span in &mut line.spans {
                span.style = span.style.add_modifier(Modifier::BOLD);
            }
            line = line.style(theme.bg(Token::SelectedBg));
        }
        lines.push(line);
    }
    if visible.is_empty() {
        lines.push(Line::styled("  No entries found", muted));
    }
    for _ in shown.len().max(1)..rows {
        lines.push(Line::default());
    }
    let position = if visible.is_empty() {
        0
    } else {
        picker.selected + 1
    };
    lines.extend([
        Line::styled(
            format!("  ({position}/{}){}", visible.len(), picker.filter.label()),
            muted,
        ),
        Line::default(),
        rule(width, border),
    ]);
    Panel { lines, cursor }
}

/// 画连线和标题需要的父子关系。
struct Shape<'a> {
    parents: HashMap<&'a str, Option<&'a str>>,
    /// 每个父条目的子条目，按先后排列。
    children: HashMap<Option<&'a str>, Vec<&'a str>>,
    calls: HashMap<&'a str, &'a ToolCall>,
    active: HashSet<&'a str>,
}

impl<'a> Shape<'a> {
    fn new(entries: &'a [Entry], leaf: Option<&'a str>) -> Self {
        let mut shape = Self {
            parents: HashMap::new(),
            children: HashMap::new(),
            calls: HashMap::new(),
            active: HashSet::new(),
        };
        for entry in entries {
            let parent = entry.parent_id.as_deref();
            shape.parents.insert(&entry.id, parent);
            shape.children.entry(parent).or_default().push(&entry.id);
            if let EntryPayload::Message(Message::Assistant(message)) = &entry.payload {
                for call in message.tool_calls() {
                    shape.calls.insert(&call.id, call);
                }
            }
        }
        let mut current = leaf;
        while let Some(id) = current
            && shape.active.insert(id)
        {
            current = shape.parents.get(id).copied().flatten();
        }
        shape
    }

    /// 只在分叉处缩进，例如 `├─ `、`│  └─ `。
    fn guide(&self, entry: &'a Entry) -> String {
        let mut path = vec![entry.id.as_str()];
        let mut seen = HashSet::from([entry.id.as_str()]);
        let mut parent = entry.parent_id.as_deref();
        while let Some(id) = parent
            && self.parents.contains_key(id)
            && seen.insert(id)
        {
            path.push(id);
            parent = self.parents.get(id).copied().flatten();
        }
        let mut guide = String::new();
        for (depth, id) in path.iter().enumerate().rev() {
            let parent = self.parents.get(id).copied().flatten();
            let siblings = self.children.get(&parent).map_or(&[][..], Vec::as_slice);
            if siblings.len() < 2 {
                continue;
            }
            let last = siblings.last() == Some(id);
            guide.push_str(match (depth == 0, last) {
                (true, true) => "└─ ",
                (true, false) => "├─ ",
                (false, true) => "   ",
                (false, false) => "│  ",
            });
        }
        guide
    }

    fn describe(&self, entry: &Entry, theme: &Theme) -> Vec<Span<'static>> {
        let paint = |text: String, token| Span::styled(text, theme.fg(token));
        let labelled = |label: &str, token, text: &str| {
            vec![
                paint(label.to_owned(), token),
                paint(one_line(text), Token::Text),
            ]
        };
        match &entry.payload {
            EntryPayload::Message(message) => match message {
                Message::User(user) => labelled("user: ", Token::Accent, &user.content),
                Message::UserWithImages { content, .. } => {
                    labelled("user: ", Token::Accent, content)
                }
                Message::Assistant(message) => {
                    let text = message.text();
                    if !text.trim().is_empty() {
                        return labelled("assistant: ", Token::Success, &text);
                    }
                    let (note, token) = match &message.error_message {
                        Some(error) => (one_line(error), Token::Error),
                        None if message.stop_reason == ahx_core::StopReason::Aborted => {
                            ("(aborted)".into(), Token::Muted)
                        }
                        None => ("(no content)".into(), Token::Muted),
                    };
                    vec![
                        paint("assistant: ".into(), Token::Success),
                        paint(note, token),
                    ]
                }
                Message::ToolResult(result) | Message::ToolResultWithImages { result, .. } => {
                    let text = match self.calls.get(result.tool_call_id.as_str()) {
                        Some(call) => describe_call(call),
                        None => format!("[{}]", result.tool_name),
                    };
                    vec![paint(text, Token::Muted)]
                }
                Message::BashExecution(bash) => {
                    let text = format!("[bash]: {}", one_line(&bash.command));
                    vec![paint(text, Token::Dim)]
                }
                Message::System(_) => vec![paint("[system]".into(), Token::Dim)],
                Message::Custom(custom) => {
                    let label = format!("[{}]: ", plain(&custom.custom_type));
                    labelled(&label, Token::CustomMessageLabel, &custom.content)
                }
                Message::CompactionSummary { tokens_before, .. } => {
                    vec![paint(compaction(*tokens_before), Token::BorderAccent)]
                }
            },
            EntryPayload::Compaction(entry) => {
                vec![paint(compaction(entry.tokens_before), Token::BorderAccent)]
            }
            EntryPayload::CompactionFailure { error_message, .. } => {
                labelled("[compaction failed]: ", Token::Error, error_message)
            }
            EntryPayload::ModelChange { model_id, .. } => {
                vec![paint(format!("[model: {}]", plain(model_id)), Token::Dim)]
            }
            EntryPayload::ThinkingLevelChange { level } => {
                vec![paint(format!("[thinking: {level}]"), Token::Dim)]
            }
            EntryPayload::SessionInfo { name } => {
                let name = name.as_deref().unwrap_or("empty");
                vec![paint(format!("[title: {}]", one_line(name)), Token::Dim)]
            }
            EntryPayload::ContextOmission { target_id } => {
                vec![paint(format!("[context omit: {target_id}]"), Token::Dim)]
            }
            EntryPayload::TurnStatus {
                outcome, ended_at, ..
            } => vec![paint(format!("[turn: {outcome} · {ended_at}]"), Token::Dim)],
        }
    }
}

fn compaction(tokens: u64) -> String {
    format!("[compaction: {}k tokens]", (tokens + 500) / 1000)
}

/// 一行放不下的部分反正看不到，只取开头。
fn one_line(text: &str) -> String {
    let start: String = text.trim().chars().take(400).collect();
    plain(&start).replace('\n', " ")
}

/// 例如 `[read: src/main.rs:5-7]`、`[bash: cargo test]`。
fn describe_call(call: &ToolCall) -> String {
    let argument = |key: &str| call.arguments[key].as_str().unwrap_or_default();
    let path = |default: &str| {
        let path = argument("path");
        home_path(Path::new(if path.is_empty() { default } else { path }))
    };
    let detail = match call.name.as_str() {
        "read" => format!("{}{}", path(""), line_range(&call.arguments)),
        "write" | "edit" => path(""),
        "ls" => path("."),
        "bash" => shortened(&one_line(argument("command")), 50),
        "grep" => format!("/{}/ in {}", argument("pattern"), path(".")),
        "find" => format!("{} in {}", argument("pattern"), path(".")),
        _ => shortened(&call.arguments.to_string(), 40),
    };
    plain(&format!("[{}: {detail}]", call.name))
}

fn shortened(text: &str, limit: usize) -> String {
    if text.chars().count() > limit {
        text.chars().take(limit).collect::<String>() + "..."
    } else {
        text.to_owned()
    }
}

fn line_range(arguments: &Value) -> String {
    match (arguments["offset"].as_u64(), arguments["limit"].as_u64()) {
        (None, None) => String::new(),
        (start, None) => format!(":{}", start.unwrap_or(1)),
        (start, Some(count)) => {
            let start = start.unwrap_or(1);
            format!(":{start}-{}", start + count.max(1) - 1)
        }
    }
}
