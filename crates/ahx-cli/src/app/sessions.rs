//! 会话：新建、续接、命名、压缩，以及把会话记录还原成对话流。

use super::*;
use ahx_core::{Entry, EntryPayload};
use ahx_host::SessionSummary;
use anyhow::Result;
use std::{collections::HashSet, path::Path};

/// /resume 打开的会话列表。
pub(crate) struct SessionPicker {
    sessions: Vec<SessionSummary>,
    /// 列出所有目录的会话，而不只是当前目录的。
    pub(crate) everywhere: bool,
    pub(crate) search: Editor,
    pub(crate) selected: usize,
    /// 启动时就打开的，取消等于退出。
    startup: bool,
}

impl SessionPicker {
    pub(crate) fn new(sessions: Vec<SessionSummary>, startup: bool) -> Self {
        Self {
            sessions,
            everywhere: false,
            search: Editor::default(),
            selected: 0,
            startup,
        }
    }

    pub(crate) fn visible(&self) -> Vec<&SessionSummary> {
        let filter = self.search.text().to_lowercase();
        let words: Vec<&str> = filter.split_whitespace().collect();
        self.sessions
            .iter()
            .filter(|session| {
                let text = format!(
                    "{}\n{}\n{}\n{}\n{}",
                    session.name.as_deref().unwrap_or_default(),
                    session.first_message,
                    session.search_text,
                    session.id,
                    session.cwd,
                )
                .to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .collect()
    }
}

impl App {
    pub(crate) async fn start_compaction(&mut self, instructions: Option<String>) {
        if self.compacting.is_some() {
            self.transcript.status("Compaction already in progress");
            return;
        }
        if self.busy || self.turn_task.is_some() {
            self.cancel_turn().await;
        }
        let cancellation = self.begin_work();
        let agent = Arc::clone(&self.agent);
        let sender = self.event_tx.clone();
        self.turn_task = Some(tokio::spawn(async move {
            let mut agent = agent.lock().await;
            let _ = agent
                .compact(instructions.as_deref(), cancellation, |event| {
                    let _ = sender.send(event);
                })
                .await;
        }));
    }

    pub(crate) fn open_resume_picker(&mut self) {
        let startup = std::mem::take(&mut self.resume_on_start);
        let Some(store) = &self.session_store else {
            self.transcript.push(Item::error("会话存储不可用"));
            return;
        };
        let sessions = store.list_current();
        if sessions.is_empty() && startup {
            self.should_quit = true;
            return;
        }
        self.open(Dialog::Sessions(SessionPicker::new(sessions, startup)));
    }

    /// Tab：在当前目录和所有目录之间切换。
    pub(super) fn toggle_session_scope(&mut self) {
        let Some(store) = &self.session_store else {
            return;
        };
        if let Some(Dialog::Sessions(picker)) = &mut self.dialog {
            picker.everywhere = !picker.everywhere;
            picker.sessions = if picker.everywhere {
                store.list_all()
            } else {
                store.list_current()
            };
            picker.selected = 0;
        }
    }

    /// 退出后回到这个会话的命令。
    pub(crate) fn resume_command(&self) -> Option<String> {
        let path = self.session_path.as_ref()?;
        let arguments = self.session_store.as_ref()?.resume_arguments(path)?;
        let words = std::iter::once("ahx".to_owned()).chain(arguments);
        let quoted: Vec<String> = words.map(|word| shell_word(&word)).collect();
        Some(quoted.join(" "))
    }

    pub(super) fn cancel_session_picker(&mut self) {
        if let Some(Dialog::Sessions(picker)) = self.dialog.take() {
            self.should_quit |= picker.startup;
        }
    }

    pub(super) async fn select_session(&mut self) {
        let Some(Dialog::Sessions(picker)) = &self.dialog else {
            return;
        };
        let Some(path) = picker
            .visible()
            .get(picker.selected)
            .map(|summary| summary.path.clone())
        else {
            return;
        };
        self.dialog = None;
        if let Err(error) = self.resume_session(&path).await {
            self.transcript
                .push(Item::error(format!("无法续接会话：{error:#}")));
        }
        self.start_next_initial_prompt();
    }

    pub(crate) async fn resume_session(&mut self, path: &Path) -> Result<()> {
        let store = self
            .session_store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("会话存储不可用"))?;
        let (loaded, writer) = if self.session_enabled {
            let (loaded, writer) = store.open(path)?;
            (loaded, Some(writer))
        } else {
            (store.load(path)?, None)
        };
        let mut missing_model = None;
        if let (Some(provider), Some(model_id)) = (&loaded.provider, &loaded.model_id) {
            if let Some(index) = self.catalog.position(provider, model_id) {
                let switch = self.catalog.connect(index)?;
                let mut agent = self.agent.lock().await;
                agent.set_model(switch.model, switch.temperature, switch.max_tool_rounds);
                self.current_model = Some(index);
                self.model = switch.name;
            } else {
                missing_model = Some(format!(
                    "会话使用的模型 {provider}/{model_id} 不在配置里，保留当前模型"
                ));
            }
        }
        let active_entries = {
            let mut agent = self.agent.lock().await;
            agent.clear_entry_sink();
            agent.replace_session(loaded.id, loaded.entries);
            if let Some(writer) = writer {
                agent.set_entry_sink(move |entry| writer.append(entry));
            }
            self.context_usage = agent.context_usage();
            self.thinking_level = agent.thinking_level();
            self.thinking_levels = agent.thinking_settings().supported_levels();
            agent.active_entries()
        };
        self.session_path = self.session_enabled.then(|| path.to_path_buf());
        self.session_name = loaded.name;
        if let Some(name) = self.session_name_override.take() {
            self.set_session_name(Some(name)).await;
        }
        self.show_entries(&active_entries);
        self.total_usage().await;
        if let Some(warning) = missing_model {
            self.transcript.push(Item::warning(warning));
        }
        self.transcript.status("Resumed session");
        Ok(())
    }

    pub(crate) async fn new_session(&mut self) -> Result<()> {
        let Some(store) = self.session_store.clone() else {
            anyhow::bail!("会话存储不可用");
        };
        let mut agent = self.agent.lock().await;
        if self.session_enabled {
            let (header, writer) = store.create()?;
            let id = uuid::Uuid::parse_str(header["id"].as_str().unwrap_or_default())?;
            self.session_path = Some(writer.path().to_path_buf());
            agent.set_entry_sink(move |entry| writer.append(entry));
            agent.start_new_session(id);
        } else {
            agent.clear_entry_sink();
            agent.start_new_session(uuid::Uuid::now_v7());
            self.session_path = None;
        }
        if let Some(index) = self.current_model {
            let model = &self.catalog.entries()[index];
            agent.record_model_change(&model.provider, &model.model);
        }
        agent.record_thinking_level();
        self.context_usage = agent.context_usage();
        drop(agent);
        self.session_name = None;
        self.spending = Spending::default();
        self.clear_transcript();
        self.transcript.status("New session started");
        Ok(())
    }

    pub(crate) async fn set_session_name(&mut self, name: Option<String>) {
        self.session_name = self.agent.lock().await.record_session_name(name);
    }

    /// 用整个会话（包括别的分支）重新累计用量。
    pub(crate) async fn total_usage(&mut self) {
        let messages: Vec<_> = {
            let agent = self.agent.lock().await;
            let assistants = agent
                .entries()
                .iter()
                .filter_map(|entry| match &entry.payload {
                    EntryPayload::Message(Message::Assistant(message)) => Some(message.clone()),
                    _ => None,
                });
            assistants.collect()
        };
        self.spending = Spending::default();
        for message in &messages {
            self.add_usage(message);
        }
    }

    fn clear_transcript(&mut self) {
        self.transcript.clear();
        self.selection = None;
        self.transcript.push(Item::Header(self.header.clone()));
    }

    /// 换到一条分支：重建对话流和输入历史。
    pub(crate) fn show_entries(&mut self, entries: &[Entry]) {
        self.rebuild_transcript(entries);
        self.editor.forget_history();
        for entry in ahx_core::context_entries(entries) {
            if let EntryPayload::Message(
                Message::User(ahx_core::UserMessage { content })
                | Message::UserWithImages { content, .. },
            ) = &entry.payload
            {
                self.editor.remember(content);
            }
        }
    }

    /// 只重建对话流，例如压缩之后。
    pub(super) fn rebuild_transcript(&mut self, entries: &[Entry]) {
        let spending = self.spending;
        self.clear_transcript();
        self.streamed = false;

        let in_context: HashSet<&str> = ahx_core::context_entries(entries)
            .into_iter()
            .map(|entry| entry.id.as_str())
            .collect();
        let last_compaction = entries
            .iter()
            .rposition(|entry| matches!(entry.payload, EntryPayload::Compaction(_)));
        if let Some(index) = last_compaction
            && let EntryPayload::Compaction(compaction) = &entries[index].payload
        {
            self.transcript.push(Item::Compacted {
                tokens: compaction.tokens_before,
            });
        }
        for (index, entry) in entries.iter().enumerate() {
            match &entry.payload {
                EntryPayload::TurnStatus { .. } => self.show_turn_status(&entry.payload),
                _ if !in_context.contains(entry.id.as_str()) => {}
                EntryPayload::Compaction(compaction) if Some(index) == last_compaction => {
                    self.transcript.push(Item::Compaction {
                        summary: compaction.summary.clone(),
                        tokens: compaction.tokens_before,
                    });
                }
                EntryPayload::CompactionFailure { error_message, .. } => {
                    self.transcript.push(Item::error(error_message));
                }
                EntryPayload::Message(message) => {
                    self.show_message(message);
                    if let Message::Assistant(message) = message {
                        for call in message.tool_calls() {
                            self.show_tool_call(
                                call.id.clone(),
                                call.name.clone(),
                                call.arguments.clone(),
                                None,
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        // 用量按整个会话累计，重排这一条分支不影响它。
        self.spending = spending;
        self.transcript.fail_running_tools("No result recorded");
    }
}

/// 需要时加单引号，可以直接粘贴到 shell 里。
fn shell_word(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./~:@+".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::shell_word;

    #[test]
    fn quotes_words_only_when_needed() {
        assert_eq!(shell_word("--session"), "--session");
        assert_eq!(shell_word("~/a b"), "'~/a b'");
        assert_eq!(shell_word("it's"), r"'it'\''s'");
        assert_eq!(shell_word(""), "''");
    }
}
