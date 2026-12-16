use super::theme::*;
use crate::app::{App, BashInfo, CANCELLED, FAILED, LineKind, RenderCache, ToolStatus, UiLine};
use ratatui::{
    Frame,
    layout::Rect,
    style::Color,
    text::{Line, Span, Text},
    widgets::{
        Block, BorderType, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
        Wrap,
    },
};
use std::{path::Path, time::Duration};

/// 对话区：每条消息是一张无标题卡片，只靠左侧色条区分角色。
pub(super) fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    if area.width < 8 || area.height == 0 {
        return;
    }
    if app.lines.is_empty() && !app.busy {
        welcome(frame, area, app);
        app.scroll.update(0, area.height as usize);
        return;
    }
    // 右侧两列留给滚动条；正文在色条右边空一列。
    let area = Rect::new(area.x, area.y, area.width - 2, area.height);
    let width = area.width.saturating_sub(2).max(1);
    let mut total = 0;
    for message in &mut app.lines {
        if message.kind == LineKind::Thinking && !app.show_thinking {
            continue;
        }
        let progress = message
            .tool_id
            .as_ref()
            .and_then(|id| app.tool_states.iter().find(|tool| &tool.id == id))
            .filter(|tool| tool.status == ToolStatus::Running)
            .and_then(|tool| tool.latest_progress.as_deref());
        if message
            .rendered
            .as_ref()
            .is_none_or(|cache| cache.width != width || cache.expanded != app.expand_tools)
        {
            message.rendered = Some(prepare(message, width, app.expand_tools, progress));
        }
        total += rows(message) + 1;
    }
    let thinking = app.busy
        && !app
            .lines
            .iter()
            .enumerate()
            .any(|(i, _)| app.is_streaming(i) || app.is_thinking_streaming(i))
        && !app
            .tool_states
            .iter()
            .any(|t| t.status == ToolStatus::Running);
    if thinking {
        total += 2;
    }
    // 最后一张卡片后面不留空行。
    let total = total.saturating_sub(1);
    app.scroll.update(total, area.height as usize);
    let offset = app.scroll.position();

    let mut start = 0;
    for (index, message) in app.lines.iter().enumerate() {
        if message.kind == LineKind::Thinking && !app.show_thinking {
            continue;
        }
        let height = rows(message);
        if let Some((visible, skipped)) = clip(area, start, height, offset) {
            card(frame, visible, skipped, index, message, app);
        }
        start += height + 1;
    }
    // 等待第一个字时只有一条色条和转动的点。
    if thinking && let Some((visible, _)) = clip(area, start, 1, offset) {
        bar(frame, visible, MINT);
        frame.render_widget(
            Paragraph::new(Span::styled(app.motion.spinner(), style(MINT))),
            inset(visible),
        );
    }
    if app.scroll.max > 0 {
        let mut state = ScrollbarState::new(total)
            .position(offset)
            .viewport_content_length(area.height as usize);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .track_style(style(BG))
                .thumb_style(style(BORDER)),
            Rect::new(area.right() + 1, area.y, 1, area.height),
            &mut state,
        );
    }
}

// 工具卡片多一行实时标题；其余卡片至少占一行，流式回复的第一个字到来前也有位置。
fn rows(message: &UiLine) -> usize {
    let body = message.rendered.as_ref().map_or(0, |c| c.height);
    if matches!(message.kind, LineKind::Tool | LineKind::Bash) {
        body + 1
    } else {
        body.max(1)
    }
}

fn card(
    frame: &mut Frame,
    visible: Rect,
    skipped: usize,
    index: usize,
    message: &UiLine,
    app: &App,
) {
    let reveal = app.motion.reveal(message.arrived, 0.35);
    let mut color = accent(message, app);
    if app.is_streaming(index) {
        color = mix(BORDER, color, 0.45 + app.motion.pulse(0.0) * 0.55);
    }
    bar(frame, visible, mix(BG, color, reveal));
    let mut body = inset(visible);
    let mut skip = skipped;
    if matches!(message.kind, LineKind::Tool | LineKind::Bash) {
        if skip == 0 {
            let header = Rect { height: 1, ..body };
            let line = if message.kind == LineKind::Bash {
                bash_header(message, app, index, body.width)
            } else {
                tool_header(message, app, body.width)
            };
            frame.render_widget(Paragraph::new(line), header);
            body.y += 1;
            body.height -= 1;
        } else {
            skip -= 1;
        }
    }
    let Some(cache) = &message.rendered else {
        return;
    };
    if body.height == 0 || cache.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(cache.text.clone())
            .style(style(mix(MUTED, TEXT, reveal)))
            .wrap(Wrap { trim: false })
            .scroll((skip.min(u16::MAX as usize) as u16, 0)),
        body,
    );
}

fn bar(frame: &mut Frame, area: Rect, color: Color) {
    frame.render_widget(
        Block::default()
            .borders(Borders::LEFT)
            .border_type(BorderType::Thick)
            .border_style(style(color)),
        area,
    );
}

fn inset(area: Rect) -> Rect {
    Rect {
        x: area.x + 2,
        width: area.width.saturating_sub(2),
        ..area
    }
}

/// 工具卡片的一行：名称、关键参数、状态。例如 "read  README.md   ✓ 12ms"。
fn tool_header(message: &UiLine, app: &App, width: u16) -> Line<'static> {
    let tool = message
        .tool_id
        .as_ref()
        .and_then(|id| app.tool_states.iter().find(|t| &t.id == id));
    let (state, color) = match tool.map(|t| (t.status, t.duration_ms)) {
        Some((ToolStatus::Done, ms)) => (format!("✓ {}", duration(ms)), DIM),
        Some((ToolStatus::Failed, ms)) => (format!("× {}", duration(ms)), RED),
        Some((ToolStatus::Cancelled, _)) => ("×".into(), DIM),
        Some((ToolStatus::Running, _)) | None => (app.motion.spinner().into(), AMBER),
    };
    let room = width.saturating_sub(state.chars().count() as u16 + 2);
    let title = fit(&message.label, room);
    let (name, detail) = title.split_once("  ").unwrap_or((title.as_str(), ""));
    let mut spans = vec![Span::styled(name.to_owned(), style(TEXT))];
    if !detail.is_empty() {
        spans.push(Span::styled(format!("  {detail}"), style(MUTED)));
    }
    if let Some(tool) = tool
        && name == "read"
        && let Some(line) = tool.read_start_line
    {
        spans.push(Span::styled(format!("  L{line}"), style(AMBER)));
    }
    if let Some(tool) = tool {
        if name == "bash"
            && let Some(label) = bash_exit_label(&message.text)
        {
            spans.push(Span::styled(format!("  {label}"), style(MUTED)));
        }
        if name == "write"
            && let Some(bytes) = tool.write_bytes
        {
            spans.push(Span::styled(
                format!("  {}", format_bytes(bytes)),
                style(MUTED),
            ));
        }
    }
    spans.push(Span::styled(format!("  {state}"), style(color)));
    Line::from(spans)
}

/// bash 工具结果末尾的状态行，例如 `Command exited with code 3`。
fn bash_exit_label(content: &str) -> Option<String> {
    let text = content.trim_end();
    if text.is_empty() {
        return None;
    }
    if let Some(index) = text.rfind("Command exited with code ")
        && let Ok(code) = text[index + "Command exited with code ".len()..]
            .trim()
            .parse::<i32>()
    {
        return Some(format!("exit {code}"));
    }
    if text.contains("Command timed out after ") {
        return Some("timeout".into());
    }
    if text.ends_with("Command aborted") {
        return Some("aborted".into());
    }
    Some("exit 0".into())
}

fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// `!` 命令卡片的一行：命令加右侧状态，例如 `! ls   exit 0 · 12ms`。
fn bash_header(message: &UiLine, app: &App, index: usize, width: u16) -> Line<'static> {
    let running = app.bash_line == Some(index) && app.bash_running();
    let (state, color) = match message.bash {
        _ if running => (app.motion.spinner().to_owned(), AMBER),
        Some(BashInfo {
            cancelled: true, ..
        }) => ("cancelled".to_owned(), DIM),
        Some(BashInfo { failed: true, .. }) => ("failed".to_owned(), RED),
        Some(info) => {
            let code = info
                .exit_code
                .map_or_else(|| "done".to_owned(), |code| format!("exit {code}"));
            let suffix = if info.truncated { " · truncated" } else { "" };
            let state = format!("{code} · {}{suffix}", duration(info.duration_ms));
            let color = if info.exit_code.is_some_and(|code| code != 0) {
                RED
            } else {
                DIM
            };
            (state, color)
        }
        None => (app.motion.spinner().to_owned(), AMBER),
    };
    let room = width.saturating_sub(state.chars().count() as u16 + 2);
    let command = fit(&format!("! {}", message.label), room);
    Line::from(vec![
        Span::styled(command, style(TEXT)),
        Span::styled(format!("  {state}"), style(color)),
    ])
}

fn duration(ms: u128) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

fn prepare(message: &UiLine, width: u16, expanded: bool, progress: Option<&str>) -> RenderCache {
    let source = clean(&message.text);
    let text = match message.kind {
        LineKind::Assistant => {
            let options = tui_markdown::Options::new(Markdown).table_width(width);
            own(tui_markdown::from_str_with_options(&source, &options))
        }
        // 运行中显示进度尾部；Ctrl-O 展开参数或结果。
        LineKind::Thinking => Text::styled(source, style(DIM)),
        LineKind::Tool if !expanded => progress
            .filter(|text| !text.is_empty())
            .map(|text| Text::styled(tail_lines(text, 3), style(DIM)))
            .unwrap_or_default(),
        LineKind::Bash if !expanded => Text::styled(tail_lines(&source, 5), style(DIM)),
        LineKind::Bash => Text::styled(source, style(MUTED)),
        LineKind::Tool => {
            let mut lines = vec![Line::styled(source, style(MUTED))];
            if let Some(diff) = message
                .details
                .as_ref()
                .and_then(|details| details.get("diff"))
                .and_then(serde_json::Value::as_str)
            {
                lines.push(Line::default());
                lines.extend(diff_lines(diff));
            }
            if let Some(text) = progress.filter(|text| !text.is_empty()) {
                lines.push(Line::styled(tail_lines(text, 3), style(DIM)));
            }
            Text::from(lines)
        }
        LineKind::Compaction => {
            let tokens = message
                .details
                .as_ref()
                .and_then(|details| details["tokensBefore"].as_u64())
                .unwrap_or_default();
            let header = format!(
                "[compaction] Compacted from {} tokens",
                crate::ui::format_tokens(tokens)
            );
            if expanded {
                let options = tui_markdown::Options::new(Markdown).table_width(width);
                own(tui_markdown::from_str_with_options(
                    &format!("{header}\n\n{source}"),
                    &options,
                ))
            } else {
                Text::styled(format!("{header} (Ctrl-O to expand)"), style(LILAC))
            }
        }
        LineKind::System => Text::styled(source, style(MUTED)),
        LineKind::Error => Text::styled(source, style(RED)),
        LineKind::User => Text::from(source),
    };
    let height = if text.lines.is_empty() {
        0
    } else {
        Paragraph::new(text.clone())
            .wrap(Wrap { trim: false })
            .line_count(width)
    };
    RenderCache {
        width,
        expanded,
        text,
        height,
    }
}

fn tail_lines(text: &str, count: usize) -> String {
    let lines: Vec<_> = text.lines().collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

/// diff 展开：新增绿、删除红、上下文暗，同 Pi 的 renderDiff（不做词内反色）。
fn diff_lines(diff: &str) -> impl Iterator<Item = Line<'static>> + '_ {
    diff.split('\n').map(|line| {
        let color = match line.chars().next() {
            Some('+') => MINT,
            Some('-') => RED,
            _ => DIM,
        };
        Line::styled(line.replace('\t', "   "), style(color))
    })
}

fn own(text: Text<'_>) -> Text<'static> {
    Text {
        alignment: text.alignment,
        style: text.style,
        lines: text
            .lines
            .into_iter()
            .map(|line| Line {
                style: line.style,
                alignment: line.alignment,
                spans: line
                    .spans
                    .into_iter()
                    .map(|s| Span::styled(s.content.into_owned(), s.style))
                    .collect(),
            })
            .collect(),
    }
}

fn accent(message: &UiLine, app: &App) -> Color {
    match message.kind {
        LineKind::User => BLUE,
        // 被打断的回复只换色条颜色，不加文字。
        LineKind::Assistant => match message.label.as_str() {
            CANCELLED => AMBER,
            FAILED => RED,
            _ => MINT,
        },
        LineKind::Thinking => DIM,
        LineKind::Compaction => LILAC,
        LineKind::System => LILAC,
        LineKind::Error => RED,
        LineKind::Bash => match message.bash {
            Some(BashInfo {
                cancelled: true, ..
            }) => DIM,
            Some(BashInfo {
                exit_code: Some(0),
                failed: false,
                ..
            }) => MINT,
            Some(BashInfo { duration_ms: 0, .. }) => AMBER,
            Some(_) => RED,
            None => MUTED,
        },
        LineKind::Tool => match message
            .tool_id
            .as_ref()
            .and_then(|id| app.tool_states.iter().find(|t| &t.id == id))
            .map(|t| t.status)
        {
            Some(ToolStatus::Failed) => RED,
            Some(ToolStatus::Done | ToolStatus::Cancelled) => DIM,
            _ => AMBER,
        },
    }
}

fn clip(area: Rect, start: usize, height: usize, offset: usize) -> Option<(Rect, usize)> {
    let first = start.max(offset);
    let end = (start + height).min(offset + area.height as usize);
    (first < end).then(|| {
        (
            Rect::new(
                area.x,
                area.y + (first - offset) as u16,
                area.width,
                (end - first) as u16,
            ),
            first - start,
        )
    })
}

/// 启动页：logo、工作区、生效的提示词来源。
fn welcome(frame: &mut Frame, area: Rect, app: &App) {
    let fade = app.motion.reveal(Duration::ZERO, 0.6);
    let mut lines = vec![
        Line::from(vec![
            Span::styled("◆ ", bold(mix(BG, MINT, fade))),
            Span::styled("ahx", bold(mix(BG, TEXT, fade))),
        ]),
        Line::from(""),
        Line::styled(
            fit(&home(&app.workspace), area.width),
            style(mix(BG, MUTED, fade)),
        ),
    ];
    if !app.prompt_sources.is_empty() {
        lines.push(Line::styled(
            fit(&app.prompt_sources.join("   "), area.width),
            style(mix(BG, DIM, fade)),
        ));
    }
    let height = (lines.len() as u16).min(area.height);
    let content = Rect::new(
        area.x,
        area.y + area.height.saturating_sub(height) / 2,
        area.width,
        height,
    );
    frame.render_widget(Paragraph::new(lines).centered(), content);
}

// 家目录缩写成 ~，例如 /home/me/Projects/ahx → ~/Projects/ahx。
fn home(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
