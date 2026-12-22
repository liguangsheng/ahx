use super::*;
use ahx_core::{EntryPayload, Message};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashSet;

impl App {
    pub(crate) async fn start_compaction(&mut self, instructions: Option<String>) {
        if self.compacting {
            self.notify("Compaction already in progress");
            return;
        }
        if self.busy || self.turn_task.is_some() {
            self.cancel_turn().await;
        }
        let cancellation = CancellationToken::new();
        self.cancel_token = Some(cancellation.clone());
        self.busy = true;
        self.compacting = true;
        self.turn_started = Some(self.motion.now);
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

    pub(crate) fn push_compaction(&mut self, summary: &str, tokens_before: u64) {
        let index = self.push(LineKind::Compaction, "COMPACTION", summary.to_owned());
        self.lines[index].details =
            Some(serde_json::json!({"tokensBefore":tokens_before,"compaction":true}));
    }

    /// 插件消息；`display` 为 false 的只给模型看。
    pub(crate) fn push_custom(&mut self, custom: &ahx_host::CustomMessage) {
        if custom.display {
            self.push(
                LineKind::System,
                custom.custom_type.clone(),
                custom.content.clone(),
            );
        }
    }

    pub(crate) fn open_resume_picker(&mut self) {
        let startup = self.resume_on_start;
        self.resume_on_start = false;
        let Some(store) = &self.session_store else {
            self.notify("会话存储不可用");
            return;
        };
        let sessions = store.list_current();
        if sessions.is_empty() {
            if startup {
                self.should_quit = true;
            } else {
                self.notify("本目录没有已保存的会话");
            }
            return;
        }
        self.session_picker = Some(SessionPicker {
            sessions,
            filter: String::new(),
            selected: 0,
            startup,
        });
        self.completion = None;
        self.scroll.offset = None;
    }

    pub(crate) fn session_picker_filter(&mut self, input: &str) {
        let Some(picker) = &mut self.session_picker else {
            return;
        };
        picker.filter.push_str(input);
        picker.selected = 0;
    }

    pub(crate) fn session_picker_backspace(&mut self) {
        if let Some(picker) = &mut self.session_picker {
            picker.filter.pop();
            picker.selected = 0;
        }
    }

    pub(crate) async fn session_picker_key(&mut self, key: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode;
        match key.code {
            KeyCode::Esc => self.cancel_session_picker(),
            KeyCode::Up => self.session_picker_move(-1),
            KeyCode::Down => self.session_picker_move(1),
            KeyCode::Enter => self.select_session().await,
            KeyCode::Backspace => self.session_picker_backspace(),
            KeyCode::Char(character)
                if !key.modifiers.intersects(
                    crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT,
                ) =>
            {
                self.session_picker_filter(&character.to_string());
            }
            _ => {}
        }
    }

    pub(crate) fn session_picker_move(&mut self, delta: isize) {
        let Some(picker) = &mut self.session_picker else {
            return;
        };
        let len = picker.visible().len();
        if len > 0 {
            picker.selected =
                (picker.selected as isize + delta).clamp(0, len as isize - 1) as usize;
        }
    }

    pub(crate) fn cancel_session_picker(&mut self) {
        let startup = self
            .session_picker
            .take()
            .is_some_and(|picker| picker.startup);
        if startup {
            self.should_quit = true;
        }
    }

    pub(crate) async fn select_session(&mut self) {
        let Some(summary) = self.session_picker.as_ref().and_then(|picker| {
            picker
                .visible()
                .get(picker.selected)
                .map(|summary| (*summary).clone())
        }) else {
            return;
        };
        self.session_picker = None;
        if let Err(error) = self.resume_session(&summary.path).await {
            self.notify(format!("无法续接会话：{error:#}"));
        }
        self.start_next_initial_prompt();
    }

    pub(crate) async fn resume_session(&mut self, path: &std::path::Path) -> Result<()> {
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
        if let (Some(provider), Some(model_id)) = (&loaded.provider, &loaded.model_id) {
            if let Some(index) = self.catalog.position(provider, model_id) {
                let switch = self.catalog.connect(index)?;
                let mut agent = self.agent.lock().await;
                agent.set_model(switch.model, switch.temperature, switch.max_tool_rounds);
                self.current_model = Some(index);
                self.model = switch.name;
            } else {
                self.notify(format!(
                    "会话模型 {provider}/{model_id} 不在当前目录中，保留当前模型"
                ));
            }
        }
        self.agent.lock().await.clear_entry_sink();

        let session_id = loaded.id;
        let entries = loaded.entries;
        let active_entries;
        {
            let mut agent = self.agent.lock().await;
            agent.replace_session(session_id, entries);
            if let Some(writer) = writer {
                agent.set_entry_sink(move |entry| writer.append(entry));
            }
            self.context_usage = agent.context_usage();
            self.thinking_level = agent.thinking_level();
            active_entries = agent.active_entries();
        }
        self.session_path = self.session_enabled.then(|| path.to_path_buf());
        self.session_name = loaded.name;
        if let Some(name) = self.session_name_override.take() {
            self.set_session_name(Some(name)).await;
        }
        self.rebuild_session_lines(&active_entries);
        self.outcome = Outcome::Done;
        self.scroll.offset = None;
        self.notify("已续接会话");
        Ok(())
    }

    pub(crate) async fn new_session(&mut self) -> Result<()> {
        let Some(store) = self.session_store.clone() else {
            self.notify("会话存储不可用");
            return Ok(());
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
        self.lines.clear();
        self.tool_states.clear();
        self.scroll = Scroll::default();
        self.outcome = Outcome::Done;
        self.notify("已新建会话");
        Ok(())
    }

    pub(crate) async fn set_session_name(&mut self, name: Option<String>) {
        self.session_name = self.agent.lock().await.record_session_name(name);
    }

    pub(crate) async fn session_info(&self) -> String {
        let agent = self.agent.lock().await;
        let (used, window) = (
            agent.context_usage().used_tokens,
            agent.context_usage().context_window,
        );
        let name = self
            .session_name
            .as_ref()
            .map(|name| format!("Name: {name}\n"))
            .unwrap_or_default();
        let tokens = if agent.context_usage().unknown {
            format!("?/{window}")
        } else {
            format!("{used}/{window}")
        };
        format!(
            "Session Info\n\n{name}File: {}\nID: {}\nMessages: {}\nTokens: {tokens}",
            self.session_path
                .as_ref()
                .map_or_else(|| "In-memory".into(), |path| path.display().to_string()),
            agent.session_id(),
            agent.history().len()
        )
    }

    pub(crate) fn rebuild_session_lines(&mut self, entries: &[ahx_core::Entry]) {
        self.lines.clear();
        self.tool_states.clear();
        self.input_history.clear();
        self.reset_input_history_navigation();
        self.streaming_line = None;
        self.streaming_thinking_line = None;
        self.streaming_started = false;
        let context_entries = ahx_core::context_entries(entries);
        let context_ids: HashSet<_> = context_entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        let selected: Vec<_> = entries
            .iter()
            .filter(|entry| {
                context_ids.contains(entry.id.as_str())
                    || matches!(entry.payload, EntryPayload::TurnStatus { .. })
            })
            .collect();
        let initial_model_change = entries.iter().find_map(|entry| {
            matches!(entry.payload, EntryPayload::ModelChange { .. }).then_some(entry.id.as_str())
        });
        let initial_thinking_change = entries.iter().find_map(|entry| {
            matches!(entry.payload, EntryPayload::ThinkingLevelChange { .. })
                .then_some(entry.id.as_str())
        });
        let latest_compaction_id = entries.iter().rev().find_map(|entry| {
            matches!(entry.payload, EntryPayload::Compaction(_)).then_some(entry.id.as_str())
        });
        for entry in selected {
            match &entry.payload {
                EntryPayload::Compaction(compaction) => {
                    if Some(entry.id.as_str()) == latest_compaction_id {
                        self.push_compaction(&compaction.summary, compaction.tokens_before);
                    }
                }
                EntryPayload::ContextOmission { .. } => {}
                EntryPayload::CompactionFailure { error_message, .. } => {
                    self.push(LineKind::Error, "COMPACTION", error_message.clone());
                }
                EntryPayload::TurnStatus {
                    outcome,
                    ended_at,
                    duration_ms,
                    total_tokens,
                    rounds,
                } => {
                    self.push_turn_status_line(
                        outcome.clone(),
                        ended_at.clone(),
                        *duration_ms,
                        *total_tokens,
                        *rounds,
                    );
                }
                EntryPayload::Message(Message::CompactionSummary {
                    summary,
                    tokens_before,
                }) => {
                    self.push_compaction(summary, *tokens_before);
                }
                EntryPayload::Message(Message::System(_)) | EntryPayload::SessionInfo { .. } => {}
                EntryPayload::Message(Message::Custom(custom)) => self.push_custom(custom),
                EntryPayload::ModelChange { provider, model_id }
                    if Some(entry.id.as_str()) != initial_model_change =>
                {
                    self.push(LineKind::System, "MODEL", format!("{provider}/{model_id}"));
                }
                EntryPayload::ModelChange { .. } => {}
                EntryPayload::ThinkingLevelChange { level }
                    if Some(entry.id.as_str()) != initial_thinking_change =>
                {
                    self.push(LineKind::System, "THINKING", level.to_string());
                }
                EntryPayload::ThinkingLevelChange { .. } => {}
                EntryPayload::Message(Message::User(user)) => {
                    self.input_history.push(user.content.clone());
                    if self.input_history.len() > INPUT_HISTORY_LIMIT {
                        self.input_history.remove(0);
                    }
                    self.push(LineKind::User, "YOU", user.content.clone());
                }
                EntryPayload::Message(Message::UserWithImages { content, images }) => {
                    self.input_history.push(content.clone());
                    if self.input_history.len() > INPUT_HISTORY_LIMIT {
                        self.input_history.remove(0);
                    }
                    let labels = images
                        .iter()
                        .map(|image| format!("[image: {}]", image.mime_type))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let text = if content.is_empty() {
                        labels
                    } else {
                        format!("{content}\n{labels}")
                    };
                    self.push(LineKind::User, "YOU", text);
                }
                EntryPayload::Message(Message::Assistant(assistant)) => {
                    for block in &assistant.content {
                        match block {
                            ahx_core::ContentBlock::Thinking { thinking, .. }
                                if !thinking.is_empty() =>
                            {
                                self.apply_event(AgentEvent::ThinkingDelta(thinking.clone()));
                            }
                            ahx_core::ContentBlock::Text { text, .. } if !text.is_empty() => {
                                self.apply_event(AgentEvent::TextDelta(text.clone()));
                            }
                            _ => {}
                        }
                    }
                    self.apply_event(AgentEvent::MessageAdded {
                        message: Message::Assistant(assistant.clone()),
                    });
                    for call in assistant.tool_calls() {
                        let args =
                            serde_json::to_string_pretty(&call.arguments).unwrap_or_default();
                        let index = self.push(
                            LineKind::Tool,
                            tool_title(&call.name, &call.arguments),
                            args,
                        );
                        self.lines[index].tool_id = Some(call.id.clone());
                        self.lines[index].call_arguments = Some(call.arguments.clone());
                        self.tool_states.push(ToolState {
                            id: call.id.clone(),
                            status: ToolStatus::Running,
                            duration_ms: 0,
                            latest_progress: None,
                            read_start_line: (call.name == "read").then(|| {
                                call.arguments
                                    .get("offset")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as usize
                            }),
                            write_bytes: (call.name == "write").then(|| {
                                call.arguments
                                    .get("content")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .len()
                            }),
                        });
                    }
                }
                EntryPayload::Message(Message::ToolResult(result)) => {
                    if let Some(tool) = self
                        .tool_states
                        .iter_mut()
                        .rev()
                        .find(|tool| tool.id == result.tool_call_id)
                    {
                        tool.status = if result.is_error {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        };
                    }
                    if let Some(line) = self
                        .lines
                        .iter_mut()
                        .rev()
                        .find(|line| line.tool_id.as_ref() == Some(&result.tool_call_id))
                    {
                        line.text = result.content.clone();
                        line.details = result.details.clone();
                        line.rendered = None;
                    }
                }
                EntryPayload::Message(Message::ToolResultWithImages { result, images }) => {
                    let labels = images
                        .iter()
                        .map(|image| format!("[image: {}]", image.mime_type))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let text = if result.content.is_empty() {
                        labels
                    } else if labels.is_empty() {
                        result.content.clone()
                    } else {
                        format!("{}\n{labels}", result.content)
                    };
                    if let Some(tool) = self
                        .tool_states
                        .iter_mut()
                        .rev()
                        .find(|tool| tool.id == result.tool_call_id)
                    {
                        tool.status = if result.is_error {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        };
                    }
                    if let Some(line) = self
                        .lines
                        .iter_mut()
                        .rev()
                        .find(|line| line.tool_id.as_ref() == Some(&result.tool_call_id))
                    {
                        line.text = text;
                        line.details = result.details.clone();
                        line.rendered = None;
                    }
                }
                EntryPayload::Message(Message::BashExecution(bash)) => {
                    let index =
                        self.push(LineKind::Bash, bash.command.clone(), bash.output.clone());
                    self.lines[index].bash = Some(BashInfo {
                        exit_code: bash.exit_code,
                        cancelled: bash.cancelled,
                        truncated: bash.truncated,
                        failed: false,
                        duration_ms: 0,
                    });
                }
            }
        }
    }
}

impl SessionPicker {
    pub(crate) fn visible(&self) -> Vec<&SessionSummary> {
        let filter = self.filter.to_lowercase();
        self.sessions
            .iter()
            .filter(|session| {
                filter.is_empty()
                    || session
                        .name
                        .as_deref()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&filter)
                    || session.first_message.to_lowercase().contains(&filter)
                    || session.search_text.to_lowercase().contains(&filter)
                    || session.id.to_lowercase().contains(&filter)
            })
            .collect()
    }
}

fn tool_title(name: &str, arguments: &Value) -> String {
    let summary = ["path", "query", "pattern", "command", "url"]
        .iter()
        .find_map(|key| arguments.get(*key).and_then(Value::as_str));
    summary.map_or_else(|| name.into(), |value| format!("{name}  {value}"))
}
