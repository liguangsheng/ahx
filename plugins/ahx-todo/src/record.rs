//! 计划工具在对话流里的记录。计划本身在输入框上方的面板里，这里只记下制定计划和出错。

use ahx_view::{Call, Lead, Part, Role, Row};
use serde_json::Value;

pub fn record(call: &Call<'_>) -> Option<Vec<Row>> {
    let action = call.arguments["action"].as_str().unwrap_or_default();
    if action != "set" && !call.failed {
        return None;
    }
    let row = |role, text: String| Row::wrapped(Lead::None, [Part::new(role, text)]);
    let title = [
        Part::new(Role::Title, "todo"),
        Part::new(Role::Muted, format!(" {action}")),
    ];
    let mut rows = vec![Row::wrapped(Lead::None, title)];
    if call.failed {
        let error = call.output.map_or("", |output| output.text);
        rows.push(row(Role::Output, error.to_owned()));
        return Some(rows);
    }

    let phases = list(&call.arguments["phases"]);
    if !call.expanded {
        let tasks = phases.iter().map(|phase| list(&phase["tasks"]).len()).sum();
        let size = format!(
            "{} · {}",
            count(phases.len(), "phase"),
            count(tasks, "task")
        );
        rows.push(row(Role::Muted, size));
        return Some(rows);
    }
    for (index, phase) in phases.iter().enumerate() {
        let name = phase["name"].as_str().unwrap_or_default();
        rows.push(row(Role::Title, format!("  {}. {name}", index + 1)));
        rows.extend(list(&phase["tasks"]).iter().map(|task| {
            let name = task["name"].as_str().unwrap_or_default();
            row(Role::Muted, format!("    ○ {name}"))
        }));
    }
    Some(rows)
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn count(number: usize, unit: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {unit}{plural}")
}
