//! 页脚：模型、thinking 档位、路径、git、上下文占用、缓存、费用和插件标签，用点隔开。
//! 样式同 pi-powerline-footer。

use super::{format_tokens, home_path};
use crate::{
    app::App,
    text::{line_width, plain, truncate},
    theme::{Theme, Token, thinking_token},
};
use ahx_host::ThinkingLevel;
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};

const MODEL: Color = Color::Rgb(0xd7, 0x87, 0xaf);
const PATH: Color = Color::Rgb(0x00, 0xaf, 0xaf);
const SEPARATOR: Color = Color::Indexed(244);
const RAINBOW: [Color; 8] = [
    Color::Rgb(0xb2, 0x81, 0xd6),
    Color::Rgb(0xd7, 0x87, 0xaf),
    Color::Rgb(0xfe, 0xbc, 0x38),
    Color::Rgb(0xe4, 0xc0, 0x0f),
    Color::Rgb(0x89, 0xd2, 0x81),
    Color::Rgb(0x00, 0xaf, 0xaf),
    Color::Rgb(0x17, 0x8f, 0xb9),
    Color::Rgb(0xb2, 0x81, 0xd6),
];

type Segment = Vec<Span<'static>>;

/// 一行放不下时折到第二行，再多的不显示。
pub(super) fn lines(app: &App, width: usize) -> Vec<Line<'static>> {
    // 左右各留一列。
    let room = width.saturating_sub(2);
    let mut rows: Vec<Line<'static>> = Vec::new();
    for segment in segments(app) {
        let segment = Line::from(segment);
        let fits = |row: &&mut Line| line_width(row) + 2 + line_width(&segment) <= room;
        if let Some(row) = rows.last_mut().filter(fits) {
            row.push_span(" ");
            row.push_span(Span::styled(".", Style::new().fg(SEPARATOR)));
            row.push_span(" ");
            row.spans.extend(segment.spans);
        } else if rows.len() < 2 {
            let mut row = truncate(&segment, room, "…");
            row.spans.insert(0, Span::raw(" "));
            rows.push(row);
        } else {
            break;
        }
    }
    rows
}

fn segments(app: &App) -> Vec<Segment> {
    let theme = &app.theme;
    let paint = |text: String, token| Span::styled(plain(&text), theme.fg(token));
    let model = app.model.strip_prefix("Claude ").unwrap_or(&app.model);
    let mut segments = vec![
        vec![Span::styled(plain(model), Style::new().fg(MODEL))],
        thinking(app.thinking_level, theme),
        vec![Span::styled(
            home_path(&app.workspace),
            Style::new().fg(PATH),
        )],
    ];
    segments.extend(git(app));
    segments.push(vec![context(app)]);
    if app.spending.cache_read > 0 {
        let tokens = format_tokens(app.spending.cache_read);
        segments.push(vec![paint(format!("cache in: {tokens}"), Token::Muted)]);
    }
    if app.spending.cost > 0.0 {
        let cost = format!("${:.2}", app.spending.cost);
        segments.push(vec![paint(cost, Token::Text)]);
    }
    let labels = app
        .plugin_views
        .iter()
        .filter_map(|view| view.status.clone());
    segments.extend(labels.map(|label| vec![paint(label, Token::Accent)]));
    segments
}

fn thinking(level: ThinkingLevel, theme: &Theme) -> Segment {
    let name = match level {
        ThinkingLevel::Minimal => "min".to_owned(),
        ThinkingLevel::Medium => "med".to_owned(),
        level => level.to_string(),
    };
    let text = format!("think:{name}");
    if level < ThinkingLevel::High {
        return vec![Span::styled(text, theme.fg(thinking_token(level)))];
    }
    // high 以上逐字换色。
    let mut colors = RAINBOW.iter().cycle();
    text.chars()
        .map(|c| match c {
            ':' => Span::raw(":"),
            c => {
                let color = colors.next().copied().unwrap_or_default();
                Span::styled(c.to_string(), Style::new().fg(color))
            }
        })
        .collect()
}

/// `⎇ main *1 +2 ?3`：未暂存、已暂存、未跟踪的文件数。
fn git(app: &App) -> Option<Segment> {
    let status = app.git.status();
    let branch = status.branch.as_ref()?;
    let changes = [
        ('*', status.unstaged, Token::Warning),
        ('+', status.staged, Token::Success),
        ('?', status.untracked, Token::Muted),
    ];
    let dirty = changes.iter().any(|(_, count, _)| *count > 0);
    let color = if dirty {
        Token::Warning
    } else {
        Token::Success
    };
    let mut segment = vec![Span::styled(
        format!("⎇ {}", plain(branch)),
        app.theme.fg(color),
    )];
    for (mark, count, token) in changes {
        if count > 0 {
            segment.push(Span::raw(" "));
            segment.push(Span::styled(format!("{mark}{count}"), app.theme.fg(token)));
        }
    }
    Some(segment)
}

/// `293k/1.0M (29.3%) AC`，`AC` 表示会自动压缩；刚压缩完还不知道占用时写 `?`。
#[allow(clippy::cast_precision_loss)]
fn context(app: &App) -> Span<'static> {
    let usage = app.context_usage;
    let window = format_tokens(usage.context_window);
    let auto = if app.auto_compact { " AC" } else { "" };
    if usage.unknown {
        return Span::styled(format!("?/{window}{auto}"), app.theme.fg(Token::Dim));
    }
    let percent = usage.used_tokens as f64 / usage.context_window.max(1) as f64 * 100.0;
    let used = format_tokens(usage.used_tokens);
    Span::styled(
        format!("{used}/{window} ({percent:.1}%){auto}"),
        app.theme.fg(context_token(percent)),
    )
}

fn context_token(percent: f64) -> Token {
    if percent > 90.0 {
        Token::Error
    } else if percent > 70.0 {
        Token::Warning
    } else {
        Token::Dim
    }
}
