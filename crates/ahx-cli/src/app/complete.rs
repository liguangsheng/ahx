use super::*;
use ahx_host::fuzzy_scores;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::cmp::Reverse;

// 内置命令；顺序即空查询时的菜单顺序。/exit 是 /quit 的别名，不单列。
const COMMANDS: [(&str, &str); 13] = [
    ("/model", "[词] 切换模型"),
    ("/thinking", "[档位] thinking 设置"),
    ("/resume", "选择会话"),
    ("/tree", "浏览会话分支"),
    ("/fork", "从消息分叉会话"),
    ("/new", "开启新会话"),
    ("/session", "会话信息"),
    ("/name", "[名称] 命名会话"),
    ("/compact", "压缩会话上下文"),
    ("/plugins", "查看扩展"),
    ("/motion", "切换动效"),
    ("/help", "快捷键与命令"),
    ("/quit", "退出"),
];

impl App {
    /// 输入变化后重算菜单：光标前是 "/命令" 或 "/model 参数" 时打开，否则关闭。
    pub(super) fn refresh_completion(&mut self) {
        self.completion = self.suggest();
    }

    /// 菜单打开时先处理导航与采纳，同 Pi；返回 false 的按键继续按普通输入处理。
    pub(super) fn completion_key(&mut self, key: KeyEvent) -> bool {
        let Some(completion) = &mut self.completion else {
            return false;
        };
        // suggest 不会产生空菜单。
        let last = completion.items.len() - 1;
        let selected = completion.selected;
        completion.selected = match key.code {
            KeyCode::Up if selected == 0 => last,
            KeyCode::Up => selected - 1,
            KeyCode::Down if selected == last => 0,
            KeyCode::Down => selected + 1,
            KeyCode::PageUp => selected.saturating_sub(COMPLETION_ROWS),
            KeyCode::PageDown => (selected + COMPLETION_ROWS).min(last),
            KeyCode::Esc => {
                self.completion = None;
                return true;
            }
            KeyCode::Tab => {
                self.accept_completion();
                return true;
            }
            // 命令名菜单补全后交给普通 Enter 执行；参数菜单只补全，再按 Enter 才执行。
            KeyCode::Enter
                if !key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                return !self.accept_completion();
            }
            _ => return false,
        };
        true
    }

    /// 把选中项写进输入框并关闭菜单；返回是否来自命令名菜单。
    fn accept_completion(&mut self) -> bool {
        let Some(completion) = self.completion.take() else {
            return false;
        };
        let item = &completion.items[completion.selected];
        let suffix = if completion.command { " " } else { "" };
        // 光标前整段换成补全结果，光标后的文本不动，撤销历史保留。
        self.input.cancel_selection();
        self.input.delete_line_by_head();
        self.input
            .insert_str(format!("{}{}{suffix}", completion.keep, item.value));
        self.reset_input_history_navigation();
        completion.command
    }

    fn suggest(&self) -> Option<Completion> {
        // 多行输入不是命令；只看光标前的文本，同 Pi。
        let [line] = self.input.lines() else {
            return None;
        };
        let before: String = line.chars().take(self.input.cursor().1).collect();
        let text = before.trim_start();
        let leading = &before[..before.len() - text.len()];
        let rest = text.strip_prefix('/')?;
        let (items, keep, typed, command) = match rest.split_once(' ') {
            None => (commands(rest), leading.to_owned(), text, true),
            Some(("model", arg)) => (
                self.model_suggestions(arg),
                format!("{leading}/model "),
                arg,
                false,
            ),
            Some(("thinking", arg)) => (
                self.thinking_suggestions(arg),
                format!("{leading}/thinking "),
                arg,
                false,
            ),
            Some(_) => return None,
        };
        if items.is_empty() {
            return None;
        }
        // 输入正是某项的开头时选中它，否则选最佳匹配，同 Pi。
        let selected = items
            .iter()
            .position(|item| !typed.is_empty() && item.value.starts_with(typed))
            .unwrap_or(0);
        Some(Completion {
            items,
            selected,
            keep,
            command,
        })
    }

    fn thinking_suggestions(&self, arg: &str) -> Vec<Suggestion> {
        let levels = self
            .agent
            .try_lock()
            .ok()
            .map(|agent| agent.thinking_settings().supported_levels())
            .unwrap_or_default();
        levels
            .into_iter()
            .filter(|level| arg.is_empty() || level.as_str().starts_with(arg))
            .map(|level| Suggestion {
                value: level.to_string(),
                label: level.to_string(),
                detail: "thinking 档位".into(),
                current: level == self.thinking_level,
                usable: true,
            })
            .collect()
    }
    fn model_suggestions(&self, arg: &str) -> Vec<Suggestion> {
        self.catalog
            .filter(arg, self.current_model)
            .into_iter()
            .map(|index| {
                let entry = &self.catalog.entries()[index];
                let mut detail = entry.provider.clone();
                if self.catalog.is_default(index) {
                    detail.push_str(" · 默认");
                }
                // provider/模型ID 能精确定位：同一模型分属多个 provider 时也不歧义。
                let value = if entry.provider.is_empty() {
                    entry.alias.clone()
                } else {
                    format!("{}/{}", entry.provider, entry.model)
                };
                Suggestion {
                    value,
                    label: entry.model.clone(),
                    detail,
                    current: self.current_model == Some(index),
                    usable: entry.problem.is_none(),
                }
            })
            .collect()
    }
}

fn commands(prefix: &str) -> Vec<Suggestion> {
    let mut scored = fuzzy_scores(prefix, COMMANDS.iter().map(|(name, _)| &name[1..]));
    scored.sort_by_key(|&(_, score)| Reverse(score));
    scored
        .into_iter()
        .map(|(index, _)| {
            let (name, detail) = COMMANDS[index];
            Suggestion {
                value: name.into(),
                label: name.into(),
                detail: detail.into(),
                current: false,
                usable: true,
            }
        })
        .collect()
}
