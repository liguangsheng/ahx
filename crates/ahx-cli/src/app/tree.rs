//! 会话树：查看所有分支，跳到某一处继续，或者从某条消息分叉出新会话。

use super::{
    dialog::{PAGE, cancels, moved},
    *,
};
use crate::ui::tree::{describe, describe_call};
use ahx_core::{Entry, EntryPayload, UserMessage};
use ahx_host::said_by_user;
use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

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

    fn accepts(self, kind: Kind) -> bool {
        match self {
            Self::Default => !matches!(kind, Kind::Setting | Kind::Silent),
            Self::NoTools => matches!(kind, Kind::User | Kind::Talk),
            Self::UserOnly => kind == Kind::User,
            Self::All => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    User,
    Talk,
    ToolResult,
    /// 只调用工具、没有正文的回复，由后面的工具条目代表。
    Silent,
    /// 模型切换之类的设置记录。
    Setting,
}

impl Kind {
    fn of(entry: &Entry) -> Self {
        match &entry.payload {
            EntryPayload::ModelChange { .. }
            | EntryPayload::ThinkingLevelChange { .. }
            | EntryPayload::SessionInfo { .. }
            | EntryPayload::ContextOmission { .. }
            | EntryPayload::TurnStatus { .. } => Self::Setting,
            EntryPayload::Message(Message::User(_) | Message::UserWithImages { .. }) => Self::User,
            EntryPayload::Message(Message::Custom(message)) if said_by_user(message).is_some() => {
                Self::User
            }
            EntryPayload::Message(
                Message::ToolResult(_) | Message::ToolResultWithImages { .. },
            ) => Self::ToolResult,
            EntryPayload::Message(Message::Assistant(message))
                if message.text().trim().is_empty()
                    && message.error_message.is_none()
                    && message.tool_calls().next().is_some() =>
            {
                Self::Silent
            }
            _ => Self::Talk,
        }
    }
}

/// 会话树的一行，不含正文；复制和选中时再从记录里读。
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub(crate) id: String,
    pub(crate) parent: Option<String>,
    kind: Kind,
    /// 显示的文字，各段有自己的颜色。
    pub(crate) label: Vec<(Token, String)>,
    /// 正文在 [`Rows::text`] 里的位置。
    text: Range<usize>,
}

/// 从会话的条目里收集各行。条目逐条给进来，用完就放掉：整个会话可能有几百 MB。
#[derive(Default)]
pub(crate) struct Rows {
    rows: Vec<Row>,
    /// 全部正文的小写，供搜索。
    text: String,
    /// 工具调用的编号和写法，结果那一行显示的是它。
    calls: HashMap<String, String>,
}

impl Rows {
    pub(crate) fn push(&mut self, entry: &Entry) {
        if let EntryPayload::Message(Message::Assistant(message)) = &entry.payload {
            let calls = message.tool_calls();
            self.calls
                .extend(calls.map(|call| (call.id.clone(), describe_call(call))));
        }
        let start = self.text.len();
        self.text.push_str(&entry_text(entry).to_lowercase());
        self.rows.push(Row {
            id: entry.id.clone(),
            parent: entry.parent_id.clone(),
            kind: Kind::of(entry),
            label: describe(entry, &self.calls),
            text: start..self.text.len(),
        });
    }
}

pub(crate) struct TreePicker {
    /// 按分支排好，父条目在子条目前面。
    pub(crate) rows: Vec<Row>,
    /// 见 [`Rows::text`]。
    text: String,
    pub(crate) mode: TreeMode,
    pub(crate) filter: TreeFilter,
    pub(crate) search: String,
    pub(crate) selected: usize,
    pub(crate) current_leaf: Option<String>,
}

impl TreePicker {
    pub(crate) fn new(rows: Rows, mode: TreeMode, current_leaf: Option<String>) -> Self {
        let mut picker = Self {
            rows: by_branch(rows.rows),
            text: rows.text,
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
            .rows
            .iter()
            .map(|row| (row.id.as_str(), row.parent.as_deref()))
            .collect();
        let visible: HashMap<&str, usize> = self
            .visible()
            .into_iter()
            .enumerate()
            .map(|(index, row)| (row.id.as_str(), index))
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

    pub(crate) fn visible(&self) -> Vec<&Row> {
        let search = self.search.to_lowercase();
        let words: Vec<&str> = search.split_whitespace().collect();
        self.rows
            .iter()
            .filter(|row| match self.mode {
                TreeMode::Navigate => self.filter.accepts(row.kind),
                TreeMode::Fork => row.kind == Kind::User && !row.text.is_empty(),
            })
            .filter(|row| {
                let text = &self.text[row.text.clone()];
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
        if self.main.busy {
            self.main.transcript.status("请求进行中，结束后再打开");
            return;
        }
        let mut rows = Rows::default();
        if let Err(error) = self.log.each(|entry| rows.push(&entry)) {
            self.unreadable(&error.into());
            return;
        }
        let leaf = self.agent.lock().await.active_leaf_id().map(str::to_owned);
        let picker = TreePicker::new(rows, mode, leaf);
        if picker.visible().is_empty() {
            self.main.transcript.status(match mode {
                TreeMode::Fork => "No messages to fork from",
                TreeMode::Navigate => "No entries in session",
            });
            return;
        }
        self.open(Dialog::Tree(picker));
    }

    pub(super) async fn tree_picker_key(&mut self, key: KeyEvent) {
        let Some(Dialog::Tree(picker)) = &mut self.main.dialog else {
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
            _ if cancels(key) => self.main.dialog = None,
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
                let id = picker.visible().get(picker.selected).map(|row| &row.id);
                match id.map(|id| self.log.entry(id)) {
                    Some(Ok(Some(entry))) => self.copy(&entry_text(&entry)).await,
                    Some(Err(error)) => self.unreadable(&error),
                    _ => {}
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
        let Some(Dialog::Tree(picker)) = self.main.dialog.take() else {
            return;
        };
        let visible = picker.visible();
        let Some(target) = visible.get(picker.selected) else {
            return;
        };
        let (result, action) = match picker.mode {
            TreeMode::Navigate => (self.navigate_tree(target).await, "跳转"),
            TreeMode::Fork => (self.fork_from(target).await, "分叉会话"),
        };
        if let Err(error) = result {
            self.main
                .transcript
                .push(Item::error(format!("无法{action}：{error:#}")));
        }
    }

    pub(super) fn unreadable(&mut self, error: &anyhow::Error) {
        self.main
            .transcript
            .push(Item::error(format!("无法读取会话：{error:#}")));
    }

    /// 选中的用户消息的原文；选中别的条目时没有。
    fn prompt_at(&self, target: &Row) -> Result<Option<String>> {
        if target.kind != Kind::User {
            return Ok(None);
        }
        let entry = self.log.entry(&target.id)?;
        let entry = entry.with_context(|| format!("Entry {} not found", target.id))?;
        Ok(Some(entry_text(&entry)))
    }

    /// 选中用户消息时回到它之前，原文放进输入框重新编辑。
    async fn navigate_tree(&mut self, target: &Row) -> Result<()> {
        let text = self.prompt_at(target)?;
        let leaf = if text.is_some() {
            target.parent.as_deref()
        } else {
            Some(target.id.as_str())
        };
        if text.is_none() && self.agent.lock().await.active_leaf_id() == leaf {
            self.main.transcript.status("Already at this point");
            return Ok(());
        }
        let running = self.running();
        let saved = self.log.branch(leaf, &self.plugin_marks().await)?;
        // 换不回当时的模型就用现在的。
        let _ = self.restore_model(saved.model).await;
        {
            let mut agent = self.agent.lock().await;
            agent.open_branch(saved.entries);
            self.main.context_usage = agent.context_usage();
            self.main.thinking_level = agent.thinking_level();
        }
        self.show_session().await;
        if let Some(text) = text.filter(|_| self.main.editor.is_empty()) {
            self.main.editor.set_text(&text);
        }
        let stopped = self.stopped_since(running);
        self.main
            .transcript
            .status(format!("Navigated to selected point{stopped}"));
        Ok(())
    }

    async fn fork_from(&mut self, target: &Row) -> Result<()> {
        let Some(text) = self.prompt_at(target)? else {
            return Ok(());
        };
        let store = self.session_store.as_ref().context("会话存储不可用")?;
        let forked = store.fork_branch(&self.log, target.parent.as_deref())?;
        let saved = forked.branch(&self.plugin_marks().await)?;
        let _ = self.restore_model(saved.model).await;
        let stopped = self.enter_session(forked, saved.entries).await;
        if let Some(goal) = &self.goal {
            goal.leave_behind();
        }
        self.main.editor.set_text(&text);
        self.main
            .transcript
            .status(format!("Forked to new session{stopped}"));
        Ok(())
    }
}

/// 同一条分支的条目排在一起，分叉处先写的一支在前。
/// 会话按写入先后记录，在两条分支之间来回时，同一支会断成几段。
fn by_branch(rows: Vec<Row>) -> Vec<Row> {
    let known: HashSet<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    let mut roots = Vec::new();
    let mut children: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        match row.parent.as_deref().filter(|id| known.contains(id)) {
            Some(parent) => children.entry(parent).or_default().push(index),
            None => roots.push(index),
        }
    }

    let mut order = Vec::with_capacity(rows.len());
    let mut placed = HashSet::new();
    // 父子互相指着的坏记录从哪一头都走不到，放在最后照样列出来。
    for start in roots.into_iter().chain(0..rows.len()) {
        let mut stack = vec![start];
        while let Some(index) = stack.pop() {
            if placed.insert(index) {
                order.push(index);
                let next = children.get(rows[index].id.as_str());
                stack.extend(next.into_iter().flatten().rev());
            }
        }
    }

    let mut rows: Vec<Option<Row>> = rows.into_iter().map(Some).collect();
    let ordered = order.into_iter().map(|index| rows[index].take());
    ordered.flatten().collect()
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
            Message::Custom(custom) => said_by_user(custom).unwrap_or(&custom.content).to_owned(),
            Message::CompactionSummary { summary, .. } => summary.clone(),
        },
        EntryPayload::Compaction(compaction) => compaction.summary.clone(),
        EntryPayload::CompactionFailure { error_message, .. } => error_message.clone(),
        EntryPayload::ModelChange {
            provider, model_id, ..
        } => format!("{provider}/{model_id}"),
        EntryPayload::ThinkingLevelChange { level } => level.to_string(),
        EntryPayload::SessionInfo { name, .. } => name.clone().unwrap_or_default(),
        EntryPayload::ContextOmission { target_id } => target_id.clone(),
        EntryPayload::TurnStatus {
            outcome, ended_at, ..
        } => format!("{outcome} · {ended_at}"),
    }
}
