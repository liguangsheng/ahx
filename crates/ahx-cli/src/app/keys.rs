use super::*;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};

const DOUBLE_ESCAPE_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

impl App {
    pub(crate) async fn handle_event(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.handle_key(key).await,
            Event::Paste(_) if self.thinking_picker.is_some() => {}
            Event::Paste(text) if self.tree_picker.is_some() => {
                if let Some(picker) = &mut self.tree_picker {
                    picker.append_filter(&text);
                }
            }
            Event::Paste(text) if self.session_picker.is_some() => {
                let text: String = text
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect();
                self.session_picker_filter(&text);
            }
            Event::Paste(text) if self.picker.is_some() => self.picker_append(&text),
            Event::Paste(text) if !self.show_help => {
                // 粘贴只插入文本；其中的换行不会提交消息或命令。
                let text: String = text
                    .chars()
                    .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                    .take(32_768)
                    .collect();
                self.input.insert_str(text);
                self.reset_input_history_navigation();
                // 同 Pi：粘贴关闭补全菜单。
                self.completion = None;
            }
            Event::Mouse(mouse) if self.tree_picker.is_some() => match mouse.kind {
                MouseEventKind::ScrollUp => {
                    if let Some(picker) = &mut self.tree_picker {
                        picker.move_selection(-1)
                    }
                }
                MouseEventKind::ScrollDown => {
                    if let Some(picker) = &mut self.tree_picker {
                        picker.move_selection(1)
                    }
                }
                _ => {}
            },
            Event::Mouse(mouse) if self.picker.is_some() => match mouse.kind {
                MouseEventKind::ScrollUp => self.picker_move(-1),
                MouseEventKind::ScrollDown => self.picker_move(1),
                _ => {}
            },
            Event::Mouse(mouse) if !self.show_help => match mouse.kind {
                MouseEventKind::ScrollUp => self.scroll.up(3),
                MouseEventKind::ScrollDown => self.scroll.down(3),
                _ => {}
            },
            _ => {}
        }
    }

    async fn handle_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        if self.thinking_picker.is_some() {
            self.thinking_picker_key(key);
            return;
        }
        if self.tree_picker.is_some() {
            self.tree_picker_key(key).await;
            return;
        }
        if self.session_picker.is_some() {
            self.session_picker_key(key).await;
            return;
        }
        if self.picker.is_some() {
            self.picker_key(key).await;
            return;
        }
        if self.show_help {
            if key.code == KeyCode::Esc && self.double_escape_tree(key.kind) {
                self.show_help = false;
                self.open_tree_picker(crate::app::tree::TreePickerMode::Navigate)
                    .await;
            } else if matches!(key.code, KeyCode::Esc | KeyCode::F(1) | KeyCode::Enter) {
                self.show_help = false;
            }
            return;
        }
        let input_text = self.input_command();
        if key.code == KeyCode::Up && key.modifiers.contains(KeyModifiers::ALT) {
            let restored = self.restore_queued_messages();
            self.notify(if restored == 0 {
                "No queued messages to restore".to_owned()
            } else {
                format!(
                    "Restored {restored} queued message{} to editor",
                    if restored > 1 { "s" } else { "" }
                )
            });
            return;
        }
        if key.code == KeyCode::Tab && self.busy && !input_text.is_empty() {
            self.queue_input(true);
            return;
        }
        if self.completion_key(key) {
            return;
        }
        if key.modifiers == KeyModifiers::NONE {
            if key.code == KeyCode::Up && self.input.cursor().0 == 0 {
                self.history_previous();
                return;
            }
            if key.code == KeyCode::Down && self.input.cursor().0 + 1 == self.input.lines().len() {
                self.history_next();
                return;
            }
        }
        match key.code {
            KeyCode::F(1) => self.open_help(),
            KeyCode::Esc if self.busy => self.cancel_turn().await,
            KeyCode::Esc if self.bash_running() => self.cancel_bash(),
            KeyCode::Esc if self.double_escape_tree(key.kind) => {
                self.open_tree_picker(crate::app::tree::TreePickerMode::Navigate)
                    .await
            }
            KeyCode::Esc => self.open_help(),
            KeyCode::Char('o') if ctrl => self.expand_tools = !self.expand_tools,
            KeyCode::Char('t') if ctrl => self.toggle_thinking(),
            KeyCode::BackTab => self.cycle_thinking(),
            // 同 Pi：Ctrl-L 选模型；Ctrl-P / Shift-Ctrl-P 切到下一个 / 上一个。
            // Shift-Ctrl-P 只在 kitty 键盘协议下能与 Ctrl-P 区分，Alt-P 是其他终端的备用键。
            KeyCode::Char('l') if ctrl => self.model_command("").await,
            KeyCode::Char(c @ ('p' | 'P')) if ctrl => {
                let back = c == 'P' || key.modifiers.contains(KeyModifiers::SHIFT);
                self.cycle_model(!back).await;
            }
            KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::ALT) => {
                self.cycle_model(false).await
            }
            KeyCode::End if ctrl => self.scroll.offset = None,
            KeyCode::PageUp => self
                .scroll
                .up(self.scroll.viewport.saturating_sub(2).max(1)),
            KeyCode::PageDown => self
                .scroll
                .down(self.scroll.viewport.saturating_sub(2).max(1)),
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.input.insert_newline();
                self.reset_input_history_navigation();
                self.completion = None;
            }
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => {
                if self.busy {
                    self.queue_input(true);
                } else {
                    self.submit_input().await;
                }
            }
            KeyCode::Char('j') if ctrl => {
                self.input.insert_newline();
                self.reset_input_history_navigation();
                self.completion = None;
            }
            // 忙时仍允许 `!` / `!!`：Pi 会把它排到本轮结束后再写进日志。
            KeyCode::Enter
                if self.busy && !input_text.starts_with('!') && !input_text.starts_with('/') =>
            {
                self.queue_input(false);
            }
            KeyCode::Enter
                if self.busy
                    && input_text.starts_with('/')
                    && input_text.split_whitespace().next() != Some("/compact") =>
            {
                self.notify("请求进行中");
            }
            KeyCode::Enter => self.submit_input().await,
            // 同 Pi：Tab 在命令里打开补全，否则照常输入。
            KeyCode::Tab => {
                self.refresh_completion();
                if self.completion.is_none() && self.input.input(key) {
                    self.reset_input_history_navigation();
                }
            }
            // 改了文本就重算菜单；菜单打开时光标移动也要重算，因为只看光标前的文本。
            _ => {
                let changed = self.input.input(key);
                if changed {
                    self.reset_input_history_navigation();
                }
                if changed || self.completion.is_some() {
                    self.refresh_completion();
                }
            }
        }
    }

    fn double_escape_tree(&mut self, kind: KeyEventKind) -> bool {
        if kind == KeyEventKind::Repeat
            || self.busy
            || self.compacting
            || self.bash_running()
            || !self.input_command().is_empty()
        {
            self.last_escape_at = None;
            return false;
        }
        let now = std::time::Instant::now();
        let is_double = self
            .last_escape_at
            .is_some_and(|last| now.duration_since(last) < DOUBLE_ESCAPE_WINDOW);
        self.last_escape_at = if is_double { None } else { Some(now) };
        is_double
    }

    fn open_help(&mut self) {
        self.show_help = true;
        self.help_opened = self.motion.now;
    }

    pub(super) fn reset_input_history_navigation(&mut self) {
        self.input_history_index = None;
        self.input_history_draft = None;
    }

    pub(super) fn record_input_history(&mut self, prompt: &str) {
        if self
            .input_history
            .last()
            .is_none_or(|entry| entry != prompt)
        {
            self.input_history.push(prompt.to_owned());
            if self.input_history.len() > super::INPUT_HISTORY_LIMIT {
                self.input_history.remove(0);
            }
        }
        self.reset_input_history_navigation();
    }

    fn history_previous(&mut self) {
        if self.input_history.is_empty() {
            return;
        }
        let index = match self.input_history_index {
            Some(index) => index.saturating_sub(1),
            None => {
                self.input_history_draft = Some(self.input.lines().join("\n"));
                self.input_history.len() - 1
            }
        };
        self.input_history_index = Some(index);
        self.show_history_input(self.input_history[index].clone());
    }

    fn history_next(&mut self) {
        let Some(index) = self.input_history_index else {
            return;
        };
        if index + 1 < self.input_history.len() {
            self.input_history_index = Some(index + 1);
            self.show_history_input(self.input_history[index + 1].clone());
        } else {
            let draft = self.input_history_draft.take().unwrap_or_default();
            self.reset_input_history_navigation();
            self.show_history_input(draft);
        }
    }

    fn show_history_input(&mut self, prompt: String) {
        self.input = editor();
        self.input.insert_str(prompt);
        self.refresh_completion();
    }

    fn input_command(&self) -> String {
        self.input.lines().join("\n").trim().to_owned()
    }

    async fn submit_input(&mut self) {
        let prompt = self.input.lines().join("\n");
        let command = prompt.trim();
        if command.is_empty() {
            return;
        }
        self.record_input_history(&prompt);
        self.input = editor();
        self.completion = None;
        // 同 Pi：`!!` 不进上下文；空命令按普通输入处理。
        for (prefix, exclude) in [("!!", true), ("!", false)] {
            if let Some(rest) = command.strip_prefix(prefix) {
                let shell = rest.trim();
                if !shell.is_empty() {
                    self.execute_bash(shell.to_owned(), exclude).await;
                    return;
                }
                break;
            }
        }
        if let Some(rest) = command.strip_prefix("/thinking")
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            self.thinking_command(rest.trim());
            return;
        }
        if let Some(rest) = command.strip_prefix("/model")
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            self.model_command(rest.trim()).await;
            return;
        }
        match command {
            "/compact" => self.start_compaction(None).await,
            _ if command
                .strip_prefix("/compact")
                .is_some_and(|rest| rest.starts_with(char::is_whitespace)) =>
            {
                let instructions = command["/compact".len()..].trim();
                self.start_compaction((!instructions.is_empty()).then(|| instructions.to_owned()))
                    .await;
            }
            "/tree" => {
                self.open_tree_picker(crate::app::tree::TreePickerMode::Navigate)
                    .await
            }
            "/fork" => {
                self.open_tree_picker(crate::app::tree::TreePickerMode::Fork)
                    .await
            }
            "/resume" if self.busy || self.compacting => self.notify("请求进行中"),
            "/resume" => self.open_resume_picker(),
            "/new" if self.busy || self.compacting => self.notify("请求进行中"),
            "/new" => {
                if let Err(error) = self.new_session().await {
                    self.notify(format!("无法新建会话：{error:#}"));
                }
            }
            "/session" => {
                let info = self.session_info().await;
                self.push(LineKind::System, "SESSION", info);
                self.scroll.offset = None;
            }
            "/name" => {
                let name = self.session_name.clone();
                if let Some(name) = name {
                    self.push(LineKind::System, "SESSION", format!("Session name: {name}"));
                } else {
                    self.notify("Usage: /name <name>");
                }
            }
            _ if command.starts_with("/name ") => {
                self.set_session_name(Some(command[6..].trim().to_owned()))
                    .await;
                self.notify("Session name updated");
            }
            "/help" => self.open_help(),
            "/plugins" => {
                self.push(
                    LineKind::System,
                    "PLUGINS",
                    if self.plugins.is_empty() {
                        "没有已注册插件".into()
                    } else {
                        self.plugins.join("\n")
                    },
                );
                self.scroll.offset = None;
            }
            "/motion" => {
                self.motion.reduced = !self.motion.reduced;
                self.notify(if self.motion.reduced {
                    "动效已关闭"
                } else {
                    "动效已开启"
                });
            }
            "/quit" | "/exit" => self.should_quit = true,
            _ => self.start_turn(prompt),
        }
    }
}
