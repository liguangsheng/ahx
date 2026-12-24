//! 造子代理：设置、模型和提示词同主会话，文件工具和主会话共用一套，各自有自己的会话记录。

mod watch;

pub use watch::{Moment, Watch};

use crate::{
    LoadedSession, Online, SavedModel, SessionLog,
    config::Config,
    models::{self, Catalog, ConnectedModel},
    prompt::{self, Prompt},
    session::{self, ROUND_LIMIT, STOPPED, TRUNCATED, record_ending},
};
use ahx_agent::{from_user, notice, said_by_user};
use ahx_core::{
    Agent, AgentConfig, AgentEvent, Boundary, Branch, CustomMessage, EntryPayload, Message, Model,
    Plugin, PluginManifest, ReplyUsage, SessionId, ThinkingLevel, Tool, ToolRegistry, TurnResult,
    context_usage,
};
use ahx_crew::{Crew, Ending, Hired, Order, Progress, Recruiter, Report, Sent, Stopper, Tools};
use ahx_goal::Goal;
use ahx_memory::Memory;
use ahx_tools::{FileTools, Shell};
use anyhow::Context;
use serde_json::json;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use watch::Live;

/// 界面手上的一份：看名单、进去看过程、对它说话、停下，以及换会话和退出时收尾。
#[derive(Clone)]
pub struct Subagents {
    crew: Crew,
    office: Arc<Office>,
}

impl Subagents {
    /// `log` 是主会话的记录。
    pub(crate) fn new(crew: Crew, kit: Kit, log: SessionLog) -> Self {
        let office = Arc::new(Office {
            kit,
            log: Mutex::new(log),
            unsaved: Mutex::default(),
            lives: Mutex::default(),
        });
        let recruiter: Arc<dyn Recruiter> = Arc::<Office>::clone(&office);
        crew.set_recruiter(recruiter);
        Self { crew, office }
    }

    /// 主会话换到了 `log`，之后派出的写在它旁边。
    pub fn follow(&self, log: &SessionLog) {
        *self.office.log() = log.clone();
        self.office.unsaved().clear();
        self.office.lives().clear();
    }

    /// 正在跑和排队的，按派出的先后。
    pub fn list(&self) -> Vec<Progress> {
        self.crew.list()
    }

    /// 做完了、报告主会话还没读到的。
    pub fn reported(&self) -> Vec<Arc<Report>> {
        self.crew.reported()
    }

    /// 已经结束的一个最后怎么样了；要读一遍它的记录。
    pub fn past(&self, id: &str) -> Option<Report> {
        self.crew.past(id)
    }

    /// 进去看它的过程，在跑的和已经结束的都可以。丢掉返回的 `events` 就算出来了。
    pub fn watch(&self, id: &str) -> anyhow::Result<Watch> {
        self.office.watch(id)
    }

    /// 用户直接对它说。在跑的下一步之前读到；已经结束的接着往下做，做完再向主会话报告一次。
    pub async fn tell(&self, id: &str, text: &str) -> Result<(), String> {
        if let Sent::Resumed(ticket) = self.crew.send(id, from_user(text)).await? {
            ticket.deliver(notice);
        }
        Ok(())
    }

    /// 用户直接对它说了、它还没读到的话。
    pub fn waiting(&self, id: &str) -> Vec<String> {
        self.crew.waiting(id)
    }

    /// 取回它还没读到的话。
    pub fn take_back(&self, id: &str) -> Vec<String> {
        self.crew.take_back(id)
    }

    /// 用户要停下这一个；已经结束时返回 false。
    pub fn stop(&self, id: &str) -> bool {
        self.crew.stop(id, Stopper::User)
    }

    /// 还有几个在跑或排队，正在收尾的不算。
    pub fn running(&self) -> usize {
        let crew = self.crew.list();
        crew.iter().filter(|member| !member.stopping).count()
    }

    /// 要退出了：全部停下，并等它们收尾。
    pub async fn shutdown(&self) {
        self.crew.shutdown().await;
    }

    /// 上次取走之后，它们的回复各用了多少。
    pub fn take_replies(&self) -> Vec<ReplyUsage> {
        self.crew.take_replies()
    }
}

/// 造子代理要用的东西。
pub(crate) struct Kit {
    pub(crate) config: Arc<Config>,
    pub(crate) catalog: Arc<Catalog>,
    pub(crate) prompt: Prompt,
    pub(crate) workspace: PathBuf,
    /// 改文件的排队锁按实例算：各用各的，并行改同一个文件会丢改动。
    pub(crate) files: FileTools,
    pub(crate) shell: Shell,
    /// 主会话开着的工具里，子代理也能用的。
    pub(crate) tools: Vec<String>,
    /// 主会话的目标：子代理花的也算在里面。
    pub(crate) goal: Goal,
    /// 子代理也看得到记着什么。
    pub(crate) memory: Option<Memory>,
    pub(crate) web: Online,
}

struct Office {
    kit: Kit,
    /// 主会话的记录。
    log: Mutex<SessionLog>,
    /// 主会话不写文件时，子代理的记录留在这里。
    unsaved: Mutex<HashMap<String, SessionLog>>,
    /// 在跑的，和有人在看的。
    lives: Mutex<HashMap<String, Live>>,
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

    fn lives(&self) -> MutexGuard<'_, HashMap<String, Live>> {
        self.lives.lock().expect("office poisoned")
    }

    /// `id` 要开始跑了。以前就在看着它的人接着看。
    fn stage(&self, id: &str, live: Live) {
        let mut lives = self.lives();
        let before = lives.remove(id);
        lives.insert(id.to_owned(), live.begin(before));
    }

    fn watch(&self, id: &str) -> anyhow::Result<Watch> {
        let mut lives = self.lives();
        lives.retain(|_, live| live.wanted());
        if !lives.contains_key(id) {
            let (log, _) = self.open(id).context("Its transcript is missing")?;
            let past = LoadedSession::read(log)?;
            let last = past.last().map(str::to_owned);
            lives.insert(id.to_owned(), Live::new(past.log, last));
        }
        let live = lives.get_mut(id).expect("刚放进去");
        let (saved, events) = live.watch()?;
        drop(lives);

        let config = &self.kit.config;
        let (model, window) = match self.recorded(saved.model) {
            Some(index) => {
                let entry = &self.kit.catalog.entries()[index];
                (entry.name.clone(), entry.context_window)
            }
            None => (config.model_name.clone(), config.context_window),
        };
        let Branch {
            context,
            thinking_level,
            ..
        } = saved.entries;
        Ok(Watch {
            model,
            thinking_level: thinking_level.unwrap_or(config.thinking_level),
            context_usage: context_usage(&context, window),
            entries: context,
            events,
        })
    }

    /// 目录里的第 `index` 个模型；None 是命令行给的那个，目录里没有它。
    fn seat(&self, index: Option<usize>, thinking: Option<ThinkingLevel>) -> anyhow::Result<Seat> {
        let thinking = thinking.unwrap_or(self.kit.config.thinking_level);
        Ok(match index {
            Some(index) => {
                let switch = self.kit.catalog.connect(index)?;
                Seat {
                    model: switch.model,
                    temperature: switch.temperature,
                    max_tool_rounds: switch.max_tool_rounds,
                    thinking,
                }
            }
            None => Seat {
                model: models::connect(&self.kit.config)?,
                temperature: self.kit.config.temperature,
                max_tool_rounds: self.kit.config.max_tool_rounds,
                thinking,
            },
        })
    }

    /// 会话里记着的模型在目录里的位置。
    fn recorded(&self, model: Option<SavedModel>) -> Option<usize> {
        self.kit.catalog.locate(&model?)
    }

    fn named(&self, name: &str) -> anyhow::Result<usize> {
        self.kit.catalog.exact(name).with_context(|| {
            let known: Vec<_> = self
                .kit
                .catalog
                .choices()
                .into_iter()
                .map(|c| c.name)
                .collect();
            format!("Unknown model \"{name}\". Available: {}", known.join(", "))
        })
    }

    /// `names` 里主会话也开着的工具，加上记忆的索引，和压缩后重发任务的插件。
    fn registry(&self, names: &[String], log: &SessionLog) -> anyhow::Result<ToolRegistry> {
        let mut registry = ToolRegistry::new();
        registry.register_tools(self.kit.files.tools())?;
        registry.register_tools(self.kit.shell.tools())?;
        if let Some(memory) = &self.kit.memory {
            registry.register_plugin(memory.for_subagent())?;
        }
        registry.register_plugin(self.kit.web.plugin())?;
        registry.register_plugin(Briefing(log.clone()))?;
        registry.retain_ordered(names);
        Ok(registry)
    }

    fn agent_config(&self, seat: &Seat, system_prompt: String) -> AgentConfig {
        AgentConfig {
            system_prompt,
            append_system_prompt: None,
            working_dir: self.kit.workspace.clone(),
            max_tool_rounds: seat.max_tool_rounds,
            temperature: seat.temperature,
            thinking_level: seat.thinking,
            retry: self.kit.config.retry.clone(),
            compaction: self.kit.config.compaction,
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

        let mut names = self.kit.tools.clone();
        names.retain(|name| match &order.tools {
            Tools::All => true,
            Tools::Except(except) => !except.contains(name),
            Tools::Only(only) => only.contains(name),
        });
        if names.is_empty() {
            anyhow::bail!("No tools are left for a \"{}\" subagent", order.role);
        }

        let session_id = SessionId::now_v7();
        let cwd = self.kit.workspace.display().to_string();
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
        let (prompt, role) = (&self.kit.prompt, &order.instructions);
        let template = prompt::render_subagent(prompt, &registry, &self.kit.workspace, role);
        let config = self.agent_config(&seat, template.render(Some(&seat.model)));
        let mut agent = Agent::new(seat.model, registry, config);
        agent.set_log(log.clone());
        agent.start_new_session(session_id);
        match index {
            Some(index) => self.kit.catalog.entries()[index].record(&mut agent),
            None => {
                let config = &self.kit.config;
                agent.record_model_change(&config.provider, &config.model, None);
            }
        }
        agent.record_thinking_level();
        let live = Live::new(log.clone(), log.last());
        self.stage(id, live.announce(&order.task));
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
        names.retain(|name| self.kit.tools.contains(name));

        let registry = self.registry(&names, &loaded.log)?;
        let config = self.agent_config(&seat, String::new());
        let entries = saved.entries;
        let mut agent =
            Agent::restore_with_session(loaded.id, seat.model, registry, config, entries);
        let transcript = loaded.log.path().map(PathBuf::from);
        let last = loaded.last().map(str::to_owned);
        agent.set_log(loaded.log.clone());
        self.stage(id, Live::new(loaded.log, last));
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

    fn heard(&self, id: &str, event: &AgentEvent) {
        for reply in event.replies() {
            self.kit.goal.spend(&reply);
        }
        if let Some(live) = self.lives().get_mut(id) {
            live.heard(event);
        }
    }

    fn closed(
        &self,
        id: &str,
        agent: &mut Agent,
        result: &TurnResult,
        ending: &Ending,
        took: Duration,
    ) {
        let outcome = match ending {
            Ending::Stopped(Stopper::User) => Some(STOPPED),
            Ending::Truncated => Some(TRUNCATED),
            Ending::RoundLimit => Some(ROUND_LIMIT),
            _ => None,
        };
        let entry = match outcome {
            Some(outcome) => session::record(agent, outcome, result, took),
            None => record_ending(agent, result, took),
        };
        let mut lives = self.lives();
        if let Some(live) = lives.get_mut(id) {
            live.heard(&AgentEvent::EntryAppended { entry });
            live.end();
        }
        lives.retain(|_, live| live.wanted());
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
            text: past.text(),
            tools: past.tools,
            tokens: past.tokens,
            took: past.took,
            transcript,
            told: past.told,
        })
    }
}

/// 压缩之后把交代过的话补发一次：长任务里的规矩写进摘要时容易丢。里面是它自己的记录。
struct Briefing(SessionLog);

impl Briefing {
    fn text(&self) -> std::io::Result<String> {
        let mut told: Vec<String> = Vec::new();
        self.0.each(|entry| {
            let (what, said) = match &entry.payload {
                EntryPayload::Message(Message::User(user)) if told.is_empty() => {
                    ("Your task", user.content.as_str())
                }
                EntryPayload::Message(Message::User(user)) => {
                    ("A later message about it", user.content.as_str())
                }
                // 只带原话，不带当时要它先回答的说明，否则它会把旧问题再答一遍。
                EntryPayload::Message(Message::Custom(message)) => match said_by_user(message) {
                    Some(said) => ("What the user wrote to you directly", said),
                    None => return,
                },
                _ => return,
            };
            told.push(format!("{what}, word for word:\n\n{said}"));
        })?;
        Ok(told.join("\n\n"))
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
