//! `agent` 工具：把一件事交给子代理做。它有自己的上下文，只把报告交回来，做法照 Claude Code。
//! `agent_send` 对派出过的一个说话，`agent_stop` 停下一个。
//!
//! 怎么造、怎么跑由 [`Crew`] 负责；这里管参数、角色、给模型的措辞，以及在对话流里显示的内容。

mod input;
mod record;
mod report;
mod role;
mod tool;
mod words;

pub use report::notice;
pub use role::Role;
pub use words::{from_user, said_by_user};

use ahx_core::{
    Boundary, CustomMessage, Entry, EntryPayload, History, Message, Plugin, PluginManifest, Tool,
};
use ahx_crew::Crew;
use ahx_view::ToolView;
use report::state;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tool::{AgentTool, SendTool, StopTool};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub const TOOL_NAME: &str = "agent";
const SEND_TOOL: &str = "agent_send";
const STOP_TOOL: &str = "agent_stop";

/// 这个插件的全部工具。
pub const TOOLS: [&str; 3] = [TOOL_NAME, SEND_TOOL, STOP_TOOL];

/// 选中 `agent` 时一起启用的工具。没有后台时用不着停下谁。
pub fn companions(background: bool) -> &'static [&'static str] {
    if background {
        &TOOLS[1..]
    } else {
        &TOOLS[1..2]
    }
}

/// 提醒模型还有哪些在跑的隐藏消息，`details.running` 列着它们。
const REMINDER: &str = "agent-running";

/// 这个插件的工具在对话流里怎么显示。
pub fn tool_view(name: &str) -> Option<ToolView> {
    match name {
        TOOL_NAME => Some(record::agent),
        SEND_TOOL => Some(record::send),
        STOP_TOOL => Some(record::stop),
        _ => None,
    }
}

/// 宿主启动时定下的。
#[derive(Default)]
pub struct Options {
    /// 报告可以晚点送达；打印和 JSON 模式没有人接收，只能等。
    pub background: bool,
    /// 角色文件里写的，和自带的同名时取代它。
    pub roles: Vec<Role>,
    /// 派活时可以另外指定的模型。
    pub models: Vec<ModelChoice>,
}

pub struct ModelChoice {
    pub name: String,
    pub reads_images: bool,
}

#[derive(Clone)]
pub struct AgentPlugin(Arc<Shared>);

struct Shared {
    crew: Crew,
    roles: Vec<Role>,
    models: Vec<ModelChoice>,
    background: bool,
    /// 换过分支或续接之后，这条分支上派到后台、却没见到报告的。
    unsettled: Mutex<Vec<Launched>>,
}

/// 派出去的一个。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Launched {
    id: String,
    role: String,
    label: String,
}

impl AgentPlugin {
    pub fn new(crew: Crew, options: Options) -> Self {
        Self(Arc::new(Shared {
            crew,
            roles: role::all(options.roles),
            models: options.models,
            background: options.background,
            unsettled: Mutex::default(),
        }))
    }
}

impl Plugin for AgentPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: TOOL_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Subagents with their own context".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![
            Box::new(AgentTool(Arc::clone(&self.0))),
            Box::new(SendTool(Arc::clone(&self.0))),
            Box::new(StopTool(Arc::clone(&self.0))),
        ]
    }

    fn load_branch(&self, history: History<'_>) {
        // 派出它的那次调用不在这条分支上的，没有人要它的报告了。
        let launched = history
            .iter()
            .filter_map(details)
            .filter_map(Launched::read);
        let ids = launched.map(|launched| launched.id).collect();
        let running = self.0.crew.keep(&ids);

        // 只看还在上下文里的：更早的报告早就送到了，还在跑的压缩后又提醒过。
        let mut unsettled: Vec<Launched> = Vec::new();
        for details in history.context.iter().filter_map(details) {
            let reminded = details["running"].as_array().into_iter().flatten();
            let mentioned = Launched::read(details);
            if let Some(mentioned) = &mentioned {
                unsettled.retain(|known| known.id != mentioned.id);
            }
            let launched = mentioned.filter(|_| details["state"] == state::BACKGROUND);
            for launched in reminded.filter_map(Launched::read).chain(launched) {
                if !unsettled.contains(&launched) {
                    unsettled.push(launched);
                }
            }
        }
        // 还在跑的，结束时自己会送来。
        unsettled.retain(|launched| !running.contains(&launched.id));
        *self.0.unsettled.lock().expect("agent state poisoned") = unsettled;
    }

    fn on_boundary(&self, boundary: &Boundary) -> Vec<CustomMessage> {
        let Boundary::Request { compacted, .. } = *boundary;
        let crew = &self.0.crew;
        let unsettled =
            std::mem::take(&mut *self.0.unsettled.lock().expect("agent state poisoned"));
        let mut messages: Vec<_> = unsettled
            .into_iter()
            .map(|launched| {
                let past = crew.past(&launched.id);
                report::notice(&past.unwrap_or_else(|| report::lost(launched)))
            })
            .collect();

        let mut running = crew.list();
        running.retain(|member| member.background);
        if compacted && !running.is_empty() {
            messages.push(report::still_running(&running));
        }
        messages
    }
}

impl Launched {
    fn read(details: &Value) -> Option<Self> {
        let text = |key: &str| details[key].as_str().map(str::to_owned);
        Some(Self {
            id: text("agent")?,
            role: text("role").unwrap_or_default(),
            label: text("label").unwrap_or_default(),
        })
    }
}

/// 派活和报告在会话里留下的 `details`：`agent` 系列工具的结果，和晚到的报告、提醒。
fn details(entry: &Entry) -> Option<&Value> {
    match &entry.payload {
        EntryPayload::Message(Message::ToolResult(result)) => {
            let ours = TOOLS.contains(&result.tool_name.as_str());
            result.details.as_ref().filter(|_| ours)
        }
        EntryPayload::Message(Message::Custom(message)) => {
            let ours = [TOOL_NAME, REMINDER].contains(&message.custom_type.as_str());
            message.details.as_ref().filter(|_| ours)
        }
        _ => None,
    }
}
