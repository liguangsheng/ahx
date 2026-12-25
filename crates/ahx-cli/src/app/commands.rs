//! `/命令`。

use super::{tree::TreeMode, *};
use crate::transcript::Fact;
use ahx_core::{Entry, EntryPayload};

pub(super) struct Command {
    pub(super) name: &'static str,
    /// 参数写法，没有参数的为空。
    pub(super) argument: &'static str,
    pub(super) detail: &'static str,
    pub(super) needs: Needs,
}

/// 什么时候能执行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Needs {
    /// 随时，进到子代理里也行。
    Nothing,
    /// 是对主会话做的，在子代理里不行。
    Main,
    /// 还要用到主会话的 Agent，请求进行中也不行。
    IdleMain,
}

const fn command(
    name: &'static str,
    argument: &'static str,
    detail: &'static str,
    needs: Needs,
) -> Command {
    Command {
        name,
        argument,
        detail,
        needs,
    }
}

/// 顺序即空查询时的菜单顺序。
pub(super) const COMMANDS: [Command; 19] = [
    command("model", "<provider/model>", "Select model", Needs::IdleMain),
    command(
        "tree",
        "",
        "Navigate session tree (switch branches)",
        Needs::IdleMain,
    ),
    command("thinking", "<level>", "Set thinking level", Needs::Main),
    command(
        "copy",
        "",
        "Copy last agent message to clipboard",
        Needs::Nothing,
    ),
    command("name", "<name>", "Set session display name", Needs::Main),
    command(
        "rename",
        "[name]",
        "Rename this session from its last few turns",
        Needs::Main,
    ),
    command(
        "session",
        "",
        "Show session info and stats",
        Needs::IdleMain,
    ),
    command("hotkeys", "", "Show all keyboard shortcuts", Needs::Nothing),
    command(
        "fork",
        "",
        "Create a new fork from a previous user message",
        Needs::IdleMain,
    ),
    command("new", "", "Start a new session", Needs::IdleMain),
    command(
        "compact",
        "[instructions]",
        "Manually compact the session context",
        Needs::Main,
    ),
    command("resume", "", "Resume another session", Needs::IdleMain),
    command(
        "goal",
        "<condition>",
        "Keep working until a condition holds; /goal clear removes it",
        Needs::Main,
    ),
    command("strict", "", "把 AGENTS.strict.md 放进对话", Needs::Main),
    command(
        "stop",
        "",
        "Stop everything in the background; inside a subagent or command, stop just it",
        Needs::Nothing,
    ),
    command(
        "memory",
        "[list|search <词>|read]",
        "查看这个项目的持久记忆",
        Needs::Main,
    ),
    command("plugins", "", "查看已加载的插件", Needs::Nothing),
    command("motion", "", "开关动画", Needs::Nothing),
    command("quit", "", "Quit ahx", Needs::Nothing),
];

const HOTKEYS: &str = include_str!("hotkeys.md");

impl App {
    /// 发送输入框里的内容：命令、`!` 命令或者消息。忙时消息排队，插进当前这一轮。
    pub(super) async fn submit_input(&mut self) {
        let text = self.here_mut().editor.take();
        self.completion = None;
        if text.is_empty() {
            return;
        }
        self.here_mut().editor.remember(&text);
        self.back_unless_stop(&text);
        self.here_mut().transcript.follow();
        // `!!` 的输出不进上下文；只有感叹号时按普通消息处理。
        for (prefix, excluded) in [("!!", true), ("!", false)] {
            if let Some(rest) = text.strip_prefix(prefix) {
                let script = rest.trim();
                if !script.is_empty() && self.visit.is_some() {
                    self.main_only("! 命令");
                    return;
                }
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
        if self.visit.is_some() {
            self.tell(text);
        } else if self.main.busy {
            self.main.queued_messages = self.agent_queue.steer(text);
        } else {
            self.start_turn(text, Vec::new());
        }
    }

    /// 返回是否是命令；不认识的 `/xxx` 当作普通消息。
    pub(super) async fn run_command(&mut self, text: &str) -> bool {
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
        if command.needs != Needs::Nothing && self.visit.is_some() {
            self.main_only(&format!("/{name}"));
            return true;
        }
        if command.needs == Needs::IdleMain && self.main.busy {
            let text = format!("请求进行中，结束后再执行 /{name}");
            self.main.transcript.status(text);
            return true;
        }
        match name {
            "model" => self.model_command(argument).await,
            "tree" => self.open_tree(TreeMode::Navigate).await,
            "fork" => self.open_tree(TreeMode::Fork).await,
            "thinking" => self.thinking_command(argument),
            "copy" => self.copy_last_reply(false).await,
            "name" => self.name_command(argument).await,
            "rename" => self.rename_command(argument).await,
            "session" => self.session_command().await,
            "hotkeys" => self.show_hotkeys(),
            "new" => {
                if let Err(error) = self.new_session().await {
                    self.here_mut()
                        .transcript
                        .push(Item::error(format!("无法新建会话：{error:#}")));
                }
            }
            "compact" => {
                let instructions = (!argument.is_empty()).then(|| argument.to_owned());
                self.start_compaction(instructions).await;
            }
            "resume" => self.open_resume_picker(),
            "goal" => self.goal_command(goals::Command::parse(argument)).await,
            "strict" => self.strict_command().await,
            "stop" => self.stop_command().await,
            "memory" => self.memory_command(argument),
            "plugins" => {
                let text = if self.plugins.is_empty() {
                    "没有加载插件".into()
                } else {
                    self.plugins.join("\n")
                };
                self.here_mut().transcript.push(Item::Facts(vec![
                    Fact::Heading("Plugins".into()),
                    Fact::Text(text),
                ]));
            }
            "motion" => {
                self.motion.reduced = !self.motion.reduced;
                let text = if self.motion.reduced {
                    "动画已关闭"
                } else {
                    "动画已开启"
                };
                self.here_mut().transcript.status(text);
            }
            "quit" => self.should_quit = true,
            _ => return false,
        }
        true
    }

    /// 在子代理里做了只对主会话有用的事。
    fn main_only(&mut self, what: &str) {
        let text = format!("主会话里才能用 {what}");
        self.here_mut().transcript.status(text);
    }

    pub(super) fn show_hotkeys(&mut self) {
        self.here_mut().transcript.push(Item::Document(HOTKEYS));
        self.here_mut().transcript.follow();
    }

    pub(super) async fn name_command(&mut self, name: &str) {
        if name.is_empty() {
            match &self.session_name {
                Some(name) => {
                    let text = format!("Session name: {name}");
                    self.main.transcript.status(text);
                }
                None => self
                    .main
                    .transcript
                    .push(Item::warning("Usage: /name <name>")),
            }
            return;
        }
        self.set_session_name(name.to_owned()).await;
        self.announce_name();
    }

    pub(super) async fn copy(&mut self, text: &str) {
        match crate::clipboard::copy(text).await {
            Ok(()) => self.show_flash("Copied!"),
            Err(error) => self.show_flash(error),
        }
    }

    /// 复制最后一条回复。`quiet` 时只在右上角闪一下。
    pub(super) async fn copy_last_reply(&mut self, quiet: bool) {
        let last = self
            .here()
            .transcript
            .items()
            .rev()
            .find_map(|item| match item {
                Item::Reply(text) => Some(text.trim().to_owned()),
                _ => None,
            });
        let Some(text) = last else {
            self.here_mut()
                .transcript
                .push(Item::error("No agent messages to copy yet."));
            return;
        };
        if quiet {
            self.copy(&text).await;
            return;
        }
        match crate::clipboard::copy(&text).await {
            Ok(()) => self
                .here_mut()
                .transcript
                .status("Copied last agent message to clipboard"),
            Err(error) => self.here_mut().transcript.push(Item::error(error)),
        }
    }

    async fn session_command(&mut self) {
        let mut counts = Counts::default();
        if let Err(error) = self.log.each(|entry| counts.add(&entry)) {
            self.unreadable(&error.into());
            return;
        }
        let id = self.agent.lock().await.session_id();
        let number = crate::transcript::grouped;
        let pair = |label: &str, value: String| Fact::Pair(label.into(), value, String::new());
        let mut facts = vec![Fact::Heading("Session Info".into()), Fact::Gap];
        if let Some(name) = &self.session_name {
            facts.push(pair("Name:", name.clone()));
        }
        let file = self
            .log
            .path()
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
        self.main.transcript.push(Item::Facts(facts));
    }
}

/// 整个会话的消息，包括别的分支和已经压缩掉的。
#[derive(Default)]
struct Counts {
    total: usize,
    user: usize,
    assistant: usize,
    calls: usize,
    results: usize,
}

impl Counts {
    fn add(&mut self, entry: &Entry) {
        let EntryPayload::Message(message) = &entry.payload else {
            return;
        };
        self.total += 1;
        match message {
            Message::User(_) | Message::UserWithImages { .. } => self.user += 1,
            Message::Assistant(message) => {
                self.assistant += 1;
                self.calls += message.tool_calls().count();
            }
            Message::ToolResult(_) | Message::ToolResultWithImages { .. } => self.results += 1,
            _ => {}
        }
    }
}
