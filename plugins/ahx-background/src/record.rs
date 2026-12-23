//! 在对话流里的记录。启动算执行了一条命令，和前后的步骤并成一行；结束时单独一行，一直显示，
//! 展开后是输出的末尾。
//!
//! ```text
//! $ Full test suite  test result: ok. 680 passed               2m 10s
//! ```

use crate::report::state;
use ahx_tools::jobs::label_of;
use ahx_view::{Call, Lead, Part, Record, Role, Row, Stage};
use serde_json::Value;
use std::time::Duration;

pub(crate) fn command(call: &Call<'_>) -> Option<Record> {
    let details = details(call);
    let command = call.arguments["command"].as_str().unwrap_or_default();
    let label = text(details, "label").or_else(|| text(call.arguments, "description"));
    let label = label.map_or_else(|| label_of(command), str::to_owned);
    let title = [Part::new(Role::Plain, "$"), Part::new(Role::Accent, label)];
    let mut rows = vec![Row::clipped(Lead::None, title)];
    if call.expanded {
        rows.extend(lines(command, Role::Dim));
        if call.failed {
            rows.extend(lines(output(call), Role::Error));
        } else {
            rows.extend(lines(output(call), Role::Output));
            // 展开后标题里没有这一段。
            let notes = ending(details).into_iter().chain(file(details));
            rows.extend(notes.map(|note| Row::wrapped(Lead::None, [note])));
        }
    }
    // 通知没有参数。
    let stage = if call.arguments.is_null() {
        Stage::Lasting
    } else {
        Stage::Command
    };
    let took = details["tookMs"].as_u64().map(Duration::from_millis);
    Some(Record {
        result: outcome(call),
        took,
        ..Record::new(stage, rows)
    })
}

/// 停下一条，例如 `Stop dev server`。
pub(crate) fn stop(call: &Call<'_>) -> Option<Record> {
    let id = text(call.arguments, "id").unwrap_or_default();
    let label = text(details(call), "label").unwrap_or(id);
    let title = [
        Part::new(Role::Title, "Stop"),
        Part::new(Role::Accent, label),
    ];
    let mut rows = vec![Row::clipped(Lead::None, title)];
    if call.expanded {
        rows.extend(lines(output(call), Role::Output));
    }
    let failed = call.failed.then(|| output(call));
    Some(Record {
        result: failed.map(|error| Part::new(Role::Error, error)),
        ..Record::new(Stage::Step, rows)
    })
}

/// 怎么样了，例如 `exit 1 · 3 tests failed`；成功时只写输出的最后一行，同 `bash`。
fn outcome(call: &Call<'_>) -> Option<Part> {
    if call.failed {
        let error = output(call).lines().next().unwrap_or_default();
        return Some(Part::new(Role::Error, error));
    }
    let details = details(call);
    let state = details["state"].as_str()?;
    let ending = ending(details);
    // 没有结果的，或者中途停掉的，最后输出了什么不要紧。
    if [state::BACKGROUND, state::LOST, state::STOPPED].contains(&state) {
        return ending.or_else(|| Some(Part::new(Role::Muted, "in background")));
    }
    let mut last = output(call).lines().rev().map(str::trim);
    let last = last.find(|line| !line.is_empty());
    Some(match (ending, last) {
        (Some(ending), Some(last)) => Part::new(ending.role, format!("{} · {last}", ending.text)),
        (Some(ending), None) => ending,
        (None, last) => Part::new(Role::Muted, last.unwrap_or("exit 0")),
    })
}

/// 怎么结束的；还没结束，或者顺利结束时为 None。
fn ending(details: &Value) -> Option<Part> {
    let (role, text) = match (details["state"].as_str()?, details["code"].as_i64()) {
        (state::BACKGROUND, _) | (state::EXITED, Some(0)) => return None,
        (state::EXITED, Some(code)) => (Role::Error, format!("exit {code}")),
        (state::TIMED_OUT, _) => (Role::Error, "timed out".into()),
        (state::STOPPED, _) => (Role::Muted, "stopped".into()),
        (state::LOST, _) => (Role::Muted, "stopped with ahx".into()),
        _ => (Role::Error, "failed".into()),
    };
    Some(Part::new(role, text))
}

/// 输出原文，去掉写给模型看的开头一段；刚启动时还没有。
fn output<'a>(call: &Call<'a>) -> &'a str {
    let Some(output) = &call.output else {
        return "";
    };
    let text = match output.text.split_once("\n\n") {
        _ if output.details["state"] == state::BACKGROUND => "",
        Some((_, text)) if output.text.starts_with("[command ") => text,
        _ if output.details["state"] == state::LOST => "",
        _ => output.text,
    };
    if text == "(no output)" { "" } else { text }
}

/// 完整的输出在哪里；已经全列出来时不写。
fn file(details: &Value) -> Option<Part> {
    let shown = details["cut"] == false;
    let file = text(details, "file").filter(|_| !shown)?;
    Some(Part::new(Role::Dim, format!("Output: {file}")))
}

fn details<'a>(call: &Call<'a>) -> &'a Value {
    call.output
        .as_ref()
        .map_or(&Value::Null, |output| output.details)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    let text = value[key].as_str()?.trim();
    (!text.is_empty()).then_some(text)
}

fn lines(text: &str, role: Role) -> impl Iterator<Item = Row> {
    text.lines()
        .map(move |line| Row::wrapped(Lead::None, [Part::new(role, line)]))
}
