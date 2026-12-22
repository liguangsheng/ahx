//! 从左到右走过的光：正在执行的步骤和输入框的上边线上反复走，一轮刚结束时在结尾那一行走一次。
//! 只改画好的字符格，不影响排版缓存。

use crate::{
    app::App,
    theme::{Theme, Token},
    transcript::Light,
};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::Modifier,
};
use std::{f64::consts::PI, ops::Range, time::Duration};

/// 执行中的步骤多久扫一遍。
const PERIOD: Duration = Duration::from_secs(2);
/// 刚结束时那一次扫多久。
pub(crate) const ONCE: Duration = Duration::from_millis(900);
/// 光的中心到边缘有几列。
const REACH: f64 = 8.0;

/// 输入框上边线上的光多久流过一遍，中心到边缘有几列。
const FLOW: Duration = Duration::from_millis(2_400);
const FLOW_REACH: f64 = 22.0;
/// 做完时整条线先亮到这么亮，再暗下去。
const AFTERGLOW: f64 = 0.7;

/// 画出 `row` 这一行上的光。
pub(super) fn draw(buffer: &mut Buffer, row: Rect, light: Light, app: &App) {
    let progress = |elapsed: Duration, whole: Duration| elapsed.as_secs_f64() / whole.as_secs_f64();
    match light {
        Light::Running(columns) => {
            let spinner = Position::new(row.x + 1, row.y);
            if row.contains(spinner) {
                let style = app.theme.fg(Token::Accent);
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
        Light::Finished(columns) => {
            if let Some(elapsed) = app.settling() {
                sweep(buffer, row, columns, progress(elapsed, ONCE), &app.theme);
            }
        }
    }
}

/// 输入框上边线的光，颜色是 `tone`：做事时一遍遍流过，刚做完时整条线亮一下再暗下去。
pub(super) fn along(buffer: &mut Buffer, row: Rect, tone: Token, app: &App) {
    let fading = app
        .settling()
        .map(|elapsed| AFTERGLOW * (1.0 - elapsed.as_secs_f64() / ONCE.as_secs_f64()));
    let center = app.flowing().then(|| {
        let elapsed = app.elapsed().as_secs_f64() % FLOW.as_secs_f64();
        front(
            usize::from(row.width),
            elapsed / FLOW.as_secs_f64(),
            FLOW_REACH,
        )
    });
    if fading.is_none() && center.is_none() {
        return;
    }
    let tone = app.theme.color(tone);
    for (offset, place) in row.columns().enumerate() {
        let cell = &mut buffer[place.as_position()];
        if cell.symbol() != "─" {
            continue;
        }
        let strength = match center {
            Some(center) => brightness(offset, center, FLOW_REACH),
            None => fading.unwrap_or(0.0),
        };
        cell.set_fg(app.theme.blend(cell.fg, tone, strength));
        // 取不到配色的终端里，细线靠暗淡和文字区分。
        if strength > 0.5 {
            cell.modifier.remove(Modifier::DIM);
        }
    }
}

/// 光的中心现在在第几列；`progress` 从 0 到 1，从左侧外面走到右侧外面。
#[allow(clippy::cast_precision_loss)]
fn front(columns: usize, progress: f64, reach: f64) -> f64 {
    (columns as f64 + 2.0 * reach) * progress - reach
}

/// 离中心越近越亮，超出 `reach` 列为 0。
#[allow(clippy::cast_precision_loss)]
fn brightness(column: usize, center: f64, reach: f64) -> f64 {
    let distance = (column as f64 - center).abs();
    if distance >= reach {
        return 0.0;
    }
    f64::midpoint(1.0, (PI * distance / reach).cos())
}

/// `progress` 从 0 到 1，光从左侧外面扫到右侧外面。
fn sweep(buffer: &mut Buffer, row: Rect, columns: Range<usize>, progress: f64, theme: &Theme) {
    let center = front(columns.len(), progress, REACH);
    for (offset, column) in columns.enumerate() {
        let strength = brightness(offset, center, REACH);
        let place = Position::new(row.x.saturating_add(column as u16), row.y);
        if strength == 0.0 || !row.contains(place) {
            continue;
        }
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
