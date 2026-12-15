use super::theme::*;
use crate::app::App;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};

// 可见行数；超出时以选中行为中心滚动，同 Pi。
const VISIBLE: usize = 10;

/// /model 选择器：筛选框、按分数排好的模型、选中项详情。
pub(super) fn draw(frame: &mut Frame, app: &App) {
    let Some(picker) = &app.picker else {
        return;
    };
    let screen = frame.area();
    let rows = picker.matches.len().clamp(1, VISIBLE) as u16;
    let width = screen.width.saturating_sub(4).min(88);
    let height = (rows + 6).min(screen.height.saturating_sub(2)).max(3);
    let area = Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + screen.height.saturating_sub(height) / 3,
        width,
        height.min(screen.height),
    );
    frame.render_widget(Clear, area);
    let card = panel()
        .border_style(style(BLUE))
        .title_top(Line::styled(" 模型 ", bold(BLUE)));
    let inside = card.inner(area);
    frame.render_widget(card, area);
    let [search, _, list, _, info] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inside);

    let count = format!("{}/{}", picker.matches.len(), app.catalog.entries().len());
    let [query, counter] = Layout::horizontal([
        Constraint::Min(1),
        Constraint::Length(count.len() as u16 + 1),
    ])
    .areas(search);
    let typed = Span::styled(
        fit(&picker.query, query.width.saturating_sub(4)),
        style(TEXT),
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("› ", bold(MINT)),
            typed,
            Span::styled("▏", style(MINT)),
        ])),
        query,
    );
    frame.render_widget(
        Paragraph::new(count).style(style(DIM)).right_aligned(),
        counter,
    );

    let Some(&chosen) = picker.matches.get(picker.selected) else {
        frame.render_widget(Paragraph::new("没有匹配的模型").style(style(MUTED)), list);
        return;
    };
    let visible = (list.height as usize).clamp(1, VISIBLE);
    let start = picker
        .selected
        .saturating_sub(visible / 2)
        .min(picker.matches.len().saturating_sub(visible));
    let lines: Vec<Line> = picker.matches[start..]
        .iter()
        .take(visible)
        .enumerate()
        .map(|(offset, &index)| row(app, index, start + offset == picker.selected))
        .collect();
    frame.render_widget(Block::default().style(style(TEXT).bg(PANEL)), list);
    frame.render_widget(Paragraph::new(lines), list);
    frame.render_widget(Paragraph::new(detail(app, chosen)), info);
}

/// 同 Pi 的行格式：ID、有区别的名称、别名、[provider]、默认标记。
/// 名称和不可用原因放到详情行，行本身保持短，窄终端也不截掉关键信息。
fn row(app: &App, index: usize, selected: bool) -> Line<'static> {
    let entry = &app.catalog.entries()[index];
    let usable = entry.problem.is_none();
    let main = if !usable {
        style(DIM)
    } else if selected {
        bold(MINT)
    } else {
        style(TEXT)
    };
    let current = app.current_model == Some(index);
    let mut spans = vec![
        Span::styled(if selected { "› " } else { "  " }, bold(MINT)),
        Span::styled(if current { "✓ " } else { "  " }, bold(MINT)),
        Span::styled(entry.model.clone(), main),
    ];
    if let Some(name) = distinct_name(&entry.name, &entry.model) {
        spans.push(Span::styled(format!(" ({name})"), style(MUTED)));
    }
    // 别名只在无法从 ID 推出时显示，例如 glm → glm-5.4。
    let qualified = format!("{}/{}", entry.provider, entry.model);
    if entry.alias != entry.model && entry.alias != qualified {
        spans.push(Span::styled(format!(" · {}", entry.alias), style(MUTED)));
    }
    if !entry.provider.is_empty() {
        spans.push(Span::styled(format!(" [{}]", entry.provider), style(DIM)));
    }
    if app.catalog.is_default(index) {
        spans.push(Span::styled(" · 默认", style(MUTED)));
    }
    if !usable {
        spans.push(Span::styled(" · 不可用", style(RED)));
    }
    let line = Line::from(spans);
    if selected {
        line.style(Style::default().bg(RAISED))
    } else {
        line
    }
}

fn detail(app: &App, index: usize) -> Line<'static> {
    let entry = &app.catalog.entries()[index];
    match &entry.problem {
        Some(problem) => Line::from(vec![
            Span::styled(format!("{} · ", entry.name), style(MUTED)),
            Span::styled(problem.clone(), style(RED)),
        ]),
        None => Line::styled(
            format!("{} · {} · {}", entry.name, entry.provider_name, entry.api),
            style(MUTED),
        ),
    }
}

/// 名称里有 ID 没有的词才显示，同 Pi。
/// 例如 "GLM 5.3 Flash" 只是 glm-5.3-flash 换了写法，不重复；"Fast Router" 则显示。
fn distinct_name(name: &str, id: &str) -> Option<String> {
    let words = |text: &str| -> Vec<String> {
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let id_words = words(id);
    let compact = id_words.concat();
    // 单字符的词必须整词命中："4" 不算被 "mistral-small-2603" 覆盖。
    let covered = |word: &String| {
        id_words.contains(word) || (word.chars().count() > 1 && compact.contains(word.as_str()))
    };
    let name = name.trim();
    (!name.is_empty() && !words(name).iter().all(covered)).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::distinct_name;

    #[test]
    fn name_is_shown_only_when_it_adds_words() {
        assert_eq!(distinct_name("GLM 5.3 Flash", "glm-5.3-flash"), None);
        assert_eq!(distinct_name("Claude Opus 5.5", "claude-opus-5-5"), None);
        assert_eq!(distinct_name("  ", "anything"), None);
        assert_eq!(
            distinct_name("Fast Router", "glm-5.4").as_deref(),
            Some("Fast Router")
        );
        assert_eq!(
            distinct_name("Small 4", "mistral-small-2603").as_deref(),
            Some("Small 4")
        );
    }
}
