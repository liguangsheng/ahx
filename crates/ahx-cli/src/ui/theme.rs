use ratatui::{
    style::{Color, Modifier, Style},
    widgets::{Block, BorderType, Padding},
};
use unicode_width::UnicodeWidthChar;

pub(super) const BG: Color = Color::Rgb(12, 16, 22);
pub(super) const PANEL: Color = Color::Rgb(19, 25, 34);
pub(super) const RAISED: Color = Color::Rgb(26, 34, 45);
pub(super) const BORDER: Color = Color::Rgb(43, 55, 71);
pub(super) const TEXT: Color = Color::Rgb(225, 233, 242);
pub(super) const MUTED: Color = Color::Rgb(142, 158, 180);
pub(super) const DIM: Color = Color::Rgb(83, 101, 125);
pub(super) const MINT: Color = Color::Rgb(128, 232, 199);
pub(super) const BLUE: Color = Color::Rgb(143, 180, 255);
pub(super) const LILAC: Color = Color::Rgb(191, 170, 255);
pub(super) const AMBER: Color = Color::Rgb(239, 195, 129);
pub(super) const RED: Color = Color::Rgb(255, 139, 158);

pub(super) fn style(color: Color) -> Style {
    Style::default().fg(color)
}
pub(super) fn bold(color: Color) -> Style {
    style(color).add_modifier(Modifier::BOLD)
}

pub(super) fn panel() -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(style(BORDER))
        .style(style(TEXT).bg(PANEL))
        .padding(Padding::horizontal(1))
}

pub(super) fn mix(from: Color, to: Color, amount: f32) -> Color {
    let (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) = (from, to) else {
        return to;
    };
    let a = amount.clamp(0.0, 1.0);
    let blend = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * a).round() as u8;
    Color::Rgb(blend(r1, r2), blend(g1, g2), blend(b1, b2))
}

pub(super) fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

pub(super) fn fit(text: &str, width: u16) -> String {
    let text = clean(text).replace(['\n', '\t'], " ");
    let width = width as usize;
    if unicode_width::UnicodeWidthStr::width(text.as_str()) <= width {
        return text;
    }
    if width == 0 {
        return String::new();
    }
    let mut result = String::new();
    let mut used = 0;
    for c in text.chars() {
        let next = c.width().unwrap_or(0);
        if used + next >= width {
            break;
        }
        result.push(c);
        used += next;
    }
    result.push('…');
    result
}

#[derive(Clone)]
pub(super) struct Markdown;

impl tui_markdown::StyleSheet for Markdown {
    fn heading(&self, _: u8) -> Style {
        bold(MINT)
    }
    fn heading_marker(&self, _: u8) -> &str {
        ""
    }
    // 代码块不显示 ``` 分隔行，靠语法高亮与正文区分。
    fn code_block_fence(&self) -> &str {
        ""
    }
    fn code(&self) -> Style {
        style(BLUE).bg(RAISED)
    }
    fn link(&self) -> Style {
        style(LILAC).add_modifier(Modifier::UNDERLINED)
    }
    fn blockquote(&self) -> Style {
        style(MUTED)
    }
    fn table_border(&self) -> Style {
        style(BORDER)
    }
    fn table_header(&self) -> Style {
        bold(MINT)
    }
}
