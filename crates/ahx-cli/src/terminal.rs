use anyhow::{Context, Result, bail};
use crossterm::{
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
};
use ratatui::DefaultTerminal;
use std::io::{self, IsTerminal};

pub(crate) struct Session {
    pub(crate) terminal: DefaultTerminal,
}

impl Session {
    pub(crate) fn enter() -> Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            bail!("fullscreen 模式需要交互式终端；请直接运行 ahx，而不是通过管道调用");
        }
        let terminal = ratatui::try_init().inspect_err(|_| ratatui::restore())?;
        let session = Self { terminal };
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            leave_input_modes();
            previous(info);
        }));
        execute!(io::stdout(), EnableBracketedPaste, EnableMouseCapture)
            .context("无法启用终端输入模式")?;
        // 同 Pi 开启 kitty 键盘协议：Shift-Enter、Shift-Ctrl-P 才能和 Enter、Ctrl-P 区分。
        // 不支持的终端忽略这段序列，按键照旧上报。
        let _ = execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
        Ok(session)
    }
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
