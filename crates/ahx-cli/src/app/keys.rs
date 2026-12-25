//! 键盘和粘贴事件的分派，键位同 Pi 的默认设置。

use super::{tree::TreeMode, *};
use crate::{clipboard::Content, editor::Outcome, files};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// 在子代理里按了只对主会话有用的键。
const MAIN_ONLY: &str = "主会话里才能用";

/// 两次按键间隔在这以内算连按。
const DOUBLE_PRESS: Duration = Duration::from_millis(500);

impl App {
    /// 返回是否需要重画。
    pub(crate) async fn handle_event(&mut self, event: Event) -> bool {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.handle_key(key).await,
            Event::Paste(text) if self.here().dialog.is_some() => self.dialog_paste(&text),
            Event::Paste(text) => {
                self.here_mut().editor.paste(&text);
                self.completion = None;
            }
            Event::Mouse(mouse) => return self.handle_mouse(mouse).await,
            _ => {}
        }
        true
    }

    async fn handle_key(&mut self, key: KeyEvent) {
        self.selection = None;
        self.pointer = None;
        self.awaiting_files = false;
        self.git.touch();
        if key.code == KeyCode::Esc && self.just_left(DOUBLE_PRESS) {
            return;
        }
        if let Some(dialog) = &self.here().dialog {
            // 看着命令时弹出了提问：`Esc` 先回主会话，不是取消它。
            let asked = matches!(dialog, Dialog::Ask(_)) && self.viewed.is_some();
            if asked && key.code == KeyCode::Esc {
                self.leave_by_escape();
            } else {
                self.dialog_key(key).await;
            }
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if ctrl && !alt && key.code == KeyCode::Char('c') {
            self.interrupt();
            return;
        }
        if self.completion_key(key) || self.scroll_key(key) {
            return;
        }
        match key.code {
            KeyCode::Esc => self.escape(key.kind).await,
            KeyCode::Char('d') if ctrl && !alt && self.here().editor.is_empty() => {
                self.should_quit = true;
            }
            KeyCode::Char('z') if ctrl && !alt => self.detour = Some(Detour::Suspend),
            KeyCode::Char('g') if ctrl && !alt => self.edit_externally(),
            KeyCode::Char('x') if ctrl && !alt => self.copy_last_reply(true).await,
            KeyCode::Char('v') if ctrl && !alt => self.paste_clipboard().await,
            KeyCode::Char('o') if ctrl && !alt => self.toggle_tools(),
            KeyCode::Char('t') if ctrl && !alt => self.toggle_thinking(),
            KeyCode::Char('l' | 'p' | 'P') if self.visit.is_some() && (ctrl || alt) => {
                self.show_flash(MAIN_ONLY);
            }
            KeyCode::BackTab if self.visit.is_some() => self.show_flash(MAIN_ONLY),
            KeyCode::Char('l') if ctrl && !alt => self.model_command("").await,
            // Shift-Ctrl-P 只在 kitty 键盘协议下能与 Ctrl-P 区分，Alt-P 是其他终端的备用键。
            KeyCode::Char('p' | 'P') if ctrl => {
                self.cycle_model(!shift && key.code == KeyCode::Char('p'))
                    .await;
            }
            KeyCode::Char('p') if alt => self.cycle_model(false).await,
            KeyCode::BackTab => self.cycle_thinking(),
            KeyCode::F(1) => {
                self.back_to_main();
                self.show_hotkeys();
            }

            KeyCode::Up if alt => self.restore_queue().await,
            KeyCode::Tab if self.here().editor.is_empty() && self.visit_next() => {}
            KeyCode::Tab => self.tab(),
            KeyCode::Enter if alt && self.main.busy && self.visit.is_none() => {
                self.queue_follow_up().await;
            }
            KeyCode::Enter if alt => self.submit_input().await,
            _ => self.edit(key).await,
        }
    }

    /// 滚动对话区的键；回答提问时也能用。返回是否认识这个键。
    pub(super) fn scroll_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Up if ctrl && !alt => self.jump_to_prompt(-1),
            KeyCode::Down if ctrl => self.jump_to_prompt(1),
            KeyCode::Home if ctrl => self.page_mut().scroll_to_start(),
            KeyCode::End if ctrl => self.page_mut().scroll_to_end(),
            KeyCode::PageUp if !ctrl => self.scroll_page(-1),
            KeyCode::PageDown if !ctrl => self.scroll_page(1),
            _ => return false,
        }
        true
    }

    async fn edit(&mut self, key: KeyEvent) {
        self.last_typed = Some(Instant::now());
        match self.here_mut().editor.handle(key) {
            Outcome::Submit => self.submit_input().await,
            Outcome::Changed => self.refresh_completion(),
            // 菜单只看光标前的文字，光标动了也要重算。
            Outcome::Moved if self.completion.is_some() => self.refresh_completion(),
            Outcome::Moved | Outcome::Ignored => {}
        }
    }

    /// Ctrl-C：第一次清空输入框，紧接着再按一次退出。
    fn interrupt(&mut self) {
        let now = Instant::now();
        let again = self
            .last_interrupt
            .is_some_and(|last| now.duration_since(last) < DOUBLE_PRESS);
        self.last_interrupt = Some(now);
        if again {
            self.should_quit = true;
        } else {
            self.here_mut().editor.set_text("");
            self.completion = None;
        }
    }

    async fn escape(&mut self, kind: KeyEventKind) {
        let last = self.last_escape.take();
        if self.inside().is_some() {
            self.leave_by_escape();
        } else if self.main.busy {
            self.quiet = true;
            self.cancel_turn().await;
        } else if self.shell_running() {
            self.cancel_shell();
        } else if self.here().editor.text().trim_start().starts_with('!') {
            self.here_mut().editor.set_text("");
        } else if self.here().editor.is_empty() && kind != KeyEventKind::Repeat {
            let now = Instant::now();
            if last.is_some_and(|last| now.duration_since(last) < DOUBLE_PRESS) {
                self.open_tree(TreeMode::Navigate).await;
            } else {
                self.last_escape = Some(now);
            }
        }
    }

    pub(super) fn toggle_tools(&mut self) {
        self.expand_tools = !self.expand_tools;
        self.main.transcript.reset_folds();
        self.here_mut().transcript.reset_folds();
        self.show_flash(if self.expand_tools {
            "Steps: expanded"
        } else {
            "Steps: collapsed"
        });
    }

    async fn restore_queue(&mut self) {
        let visited = self.visit.as_ref().map(|visit| visit.id.clone());
        let count = match visited {
            Some(id) => self.take_back(&id).await,
            None => self.restore_queued_messages(),
        };
        self.here_mut().transcript.status(match count {
            0 => "No queued messages to restore".to_owned(),
            1 => "Restored 1 queued message to editor".to_owned(),
            count => format!("Restored {count} queued messages to editor"),
        });
    }

    fn scroll_page(&mut self, pages: isize) {
        self.page_mut().scroll_page(pages);
        self.scrolled_at = Some(self.motion.now);
    }

    fn jump_to_prompt(&mut self, step: isize) {
        self.page_mut().scroll_to_prompt(step);
        self.scrolled_at = Some(self.motion.now);
    }

    /// 剪贴板里是图片时存成临时文件，把路径写进输入框，模型用 read 工具看图；是文字时直接粘贴。
    async fn paste_clipboard(&mut self) {
        let text = match crate::clipboard::paste().await {
            Some(Content::Text(text)) => text,
            Some(Content::Image(bytes, extension)) => match files::keep_image(&bytes, extension) {
                Ok(path) => {
                    let (_, before) = self.here().editor.before_cursor();
                    let apart = before.is_empty() || before.ends_with(char::is_whitespace);
                    format!("{}{}", if apart { "" } else { " " }, path.display())
                }
                Err(error) => {
                    self.here_mut()
                        .transcript
                        .push(Item::error(format!("无法保存剪贴板里的图片：{error:#}")));
                    return;
                }
            },
            None => return,
        };
        self.here_mut().editor.paste(&text);
        self.completion = None;
    }

    /// 编辑器依次取设置、VISUAL、EDITOR，都没有时用 nano。
    pub(super) fn edit_externally(&mut self) {
        let command = self
            .external_editor
            .clone()
            .or_else(|| std::env::var("VISUAL").ok())
            .or_else(|| std::env::var("EDITOR").ok())
            .filter(|command| !command.trim().is_empty())
            .unwrap_or_else(|| "nano".into());
        self.detour = Some(Detour::Editor(command));
    }
}
