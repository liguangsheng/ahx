//! 后台命令的情况写成给模型看的文字，和给界面看的 `details`。

use crate::{Launched, REMINDER, TOOL_NAME};
use ahx_core::{CustomMessage, ToolOutput};
use ahx_tools::{
    format_size,
    jobs::{Ending, Job, MAX_OUTPUT, Report, Stopper, Wording},
};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

/// 宿主接线时交给登记处。
pub const WORDING: Wording = Wording { moved, notice };

/// 结果里最多带这么多输出的末尾，更早的让模型去读文件。
const MAX_TAIL: usize = 8 * 1024;

/// `details.state`：界面据此决定怎么写，续接时据此知道哪些还没有结果。
pub(crate) mod state {
    /// 已经启动，结果以后作为通知送达。
    pub(crate) const BACKGROUND: &str = "background";
    pub(crate) const EXITED: &str = "exited";
    pub(crate) const TIMED_OUT: &str = "timed_out";
    pub(crate) const STOPPED: &str = "stopped";
    pub(crate) const FAILED: &str = "failed";
    /// 不知道怎么结束的。
    pub(crate) const LOST: &str = "lost";
}

const LATER: &str =
    "When it exits, its exit code and the end of its output will arrive as a message.";

/// 说明里也写了，但离得远：有的模型还是会用 `sleep` 干等，或者反复去看。
const MEANWHILE: &str = "Until then never sleep or poll to wait for it: when nothing else is left to do, end your turn, even if your plan is unfinished. You will be called again when it exits.";

const AUTOMATIC: &str = "This is an automatic notice, not a message from the user.";

/// 启动之后马上返回的话。
pub(crate) fn started(job: &Job) -> ToolOutput {
    let (id, file) = (&job.id, whereabouts(&job.file));
    let text = format!("Started command {id} in the background. {file}\n{LATER} {MEANWHILE}");
    launched(text, job)
}

/// `bash` 等到一半用户插了话。
fn moved(job: &Job) -> ToolOutput {
    let (id, file) = (&job.id, whereabouts(&job.file));
    let text = format!(
        "The command is still running. It was moved to the background as {id} because the user sent a message; answer the user first. {file}\n{LATER}"
    );
    launched(text, job)
}

fn launched(content: String, job: &Job) -> ToolOutput {
    let details = json!({
        "job": job.id,
        "label": job.label,
        "state": state::BACKGROUND,
        "file": path(&job.file),
    });
    ToolOutput {
        content,
        images: Vec::new(),
        details: Some(details),
    }
}

fn whereabouts(file: &Result<PathBuf, String>) -> String {
    match file {
        Ok(path) => format!("Its output goes to {}.", path.display()),
        Err(error) => format!("Its full output cannot be saved: {error}."),
    }
}

/// 模型让它停下，结果由这次调用带回。
pub(crate) fn stopped(report: &Report) -> ToolOutput {
    ToolOutput {
        content: text(report, None),
        images: Vec::new(),
        details: Some(details(report)),
    }
}

/// 要停的那个不在跑。
pub(crate) fn not_running(id: &str, running: &[Job]) -> String {
    let ids: Vec<&str> = running.iter().map(|job| job.id.as_str()).collect();
    let others = match ids.as_slice() {
        [] => "No command is running in the background".into(),
        ids => format!("Running: {}", ids.join(", ")),
    };
    format!("Command \"{id}\" is not running; it may have exited already. {others}.")
}

/// 结束时送进对话的通知。
pub(crate) fn notice(report: &Report) -> CustomMessage {
    CustomMessage {
        custom_type: TOOL_NAME.into(),
        content: text(report, Some(AUTOMATIC)),
        display: true,
        details: Some(details(report)),
    }
}

/// 启动过，结果没有送到，也查不到了：ahx 退出过，或者换到别的会话又回来了。
pub(crate) fn lost(launched: &Launched) -> CustomMessage {
    let Launched { id, label, file } = launched;
    let saved = match file {
        Some(file) => format!(" Its output up to then may still be in {file}."),
        None => String::new(),
    };
    CustomMessage {
        custom_type: TOOL_NAME.into(),
        content: format!(
            "[command {id} \"{label}\" was stopped before its result arrived]\n{AUTOMATIC} ahx was closed or moved to another session. Start the command again only if it is still needed.{saved}"
        ),
        display: true,
        details: Some(json!({ "job": id, "label": label, "state": state::LOST, "file": file })),
    }
}

/// 压缩之后提醒模型还有哪些在跑，免得它以为没启动过。
pub(crate) fn still_running(running: &[Job]) -> CustomMessage {
    let named = |job: &Job| {
        let file = whereabouts(&job.file);
        format!("- {} \"{}\". {file}", job.id, job.label)
    };
    let names: Vec<String> = running.iter().map(named).collect();
    let list: Vec<Value> = running
        .iter()
        .map(|job| json!({ "job": job.id, "label": job.label, "file": path(&job.file) }))
        .collect();
    CustomMessage {
        custom_type: REMINDER.into(),
        content: format!(
            "These commands are still running in the background. Do not start them again; a message will arrive when each one exits.\n{}",
            names.join("\n")
        ),
        display: false,
        details: Some(json!({ "running": list })),
    }
}

/// 第一段写怎么结束的，以 `note` 开头写要说明的；空一行之后是输出的末尾。
fn text(report: &Report, note: Option<&str>) -> String {
    let leaving = "ahx was closed or moved to another session. Start the command again only if it is still needed.";
    let (ending, advice) = match &report.ending {
        Ending::Exited(code) => (format!("exited with code {code}"), None),
        Ending::TimedOut(seconds) => (format!("timed out after {seconds} seconds"), None),
        Ending::Flooded => (
            "was stopped".into(),
            Some(format!(
                "It wrote more than {} GB of output; reduce that before running it again.",
                MAX_OUTPUT >> 30
            )),
        ),
        Ending::Stopped(Stopper::Model) => ("was stopped".into(), None),
        Ending::Stopped(Stopper::User) => (
            "was stopped by the user".into(),
            Some("Do not start it again unless asked.".into()),
        ),
        Ending::Stopped(Stopper::Leaving) => (
            "was stopped before it finished".into(),
            Some(leaving.into()),
        ),
        Ending::Failed(why) => ("failed".into(), Some(format!("Error: {why}."))),
    };
    let tail = tail(&report.output);
    let body = match tail.trim_end() {
        // 以后再查时，文件可能已经没了。
        "" if report.output.is_empty() && report.size > 0 => "(its output is no longer available)",
        "" => "(no output)",
        text => text,
    };

    let mut head = format!(
        "[command {} \"{}\" {ending} · {}]",
        report.id,
        report.label,
        clock(report.took)
    );
    let notes = note.map(str::to_owned).into_iter().chain(advice);
    let notes: Vec<String> = notes.chain(rest(report)).collect();
    if !notes.is_empty() {
        head.push('\n');
        head.push_str(&notes.join(" "));
    }
    format!("{head}\n\n{body}")
}

/// 输出没有全带上时，写明一共多少、在哪里。
fn rest(report: &Report) -> Option<String> {
    let shown = tail(&report.output).len();
    let whole = shown == report.output.len() && report.size <= report.output.len();
    if whole || shown == 0 {
        return None;
    }
    let size = format_size(report.size);
    Some(match &report.file {
        Ok(path) => format!(
            "Only the end of its output is shown; all {size} are in {}.",
            path.display()
        ),
        Err(error) => format!(
            "Only the end of its {size} of output is shown; the rest could not be saved: {error}."
        ),
    })
}

/// 最后 [`MAX_TAIL`] 字节，从一行的开头起；这一行自己就更长时从中间起。
fn tail(output: &str) -> &str {
    let mut start = output.len().saturating_sub(MAX_TAIL);
    if start == 0 {
        return output;
    }
    while !output.is_char_boundary(start) {
        start += 1;
    }
    let kept = &output[start..];
    if output[..start].ends_with('\n') {
        return kept;
    }
    match kept.split_once('\n') {
        Some((_, lines)) if !lines.trim().is_empty() => lines,
        _ => kept,
    }
}

fn details(report: &Report) -> Value {
    let (state, code) = match report.ending {
        Ending::Exited(code) => (state::EXITED, Some(code)),
        Ending::TimedOut(_) => (state::TIMED_OUT, None),
        Ending::Flooded | Ending::Failed(_) => (state::FAILED, None),
        Ending::Stopped(_) => (state::STOPPED, None),
    };
    json!({
        "job": report.id,
        "label": report.label,
        "state": state,
        "code": code,
        "tookMs": report.took.as_millis() as u64,
        "file": path(&report.file),
        "cut": rest(report).is_some(),
    })
}

fn path(file: &Result<PathBuf, String>) -> Option<String> {
    let path = file.as_ref().ok()?;
    Some(path.display().to_string())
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
