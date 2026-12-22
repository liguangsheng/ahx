//! 按键对应的编辑动作。

use super::{Direction, Editor, Last};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::fmt::Write as _;

/// 一个按键的结果，应用层据此刷新补全或发送。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// 编辑器不认识这个键。
    Ignored,
    /// 只动了光标。
    Moved,
    Changed,
    /// 按了 Enter，内容还没取走。
    Submit,
}

impl Editor {
    pub(crate) fn handle(&mut self, key: KeyEvent) -> Outcome {
        use Direction::{Backward, Forward};

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if let Some(direction) = self.jump.take()
            && let KeyCode::Char(target) = key.code
            && !ctrl
            && !alt
        {
            self.jump_to(target, direction);
            return Outcome::Moved;
        }

        let before = self.content.lines.clone();
        match key.code {
            KeyCode::Enter if shift && !ctrl && !alt => self.new_line(),
            KeyCode::Enter if !ctrl && !alt => {
                // 分不清 Shift-Enter 的终端里，行尾写 `\` 再按 Enter 也能换行。
                if !self.before_cursor().1.ends_with('\\') {
                    return Outcome::Submit;
                }
                self.delete(Backward);
                self.new_line();
            }
            KeyCode::Char('j') if ctrl && !alt => self.new_line(),

            KeyCode::Up if !ctrl && !alt && !shift => self.up(),
            KeyCode::Down if !ctrl && !alt && !shift => self.down(),
            KeyCode::PageUp if ctrl => self.move_rows(-self.page.cast_signed()),
            KeyCode::PageDown if ctrl => self.move_rows(self.page.cast_signed()),
            KeyCode::Left if ctrl || alt => self.go(self.step_word(Backward)),
            KeyCode::Right if ctrl || alt => self.go(self.step_word(Forward)),
            KeyCode::Char('b') if alt && !ctrl => self.go(self.step_word(Backward)),
            KeyCode::Char('f') if alt && !ctrl => self.go(self.step_word(Forward)),
            KeyCode::Left => self.go(self.step(Backward)),
            KeyCode::Right => self.go(self.step(Forward)),
            KeyCode::Char('b') if ctrl && !alt => self.go(self.step(Backward)),
            KeyCode::Char('f') if ctrl && !alt => self.go(self.step(Forward)),
            KeyCode::Home if !ctrl => self.line_start(),
            KeyCode::End if !ctrl => self.line_finish(),
            KeyCode::Char('a') if ctrl && !alt => self.line_start(),
            KeyCode::Char('e') if ctrl && !alt => self.line_finish(),
            // 不支持 kitty 协议的终端把 Ctrl-] 报成 Ctrl-5。
            KeyCode::Char(']' | '5') if ctrl => {
                self.jump = Some(if alt { Backward } else { Forward });
            }

            KeyCode::Backspace if alt || ctrl => self.kill(self.step_word(Backward), Backward),
            KeyCode::Backspace => self.delete(Backward),
            KeyCode::Char('h') if ctrl && !alt => self.delete(Backward),
            KeyCode::Delete if alt => self.kill(self.step_word(Forward), Forward),
            KeyCode::Delete => self.delete(Forward),
            KeyCode::Char('d') if ctrl && !alt => self.delete(Forward),
            KeyCode::Char('d') if alt && !ctrl => self.kill(self.step_word(Forward), Forward),
            KeyCode::Char('w') if ctrl && !alt => self.kill(self.step_word(Backward), Backward),
            KeyCode::Char('u') if ctrl && !alt => self.kill(self.line_end(Backward), Backward),
            KeyCode::Char('k') if ctrl && !alt => self.kill(self.line_end(Forward), Forward),
            KeyCode::Char('y') if ctrl && !alt => self.yank(),
            KeyCode::Char('y') if alt && !ctrl => self.yank_older(),
            // Ctrl-- 在传统终端里报成 Ctrl-7。
            KeyCode::Char('-' | '_' | '7') if ctrl && !alt => self.undo(),

            KeyCode::Char(c) if !ctrl && !alt => self.type_char(c),
            _ => return Outcome::Ignored,
        }
        if before == self.content.lines {
            Outcome::Moved
        } else {
            Outcome::Changed
        }
    }

    fn line_start(&mut self) {
        self.last = Last::Other;
        self.move_to(self.content.cursor.line, 0);
    }

    fn line_finish(&mut self) {
        self.last = Last::Other;
        self.move_to(self.content.cursor.line, self.line().len());
    }

    /// 在第一行时翻上一条历史；写了内容时先跳到行首，再按一次才翻。
    fn up(&mut self) {
        let rows = self.rows();
        if self.current_row(&rows) > 0 {
            self.move_rows(-1);
        } else if self.history.browsing() || self.content.cursor.column == 0 {
            self.last = Last::Other;
            let entering = !self.history.browsing();
            let Some(prompt) = self.history.older(&self.content).map(str::to_owned) else {
                return;
            };
            if entering {
                self.snapshot();
            }
            self.replace(&prompt, Direction::Backward);
        } else {
            self.line_start();
        }
    }

    fn down(&mut self) {
        let rows = self.rows();
        if self.current_row(&rows) + 1 < rows.len() {
            self.move_rows(1);
            return;
        }
        if !self.history.browsing() {
            self.line_finish();
            return;
        }
        self.last = Last::Other;
        match self.history.newer().map(|entry| entry.map(str::to_owned)) {
            Some(Ok(prompt)) => self.replace(&prompt, Direction::Forward),
            Some(Err(draft)) => {
                self.content = draft;
                self.goal = None;
                self.scroll = 0;
            }
            None => {}
        }
    }
}

impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut text = self.text();
        write!(text, " @{:?}", self.content.cursor)?;
        f.write_str(&text)
    }
}
