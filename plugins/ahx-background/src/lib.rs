//! `bash_background` 工具：长命令放到后台跑，结束时把退出码和输出的末尾送进对话。
//! `bash_stop` 停下一条。
//!
//! 进程由 [`Jobs`] 管；这里管参数、给模型的措辞，以及在对话流里显示的内容。

mod record;
mod report;
mod tool;

pub use report::WORDING;

use ahx_core::{
    Boundary, CustomMessage, Entry, EntryPayload, History, Message, Plugin, PluginManifest, Tool,
};
use ahx_tools::{Shell, jobs::Jobs};
use ahx_view::ToolView;
use report::state;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tool::{StartTool, StopTool};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub const TOOL_NAME: &str = "bash_background";
const STOP_TOOL: &str = "bash_stop";

/// 这个插件的全部工具；后面几个只在启动过之后有用，选了第一个就带上。
pub const TOOLS: [&str; 2] = [TOOL_NAME, STOP_TOOL];

/// 提醒模型还有哪些在跑的隐藏消息，`details.running` 列着它们。
const REMINDER: &str = "bash-running";

/// 这个插件的工具在对话流里怎么显示。
pub fn tool_view(name: &str) -> Option<ToolView> {
    match name {
        TOOL_NAME => Some(record::command),
        STOP_TOOL => Some(record::stop),
        _ => None,
    }
}

#[derive(Clone)]
pub struct BackgroundPlugin(Arc<Shared>);

struct Shared {
    jobs: Jobs,
    shell: Shell,
    /// 换过分支或续接之后，这条分支上启动过、却没见到结果的。
    unsettled: Mutex<Vec<Launched>>,
}

/// 启动过的一条命令。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Launched {
    id: String,
    label: String,
    /// 输出写在哪个文件。
    file: Option<String>,
}

impl BackgroundPlugin {
    pub fn new(jobs: Jobs, shell: Shell) -> Self {
        Self(Arc::new(Shared {
            jobs,
            shell,
            unsettled: Mutex::default(),
        }))
    }
}

impl Plugin for BackgroundPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "background".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Long commands in the background".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![
            Box::new(StartTool(Arc::clone(&self.0))),
            Box::new(StopTool(Arc::clone(&self.0))),
        ]
    }

    fn load_branch(&self, history: History<'_>) {
        // 启动它的那次调用不在这条分支上的，没有人要它的结果了。`bash` 转过来的，
        // 那次调用压缩之后就看不到了，从提醒里认。
        let known = history.iter().filter_map(details).flat_map(|details| {
            let reminded = running(details);
            Launched::read(details).into_iter().chain(reminded)
        });
        let ids = known.map(|launched| launched.id).collect();
        let still = self.0.jobs.keep(&ids);

        // 只看还在上下文里的：更早的结果早就送到了，还在跑的压缩后又提醒过。
        let mut unsettled: Vec<Launched> = Vec::new();
        for details in history.context.iter().filter_map(details) {
            let mentioned = Launched::read(details);
            if let Some(mentioned) = &mentioned {
                unsettled.retain(|known| known.id != mentioned.id);
            }
            let launched = mentioned.filter(|_| details["state"] == state::BACKGROUND);
            for launched in running(details).chain(launched) {
                if !unsettled.contains(&launched) {
                    unsettled.push(launched);
                }
            }
        }
        // 还在跑的，结束时自己会送来。
        unsettled.retain(|launched| !still.contains(&launched.id));
        *self.0.unsettled.lock().expect("jobs poisoned") = unsettled;
    }

    fn on_boundary(&self, boundary: &Boundary) -> Vec<CustomMessage> {
        let Boundary::Request { compacted, .. } = *boundary;
        let jobs = &self.0.jobs;
        let unsettled = std::mem::take(&mut *self.0.unsettled.lock().expect("jobs poisoned"));
        let mut messages: Vec<_> = unsettled
            .into_iter()
            .map(|launched| match jobs.past(&launched.id) {
                Some(past) => report::notice(&past),
                None => report::lost(&launched),
            })
            .collect();

        let mut running = jobs.list();
        running.retain(|job| !job.stopping);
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
            id: text("job")?,
            label: text("label").unwrap_or_default(),
            file: text("file"),
        })
    }
}

/// 提醒里列着的那些。
fn running(details: &Value) -> impl Iterator<Item = Launched> {
    let running = details["running"].as_array().into_iter().flatten();
    running.filter_map(Launched::read)
}

/// 启动和结束在会话里留下的 `details`：工具的结果，`bash` 转到后台时的结果，和通知、提醒。
fn details(entry: &Entry) -> Option<&Value> {
    match &entry.payload {
        EntryPayload::Message(Message::ToolResult(result)) => {
            let ours = [TOOL_NAME, STOP_TOOL, "bash"].contains(&result.tool_name.as_str());
            result.details.as_ref().filter(|_| ours)
        }
        EntryPayload::Message(Message::Custom(message)) => {
            let ours = [TOOL_NAME, REMINDER].contains(&message.custom_type.as_str());
            message.details.as_ref().filter(|_| ours)
        }
        _ => None,
    }
}
