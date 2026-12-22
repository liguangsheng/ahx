//! 一道从左到右扫过文字的光：正在执行的步骤上反复扫，过程刚收起时扫一次。
//! 只改画好的字符格，不影响排版缓存。

use crate::{app::App, theme::Theme, transcript::Light};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
};
use std::{f64::consts::PI, ops::Range, time::Duration};

/// 执行中的步骤多久扫一遍。
const PERIOD: Duration = Duration::from_secs(2);
/// 刚收起时那一次扫多久。
pub(crate) const ONCE: Duration = Duration::from_millis(900);
/// 光的中心到边缘有几列。
const REACH: f64 = 8.0;

/// 画出 `row` 这一行上的光。
pub(super) fn draw(buffer: &mut Buffer, row: Rect, light: Light, app: &App) {
    let progress = |elapsed: Duration, whole: Duration| elapsed.as_secs_f64() / whole.as_secs_f64();
    match light {
        Light::Running(columns) => {
            let spinner = Position::new(row.x + 1, row.y);
            if row.contains(spinner) {
                let style = app.theme.fg(crate::theme::Token::Accent);
                buffer[spinner]
                    .set_symbol(app.motion.spinner())
                    .set_style(style);
            }
            if !app.motion.reduced {
                let elapsed = app.motion.now.as_millis() % PERIOD.as_millis();
                let elapsed = Duration::from_millis(elapsed as u64);
                sweep(buffer, row, columns, progress(elapsed, PERIOD), &app.theme);
            }
        }
        Light::Folded(columns) => {
            if let Some(elapsed) = app.settling() {
                sweep(buffer, row, columns, progress(elapsed, ONCE), &app.theme);
            }
        }
    }
}

/// `progress` 从 0 到 1，光从左侧外面扫到右侧外面。
fn sweep(buffer: &mut Buffer, row: Rect, columns: Range<usize>, progress: f64, theme: &Theme) {
    #[allow(clippy::cast_precision_loss)]
    let center = (columns.len() as f64 + 2.0 * REACH) * progress - REACH;
    for (offset, column) in columns.enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let distance = (offset as f64 - center).abs();
        let place = Position::new(row.x.saturating_add(column as u16), row.y);
        if distance >= REACH || !row.contains(place) {
            continue;
        }
        let strength = f64::midpoint(1.0, (PI * distance / REACH).cos());
        let cell = &mut buffer[place];
        if let Some(color) = theme.lit(cell.fg, strength) {
            cell.set_fg(color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Display, Rgb, TerminalColors};
    use ratatui::style::{Color, Style};

    fn theme() -> Theme {
        let color = |value| Rgb {
            r: value,
            g: value,
            b: value,
        };
        Theme::system(&Display {
            colors: TerminalColors {
                foreground: Some(color(220)),
                background: Some(color(10)),
                palette: None,
            },
            true_color: true,
            dark_hint: None,
        })
    }

    #[test]
    fn the_light_moves_to_the_right_and_leaves_no_trace() {
        let theme = theme();
        let row = Rect::new(0, 0, 40, 1);
        let gray = Color::Rgb(100, 100, 100);
        let brightest = |progress: f64| {
            let mut buffer = Buffer::empty(row);
            buffer.set_string(0, 0, "x".repeat(40), Style::new().fg(gray));
            sweep(&mut buffer, row, 3..33, progress, &theme);
            let lit = (0..40).filter(|x| buffer[(*x, 0)].fg != gray);
            let level = |x: &u16| match buffer[(*x, 0)].fg {
                Color::Rgb(r, ..) => r,
                _ => 0,
            };
            lit.max_by_key(level)
        };
        assert_eq!(brightest(0.0), None);
        assert_eq!(brightest(0.5), Some(18));
        assert!(brightest(0.3) < brightest(0.5) && brightest(0.5) < brightest(0.7));
        assert_eq!(brightest(1.0), None);
    }
}
