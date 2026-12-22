//! 会话树：查看所有分支，跳到某一处继续，或者从某条消息分叉出新会话。

use super::{
    dialog::{PAGE, cancels, moved},
    *,
};
use ahx_core::{Entry, EntryPayload, UserMessage};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TreeMode {
    Navigate,
    Fork,
}

/// 显示哪些条目。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TreeFilter {
    /// 对话内容，不含模型切换之类的设置记录。
    #[default]
    Default,
    NoTools,
    UserOnly,
    All,
}

impl TreeFilter {
    const ORDER: [Self; 4] = [Self::Default, Self::NoTools, Self::UserOnly, Self::All];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Default => "",
            Self::NoTools => " [no-tools]",
            Self::UserOnly => " [user]",
            Self::All => " [all]",
        }
    }

    fn accepts(self, entry: &Entry) -> bool {
        let settings = matches!(
            entry.payload,
            EntryPayload::ModelChange { .. }
                | EntryPayload::ThinkingLevelChange { .. }
                | EntryPayload::SessionInfo { .. }
                | EntryPayload::ContextOmission { .. }
                | EntryPayload::TurnStatus { .. }
        );
        let tool = matches!(
            entry.payload,
            EntryPayload::Message(Message::ToolResult(_) | Message::ToolResultWithImages { .. })
        );
        // 只调用工具、没有正文的回复由后面的工具条目代表。
        let silent = matches!(
            &entry.payload,
            EntryPayload::Message(Message::Assistant(message))
                if message.text().trim().is_empty() && message.error_message.is_none()
                    && message.tool_calls().next().is_some()
        );
        match self {
            Self::Default => !settings && !silent,
            Self::NoTools => !settings && !silent && !tool,
            Self::UserOnly => user_text(entry).is_some(),
            Self::All => true,
        }
    }
}

pub(crate) struct TreePicker {
    /// 按分支排好，父条目在子条目前面。
    pub(crate) entries: Vec<Entry>,
    pub(crate) mode: TreeMode,
    pub(crate) filter: TreeFilter,
    pub(crate) search: String,
    pub(crate) selected: usize,
    pub(crate) current_leaf: Option<String>,
}

impl TreePicker {
    pub(crate) fn new(entries: Vec<Entry>, mode: TreeMode, current_leaf: Option<String>) -> Self {
        let mut picker = Self {
            entries: by_branch(entries),
            mode,
            filter: TreeFilter::default(),
            search: String::new(),
            selected: 0,
            current_leaf,
        };
        picker.select_current();
        picker
    }

    /// 选中当前位置；它被过滤掉时选最近的祖先。
    fn select_current(&mut self) {
        let parents: HashMap<&str, Option<&str>> = self
            .entries
            .iter()
            .map(|entry| (entry.id.as_str(), entry.parent_id.as_deref()))
            .collect();
        let visible: HashMap<&str, usize> = self
            .visible()
            .into_iter()
            .enumerate()
            .map(|(index, entry)| (entry.id.as_str(), index))
            .collect();
        let mut current = self.current_leaf.as_deref();
        let mut seen = HashSet::new();
        let selected = loop {
            match current {
                Some(id) if seen.insert(id) => match visible.get(id) {
                    Some(index) => break *index,
                    None => current = parents.get(id).copied().flatten(),
                },
                _ => break visible.len().saturating_sub(1),
            }
        };
        self.selected = selected;
    }

    pub(crate) fn visible(&self) -> Vec<&Entry> {
        let search = self.search.to_lowercase();
        let words: Vec<&str> = search.split_whitespace().collect();
        self.entries
            .iter()
            .filter(|entry| match self.mode {
                TreeMode::Navigate => self.filter.accepts(entry),
                TreeMode::Fork => user_text(entry).is_some_and(|text| !text.is_empty()),
            })
            .filter(|entry| {
                let text = entry_text(entry).to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .collect()
    }

    pub(crate) fn search_for(&mut self, text: &str) {
        self.search.extend(text.chars().filter(|c| !c.is_control()));
        self.selected = self.visible().len().saturating_sub(1);
    }

    fn set_filter(&mut self, filter: TreeFilter) {
        // 再按一次回到默认。
        self.filter = if self.filter == filter {
            TreeFilter::Default
        } else {
            filter
        };
        self.select_current();
    }

    fn cycle_filter(&mut self, step: isize) {
        let count = TreeFilter::ORDER.len().cast_signed();
        let index = TreeFilter::ORDER
            .iter()
            .position(|filter| *filter == self.filter)
            .unwrap_or(0)
            .cast_signed();
        self.filter = TreeFilter::ORDER[(index + step).rem_euclid(count).cast_unsigned()];
        self.select_current();
    }
}

impl App {
    pub(crate) async fn open_tree(&mut self, mode: TreeMode) {
        if self.busy {
            self.transcript.status("请求进行中，结束后再打开");
            return;
        }
        let (entries, leaf) = {
            let agent = self.agent.lock().await;
            (
                agent.entries().to_vec(),
                agent.active_leaf_id().map(str::to_owned),
            )
        };
        let picker = TreePicker::new(entries, mode, leaf);
        if picker.visible().is_empty() {
            self.transcript.status(match mode {
                TreeMode::Fork => "No messages to fork from",
                TreeMode::Navigate => "No entries in session",
            });
            return;
        }
        self.open(Dialog::Tree(picker));
    }

    pub(super) async fn tree_picker_key(&mut self, key: KeyEvent) {
        let Some(Dialog::Tree(picker)) = &mut self.dialog else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let total = picker.visible().len();
        match key.code {
            KeyCode::Esc if !picker.search.is_empty() => {
                picker.search.clear();
                picker.select_current();
            }
            _ if cancels(key) => self.dialog = None,
            KeyCode::Enter => self.select_tree_entry().await,
            KeyCode::Home => picker.selected = 0,
            KeyCode::End => picker.selected = total.saturating_sub(1),
            KeyCode::Left if !ctrl && !alt => {
                picker.selected = picker.selected.saturating_sub(PAGE);
            }
            KeyCode::Right if !ctrl && !alt => {
                picker.selected = (picker.selected + PAGE).min(total.saturating_sub(1));
            }
            KeyCode::Char('d') if ctrl => picker.set_filter(TreeFilter::Default),
            KeyCode::Char('t') if ctrl => picker.set_filter(TreeFilter::NoTools),
            KeyCode::Char('u') if ctrl => picker.set_filter(TreeFilter::UserOnly),
            KeyCode::Char('a') if ctrl => picker.set_filter(TreeFilter::All),
            KeyCode::Char('o' | 'O') if ctrl => {
                let back = key.modifiers.contains(KeyModifiers::SHIFT);
                picker.cycle_filter(if back { -1 } else { 1 });
            }
            KeyCode::Char('x') if ctrl => {
                let text = picker
                    .visible()
                    .get(picker.selected)
                    .map(|entry| entry_text(entry));
                if let Some(text) = text {
                    self.copy(&text).await;
                }
            }
            KeyCode::Backspace => {
                picker.search.pop();
                picker.selected = picker.visible().len().saturating_sub(1);
            }
            KeyCode::Char(c) if !ctrl && !alt => picker.search_for(c.encode_utf8(&mut [0; 4])),
            _ => {
                if let Some(selected) = moved(picker.selected, total, key, PAGE) {
                    picker.selected = selected;
                }
            }
        }
    }

    async fn select_tree_entry(&mut self) {
        let Some(Dialog::Tree(picker)) = self.dialog.take() else {
            return;
        };
        let Some(entry) = picker
            .visible()
            .get(picker.selected)
            .map(|entry| (*entry).clone())
        else {
            return;
        };
        match picker.mode {
            TreeMode::Navigate => self.navigate_tree(entry).await,
            TreeMode::Fork => self.fork_from_entry(entry).await,
        }
    }

    /// 选中用户消息时回到它之前，原文放进输入框重新编辑。
    async fn navigate_tree(&mut self, target: Entry) {
        let (leaf, text) = match user_text(&target) {
            Some(text) => (target.parent_id.clone(), Some(text.to_owned())),
            None => (Some(target.id.clone()), None),
        };
        let current = self.agent.lock().await.active_leaf_id().map(str::to_owned);
        if text.is_none() && current.as_deref() == Some(target.id.as_str()) {
            self.transcript.status("Already at this point");
            return;
        }
        let entries = self.agent.lock().await.entries().to_vec();
        self.restore_branch_model(&entries, leaf.as_deref()).await;
        let moved = {
            let mut agent = self.agent.lock().await;
            let moved = agent.navigate_to(leaf.as_deref());
            self.context_usage = agent.context_usage();
            self.thinking_level = agent.thinking_level();
            moved.map(|()| agent.active_entries())
        };
        match moved {
            Ok(entries) => self.show_entries(&entries),
            Err(error) => {
                self.transcript.push(Item::error(error));
                return;
            }
        }
        if let Some(text) = text.filter(|_| self.editor.is_empty()) {
            self.editor.set_text(&text);
        }
        self.transcript.status("Navigated to selected point");
    }

    async fn fork_from_entry(&mut self, selected: Entry) {
        let Some(text) = user_text(&selected).map(str::to_owned) else {
            return;
        };
        let source = self.session_path.clone();
        let entries = self.agent.lock().await.entries().to_vec();
        let branch = ahx_core::branch_entries(&entries, selected.parent_id.as_deref());
        let (id, forked, writer) = if self.session_enabled {
            let Some(store) = self.session_store.clone() else {
                self.transcript.push(Item::error("会话存储不可用"));
                return;
            };
            match store.fork_branch(source.as_deref(), &branch) {
                Ok((loaded, writer)) => {
                    self.session_name = loaded.name;
                    (loaded.id, loaded.entries, Some(writer))
                }
                Err(error) => {
                    self.transcript
                        .push(Item::error(format!("无法分叉会话：{error:#}")));
                    return;
                }
            }
        } else {
            self.session_name = None;
            (uuid::Uuid::now_v7(), rechain(branch.clone()), None)
        };
        self.session_path = writer.as_ref().map(|writer| writer.path().to_path_buf());

        let current_model = self.current_model.map(|index| {
            let model = &self.catalog.entries()[index];
            (model.provider.clone(), model.model.clone())
        });
        let active = {
            let mut agent = self.agent.lock().await;
            agent.clear_entry_sink();
            agent.replace_session(id, forked);
            if let Some(writer) = writer {
                agent.set_entry_sink(move |entry| writer.append(entry));
            }
            // 从第一条消息分叉时没有历史，新会话要重新记下开头的设置。
            if branch.is_empty() {
                agent.begin_session();
                if let Some((provider, model)) = &current_model {
                    agent.record_model_change(provider, model);
                }
                agent.record_thinking_level();
            }
            self.context_usage = agent.context_usage();
            self.thinking_level = agent.thinking_level();
            agent.active_entries()
        };
        let leaf = active.last().map(|entry| entry.id.clone());
        self.restore_branch_model(&active, leaf.as_deref()).await;
        self.show_entries(&active);
        self.total_usage().await;
        self.editor.set_text(&text);
        self.transcript.status("Forked to new session");
    }

    /// 换回这条分支最后使用的模型。
    async fn restore_branch_model(&mut self, entries: &[Entry], leaf: Option<&str>) {
        let branch = ahx_core::branch_entries(entries, leaf);
        let index = branch.iter().rev().find_map(|entry| match &entry.payload {
            EntryPayload::ModelChange { provider, model_id } => {
                Some(self.catalog.position(provider, model_id))
            }
            _ => None,
        });
        let Some(index) = index.flatten() else {
            return;
        };
        let Ok(switch) = self.catalog.connect(index) else {
            return;
        };
        let mut agent = self.agent.lock().await;
        agent.set_model(switch.model, switch.temperature, switch.max_tool_rounds);
        self.model = switch.name;
        self.context_usage = agent.context_usage();
        self.current_model = Some(index);
        self.thinking_level = agent.thinking_level();
        self.thinking_levels = agent.thinking_settings().supported_levels();
    }
}

/// 同一条分支的条目排在一起，分叉处先写的一支在前。
/// 会话按写入先后记录，在两条分支之间来回时，同一支会断成几段。
fn by_branch(entries: Vec<Entry>) -> Vec<Entry> {
    let known: HashSet<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
    let mut roots = Vec::new();
    let mut children: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        match entry.parent_id.as_deref().filter(|id| known.contains(id)) {
            Some(parent) => children.entry(parent).or_default().push(index),
            None => roots.push(index),
        }
    }

    let mut order = Vec::with_capacity(entries.len());
    let mut placed = HashSet::new();
    // 父子互相指着的坏记录从哪一头都走不到，放在最后照样列出来。
    for start in roots.into_iter().chain(0..entries.len()) {
        let mut stack = vec![start];
        while let Some(index) = stack.pop() {
            if placed.insert(index) {
                order.push(index);
                let next = children.get(entries[index].id.as_str());
                stack.extend(next.into_iter().flatten().rev());
            }
        }
    }

    let mut entries: Vec<Option<Entry>> = entries.into_iter().map(Some).collect();
    let ordered = order.into_iter().map(|index| entries[index].take());
    ordered.flatten().collect()
}

fn rechain(mut entries: Vec<Entry>) -> Vec<Entry> {
    let mut parent = None;
    for entry in &mut entries {
        entry.parent_id = parent;
        parent = Some(entry.id.clone());
    }
    entries
}

/// 用户消息的文字；别的条目返回 None。
fn user_text(entry: &Entry) -> Option<&str> {
    match &entry.payload {
        EntryPayload::Message(
            Message::User(UserMessage { content }) | Message::UserWithImages { content, .. },
        ) => Some(content),
        _ => None,
    }
}

/// 条目的正文，用于搜索和复制。
pub(crate) fn entry_text(entry: &Entry) -> String {
    match &entry.payload {
        EntryPayload::Message(message) => match message {
            Message::User(UserMessage { content }) | Message::UserWithImages { content, .. } => {
                content.clone()
            }
            Message::Assistant(message) => message.text(),
            Message::ToolResult(result) | Message::ToolResultWithImages { result, .. } => {
                result.content.clone()
            }
            Message::BashExecution(message) => message.command.clone(),
            Message::System(_) => String::new(),
            Message::Custom(custom) => custom.content.clone(),
            Message::CompactionSummary { summary, .. } => summary.clone(),
        },
        EntryPayload::Compaction(compaction) => compaction.summary.clone(),
        EntryPayload::CompactionFailure { error_message, .. } => error_message.clone(),
        EntryPayload::ModelChange { provider, model_id } => format!("{provider}/{model_id}"),
        EntryPayload::ThinkingLevelChange { level } => level.to_string(),
        EntryPayload::SessionInfo { name } => name.clone().unwrap_or_default(),
        EntryPayload::ContextOmission { target_id } => target_id.clone(),
        EntryPayload::TurnStatus {
            outcome, ended_at, ..
        } => format!("{outcome} · {ended_at}"),
    }
}
