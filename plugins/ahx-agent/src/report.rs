//! 子代理的情况写成给模型看的文字，和给界面看的 `details`。

use crate::{Launched, REMINDER, TOOL_NAME};
use ahx_core::{CustomMessage, ToolError, ToolOutput};
use ahx_crew::{Ending, Progress, Report, Stopper};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

/// 报告最多这么长，更长的让模型去看完整记录。
const MAX_REPORT: usize = 50 * 1024;

/// 用户直接对它说的话，每句在报告开头最多引用这么长。
const MAX_TOLD: usize = 2 * 1024;

/// `details.state`：界面据此决定怎么写，续接时据此知道哪些报告还没送到。
pub(crate) mod state {
    pub(crate) const QUEUED: &str = "queued";
    pub(crate) const RUNNING: &str = "running";
    /// 已经派出，报告以后作为通知送达。
    pub(crate) const BACKGROUND: &str = "background";
    pub(crate) const FINISHED: &str = "finished";
    pub(crate) const PARTIAL: &str = "partial";
    pub(crate) const FAILED: &str = "failed";
    pub(crate) const STOPPED: &str = "stopped";
}

/// 放到后台之后要做什么。说明里也写了，但离得远：有的模型会自己重做一遍，嫌慢把它停掉，
/// 或者用 `sleep` 干等。
const LATER: &str = "Its report will arrive as a message when it finishes. Until then do not do its work yourself, and do not check on it, hurry it or stop it for being slow. Never sleep or poll to wait for it: when nothing else is left to do, end your turn, even if your plan is unfinished. You will be called again when the report is in.";

/// 等的时候到目前为止的情况，只给界面看。
pub(crate) fn ongoing(progress: &Progress) -> ToolOutput {
    let state = match progress.started {
        Some(_) => state::RUNNING,
        None => state::QUEUED,
    };
    output(String::new(), details_of(progress, state))
}

/// 派到后台之后马上返回的话。
pub(crate) fn started(progress: &Progress) -> ToolOutput {
    let text = format!(
        "Started subagent {} in the background. {LATER}",
        progress.id
    );
    output(text, details_of(progress, state::BACKGROUND))
}

/// 对已经结束的一个说了话，它在后台接着做。
pub(crate) fn resumed(progress: &Progress) -> ToolOutput {
    let text = format!(
        "Subagent {} is continuing in the background. {LATER}",
        progress.id
    );
    output(text, details_of(progress, state::BACKGROUND))
}

/// 对正在跑的一个说了话。
pub(crate) fn heard(progress: &Progress) -> ToolOutput {
    let text = format!(
        "Subagent {} is still running and will read the message before its next step.",
        progress.id
    );
    // 有人在等它的，报告归等的那次调用，不会另外送来。
    let state = if progress.background {
        state::BACKGROUND
    } else {
        state::RUNNING
    };
    output(text, details_of(progress, state))
}

/// 等到一半用户插了话。
pub(crate) fn moved(progress: &Progress) -> ToolOutput {
    let text = format!(
        "Subagent {} is still running. It was moved to the background because the user sent a message; answer the user first. Its report will arrive as a message when it finishes.",
        progress.id
    );
    output(text, details_of(progress, state::BACKGROUND))
}

/// 等到了报告。没做成的按出错交给模型。
pub(crate) fn handed_back(report: &Report) -> Result<ToolOutput, ToolError> {
    match report.ending {
        Ending::Failed(_) => Err(ToolError::Direct(text(report))),
        _ => Ok(output(text(report), details(report))),
    }
}

/// 要停的那个不在跑。
pub(crate) fn not_running(id: &str, running: &[Progress]) -> String {
    let ids: Vec<&str> = running.iter().map(|member| member.id.as_str()).collect();
    let others = match ids.as_slice() {
        [] => "No subagent is running".into(),
        ids => format!("Running: {}", ids.join(", ")),
    };
    format!("Subagent \"{id}\" is not running; it may have finished already. {others}.")
}

/// 后台的报告作为通知送达。
pub fn notice(report: &Report) -> CustomMessage {
    CustomMessage {
        custom_type: TOOL_NAME.into(),
        content: text(report),
        display: true,
        details: Some(details(report)),
    }
}

/// 压缩之后提醒模型还有哪些在跑，免得它以为没派过。
pub(crate) fn still_running(running: &[Progress]) -> CustomMessage {
    let named = |member: &Progress| format!("- {} \"{}\"", member.id, member.label);
    let names: Vec<String> = running.iter().map(named).collect();
    let list: Vec<Value> = running
        .iter()
        .map(|member| json!({ "agent": member.id, "role": member.role, "label": member.label }))
        .collect();
    CustomMessage {
        custom_type: REMINDER.into(),
        content: format!(
            "These subagents are still running in the background. Do not start them again; their reports will arrive as messages.\n{}",
            names.join("\n")
        ),
        display: false,
        details: Some(json!({ "running": list })),
    }
}

/// 找不到它的记录了，只能说它没做完。
pub(crate) fn lost(launched: Launched) -> Report {
    Report {
        id: launched.id,
        role: launched.role,
        label: launched.label,
        model: None,
        ending: Ending::Stopped(Stopper::Leaving),
        text: String::new(),
        tools: 0,
        tokens: 0,
        took: Duration::ZERO,
        transcript: None,
        told: Vec::new(),
    }
}

/// 第一段写结局，并注明这不是用户说的话；空一行之后是原文。
pub(crate) fn text(report: &Report) -> String {
    let from = "This is the subagent's report, not a message from the user.";
    let words = "Below is the last thing the subagent said, not a message from the user.";
    let (ending, note) = match &report.ending {
        Ending::Completed => ("finished", from.into()),
        Ending::Truncated => (
            "was cut off",
            format!("Its last message hit the length limit, so the report is partial. {from}"),
        ),
        Ending::RoundLimit => (
            "stopped at its tool round limit",
            format!("It did not finish. {words}"),
        ),
        Ending::Failed(why) => ("failed", format!("Error: {why}\n{words}")),
        Ending::Stopped(Stopper::Parent) => ("was stopped", words.into()),
        Ending::Stopped(Stopper::User) => (
            "was stopped by the user",
            format!("Do not start it again unless asked. {words}"),
        ),
        Ending::Stopped(Stopper::Leaving) => (
            "was stopped before it finished",
            format!(
                "ahx was closed or moved to another session. Start it again only if it is still needed. {words}"
            ),
        ),
    };
    let tools = counted(report.tools, "tool call");
    let head = format!(
        "[subagent {} \"{}\" {ending} · {tools} · {}]\n{note}{}",
        report.id,
        report.label,
        clock(report.took),
        told(&report.told)
    );
    format!("{head}\n\n{}", body(report))
}

/// 用户直接对它说过什么。派活的一方没听到，不写明就看不懂它为什么多做或者少做了。
/// 每行前面加上 `>`，里面的空行也不会断开开头这一段。
fn told(words: &[String]) -> String {
    if words.is_empty() {
        return String::new();
    }
    let quoted: Vec<String> = words
        .iter()
        .map(|words| {
            let (kept, more) = match cut(words, MAX_TOLD) {
                kept if kept.len() < words.len() => (kept, " …"),
                whole => (whole, ""),
            };
            let lines = kept.lines().map(|line| format!("> {line}"));
            let lines: Vec<String> = lines.map(|line| line.trim_end().to_owned()).collect();
            lines.join("\n") + more
        })
        .collect();
    format!("\nThe user spoke to it directly:\n{}", quoted.join("\n>\n"))
}

fn body(report: &Report) -> String {
    let text = report.text.trim();
    if text.is_empty() {
        return "(no text output)".into();
    }
    let kept = cut(text, MAX_REPORT);
    if kept.len() == text.len() {
        return text.into();
    }
    let rest = match &report.transcript {
        Some(path) => format!("The full transcript is in {}", path.display()),
        None => "The rest was not saved".into(),
    };
    format!("{kept}\n\n[Report cut at 50 KB. {rest}]")
}

/// 开头最多 `limit` 字节。
fn cut(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn details(report: &Report) -> Value {
    let state = match report.ending {
        Ending::Completed => state::FINISHED,
        Ending::Truncated | Ending::RoundLimit => state::PARTIAL,
        Ending::Failed(_) => state::FAILED,
        Ending::Stopped(_) => state::STOPPED,
    };
    json!({
        "agent": report.id,
        "role": report.role,
        "label": report.label,
        "model": report.model,
        "state": state,
        "tools": report.tools,
        "tokens": report.tokens,
        "tookMs": report.took.as_millis() as u64,
        "transcript": report.transcript.as_deref().map(Path::to_string_lossy),
    })
}

fn details_of(progress: &Progress, state: &str) -> Value {
    json!({
        "agent": progress.id,
        "role": progress.role,
        "label": progress.label,
        "model": progress.model,
        "state": state,
        "tools": progress.tools,
        "tokens": progress.tokens,
    })
}

fn output(content: String, details: Value) -> ToolOutput {
    ToolOutput {
        content,
        images: Vec::new(),
        details: Some(details),
    }
}

/// `45s`、`2m 10s`、`1h 2m`。
fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{minutes}m {}s", seconds % 60),
        _ => format!("{hours}h {minutes}m"),
    }
}

/// `1 tool call`、`12 tool calls`。
pub(crate) fn counted(count: usize, unit: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}
