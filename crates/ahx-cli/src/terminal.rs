//! 终端驱动：进入和离开全屏、查询颜色和能力。

mod query;

use crate::theme::Display;
use anyhow::{Context, Result, bail};
use crossterm::{
    cursor::Show,
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    style::Print,
    terminal::{
        BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
        SetTitle, disable_raw_mode, enable_raw_mode,
    },
};
use ratatui::{DefaultTerminal, Frame, layout::Rect};
use std::{
    env,
    io::{self, IsTerminal},
};

pub(crate) struct Session {
    pub(crate) terminal: DefaultTerminal,
    pub(crate) display: Display,
    /// 查询颜色期间用户已经敲下的文字，交给输入框。
    pub(crate) typed: String,
}

impl Session {
    pub(crate) fn enter() -> Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            bail!("fullscreen 模式需要交互式终端；请直接运行 ahx，而不是通过管道调用");
        }
        let terminal = ratatui::try_init().inspect_err(|_| ratatui::restore())?;
        let mut session = Self {
            terminal,
            display: Display::default(),
            typed: String::new(),
        };
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            leave_input_modes();
            previous(info);
        }));
        let (colors, typed) = query::colors();
        session.display = Display {
            colors,
            true_color: true_color(),
            dark_hint: env::var("COLORFGBG")
                .ok()
                .and_then(|value| dark_hint(&value)),
        };
        session.typed = typed;
        enter_input_modes()?;
        Ok(session)
    }

    /// 画一帧。`render` 返回输入位置，终端光标不显示，但放到那里，输入法的候选框跟着它。
    pub(crate) fn draw(
        &mut self,
        render: impl FnOnce(&mut Frame<'_>) -> Option<(u16, u16)>,
    ) -> Result<()> {
        // 支持的终端会等整帧写完再显示，不会闪。
        execute!(io::stdout(), BeginSynchronizedUpdate)?;
        let mut cursor = None;
        let drawn = self
            .terminal
            .draw(|frame| cursor = render(frame))
            .map(|_| ());
        if let Some(position) = cursor {
            self.terminal.set_cursor_position(position)?;
        }
        execute!(io::stdout(), EndSynchronizedUpdate)?;
        Ok(drawn?)
    }

    pub(crate) fn set_title(&self, title: &str) {
        let title: String = title.chars().filter(|c| !c.is_control()).collect();
        let _ = execute!(io::stdout(), SetTitle(title));
    }

    /// 响铃；终端怎么提醒由它自己的设置决定。
    pub(crate) fn ring(&self) {
        let _ = execute!(io::stdout(), Print('\x07'));
    }

    /// 暂时把终端还给别的程序。
    pub(crate) fn pause(&mut self) -> Result<()> {
        leave_input_modes();
        disable_raw_mode()?;
        execute!(io::stdout(), LeaveAlternateScreen, Show)?;
        Ok(())
    }

    /// 从 `pause` 回来，下一帧整屏重画。
    pub(crate) fn resume(&mut self) -> Result<()> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        enter_input_modes()?;
        // `clear` 会查询光标位置，应答会混进按键里；`resize` 同样清屏重画，但不查询。
        let size = self.terminal.size()?;
        self.terminal
            .resize(Rect::new(0, 0, size.width, size.height))?;
        Ok(())
    }

    /// 挂起到后台，等 `fg` 回来。
    #[cfg(unix)]
    pub(crate) fn suspend(&mut self) -> Result<()> {
        self.pause()?;
        // 整个进程组一起停，shell 才会收回终端。停在这一句里，`fg` 之后继续。
        rustix::process::kill_current_process_group(rustix::process::Signal::TSTP)?;
        self.resume()
    }

    #[cfg(not(unix))]
    pub(crate) fn suspend(&mut self) -> Result<()> {
        Ok(())
    }
}

fn enter_input_modes() -> Result<()> {
    execute!(io::stdout(), EnableBracketedPaste, EnableMouseCapture)
        .context("无法启用终端输入模式")?;
    // 开启 kitty 键盘协议：Shift-Enter、Shift-Ctrl-P 才能和 Enter、Ctrl-P 区分。
    // 不支持的终端忽略这段序列，按键照旧上报。
    let _ = execute!(
        io::stdout(),
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    Ok(())
}

/// 能否直接用 24 位颜色。tmux 会按外层终端的能力转换，只看它自己的声明；
/// screen 会丢掉 24 位颜色，继承来的 COLORTERM 不可信。
fn true_color() -> bool {
    let term = env::var("TERM").unwrap_or_default();
    let direct = term.ends_with("-direct");
    if term.starts_with("screen") && env::var_os("TMUX").is_none() {
        return direct;
    }
    let hinted = env::var("COLORTERM").is_ok_and(|value| value == "truecolor" || value == "24bit");
    if term.starts_with("tmux") || env::var_os("TMUX").is_some() {
        return hinted || direct;
    }
    hinted
        || direct
        || [
            "KITTY_WINDOW_ID",
            "GHOSTTY_RESOURCES_DIR",
            "WEZTERM_PANE",
            "ALACRITTY_WINDOW_ID",
            "ITERM_SESSION_ID",
            "WT_SESSION",
        ]
        .iter()
        .any(|name| env::var_os(name).is_some())
}

/// COLORFGBG 形如 `15;0` 或 `15;default;0`，末项是背景的 ANSI 编号；0–6 和 8 算深色，同 Vim。
fn dark_hint(value: &str) -> Option<bool> {
    let index: u8 = value.rsplit(';').next()?.trim().parse().ok()?;
    (index < 16).then_some(index <= 6 || index == 8)
}

// 退出和 panic 共用。键盘协议单独恢复：在不支持它的平台上失败，也不能挡住后面的恢复。
fn leave_input_modes() {
    let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
}

impl Drop for Session {
    fn drop(&mut self) {
        leave_input_modes();
        let _ = self.terminal.show_cursor();
        ratatui::restore();
    }
}

#[cfg(test)]
mod tests {
    use super::dark_hint;

    #[test]
    fn the_background_index_decides_dark_or_light() {
        assert_eq!(dark_hint("15;0"), Some(true));
        assert_eq!(dark_hint("12;default;8"), Some(true));
        assert_eq!(dark_hint("0;15"), Some(false));
        assert_eq!(dark_hint("0;7"), Some(false));
        assert_eq!(dark_hint("15;default"), None);
        assert_eq!(dark_hint("0;99"), None);
    }
}
