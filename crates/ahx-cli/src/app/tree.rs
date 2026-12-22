use super::*;
use ahx_core::{Entry, EntryPayload};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const TREE_PAGE_STEP: isize = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TreePickerMode {
    Navigate,
    Fork,
}

pub(crate) struct TreePicker {
    pub(crate) entries: Vec<Entry>,
    pub(crate) mode: TreePickerMode,
    pub(crate) filter: String,
    pub(crate) selected: usize,
    pub(crate) current_leaf_id: Option<String>,
}

impl TreePicker {
    #[cfg(test)]
    pub(crate) fn new(entries: Vec<Entry>, mode: TreePickerMode) -> Self {
        let active_leaf = entries.last().map(|entry| entry.id.clone());
        Self::new_at_leaf(entries, mode, active_leaf)
    }

    pub(crate) fn new_at_leaf(
        entries: Vec<Entry>,
        mode: TreePickerMode,
        current_leaf_id: Option<String>,
    ) -> Self {
        let mut picker = Self {
            entries,
            mode,
            filter: String::new(),
            selected: 0,
            current_leaf_id,
        };
        let visible = picker.visible();
        let by_id: std::collections::HashMap<_, _> = picker
            .entries
            .iter()
            .map(|entry| (entry.id.as_str(), entry))
            .collect();
        let mut current = picker.current_leaf_id.as_deref();
        let mut seen = std::collections::HashSet::new();
        let mut selected = None;
        while let Some(id) = current {
            if !seen.insert(id) {
                break;
            }
            if let Some(index) = visible.iter().position(|entry| entry.id == id) {
                selected = Some(index);
                break;
            }
            current = by_id.get(id).and_then(|entry| entry.parent_id.as_deref());
        }
        picker.selected = selected.unwrap_or_else(|| visible.len().saturating_sub(1));
        picker
    }

    pub(crate) fn visible(&self) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|entry| {
                let text = entry_text(entry);
                let is_forkable_user = matches!(
                    &entry.payload,
                    EntryPayload::Message(ahx_core::Message::User(message))
                        if !message.content.is_empty()
                );
                (self.mode != TreePickerMode::Fork || is_forkable_user)
                    && (self.filter.is_empty()
                        || text.to_lowercase().contains(&self.filter.to_lowercase()))
            })
            .collect()
    }

    pub(crate) fn append_filter(&mut self, text: &str) {
        self.filter.extend(text.chars().filter(|c| !c.is_control()));
        self.selected = self.visible().len().saturating_sub(1);
    }

    pub(crate) fn move_selection(&mut self, delta: isize) {
        let len = self.visible().len();
        if len > 0 {
            self.selected = (self.selected as isize + delta).clamp(0, len as isize - 1) as usize;
        }
    }
}

impl App {
    pub(crate) async fn open_tree_picker(&mut self, mode: TreePickerMode) {
        if self.busy || self.compacting || self.bash_running() {
            self.notify("请求进行中");
            return;
        }
        let (entries, current_leaf_id) = {
            let agent = self.agent.lock().await;
            (
                agent.entries().to_vec(),
                agent.active_leaf_id().map(str::to_owned),
            )
        };
        let picker = TreePicker::new_at_leaf(entries, mode, current_leaf_id);
        if picker.visible().is_empty() {
            self.notify(if mode == TreePickerMode::Fork {
                "No messages to fork from"
            } else {
                "No entries in session"
            });
            return;
        }
        self.tree_picker = Some(picker);
        self.completion = None;
        self.scroll.offset = None;
    }

    pub(crate) async fn tree_picker_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.tree_picker = None,
            KeyCode::Up => {
                if let Some(picker) = &mut self.tree_picker {
                    picker.move_selection(-1)
                }
            }
            KeyCode::Down => {
                if let Some(picker) = &mut self.tree_picker {
                    picker.move_selection(1)
                }
            }
            KeyCode::PageUp => {
                if let Some(picker) = &mut self.tree_picker {
                    picker.move_selection(-TREE_PAGE_STEP)
                }
            }
            KeyCode::PageDown => {
                if let Some(picker) = &mut self.tree_picker {
                    picker.move_selection(TREE_PAGE_STEP)
                }
            }
            KeyCode::Home => {
                if let Some(picker) = &mut self.tree_picker {
                    picker.selected = 0;
                }
            }
            KeyCode::End => {
                if let Some(picker) = &mut self.tree_picker {
                    picker.selected = picker.visible().len().saturating_sub(1);
                }
            }
            KeyCode::Backspace => {
                if let Some(picker) = &mut self.tree_picker {
                    picker.filter.pop();
                    picker.selected = picker.visible().len().saturating_sub(1);
                }
            }
            KeyCode::Enter => self.select_tree_entry().await,
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if let Some(picker) = &mut self.tree_picker {
                    picker.append_filter(&character.to_string());
                }
            }
            _ => {}
        }
    }

    async fn select_tree_entry(&mut self) {
        let Some(picker) = self.tree_picker.take() else {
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
            TreePickerMode::Navigate => self.navigate_tree(entry).await,
            TreePickerMode::Fork => self.fork_from_entry(entry).await,
        }
    }

    async fn navigate_tree(&mut self, target: Entry) {
        let (leaf_id, editor_text) = match &target.payload {
            EntryPayload::Message(ahx_core::Message::User(user)) => {
                (target.parent_id.clone(), Some(user.content.clone()))
            }
            _ => (Some(target.id.clone()), None),
        };
        let current_leaf = self.agent.lock().await.active_leaf_id().map(str::to_owned);
        if current_leaf.as_deref() == Some(target.id.as_str())
            && leaf_id.as_deref() == Some(target.id.as_str())
        {
            self.notify("Already at this point");
            return;
        }
        let entries = self.agent.lock().await.entries().to_vec();
        self.restore_branch_model(&entries, leaf_id.as_deref())
            .await;
        let active_entries;
        {
            let mut agent = self.agent.lock().await;
            if let Err(error) = agent.navigate_to(leaf_id.as_deref()) {
                drop(agent);
                self.notify(error);
                return;
            }
            self.context_usage = agent.context_usage();
            self.thinking_level = agent.thinking_level();
            active_entries = agent.active_entries();
        }
        self.rebuild_session_lines(&active_entries);
        if let Some(text) = editor_text.filter(|_| self.input.is_empty()) {
            self.input.clear();
            self.input.insert_str(text);
        }
        self.notify("Navigated to selected point");
    }

    async fn fork_from_entry(&mut self, selected: Entry) {
        let EntryPayload::Message(ahx_core::Message::User(user)) = selected.payload else {
            return;
        };
        let source_path = self.session_path.clone();
        let all_entries = self.agent.lock().await.entries().to_vec();
        let branch = ahx_core::branch_entries(&all_entries, selected.parent_id.as_deref());
        let branch_is_empty = branch.is_empty();
        let model_state = self.current_model.map(|index| {
            let model = &self.catalog.entries()[index];
            (model.provider.clone(), model.model.clone())
        });
        if self.session_enabled {
            let Some(store) = self.session_store.clone() else {
                self.notify("会话存储不可用");
                return;
            };
            match store.fork_branch(source_path.as_deref(), &branch) {
                Ok((loaded, writer)) => {
                    let session_path = writer.path().to_path_buf();
                    let entries = loaded.entries;
                    let active_entries;
                    {
                        let mut agent = self.agent.lock().await;
                        agent.clear_entry_sink();
                        agent.replace_session(loaded.id, entries);
                        agent.set_entry_sink(move |entry| writer.append(entry));
                        if branch_is_empty {
                            agent.begin_session();
                            if let Some((provider, model_id)) = &model_state {
                                agent.record_model_change(provider, model_id);
                            }
                            agent.record_thinking_level();
                        }
                        self.context_usage = agent.context_usage();
                        self.thinking_level = agent.thinking_level();
                        active_entries = agent.active_entries();
                    }
                    self.session_path = Some(session_path);
                    self.session_name = loaded.name;
                    self.restore_branch_model(
                        &active_entries,
                        active_entries.last().map(|entry| entry.id.as_str()),
                    )
                    .await;
                    self.rebuild_session_lines(&active_entries);
                }
                Err(error) => {
                    self.notify(format!("无法分叉会话：{error:#}"));
                    return;
                }
            }
        } else {
            let forked = rechain(branch);
            let active_entries;
            {
                let mut agent = self.agent.lock().await;
                agent.replace_session(uuid::Uuid::now_v7(), forked);
                if branch_is_empty {
                    agent.begin_session();
                    if let Some((provider, model_id)) = &model_state {
                        agent.record_model_change(provider, model_id);
                    }
                    agent.record_thinking_level();
                }
                self.context_usage = agent.context_usage();
                active_entries = agent.active_entries();
            }
            self.session_path = None;
            self.session_name = None;
            self.restore_branch_model(
                &active_entries,
                active_entries.last().map(|entry| entry.id.as_str()),
            )
            .await;
            self.rebuild_session_lines(&active_entries);
        }
        self.input.clear();
        self.input.insert_str(user.content);
        self.notify("Forked to new session");
    }

    async fn restore_branch_model(&mut self, entries: &[Entry], leaf_id: Option<&str>) {
        let branch = ahx_core::branch_entries(entries, leaf_id);
        let selected = branch.iter().rev().find_map(|entry| match &entry.payload {
            EntryPayload::ModelChange { provider, model_id } => {
                Some((provider.as_str(), model_id.as_str()))
            }
            _ => None,
        });
        let Some((provider, model_id)) = selected else {
            return;
        };
        let Some(index) = self.catalog.position(provider, model_id) else {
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
    }
}

fn rechain(mut entries: Vec<Entry>) -> Vec<Entry> {
    let mut parent = None;
    for entry in &mut entries {
        entry.parent_id = parent;
        parent = Some(entry.id.clone());
    }
    entries
}

pub(crate) fn entry_text(entry: &Entry) -> String {
    match &entry.payload {
        EntryPayload::Message(ahx_core::Message::User(message)) => message.content.clone(),
        EntryPayload::Message(ahx_core::Message::UserWithImages { content, images }) => {
            format!(
                "{}{}",
                content,
                if images.is_empty() { "" } else { " [image]" }
            )
        }
        EntryPayload::Message(ahx_core::Message::Assistant(message)) => message.text(),
        EntryPayload::Message(ahx_core::Message::ToolResult(message)) => message.content.clone(),
        EntryPayload::Message(ahx_core::Message::ToolResultWithImages { result, images }) => {
            format!(
                "{}{}",
                result.content,
                if images.is_empty() { "" } else { " [image]" }
            )
        }
        EntryPayload::Message(ahx_core::Message::BashExecution(message)) => message.command.clone(),
        EntryPayload::Message(ahx_core::Message::System(_)) => "System prompt".into(),
        EntryPayload::Message(ahx_core::Message::Custom(custom)) => custom.content.clone(),
        EntryPayload::Message(ahx_core::Message::CompactionSummary { summary, .. }) => {
            summary.clone()
        }
        EntryPayload::ModelChange { provider, model_id } => format!("Model: {provider}/{model_id}"),
        EntryPayload::ThinkingLevelChange { level } => format!("Thinking: {level}"),
        EntryPayload::SessionInfo { name } => name.clone().unwrap_or_else(|| "Session info".into()),
        EntryPayload::Compaction(entry) => entry.summary.clone(),
        EntryPayload::ContextOmission { target_id } => format!("Omitted: {target_id}"),
        EntryPayload::CompactionFailure { error_message, .. } => error_message.clone(),
        EntryPayload::TurnStatus {
            outcome, ended_at, ..
        } => format!("{outcome} · {ended_at}"),
    }
}
