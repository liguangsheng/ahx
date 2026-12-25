//! 在对话流里的记录。启动算执行了一条命令，和前后的步骤并成一行；结束时单独一行，一直显示，
//! 展开后是输出的末尾，点 `… 1.2MB of output` 进到里面看全部。
//!
//! ```text
//! $ Full test suite  test result: ok. 680 passed               2m 10s
//! ```

use crate::Past;
use ahx_tools::{
    format_size,
    jobs::{Ending, label_of},
};
use ahx_view::{Call, Inside, Lead, Part, Record, Role, Row, Stage};
use serde_json::Value;

pub(crate) fn command(call: &Call<'_>) -> Option<Record> {
    let past = past(call);
    let command = call.arguments["command"].as_str().unwrap_or_default();
    let label = past.as_ref().map(|past| past.label.trim());
    let label = label.filter(|label| !label.is_empty());
    let label = label.or_else(|| text(call.arguments, "description"));
    let label = label.map_or_else(|| label_of(command), str::to_owned);
    let title = [Part::new(Role::Plain, "$"), Part::new(Role::Accent, label)];
    let mut rows = vec![Row::clipped(Lead::None, title)];
    if call.expanded {
        rows.extend(past.as_ref().map(inside));
        rows.extend(lines(command, Role::Dim));
        let role = if call.failed {
            Role::Error
        } else {
            Role::Output
        };
        rows.extend(lines(output(call, past.as_ref()), role));
        // 展开后标题里没有这一段。
        let ending = past.as_ref().and_then(ending);
        rows.extend(ending.map(|note| Row::wrapped(Lead::None, [note])));
    }
    // 通知没有参数。
    let stage = if call.arguments.is_null() {
        Stage::Lasting
    } else {
        Stage::Command
    };
    Some(Record {
        result: outcome(call, past.as_ref()),
        took: past.and_then(|past| past.took),
        ..Record::new(stage, rows)
    })
}

/// 停下一条，例如 `Stop dev server`。
pub(crate) fn stop(call: &Call<'_>) -> Option<Record> {
    let past = past(call);
    let id = text(call.arguments, "id").unwrap_or_default();
    let label = past.as_ref().map_or(id, |past| &past.label);
    let title = [
        Part::new(Role::Title, "Stop"),
        Part::new(Role::Accent, label),
    ];
    let mut rows = vec![Row::clipped(Lead::None, title)];
    if call.expanded {
        rows.extend(past.as_ref().map(inside));
        rows.extend(lines(output(call, past.as_ref()), Role::Output));
    }
    let failed = call.failed.then(|| output(call, None));
    Some(Record {
        result: failed.map(|error| Part::new(Role::Error, error)),
        ..Record::new(Stage::Step, rows)
    })
}

/// 点了进到里面看全部输出，例如 `… 1.2MB of output`；刚启动时还不知道有多少。
/// 写在输出前面：下面列的只是末尾，常常比一屏还长，写在后面要滚到底才点得到。
fn inside(past: &Past) -> Row {
    let size = match past.size {
        None => "… output".into(),
        Some(0) => "… no output".into(),
        Some(size) => format!("… {} of output", format_size(size)),
    };
    Row {
        inside: Some(Inside::Command(past.id.clone())),
        ..Row::clipped(Lead::None, [Part::new(Role::Dim, size)])
    }
}

/// 怎么样了，例如 `exit 1 · 3 tests failed`；成功时只写输出的最后一行，同 `bash`。
fn outcome(call: &Call<'_>, past: Option<&Past>) -> Option<Part> {
    if call.failed {
        let error = output(call, past).lines().next().unwrap_or_default();
        return Some(Part::new(Role::Error, error));
    }
    let past = past?;
    let ending = ending(past);
    // 没有结果的，或者中途停掉的，最后输出了什么不要紧。
    if matches!(past.ending, None | Some(Ending::Stopped(_))) {
        return ending.or_else(|| Some(Part::new(Role::Muted, "in background")));
    }
    let mut last = output(call, Some(past)).lines().rev().map(str::trim);
    let last = last.find(|line| !line.is_empty());
    Some(match (ending, last) {
        (Some(ending), Some(last)) => Part::new(ending.role, format!("{} · {last}", ending.text)),
        (Some(ending), None) => ending,
        (None, last) => Part::new(Role::Muted, last.unwrap_or("exit 0")),
    })
}

/// 怎么结束的；还没结束，或者顺利结束时为 None。
fn ending(past: &Past) -> Option<Part> {
    let (role, text) = match past.ending.as_ref()? {
        Ending::Exited(0) => return None,
        Ending::Exited(code) => (Role::Error, format!("exit {code}")),
        Ending::TimedOut(_) => (Role::Error, "timed out".into()),
        Ending::Stopped(_) if past.took.is_none() => (Role::Muted, "stopped with ahx".into()),
        Ending::Stopped(_) => (Role::Muted, "stopped".into()),
        Ending::Flooded | Ending::Failed(_) => (Role::Error, "failed".into()),
    };
    Some(Part::new(role, text))
}

/// 输出原文，去掉写给模型看的开头一段；刚启动的，和没有等到结果的，没有带着输出。
fn output<'a>(call: &Call<'a>, past: Option<&Past>) -> &'a str {
    let Some(output) = &call.output else {
        return "";
    };
    if past.is_some_and(|past| past.took.is_none()) {
        return "";
    }
    let text = match output.text.split_once("\n\n") {
        Some((_, text)) if output.text.starts_with("[command ") => text,
        _ => output.text,
    };
    if text == "(no output)" { "" } else { text }
}

fn past(call: &Call<'_>) -> Option<Past> {
    Past::read(call.output.as_ref()?.details)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    let text = value[key].as_str()?.trim();
    (!text.is_empty()).then_some(text)
}

fn lines(text: &str, role: Role) -> impl Iterator<Item = Row> {
    text.lines()
        .map(move |line| Row::wrapped(Lead::None, [Part::new(role, line)]))
}
