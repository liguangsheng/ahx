//! 在对话流里的记录。每个子代理占一行，做完了也一直显示；展开后有任务和报告，点 `… 12 steps`
//! 进到里面。
//!
//! ```text
//! Agent explore  Map the entry point                           1m 20s
//!   12 tools · 45k tokens
//!   … 12 steps
//!   Find where the program starts.
//!
//!   It starts in src/main.rs.
//! ```
//!
//! 在后台跑的有两行：派出时一行，报告送到时再有一行。对它说话也占一行，写作 `Message`。

use crate::report::{counted, state};
use ahx_view::{Call, Inside, Lead, Part, Record, Role, Row, Stage};
use serde_json::Value;
use std::time::Duration;

pub(crate) fn agent(call: &Call<'_>) -> Option<Record> {
    let given = |key: &str| text(call.arguments, key).unwrap_or_default();
    let role = text(call.arguments, "subagent_type").unwrap_or("general");
    Some(record(
        call,
        "Agent",
        role,
        given("description"),
        given("prompt"),
    ))
}

pub(crate) fn send(call: &Call<'_>) -> Option<Record> {
    let given = |key: &str| text(call.arguments, key).unwrap_or_default();
    Some(record(
        call,
        "Message",
        "",
        given("agent"),
        given("message"),
    ))
}

/// 让一个子代理做事的那一行。`role`、`label` 是知道它是谁之前先写的，`said` 是对它说的话。
fn record(call: &Call<'_>, name: &str, role: &str, label: &str, said: &str) -> Record {
    let details = details(call);
    let role = text(details, "role").unwrap_or(role);
    let label = text(details, "label").unwrap_or(label);
    let role = (!role.is_empty()).then(|| Part::new(Role::Muted, format!("{role}  ")));
    let title: Vec<Part> = [Part::new(Role::Title, name)]
        .into_iter()
        .chain(role)
        .chain([Part::new(Role::Accent, label)])
        .collect();
    let mut rows = vec![Row::clipped(Lead::None, title)];
    if call.expanded {
        // 展开后标题里没有这一段，在下面写全。
        rows.extend(outcome(call).map(|part| Row::wrapped(Lead::None, [part])));
        rows.extend(inside(call));
        rows.extend(lines(said, Role::Dim));
        let report = report(call);
        if !said.is_empty() && !report.is_empty() {
            rows.extend(lines("\n", Role::Dim));
        }
        rows.extend(lines(report, Role::Output));
    }
    Record {
        result: outcome(call),
        took: took(details),
        ..Record::new(Stage::Lasting, rows)
    }
}

/// 停下一个，例如 `Stop Map the entry point`。
pub(crate) fn stop(call: &Call<'_>) -> Option<Record> {
    let id = text(call.arguments, "agent").unwrap_or_default();
    let label = text(details(call), "label").unwrap_or(id);
    let title = [
        Part::new(Role::Title, "Stop"),
        Part::new(Role::Accent, label),
    ];
    let mut rows = vec![Row::clipped(Lead::None, title)];
    if call.expanded {
        rows.extend(inside(call));
        rows.extend(lines(report(call), Role::Output));
    }
    Some(Record {
        result: outcome(call),
        ..Record::new(Stage::Step, rows)
    })
}

/// 点了进到这个子代理里看它的过程，例如 `… 12 steps`；刚派出时还不知道有几步。
/// 写在任务和报告前面：它们常常比一屏还长，写在后面要滚到底才点得到。
fn inside(call: &Call<'_>) -> Option<Row> {
    let details = details(call);
    // 等到一半出错的只有文字，编号写在开头：`[subagent 3fa9c1d2 "…" failed · …]`。
    let named = || {
        let text = call.output.as_ref()?.text;
        text.strip_prefix("[subagent ")?.split(' ').next()
    };
    let id = text(details, "agent").or_else(named)?;
    let steps = match details["tools"].as_u64() {
        None | Some(0) => "… steps".into(),
        Some(count) => format!("… {}", counted(count as usize, "step")),
    };
    Some(Row {
        inside: Some(Inside::Subagent(id.to_owned())),
        ..Row::clipped(Lead::None, [Part::new(Role::Dim, steps)])
    })
}

/// 做得怎么样，例如 `12 tools · 45k tokens`；没做成时写原因。
fn outcome(call: &Call<'_>) -> Option<Part> {
    let details = details(call);
    let state = details["state"].as_str();
    if call.failed || state == Some(state::FAILED) {
        return Some(Part::new(Role::Error, reason(call)));
    }
    let (name, spent) = ended(details);
    let note = match state? {
        state::QUEUED => Some("waiting for a slot"),
        state::BACKGROUND => Some("in background"),
        state::PARTIAL | state::STOPPED => Some(name),
        _ => None,
    };
    let notes: Vec<String> = text(details, "model")
        .into_iter()
        .chain(note)
        .map(str::to_owned)
        .chain(spent)
        .collect();
    (!notes.is_empty()).then(|| Part::new(Role::Muted, notes.join(" · ")))
}

/// 结束的一个怎么样了，例如 `finished`，以及用了多少。
fn ended(details: &Value) -> (&str, Option<String>) {
    let state = match details["state"].as_str() {
        Some(state::PARTIAL) => "incomplete",
        state => state.unwrap_or_default(),
    };
    let count = |key: &str| details[key].as_u64().unwrap_or(0);
    (state, spent(count("tools") as usize, count("tokens")))
}

/// 用了几次工具、上下文多大；还没开始时没有。
fn spent(tools: usize, tokens: u64) -> Option<String> {
    let tools = (tools > 0).then(|| counted(tools, "tool"));
    let tokens = (tokens > 0).then(|| format!("{} tokens", thousands(tokens)));
    let parts: Vec<String> = tools.into_iter().chain(tokens).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `950`、`8.4k`、`180k`、`1.2M`。
#[allow(clippy::cast_precision_loss)]
fn thousands(tokens: u64) -> String {
    match tokens {
        0..1_000 => tokens.to_string(),
        1_000..10_000 => format!("{:.1}k", tokens as f64 / 1e3),
        10_000..1_000_000 => format!("{}k", (tokens + 500) / 1_000),
        _ => format!("{:.1}M", tokens as f64 / 1e6),
    }
}

/// 出错的原因：报告里 `Error: ` 那一行，或者拒绝派出时的第一行。
fn reason(call: &Call<'_>) -> String {
    let text = call.output.as_ref().map_or("", |output| output.text);
    let mut lines = text.lines();
    let error = text.lines().find_map(|line| line.strip_prefix("Error: "));
    error.or_else(|| lines.next()).unwrap_or_default().into()
}

/// 报告原文，去掉写给模型看的开头一段；刚派到后台时还没有。
fn report<'a>(call: &Call<'a>) -> &'a str {
    let Some(output) = &call.output else {
        return "";
    };
    if output.details["state"] == state::BACKGROUND {
        return "";
    }
    match output.text.split_once("\n\n") {
        Some((_, report)) => report,
        None => output.text,
    }
}

fn details<'a>(call: &Call<'a>) -> &'a Value {
    call.output
        .as_ref()
        .map_or(&Value::Null, |output| output.details)
}

fn took(details: &Value) -> Option<Duration> {
    details["tookMs"].as_u64().map(Duration::from_millis)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    let text = value[key].as_str()?.trim();
    (!text.is_empty()).then_some(text)
}

fn lines(text: &str, role: Role) -> impl Iterator<Item = Row> {
    text.lines()
        .map(move |line| Row::wrapped(Lead::None, [Part::new(role, line)]))
}
