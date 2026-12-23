//! 状态栏，固定一行：左边是模型、思考档位和费用，右边是目录和分支。
//! 上下文占用画在输入框的下边线上，见 [`super::ruler`]。
//!
//! ```text
//!    Opus 5.6  max   $0.09                     ~/Projects/ahx  main ±2
//! ```

use super::home_path;
use crate::{
    app::App,
    text::{clip_path, line_width, plain, truncate, width as text_width},
    theme::{Theme, Token, thinking_token},
    transcript::GUTTER,
};
use ahx_host::ThinkingLevel;
use ratatui::text::{Line, Span};

/// 两组之间至少隔几列，一组里的几项也隔这么多。
const GAP: usize = 3;
/// 最后一级目录的名字很长时，至少留这么多列，再少就不写路径。
const LEAST_PATH: usize = 12;

type Spans = Vec<Span<'static>>;

pub(super) fn line(app: &App, width: usize) -> Line<'static> {
    // 左边与输入框的文字对齐，右边与边线对齐。
    let room = width.saturating_sub(GUTTER + 1);
    let model = model(app);
    let branch = branch(app);
    let path = home_path(&app.workspace);

    // 放不下时插件标签先让位，然后是费用。
    let mut extras = extras(app);
    let least = size(&model) + GAP + size(&place(&path, &branch, &app.theme));
    while !extras.is_empty() && least + size(&joined(&extras)) > room {
        extras.pop();
    }
    let mut left = model;
    left.extend(joined(&extras));

    // 再从头部省略路径，然后是分支。
    let spare = room.saturating_sub(size(&left) + GAP);
    let beside = size(&place("", &branch, &app.theme));
    let mut right = if spare >= beside + least_path(&path) {
        place(&clip_path(&path, spare - beside), &branch, &app.theme)
    } else {
        branch
    };
    if size(&right) > spare {
        right.clear();
    }

    let left = truncate(&Line::from(left), room, "…");
    let between = room.saturating_sub(line_width(&left) + size(&right));
    let mut line = Line::raw(" ".repeat(GUTTER));
    line.spans.extend(left.spans);
    line.push_span(" ".repeat(between));
    line.spans.extend(right);
    line
}

/// 从头部省略后要写得下最后一级目录，例如 `…/ahx`。
fn least_path(path: &str) -> usize {
    let last = path.rsplit('/').next().unwrap_or(path);
    LEAST_PATH
        .min(text_width("…/") + text_width(last))
        .min(text_width(path))
}

fn size(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| text_width(&span.content)).sum()
}

/// `Opus 5.6  max`；不思考时只写模型。
fn model(app: &App) -> Spans {
    let theme = &app.theme;
    let here = app.here();
    let name = here.model.strip_prefix("Claude ").unwrap_or(&here.model);
    let mut spans = vec![Span::styled(plain(name), theme.fg(Token::Muted))];
    let level = match here.thinking_level {
        ThinkingLevel::Off => return spans,
        ThinkingLevel::Minimal => "min".to_owned(),
        ThinkingLevel::Medium => "med".to_owned(),
        level => level.to_string(),
    };
    let style = theme.fg(thinking_token(here.thinking_level));
    spans.push(Span::styled(format!("  {level}"), style));
    spans
}

/// 费用和插件的标签，放不下时从末尾去掉。
fn extras(app: &App) -> Spans {
    let theme = &app.theme;
    let mut spans = Vec::new();
    if app.spending.cost > 0.0 {
        let cost = format!("${:.2}", app.spending.cost);
        spans.push(Span::styled(cost, theme.fg(Token::Dim)));
    }
    // 插件说的是主会话的事。
    let views = app.plugin_views.iter().filter(|_| app.visit.is_none());
    let labels = views.filter_map(|view| view.status.as_ref());
    spans.extend(labels.map(|label| Span::styled(plain(label), theme.fg(Token::Muted))));
    spans
}

fn joined(extras: &[Span<'static>]) -> Spans {
    let gap = Span::raw(" ".repeat(GAP));
    extras
        .iter()
        .flat_map(|span| [gap.clone(), span.clone()])
        .collect()
}

/// `main ±2`，后面是有改动的文件数；不在仓库里时为空。
fn branch(app: &App) -> Spans {
    let status = app.git.status();
    let Some(branch) = &status.branch else {
        return Vec::new();
    };
    let mut spans = vec![Span::styled(plain(branch), app.theme.fg(Token::Muted))];
    if status.changed > 0 {
        let changed = format!(" ±{}", status.changed);
        spans.push(Span::styled(changed, app.theme.fg(Token::Warning)));
    }
    spans
}

/// 目录和分支，中间隔两列。
fn place(path: &str, branch: &[Span<'static>], theme: &Theme) -> Spans {
    let mut spans = vec![Span::styled(plain(path), theme.fg(Token::Dim))];
    if !branch.is_empty() {
        spans.push(Span::raw("  "));
        spans.extend_from_slice(branch);
    }
    spans
}
