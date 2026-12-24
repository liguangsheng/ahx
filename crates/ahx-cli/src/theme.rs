//! 界面颜色。槽位、`dark`、`light` 和 `system` 主题以及主题文件格式都同 Pi。

mod color;
mod system;
#[cfg(test)]
mod tests;
mod token;

pub(crate) use color::Rgb;
pub(crate) use system::TerminalColors;
pub(crate) use token::Token;

use ahx_host::{ThinkingLevel, view::Role};
use ratatui::style::{Color, Modifier, Style};
use serde_json::{Map, Value};
use std::{fs, path::Path};
use system::Swatch;

const SYSTEM: &str = "system";

/// 终端的显示能力和它报出的颜色。
#[derive(Clone, Debug, Default)]
pub(crate) struct Display {
    pub(crate) colors: TerminalColors,
    pub(crate) true_color: bool,
    /// 环境变量 COLORFGBG 给出的明暗，终端没报背景色时参考。
    pub(crate) dark_hint: Option<bool>,
}

impl Display {
    fn is_dark(&self) -> bool {
        match self.colors.background {
            Some(background) => system::is_dark(background, self.colors.foreground),
            None => self.dark_hint.unwrap_or(true),
        }
    }
}

pub(crate) struct Theme {
    colors: Vec<Color>,
    faint: Vec<Token>,
    /// 光最亮处的颜色，即终端的前景色；终端不支持真彩色时为 None，不画光。
    glow: Option<Rgb>,
}

impl Theme {
    /// 按 `theme` 设置加载：主题名，或 `浅色/深色` 一对，由终端背景决定用哪个；不写时用 system。
    /// 自定义主题在 `<配置目录>/themes/<名字>.json`。加载失败时退回 system 并返回原因。
    pub(crate) fn load(
        setting: Option<&str>,
        display: &Display,
        themes: &Path,
    ) -> (Self, Option<String>) {
        let name = match setting.map(|setting| (setting, setting.split_once('/'))) {
            None => SYSTEM,
            Some((_, Some((light, dark)))) => {
                if display.is_dark() {
                    dark.trim()
                } else {
                    light.trim()
                }
            }
            Some((name, None)) => name,
        };
        if name == SYSTEM {
            return (Self::system(display), None);
        }
        let parsed = match name {
            "dark" => parse(include_str!("theme/dark.json")),
            "light" => parse(include_str!("theme/light.json")),
            _ => read(name, themes),
        };
        match parsed {
            Ok(swatches) => {
                let theme = Self::new(&swatches, Vec::new(), display.true_color);
                (theme.lit_like(display), None)
            }
            Err(error) => (
                Self::system(display),
                Some(format!(
                    "Failed to load theme \"{name}\": {error}\nFell back to the system theme."
                )),
            ),
        }
    }

    pub(crate) fn system(display: &Display) -> Self {
        let generated = system::generate(&display.colors);
        Self::new(&generated.swatches, generated.faint, display.true_color).lit_like(display)
    }

    fn lit_like(mut self, display: &Display) -> Self {
        let level = if display.is_dark() { 255 } else { 0 };
        let extreme = Rgb {
            r: level,
            g: level,
            b: level,
        };
        self.glow = display
            .true_color
            .then(|| display.colors.foreground.unwrap_or(extreme));
        self
    }

    /// 每个槽位颜色都不同的主题，从颜色能反查用的是哪个槽位。
    #[cfg(test)]
    pub(crate) fn markers() -> Self {
        let swatches: Vec<_> = (16..)
            .zip(Token::ALL)
            .map(|(index, token)| (*token, Swatch::Ansi(index)))
            .collect();
        Self::new(&swatches, Vec::new(), true)
    }

    fn new(swatches: &[(Token, Swatch)], faint: Vec<Token>, true_color: bool) -> Self {
        let mut colors = vec![Color::Reset; Token::ALL.len()];
        for (token, swatch) in swatches {
            colors[*token as usize] = match swatch {
                Swatch::Default => Color::Reset,
                Swatch::Ansi(index) => Color::Indexed(*index),
                Swatch::Rgb(rgb) if true_color => Color::Rgb(rgb.r, rgb.g, rgb.b),
                Swatch::Rgb(rgb) => Color::Indexed(rgb.indexed()),
            };
        }
        Self {
            colors,
            faint,
            glow: None,
        }
    }

    /// 被光照到的文字换成什么颜色，`strength` 从 0 到 1；本来就用默认颜色的不变。
    pub(crate) fn lit(&self, color: Color, strength: f64) -> Option<Color> {
        let glow = self.glow?;
        matches!(color, Color::Rgb(..))
            .then(|| self.blend(color, Color::Rgb(glow.r, glow.g, glow.b), strength))
    }

    /// 从 `from` 过渡到 `to`，`strength` 从 0 到 1。画不出中间色的终端过半就换成 `to`。
    pub(crate) fn blend(&self, from: Color, to: Color, strength: f64) -> Color {
        let (Some(_), Color::Rgb(r, g, b), Color::Rgb(r2, g2, b2)) = (self.glow, from, to) else {
            return if strength > 0.5 { to } else { from };
        };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let mix = |from: u8, to: u8| {
            let (from, to) = (f64::from(from), f64::from(to));
            (from + (to - from) * strength.clamp(0.0, 1.0)).round() as u8
        };
        Color::Rgb(mix(r, r2), mix(g, g2), mix(b, b2))
    }

    /// 串起步骤的竖线、输入框的边线，比文字淡得多，用滚动条轨道的颜色。
    pub(crate) fn rule(&self) -> Style {
        self.fg(Token::ScrollbarTrack)
    }

    pub(crate) fn color(&self, token: Token) -> Color {
        self.colors[token as usize]
    }

    /// 以该槽位为前景色的样式。
    pub(crate) fn fg(&self, token: Token) -> Style {
        let style = Style::new().fg(self.color(token));
        if self.faint.contains(&token) {
            style.add_modifier(Modifier::DIM)
        } else {
            style
        }
    }

    pub(crate) fn bold(&self, token: Token) -> Style {
        self.fg(token).add_modifier(Modifier::BOLD)
    }

    pub(crate) fn bg(&self, token: Token) -> Style {
        Style::new().bg(self.color(token))
    }

    /// 插件给的文字，按它的作用上色。
    pub(crate) fn role(&self, role: Role) -> Style {
        self.fg(match role {
            Role::Plain => Token::Text,
            Role::Title => return self.bold(Token::ToolTitle),
            Role::Accent => Token::Accent,
            Role::Muted => Token::Muted,
            Role::Dim => Token::Dim,
            Role::Output => Token::ToolOutput,
            Role::Success => Token::Success,
            Role::Warning => Token::Warning,
            Role::Error => Token::Error,
        })
    }
}

/// 输入框的提示符、光标和流光随 thinking 档位变色。
pub(crate) fn thinking_token(level: ThinkingLevel) -> Token {
    match level {
        ThinkingLevel::Off => Token::ThinkingOff,
        ThinkingLevel::Minimal => Token::ThinkingMinimal,
        ThinkingLevel::Low => Token::ThinkingLow,
        ThinkingLevel::Medium => Token::ThinkingMedium,
        ThinkingLevel::High => Token::ThinkingHigh,
        ThinkingLevel::XHigh => Token::ThinkingXhigh,
        ThinkingLevel::Max => Token::ThinkingMax,
    }
}

fn read(name: &str, themes: &Path) -> Result<Vec<(Token, Swatch)>, String> {
    let path = themes.join(format!("{name}.json"));
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!("Theme not found: {}", path.display()));
        }
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    parse(text.strip_prefix('\u{feff}').unwrap_or(&text))
}

fn parse(text: &str) -> Result<Vec<(Token, Swatch)>, String> {
    let theme: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let empty = Map::new();
    let vars = theme["vars"].as_object().unwrap_or(&empty);
    let colors = theme["colors"]
        .as_object()
        .ok_or("expected an object with a \"colors\" map")?;
    Token::ALL
        .iter()
        .map(|&token| {
            let value = colors
                .get(token.name())
                .or_else(|| colors.get(token.fallback()?.name()))
                .ok_or_else(|| format!("missing color {}", token.name()))?;
            Ok((token, swatch(value, vars)?))
        })
        .collect()
}

/// 颜色可以是 `""`（终端默认）、256 色编号、颜色字符串，或 vars 里的名字；名字可以再指向名字。
fn swatch(value: &Value, vars: &Map<String, Value>) -> Result<Swatch, String> {
    let mut value = value;
    // 最多跟到变量个数那么多层，超过就是互相引用。
    for _ in 0..=vars.len() {
        if let Some(index) = value.as_u64() {
            return u8::try_from(index)
                .map(Swatch::Ansi)
                .map_err(|_| format!("ANSI color index must be from 0 to 255: {index}"));
        }
        let Some(text) = value.as_str() else {
            return Err(format!("Invalid color value: {value}"));
        };
        if text.is_empty() {
            return Ok(Swatch::Default);
        }
        if let Some(rgb) = color::parse(text) {
            return Ok(Swatch::Rgb(rgb));
        }
        value = vars
            .get(text)
            .ok_or_else(|| format!("Variable reference not found: {text}"))?;
    }
    Err("Circular variable reference".into())
}
