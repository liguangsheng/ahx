//! 输入框的补全菜单：`/命令`、命令的参数、`@文件` 和 Tab 补全路径。

use super::{
    commands::{COMMANDS, Needs},
    *,
};
use crate::{listing, text::width};
use ahx_host::fuzzy_scores;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{cmp::Reverse, ops::Range};

/// 菜单一次显示的行数；翻页也按这个步长。
const ROWS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// 命令名：Enter 补全后直接执行。
    Command,
    /// 命令参数：只补全。
    Argument,
    File,
}

pub(crate) struct Completion {
    pub(crate) items: Vec<Suggestion>,
    pub(crate) selected: usize,
    kind: Kind,
    /// 采纳时替换掉光标前这么多字节。
    typed: usize,
}

impl Completion {
    /// 菜单里显示哪几项。
    pub(crate) fn shown(&self) -> Range<usize> {
        window(self.selected, self.items.len(), ROWS)
    }

    /// 第一列的宽度，说明从同一列开始。文件名长短差得多，固定一个宽度，边输入边过滤时不来回跳。
    pub(crate) fn column(&self) -> usize {
        const MAX: usize = 32;
        if self.kind == Kind::File {
            return MAX;
        }
        let widest = self.items.iter().map(|item| width(&item.label) + 2).max();
        widest.unwrap_or(0).clamp(12, MAX)
    }

    /// 滚轮：移动选中项，停在两端。
    pub(super) fn step(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.items.len() - 1);
    }
}

pub(crate) struct Suggestion {
    /// 写进输入框的文本。
    value: String,
    pub(crate) label: String,
    pub(crate) detail: String,
    pub(crate) usable: bool,
}

impl App {
    /// 输入变化后重算菜单，没有可补全的内容时关闭。
    pub(super) fn refresh_completion(&mut self) {
        self.completion = self.suggest();
    }

    /// 菜单打开时先处理导航与采纳；返回 false 的按键继续按普通输入处理。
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
            KeyCode::PageUp => selected.saturating_sub(ROWS),
            KeyCode::PageDown => (selected + ROWS).min(last),
            KeyCode::Esc => {
                self.completion = None;
                return true;
            }
            KeyCode::Tab => {
                self.accept_completion();
                return true;
            }
            // 命令名补全后交给普通 Enter 执行。
            KeyCode::Enter
                if !key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                return self.accept_completion() != Some(Kind::Command);
            }
            _ => return false,
        };
        true
    }

    /// 点了菜单的第几行；最后一行可能是计数，点它没有反应。
    pub(super) fn click_completion(&mut self, row: usize) {
        let Some(completion) = &mut self.completion else {
            return;
        };
        if let Some(index) = completion.shown().nth(row) {
            completion.selected = index;
            self.accept_completion();
        }
    }

    /// Tab：命令照常补全，其他位置补全路径；只有一个结果时直接采纳。
    pub(super) fn tab(&mut self) {
        self.refresh_completion();
        if self.completion.is_some() {
            return;
        }
        let (_, before) = self.here().editor.before_cursor();
        let typed = path_token(before);
        let found = listing::browse(&self.workspace, self.home.as_deref(), typed);
        let typed = typed.len();
        self.completion = files(found, typed);
        if self
            .completion
            .as_ref()
            .is_some_and(|completion| completion.items.len() == 1)
        {
            self.accept_completion();
        }
    }

    /// 把选中项写进输入框并关闭菜单，返回它的种类。
    fn accept_completion(&mut self) -> Option<Kind> {
        let completion = self.completion.take()?;
        let item = &completion.items[completion.selected];
        let directory = completion.kind == Kind::File && item.value.ends_with('/');
        let mut text = item.value.clone();
        if directory {
            // 进了目录还能接着选里面的文件，先留着 `@`。
            let (_, before) = self.here().editor.before_cursor();
            if before[before.len() - completion.typed..].starts_with('@') {
                text.insert(0, '@');
            }
        } else if completion.kind != Kind::Argument {
            text.push(' ');
        }
        self.here_mut().editor.complete(completion.typed, &text);
        if directory {
            self.refresh_completion();
        }
        Some(completion.kind)
    }

    fn suggest(&mut self) -> Option<Completion> {
        let (line, before) = self.here().editor.before_cursor();
        let before = before.to_owned();
        let command = before.trim_start();
        // 命令只能写在第一行。
        if line == 0
            && let Some(rest) = command.strip_prefix('/')
        {
            let Some((name, argument)) = rest.split_once(' ') else {
                let inside = self.visit.is_some();
                return menu(commands(rest, inside), Kind::Command, command);
            };
            let items = match name {
                "model" => self.model_suggestions(argument),
                "thinking" => self.thinking_suggestions(argument),
                _ => Vec::new(),
            };
            if !items.is_empty() {
                return menu(items, Kind::Argument, argument);
            }
        }
        let query = at_token(&before)?;
        let found = if query.starts_with(['/', '~', '.']) {
            listing::browse(&self.workspace, self.home.as_deref(), query)
        } else {
            let found = self.listing.search(query);
            self.awaiting_files = self.listing.scanning();
            found
        };
        files(found, query.len() + 1)
    }

    fn thinking_suggestions(&self, argument: &str) -> Vec<Suggestion> {
        self.thinking_levels
            .iter()
            .filter(|level| level.as_str().starts_with(argument))
            .map(|level| Suggestion {
                value: level.to_string(),
                label: level.to_string(),
                detail: String::new(),
                usable: true,
            })
            .collect()
    }

    fn model_suggestions(&self, argument: &str) -> Vec<Suggestion> {
        self.catalog
            .filter(argument, self.current_model)
            .into_iter()
            .map(|index| {
                let entry = &self.catalog.entries()[index];
                let label = self.catalog.label(index);
                // 带上 provider 才能精确定位：同一模型可能分属多个 provider。
                let value = if entry.provider.is_empty() {
                    entry.alias.clone()
                } else {
                    format!("{}/{label}", entry.provider)
                };
                Suggestion {
                    value,
                    label: label.to_owned(),
                    detail: entry.provider.clone(),
                    usable: entry.problem.is_none(),
                }
            })
            .collect()
    }
}

/// 输入正是某项的开头时选中它，否则选最佳匹配。
fn menu(items: Vec<Suggestion>, kind: Kind, typed: &str) -> Option<Completion> {
    if items.is_empty() {
        return None;
    }
    let selected = items
        .iter()
        .position(|item| !typed.is_empty() && item.value.starts_with(typed))
        .unwrap_or(0);
    Some(Completion {
        items,
        selected,
        kind,
        typed: typed.len(),
    })
}

fn files(paths: Vec<String>, typed: usize) -> Option<Completion> {
    let items: Vec<Suggestion> = paths
        .into_iter()
        .map(|path| {
            let bare = path.trim_end_matches('/');
            let name = bare.rsplit('/').next().unwrap_or(bare);
            let slash = &path[bare.len()..];
            Suggestion {
                label: format!("{name}{slash}"),
                detail: bare.to_owned(),
                // 含空格的路径加引号，目录还要接着往下选，不加。
                value: if path.contains(separates) && slash.is_empty() {
                    format!("\"{path}\"")
                } else {
                    path.clone()
                },
                usable: true,
            }
        })
        .collect();
    (!items.is_empty()).then_some(Completion {
        items,
        selected: 0,
        kind: Kind::File,
        typed,
    })
}

/// 光标前正在写的 `@路径`，不含 `@`。`@` 前面要是空白、中文标点或左括号，`a@b` 不算。
fn at_token(before: &str) -> Option<&str> {
    let start = before.rfind('@')?;
    let query = &before[start + 1..];
    let boundary = before[..start].chars().next_back().is_none_or(|c| {
        c.is_whitespace() || "([{<`\"'".contains(c) || (!c.is_ascii() && !c.is_alphanumeric())
    });
    (boundary && !query.contains(separates)).then_some(query)
}

/// 路径写到这个字为止。
fn separates(c: char) -> bool {
    c.is_whitespace() || "，。；：！？、（）".contains(c)
}

/// 光标前的最后一个词，按空白和引号断开。
fn path_token(before: &str) -> &str {
    let start = before
        .rfind(|c: char| c.is_whitespace() || "\"'`(=".contains(c))
        .map_or(0, |at| {
            at + before[at..].chars().next().map_or(1, char::len_utf8)
        });
    &before[start..]
}

/// 在子代理里只列出在那里用得上的。
fn commands(prefix: &str, inside: bool) -> Vec<Suggestion> {
    let mut scored = fuzzy_scores(prefix, COMMANDS.iter().map(|command| command.name));
    scored.sort_by_key(|&(_, score)| Reverse(score));
    scored
        .into_iter()
        .map(|(index, _)| &COMMANDS[index])
        .filter(|command| !inside || command.needs == Needs::Nothing)
        .map(|command| Suggestion {
            value: format!("/{}", command.name),
            label: command.name.into(),
            detail: if command.argument.is_empty() {
                command.detail.into()
            } else {
                format!("{} — {}", command.argument, command.detail)
            },
            usable: true,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{at_token, path_token};

    #[test]
    fn finds_the_path_being_typed() {
        for (before, expected) in [
            ("看看 @src/ma", Some("src/ma")),
            ("看看，@", Some("")),
            ("(@a", Some("a")),
            ("me@example", None),
            ("@a b", None),
            ("@a，然后", None),
            ("none", None),
        ] {
            assert_eq!(at_token(before), expected, "{before}");
        }
        for (before, expected) in [
            ("cat src/ma", "src/ma"),
            ("\"my", "my"),
            ("中文　全角", "全角"),
            ("", ""),
        ] {
            assert_eq!(path_token(before), expected, "{before}");
        }
    }
}
