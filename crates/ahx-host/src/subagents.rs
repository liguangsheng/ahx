//! 造子代理：设置、模型和提示词同主会话，文件工具和主会话共用一套，各自有自己的会话记录。

use crate::{
    LoadedSession, ReplyUsage, SessionLog,
    config::Config,
    models::{self, Catalog, ConnectedModel},
    prompt::{self, Prompt},
    session::{self, ROUND_LIMIT, STOPPED, TRUNCATED, record_ending},
};
use ahx_core::{
    Agent, AgentConfig, Boundary, CustomMessage, EntryPayload, Message, Model, Plugin,
    PluginManifest, SessionId, ThinkingLevel, Tool, ToolRegistry, TurnResult,
};
use ahx_crew::{Crew, Ending, Hired, Order, Recruiter, Report, Stopper, Tools};
use ahx_tools::{FileTools, Shell};
use anyhow::Context;
use serde_json::json;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

/// 界面手上的一份：停下、换会话和退出时收尾，以及取走用量。
#[derive(Clone)]
pub struct Subagents {
    crew: Crew,
    office: Arc<Office>,
}

impl Subagents {
    pub(crate) fn new(crew: Crew, office: Office) -> Self {
        let office = Arc::new(office);
        let recruiter: Arc<dyn Recruiter> = Arc::<Office>::clone(&office);
        crew.set_recruiter(recruiter);
        Self { crew, office }
    }

    /// 主会话换到了 `log`，之后派出的写在它旁边。
    pub fn follow(&self, log: &SessionLog) {
        *self.office.log() = log.clone();
        self.office.unsaved().clear();
    }

    /// 还有几个在跑或排队，正在收尾的不算。
    pub fn running(&self) -> usize {
        let crew = self.crew.list();
        crew.iter().filter(|member| !member.stopping).count()
    }

    /// 用户要全部停下。
    pub fn stop_all(&self) {
        self.crew.stop_all(Stopper::User);
    }

    /// 要退出了：全部停下，并等它们收尾。
    pub async fn shutdown(&self) {
        self.crew.shutdown().await;
    }

    /// 上次取走之后，它们的回复各用了多少。
    pub fn take_replies(&self) -> Vec<ReplyUsage> {
        let replies = self.crew.take_replies().into_iter();
        replies
            .map(|reply| ReplyUsage {
                provider: reply.provider,
                model: reply.model,
                usage: reply.usage,
            })
            .collect()
    }
}

/// 造子代理要用的东西。
pub(crate) struct Office {
    pub(crate) config: Arc<Config>,
    pub(crate) catalog: Arc<Catalog>,
    pub(crate) prompt: Prompt,
    pub(crate) workspace: PathBuf,
    /// 改文件的排队锁按实例算：各用各的，并行改同一个文件会丢改动。
    pub(crate) files: FileTools,
    pub(crate) shell: Shell,
    /// 主会话开着的工具里，子代理也能用的。
    pub(crate) tools: Vec<String>,
    /// 主会话的记录。
    pub(crate) log: Mutex<SessionLog>,
    /// 主会话不写文件时，子代理的记录留在这里。
    pub(crate) unsaved: Mutex<HashMap<String, SessionLog>>,
}

/// 选好并连上的模型，和它的运行参数。
struct Seat {
    model: ConnectedModel,
    temperature: Option<f32>,
    max_tool_rounds: Option<usize>,
    thinking: ThinkingLevel,
}

impl Office {
    fn log(&self) -> MutexGuard<'_, SessionLog> {
        self.log.lock().expect("office poisoned")
    }

    fn unsaved(&self) -> MutexGuard<'_, HashMap<String, SessionLog>> {
        self.unsaved.lock().expect("office poisoned")
    }

    /// 目录里的第 `index` 个模型；None 是命令行给的那个，目录里没有它。
    fn seat(&self, index: Option<usize>, thinking: Option<ThinkingLevel>) -> anyhow::Result<Seat> {
        let thinking = thinking.unwrap_or(self.config.thinking_level);
        Ok(match index {
            Some(index) => {
                let switch = self.catalog.connect(index)?;
                Seat {
                    model: switch.model,
                    temperature: switch.temperature,
                    max_tool_rounds: switch.max_tool_rounds,
                    thinking,
                }
            }
            None => Seat {
                model: models::connect(&self.config)?,
                temperature: self.config.temperature,
                max_tool_rounds: self.config.max_tool_rounds,
                thinking,
            },
        })
    }

    /// 会话里记着的模型在目录里的位置；`model` 是 provider 和模型 ID。
    fn recorded(&self, model: Option<(String, String)>) -> Option<usize> {
        let (provider, model) = model?;
        self.catalog.position(&provider, &model)
    }

    fn named(&self, name: &str) -> anyhow::Result<usize> {
        self.catalog.exact(name).with_context(|| {
            let known: Vec<_> = self.catalog.choices().into_iter().map(|c| c.name).collect();
            format!("Unknown model \"{name}\". Available: {}", known.join(", "))
        })
    }

    /// `names` 里主会话也开着的工具，加上压缩后重发任务的插件。
    fn registry(&self, names: &[String], log: &SessionLog) -> anyhow::Result<ToolRegistry> {
        let mut registry = ToolRegistry::new();
        registry.register_tools(self.files.tools())?;
        registry.register_tools(self.shell.tools())?;
        registry.register_plugin(Briefing(log.clone()))?;
        registry.retain_ordered(names);
        Ok(registry)
    }

    fn agent_config(&self, seat: &Seat, system_prompt: String) -> AgentConfig {
        AgentConfig {
            system_prompt,
            append_system_prompt: None,
            working_dir: self.workspace.clone(),
            max_tool_rounds: seat.max_tool_rounds,
            temperature: seat.temperature,
            thinking_level: seat.thinking,
            retry: self.config.retry.clone(),
            compaction: self.config.compaction,
        }
    }

    fn build(&self, id: &str, order: &Order) -> anyhow::Result<Hired> {
        let session = self.log().clone();
        // 没有另外指定时，模型和思考档位同派出它的那条回复。
        let current = session.settings()?;
        let parent = self.recorded(current.model);
        let index = match &order.model {
            Some(name) => Some(self.named(name)?),
            None => parent,
        };
        let seat = self.seat(index, order.thinking.or(current.thinking_level))?;
        // 有的模型会把可选的参数都填上，写的其实就是自己。
        let other = (index != parent).then(|| seat.model.name().to_owned());

        let mut names = self.tools.clone();
        names.retain(|name| match &order.tools {
            Tools::All => true,
            Tools::Except(except) => !except.contains(name),
            Tools::Only(only) => only.contains(name),
        });
        if names.is_empty() {
            anyhow::bail!("No tools are left for a \"{}\" subagent", order.role);
        }

        let session_id = SessionId::now_v7();
        let cwd = self.workspace.display().to_string();
        let mut header = crate::json::session_header(session_id, &cwd);
        if let Some(parent) = session.path() {
            header["parentSession"] = json!(parent.display().to_string());
        }
        header["agent"] = json!({
            "id": id, "role": order.role, "label": order.label, "model": other, "tools": names,
        });
        let log = session.subagent(id, &header);
        let transcript = log.path().map(PathBuf::from);
        if transcript.is_none() {
            self.unsaved().insert(id.to_owned(), log.clone());
        }

        let registry = self.registry(&names, &log)?;
        let (prompt, role) = (&self.prompt, &order.instructions);
        let template = prompt::render_subagent(prompt, &registry, &self.workspace, role);
        let config = self.agent_config(&seat, template.render(Some(&seat.model)));
        let identity = [seat.model.provider(), seat.model.model_id()];
        let [provider, model] = identity.map(|text| text.unwrap_or_default().to_owned());

        let mut agent = Agent::new(seat.model, registry, config);
        agent.set_log(log);
        agent.start_new_session(session_id);
        agent.record_model_change(&provider, &model);
        agent.record_thinking_level();
        Ok(Hired {
            agent,
            model: other,
            transcript,
        })
    }

    /// 接着它的记录往下：系统提示词、模型、思考档位和工具都同上次。
    fn rebuild(&self, id: &str) -> anyhow::Result<Hired> {
        let session = self.log().clone();
        let unsaved = self.unsaved().get(id).cloned();
        let loaded = match unsaved {
            Some(log) => LoadedSession::read(log)?,
            None => {
                let found = session.find_subagent(id);
                let found = found.context("Its transcript is missing")?;
                session.resume_subagent(id, &found)?
            }
        };
        let saved = loaded.branch(&[])?;
        let seat = self.seat(self.recorded(saved.model), saved.entries.thinking_level)?;
        let other = loaded.header["agent"]["model"].as_str().map(str::to_owned);
        let recorded = loaded.header["agent"]["tools"].as_array();
        let recorded = recorded.into_iter().flatten();
        let mut names: Vec<String> = recorded
            .filter_map(|name| Some(name.as_str()?.to_owned()))
            .collect();
        names.retain(|name| self.tools.contains(name));

        let registry = self.registry(&names, &loaded.log)?;
        let config = self.agent_config(&seat, String::new());
        let entries = saved.entries;
        let mut agent =
            Agent::restore_with_session(loaded.id, seat.model, registry, config, entries);
        let transcript = loaded.log.path().map(PathBuf::from);
        agent.set_log(loaded.log);
        Ok(Hired {
            agent,
            model: other,
            transcript,
        })
    }

    /// 以前派出的一个的记录，以及它在哪个文件。
    fn open(&self, id: &str) -> Option<(SessionLog, Option<PathBuf>)> {
        if let Some(log) = self.unsaved().get(id) {
            return Some((log.clone(), None));
        }
        let file = self.log().find_subagent(id)?;
        Some((SessionLog::read_subagent(&file)?, Some(file)))
    }
}

impl Recruiter for Office {
    fn hire(&self, id: &str, order: &Order) -> Result<Hired, String> {
        self.build(id, order).map_err(|error| format!("{error:#}"))
    }

    fn recall(&self, id: &str) -> Result<Hired, String> {
        self.rebuild(id).map_err(|error| format!("{error:#}"))
    }

    fn closed(&self, agent: &mut Agent, result: &TurnResult, ending: &Ending, took: Duration) {
        let outcome = match ending {
            Ending::Stopped(Stopper::User) => STOPPED,
            Ending::Truncated => TRUNCATED,
            Ending::RoundLimit => ROUND_LIMIT,
            _ => {
                record_ending(agent, result, took);
                return;
            }
        };
        session::record(agent, outcome, result, took);
    }

    fn past(&self, id: &str) -> Option<Report> {
        let (log, transcript) = self.open(id)?;
        let past = log.past().ok()?;
        let about = |key: &str| past.header["agent"][key].as_str().map(str::to_owned);
        Some(Report {
            id: id.to_owned(),
            role: about("role").unwrap_or_default(),
            label: about("label").unwrap_or_default(),
            model: about("model"),
            ending: past.ending(),
            text: past.text,
            tools: past.tools,
            tokens: past.tokens,
            took: past.took,
            transcript,
        })
    }
}

/// 压缩之后把交代过的话补发一次：长任务里的规矩写进摘要时容易丢。里面是它自己的记录。
struct Briefing(SessionLog);

impl Briefing {
    fn text(&self) -> std::io::Result<String> {
        let mut told = Vec::new();
        self.0.each(|entry| {
            if let EntryPayload::Message(Message::User(user)) = entry.payload {
                told.push(user.content);
            }
        })?;
        let mut told = told.into_iter();
        let task = told.next().unwrap_or_default();
        let mut text = format!("Your task, word for word:\n\n{task}");
        for later in told {
            text.push_str("\n\nA later message about it, word for word:\n\n");
            text.push_str(&later);
        }
        Ok(text)
    }
}

impl Plugin for Briefing {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "briefing".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Repeats the task after compaction".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }

    fn on_boundary(&self, boundary: &Boundary) -> Vec<CustomMessage> {
        let Boundary::Request { compacted, .. } = *boundary;
        let text = compacted.then(|| self.text().ok()).flatten();
        let message = |content| CustomMessage {
            custom_type: "briefing".into(),
            content,
            display: false,
            details: None,
        };
        text.map(message).into_iter().collect()
    }
}
