//! 占用输入框位置的选择器，同一时间只有一个；按键在这里分派。

use super::{tree::TreePicker, *};
use crate::editor::Outcome;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::ops::Range;

pub(crate) enum Dialog {
    Model(ModelPicker),
    Thinking(ThinkingPicker),
    Sessions(SessionPicker),
    Tree(TreePicker),
    Ask(Box<AskDialog>),
}

/// matches 是目录下标，已按显示顺序排好。
pub(crate) struct ModelPicker {
    pub(crate) search: Editor,
    pub(crate) matches: Vec<usize>,
    pub(crate) selected: usize,
}

pub(crate) struct ThinkingPicker {
    pub(crate) levels: Vec<ThinkingLevel>,
    pub(crate) selected: usize,
}

/// 选择器一页的行数。
pub(crate) const PAGE: usize = 10;

/// 列表一次显示哪几项：选中的尽量居中。
pub(crate) fn window(selected: usize, total: usize, size: usize) -> Range<usize> {
    let start = selected
        .saturating_sub(size / 2)
        .min(total.saturating_sub(size));
    start..total.min(start + size)
}

/// 列表里移动选中项：方向键到头后绕回另一端，翻页停在两端。
pub(super) fn moved(selected: usize, total: usize, key: KeyEvent, page: usize) -> Option<usize> {
    let last = total.checked_sub(1)?;
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    Some(match key.code {
        KeyCode::Up => selected.checked_sub(1).unwrap_or(last),
        KeyCode::Char('p') if ctrl => selected.checked_sub(1).unwrap_or(last),
        KeyCode::Down if selected >= last => 0,
        KeyCode::Down => selected + 1,
        KeyCode::Char('n') if ctrl && selected >= last => 0,
        KeyCode::Char('n') if ctrl => selected + 1,
        KeyCode::PageUp => selected.saturating_sub(page),
        KeyCode::PageDown => (selected + page).min(last),
        _ => return None,
    })
}

/// 取消键：Esc 或 Ctrl-C。
pub(super) fn cancels(key: KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
}

impl App {
    pub(super) fn open(&mut self, dialog: Dialog) {
        self.completion = None;
        self.main.dialog = Some(dialog);
    }

    pub(super) async fn dialog_key(&mut self, key: KeyEvent) {
        match self.main.dialog {
            Some(Dialog::Model(_)) => self.model_picker_key(key).await,
            Some(Dialog::Thinking(_)) => self.thinking_picker_key(key),
            Some(Dialog::Sessions(_)) => self.session_picker_key(key).await,
            Some(Dialog::Tree(_)) => self.tree_picker_key(key).await,
            Some(Dialog::Ask(_)) => self.ask_key(key),
            None => {}
        }
    }

    /// 粘贴到搜索框，或者提问对话框里正在写的地方。
    pub(super) fn dialog_paste(&mut self, text: &str) {
        if let Some(Dialog::Ask(ask)) = &mut self.main.dialog {
            ask.paste(text);
            return;
        }
        let text = text.replace(['\r', '\n'], " ");
        match &mut self.main.dialog {
            Some(Dialog::Model(picker)) => {
                picker.search.paste(&text);
                self.filter_models();
            }
            Some(Dialog::Sessions(picker)) => {
                picker.search.paste(&text);
                picker.selected = 0;
            }
            Some(Dialog::Tree(picker)) => picker.search_for(&text),
            Some(Dialog::Thinking(_) | Dialog::Ask(_)) | None => {}
        }
    }

    /// 滚轮移动选中项。
    pub(super) fn dialog_wheel(&mut self, delta: isize) {
        let (selected, total) = match &mut self.main.dialog {
            Some(Dialog::Model(picker)) => (&mut picker.selected, picker.matches.len()),
            Some(Dialog::Thinking(picker)) => (&mut picker.selected, picker.levels.len()),
            Some(Dialog::Sessions(picker)) => {
                let total = picker.visible().len();
                (&mut picker.selected, total)
            }
            Some(Dialog::Tree(picker)) => {
                let total = picker.visible().len();
                (&mut picker.selected, total)
            }
            Some(Dialog::Ask(_)) | None => return,
        };
        *selected = selected
            .saturating_add_signed(delta)
            .min(total.saturating_sub(1));
    }

    async fn session_picker_key(&mut self, key: KeyEvent) {
        let Some(Dialog::Sessions(picker)) = &mut self.main.dialog else {
            return;
        };
        let total = picker.visible().len();
        if cancels(key) {
            self.cancel_session_picker();
        } else if key.code == KeyCode::Tab {
            self.toggle_session_scope();
        } else if key.code == KeyCode::Enter {
            self.select_session().await;
        } else if let Some(selected) = moved(picker.selected, total, key, PAGE) {
            picker.selected = selected;
        } else if picker.search.handle(key) == Outcome::Changed {
            picker.selected = 0;
        }
    }

    fn thinking_picker_key(&mut self, key: KeyEvent) {
        let Some(Dialog::Thinking(picker)) = &mut self.main.dialog else {
            return;
        };
        if cancels(key) {
            self.main.dialog = None;
        } else if key.code == KeyCode::Enter {
            let level = picker.levels[picker.selected];
            self.main.dialog = None;
            self.set_thinking_level(level);
        } else if let Some(selected) = moved(picker.selected, picker.levels.len(), key, PAGE) {
            picker.selected = selected;
        }
    }
}
