//! `/命令`。

use super::{tree::TreeMode, *};
use crate::transcript::Fact;
use ahx_core::{Entry, EntryPayload};

pub(super) struct Command {
    pub(super) name: &'static str,
    /// 参数写法，没有参数的为空。
    pub(super) argument: &'static str,
    pub(super) detail: &'static str,
    /// 要用到 Agent，请求进行中不能执行。
    idle_only: bool,
}

const fn command(
    name: &'static str,
    argument: &'static str,
    detail: &'static str,
    idle_only: bool,
) -> Command {
    Command {
        name,
        argument,
        detail,
        idle_only,
    }
}

/// 顺序即空查询时的菜单顺序。
pub(super) const COMMANDS: [Command; 14] = [
    command("model", "<provider/model>", "Select model", true),
    command("tree", "", "Navigate session tree (switch branches)", true),
    command("thinking", "<level>", "Set thinking level", false),
    command("copy", "", "Copy last agent message to clipboard", false),
    command("name", "<name>", "Set session display name", true),
    command("session", "", "Show session info and stats", true),
    command("hotkeys", "", "Show all keyboard shortcuts", false),
    command(
        "fork",
        "",
        "Create a new fork from a previous user message",
        true,
    ),
    command("new", "", "Start a new session", true),
    command(
        "compact",
        "[instructions]",
        "Manually compact the session context",
        false,
    ),
    command("resume", "", "Resume another session", true),
    command("plugins", "", "查看已加载的插件", false),
    command("motion", "", "开关动画", false),
    command("quit", "", "Quit ahx", false),
];

const HOTKEYS: &str = include_str!("hotkeys.md");

impl App {
    /// 发送输入框里的内容：命令、`!` 命令或者消息。忙时消息排队，插进当前这一轮。
    pub(super) async fn submit_input(&mut self) {
        let text = self.editor.take();
        self.completion = None;
        if text.is_empty() {
            return;
        }
        self.editor.remember(&text);
        self.transcript.scroll_to_end();
        // `!!` 的输出不进上下文；只有感叹号时按普通消息处理。
        for (prefix, excluded) in [("!!", true), ("!", false)] {
            if let Some(rest) = text.strip_prefix(prefix) {
                let script = rest.trim();
                if !script.is_empty() {
                    self.execute_shell(script.to_owned(), excluded);
                    return;
                }
                break;
            }
        }
        if self.run_command(&text).await {
            return;
        }
        if self.busy {
            self.queued_messages = self.agent_queue.steer(text);
        } else {
            self.start_turn(text, Vec::new());
        }
    }

    /// 返回是否是命令；不认识的 `/xxx` 当作普通消息。
    async fn run_command(&mut self, text: &str) -> bool {
        let Some(rest) = text.strip_prefix('/') else {
            return false;
        };
        let (name, argument) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let argument = argument.trim();
        let name = match name {
            "exit" => "quit",
            "help" => "hotkeys",
            name => name,
        };
        let Some(command) = COMMANDS.iter().find(|command| command.name == name) else {
            return false;
        };
        if command.idle_only && self.busy {
            self.transcript
                .status(format!("请求进行中，结束后再执行 /{name}"));
            return true;
        }
        match name {
            "model" => self.model_command(argument).await,
            "tree" => self.open_tree(TreeMode::Navigate).await,
            "fork" => self.open_tree(TreeMode::Fork).await,
            "thinking" => self.thinking_command(argument),
            "copy" => self.copy_last_reply(false).await,
            "name" => self.name_command(argument).await,
            "session" => self.session_command().await,
            "hotkeys" => self.show_hotkeys(),
            "new" => {
                if let Err(error) = self.new_session().await {
                    self.transcript
                        .push(Item::error(format!("无法新建会话：{error:#}")));
                }
            }
            "compact" => {
                let instructions = (!argument.is_empty()).then(|| argument.to_owned());
                self.start_compaction(instructions).await;
            }
            "resume" => self.open_resume_picker(),
            "plugins" => {
                let text = if self.plugins.is_empty() {
                    "没有加载插件".into()
                } else {
                    self.plugins.join("\n")
                };
                self.transcript.push(Item::Facts(vec![
                    Fact::Heading("Plugins".into()),
                    Fact::Text(text),
                ]));
            }
            "motion" => {
                self.motion.reduced = !self.motion.reduced;
                self.transcript.status(if self.motion.reduced {
                    "动画已关闭"
                } else {
                    "动画已开启"
                });
            }
            "quit" => self.should_quit = true,
            _ => return false,
        }
        true
    }

    pub(super) fn show_hotkeys(&mut self) {
        self.transcript.push(Item::Reply(HOTKEYS.into()));
        self.transcript.scroll_to_end();
    }

    async fn name_command(&mut self, name: &str) {
        if name.is_empty() {
            match &self.session_name {
                Some(name) => {
                    let text = format!("Session name: {name}");
                    self.transcript.status(text);
                }
                None => self.transcript.push(Item::warning("Usage: /name <name>")),
            }
            return;
        }
        self.set_session_name(Some(name.to_owned())).await;
        let name = self.session_name.as_deref().unwrap_or(name);
        let text = format!("Session name set: {name}");
        self.transcript.status(text);
    }

    pub(super) async fn copy(&mut self, text: &str) {
        match crate::clipboard::copy(text).await {
            Ok(()) => self.show_flash("Copied!"),
            Err(error) => self.show_flash(error),
        }
    }

    /// 复制最后一条回复。`quiet` 时只在右上角闪一下。
    pub(super) async fn copy_last_reply(&mut self, quiet: bool) {
        let last = self.transcript.items().rev().find_map(|item| match item {
            Item::Reply(text) if text != HOTKEYS => Some(text.trim().to_owned()),
            _ => None,
        });
        let Some(text) = last else {
            self.transcript
                .push(Item::error("No agent messages to copy yet."));
            return;
        };
        if quiet {
            self.copy(&text).await;
            return;
        }
        match crate::clipboard::copy(&text).await {
            Ok(()) => self
                .transcript
                .status("Copied last agent message to clipboard"),
            Err(error) => self.transcript.push(Item::error(error)),
        }
    }

    async fn session_command(&mut self) {
        let (id, counts) = {
            let agent = self.agent.lock().await;
            (agent.session_id(), Counts::of(agent.entries()))
        };
        let number = crate::transcript::grouped;
        let pair = |label: &str, value: String| Fact::Pair(label.into(), value, String::new());
        let mut facts = vec![Fact::Heading("Session Info".into()), Fact::Gap];
        if let Some(name) = &self.session_name {
            facts.push(pair("Name:", name.clone()));
        }
        let file = self
            .session_path
            .as_ref()
            .map_or_else(|| "In-memory".into(), |path| path.display().to_string());
        facts.extend([
            pair("File:", file),
            pair("ID:", id.to_string()),
            Fact::Gap,
            Fact::Heading("Messages".into()),
            pair("Total:", counts.total.to_string()),
            pair("User:", counts.user.to_string()),
            pair("Assistant:", counts.assistant.to_string()),
            pair(
                "Tools:",
                format!("{} calls, {} results", counts.calls, counts.results),
            ),
            Fact::Gap,
            Fact::Heading("Tokens".into()),
        ]);
        let Spending {
            input,
            output,
            cache_read,
            cache_write,
            cost,
        } = self.spending;
        let prompt = input + cache_read + cache_write;
        facts.push(pair("Input:", number(prompt)));
        if cache_read + cache_write > 0 {
            #[allow(clippy::cast_precision_loss)]
            let rate = cache_read as f64 / prompt as f64 * 100.0;
            facts.push(Fact::Pair(
                "  Cached:".into(),
                number(cache_read),
                format!(" ({rate:.1}%)"),
            ));
            facts.push(pair("  Uncached:", number(input + cache_write)));
        }
        facts.push(pair("Output:", number(output)));
        facts.push(pair("Total:", number(prompt + output)));
        if cost > 0.0 {
            facts.extend([
                Fact::Gap,
                Fact::Heading("Cost".into()),
                pair("Total:", format!("${cost:.3}")),
            ]);
        }
        self.transcript.push(Item::Facts(facts));
    }
}

#[derive(Default)]
struct Counts {
    total: usize,
    user: usize,
    assistant: usize,
    calls: usize,
    results: usize,
}

impl Counts {
    /// 整个会话的消息，包括别的分支和已经压缩掉的。
    fn of(entries: &[Entry]) -> Self {
        let mut counts = Self::default();
        for entry in entries {
            let EntryPayload::Message(message) = &entry.payload else {
                continue;
            };
            counts.total += 1;
            match message {
                Message::User(_) | Message::UserWithImages { .. } => counts.user += 1,
                Message::Assistant(message) => {
                    counts.assistant += 1;
                    counts.calls += message.tool_calls().count();
                }
                Message::ToolResult(_) | Message::ToolResultWithImages { .. } => {
                    counts.results += 1;
                }
                _ => {}
            }
        }
        counts
    }
}
