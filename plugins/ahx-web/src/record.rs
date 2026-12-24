//! 在对话流里的记录。执行中和做完都是一行，展开后是问了什么、答了什么。
//!
//! ```text
//! Search rust 1.95 release notes  8 pages                      14s
//! Fetch doc.rust-lang.org/stable/releases.html  1.1 MB          9s
//! ```

use crate::{
    fetch::{self, size},
    search,
};
use ahx_view::{Call, Lead, Part, Record, Role, Row, Stage};
use serde_json::Value;

pub(crate) fn search(call: &Call<'_>) -> Option<Record> {
    let query = call.arguments["query"].as_str().unwrap_or_default().trim();
    let mut rows = vec![title("Search", query)];
    if call.expanded {
        rows.extend(lines(output(call), said(call)));
    }
    let count = details(call)["hits"].as_array().map_or(0, Vec::len);
    let found = match count {
        0 => Part::new(Role::Warning, "no pages"),
        1 => Part::new(Role::Muted, "1 page"),
        _ => Part::new(Role::Muted, format!("{count} pages")),
    };
    let stage = Stage::Named {
        verb: "searched the web for",
        unit: "topic",
    };
    Some(Record {
        result: outcome(call, || found),
        ..Record::new(stage, rows)
    })
}

pub(crate) fn fetch(call: &Call<'_>) -> Option<Record> {
    let url = call.arguments["url"].as_str().unwrap_or_default().trim();
    let short = url.split_once("://").map_or(url, |(_, rest)| rest);
    let mut rows = vec![title("Fetch", short.trim_end_matches('/'))];
    if call.expanded {
        let prompt = call.arguments["prompt"].as_str().unwrap_or_default();
        rows.extend(lines(prompt, Role::Dim));
        rows.extend(lines(output(call), said(call)));
    }
    let details = details(call);
    let result = || {
        if let Some(status) = details["status"].as_u64() {
            let moved = details["moved"].is_string();
            return match moved {
                true => Part::new(Role::Muted, "redirects to another site"),
                false => Part::new(Role::Warning, format!("HTTP {status}")),
            };
        }
        let bytes = details["bytes"].as_u64().unwrap_or_default();
        let mut size = size(bytes.try_into().unwrap_or(usize::MAX));
        // 存在哪里写在输出里，展开就看得到。
        if details["file"].is_string() {
            size.push_str(", saved as a file");
        }
        Part::new(Role::Muted, size)
    };
    let stage = Stage::Named {
        verb: "fetched",
        unit: "page",
    };
    Some(Record {
        result: outcome(call, result),
        ..Record::new(stage, rows)
    })
}

fn title(name: &str, subject: &str) -> Row {
    let parts = [
        Part::new(Role::Title, name),
        Part::new(Role::Accent, subject),
    ];
    Row::clipped(Lead::None, parts)
}

/// 还没做完时为 None；失败时是原因的第一行。
fn outcome(call: &Call<'_>, done: impl FnOnce() -> Part) -> Option<Part> {
    call.output.as_ref()?;
    if call.failed {
        let error = output(call).lines().next().unwrap_or_default();
        // 红色已经说明没做成，地方留给原因。
        let leads = [fetch::FAILED, search::FAILED];
        let reason = leads.iter().find_map(|lead| error.strip_prefix(lead));
        return Some(Part::new(Role::Error, reason.unwrap_or(error)));
    }
    Some(done())
}

fn output<'a>(call: &Call<'a>) -> &'a str {
    call.output.as_ref().map_or("", |output| output.text)
}

fn details<'a>(call: &Call<'a>) -> &'a Value {
    let output = call.output.as_ref();
    output.map_or(&Value::Null, |output| output.details)
}

fn said(call: &Call<'_>) -> Role {
    match call.failed {
        true => Role::Error,
        false => Role::Output,
    }
}

fn lines(text: &str, role: Role) -> impl Iterator<Item = Row> {
    text.lines()
        .map(move |line| Row::wrapped(Lead::None, [Part::new(role, line)]))
}

#[cfg(test)]
mod tests;
