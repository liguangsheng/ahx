//! 会话：新建、续接、命名、压缩，以及把会话记录还原成对话流。

use super::*;
use ahx_core::{Branch, Entry, EntryPayload};
use ahx_host::{LoadedSession, ReplyUsage, SessionSummary};
use anyhow::{Context, Result};
use std::path::Path;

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
        let path = self.log.path()?;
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
        let store = self.session_store.as_ref().context("会话存储不可用")?;
        let loaded = store.open(path)?;
        let saved = loaded.branch(&self.plugin_tools().await)?;
        let missing_model = self.restore_model(saved.model).await?;
        let stopped = self.enter_session(loaded, saved.entries).await;
        if let Some(name) = self.session_name_override.take() {
            self.set_session_name(Some(name)).await;
        }
        if let Some(warning) = missing_model {
            self.transcript.push(Item::warning(warning));
        }
        self.transcript.status(format!("Resumed session{stopped}"));
        Ok(())
    }

    /// 换到打开的会话，从 `branch` 的末尾接着往下。
    /// 返回接在操作结果后面的话，见 [`stopped_subagents`](Self::stopped_subagents)。
    pub(super) async fn enter_session(&mut self, loaded: LoadedSession, branch: Branch) -> String {
        let running = self.running_subagents();
        let agent = Arc::clone(&self.agent);
        let mut agent = agent.lock().await;
        let empty = branch.context.is_empty();
        agent.replace_session(loaded.id, branch);
        agent.set_log(loaded.log.clone());
        // 例如从第一条消息分叉：没有历史，开头的设置要重新记下。
        if empty {
            agent.begin_session();
            self.record_settings(&mut agent);
        }
        self.context_usage = agent.context_usage();
        self.thinking_level = agent.thinking_level();
        self.thinking_levels = agent.thinking_settings().supported_levels();
        drop(agent);
        self.total_usage(&loaded.replies());
        self.log = loaded.log;
        self.move_subagents();
        self.session_name = loaded.name;
        self.show_session().await;
        self.stopped_subagents(running)
    }

    /// 换成会话里用的模型：provider 和模型 ID。配置里没有它时返回提醒。
    pub(super) async fn restore_model(
        &mut self,
        model: Option<(String, String)>,
    ) -> Result<Option<String>> {
        let Some((provider, model_id)) = model else {
            return Ok(None);
        };
        let Some(index) = self.catalog.position(&provider, &model_id) else {
            return Ok(Some(format!(
                "会话使用的模型 {provider}/{model_id} 不在配置里，保留当前模型"
            )));
        };
        let switch = self.catalog.connect(index)?;
        let mut agent = self.agent.lock().await;
        agent.set_model(switch.model, switch.temperature, switch.max_tool_rounds);
        self.model = switch.name;
        self.current_model = Some(index);
        self.context_usage = agent.context_usage();
        self.thinking_level = agent.thinking_level();
        self.thinking_levels = agent.thinking_settings().supported_levels();
        Ok(None)
    }

    pub(super) async fn plugin_tools(&self) -> Vec<String> {
        self.agent.lock().await.tools().plugin_tools()
    }

    pub(crate) async fn new_session(&mut self) -> Result<()> {
        let store = self.session_store.as_ref().context("会话存储不可用")?;
        let running = self.running_subagents();
        let id = uuid::Uuid::now_v7();
        let (_, log) = store.create(id);
        let agent = Arc::clone(&self.agent);
        let mut agent = agent.lock().await;
        agent.set_log(log.clone());
        agent.start_new_session(id);
        self.record_settings(&mut agent);
        self.context_usage = agent.context_usage();
        drop(agent);
        self.log = log;
        self.move_subagents();
        self.session_name = None;
        self.spending = Spending::default();
        self.clear_transcript();
        let stopped = self.stopped_subagents(running);
        self.transcript
            .status(format!("New session started{stopped}"));
        Ok(())
    }

    /// 新会话开头记下现在的模型和思考档位。
    fn record_settings(&self, agent: &mut Agent) {
        if let Some(index) = self.current_model {
            let model = &self.catalog.entries()[index];
            agent.record_model_change(&model.provider, &model.model);
        }
        agent.record_thinking_level();
    }

    pub(crate) async fn set_session_name(&mut self, name: Option<String>) {
        self.session_name = self.agent.lock().await.record_session_name(name);
    }

    /// 重新累计用量；`replies` 是整个会话的，包括别的分支和已经压缩掉的。
    pub(crate) fn total_usage(&mut self, replies: &[ReplyUsage]) {
        self.spending = Spending::default();
        for reply in replies {
            self.add_usage(reply);
        }
    }

    fn clear_transcript(&mut self) {
        self.transcript.clear();
        self.selection = None;
        self.transcript.push(Item::Header(self.header.clone()));
    }

    /// 换过会话或分支之后，重建对话流和输入历史。
    pub(crate) async fn show_session(&mut self) {
        let agent = Arc::clone(&self.agent);
        self.show_entries(agent.lock().await.entries());
    }

    pub(crate) fn show_entries(&mut self, entries: &[Entry]) {
        self.rebuild_transcript(entries);
        self.editor.forget_history();
        for entry in entries {
            if let EntryPayload::Message(
                Message::User(ahx_core::UserMessage { content })
                | Message::UserWithImages { content, .. },
            ) = &entry.payload
            {
                self.editor.remember(content);
            }
        }
    }

    /// 只重建对话流，例如压缩之后。`entries` 是上下文用得到的条目。
    pub(super) fn rebuild_transcript(&mut self, entries: &[Entry]) {
        let spending = self.spending;
        self.clear_transcript();
        self.streamed = false;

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
