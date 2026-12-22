//! 把模型给的参数解析成动作。报错会原样交给模型，文本照 @pi9/todo。

use crate::plan::{Change, Phase, Status, Task, trim};
use serde_json::{Map, Value};
use std::collections::HashSet;

pub(crate) enum Action {
    Set(Vec<Phase>),
    Add(Vec<Phase>),
    Transition {
        changes: Vec<Change>,
        working_on: Option<String>,
    },
    View,
}

pub(crate) const NAMES: [&str; 4] = ["set", "add", "transition", "view"];

impl Action {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Set(_) => NAMES[0],
            Self::Add(_) => NAMES[1],
            Self::Transition { .. } => NAMES[2],
            Self::View => NAMES[3],
        }
    }

    pub(crate) fn parse(input: &Value) -> Result<Self, String> {
        let input = object(input, "Todo action")?;
        let name = input.get("action").and_then(Value::as_str);
        match name {
            Some(name @ ("set" | "add")) => {
                only_fields(input, &["action", "phases"], name)?;
                let phases = phases(input.get("phases"))?;
                Ok(if name == "set" {
                    Self::Set(phases)
                } else {
                    Self::Add(phases)
                })
            }
            Some(name @ "transition") => {
                only_fields(input, &["action", "transitions", "workingOn"], name)?;
                Ok(Self::Transition {
                    changes: changes(input.get("transitions"))?,
                    working_on: match input.get("workingOn") {
                        None => None,
                        given => Some(text(given, "transition workingOn")?),
                    },
                })
            }
            Some(name @ "view") => {
                only_fields(input, &["action"], name)?;
                Ok(Self::View)
            }
            _ => Err(format!("Todo action must be one of: {}.", NAMES.join(", "))),
        }
    }
}

fn phases(value: Option<&Value>) -> Result<Vec<Phase>, String> {
    let items = array(value, "phases")?;
    if items.is_empty() {
        return Err("phases must contain at least one phase.".into());
    }
    let phases = items
        .iter()
        .enumerate()
        .map(|(index, item)| phase(item, &format!("phases[{index}]")))
        .collect::<Result<Vec<_>, _>>()?;
    unique(phases.iter().map(|phase| &phase.name), |name| {
        format!("Duplicate phase name: {name}.")
    })?;
    Ok(phases)
}

fn phase(value: &Value, label: &str) -> Result<Phase, String> {
    let input = object(value, label)?;
    only_fields(input, &["name", "tasks"], label)?;
    let name = text(input.get("name"), &format!("{label}.name"))?;
    let items = array(input.get("tasks"), &format!("{label}.tasks"))?;
    if items.is_empty() {
        return Err(format!("{label}.tasks must contain at least one task."));
    }
    let tasks = items
        .iter()
        .enumerate()
        .map(|(index, item)| task(item, &format!("{label}.tasks[{index}]")))
        .collect::<Result<Vec<_>, _>>()?;
    unique(tasks.iter().map(|task| &task.name), |task| {
        format!("Duplicate task name in phase {name}: {task}.")
    })?;
    Ok(Phase { name, tasks })
}

/// 新任务一律从 pending 开始，参数里不接受状态。
fn task(value: &Value, label: &str) -> Result<Task, String> {
    let input = object(value, label)?;
    only_fields(input, &["name", "description"], label)?;
    Ok(Task {
        name: text(input.get("name"), &format!("{label}.name"))?,
        description: text(input.get("description"), &format!("{label}.description"))?,
        status: Status::Pending,
    })
}

fn changes(value: Option<&Value>) -> Result<Vec<Change>, String> {
    array(value, "transitions")?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let label = format!("transitions[{index}]");
            let input = object(item, &label)?;
            only_fields(input, &["phase", "task", "status"], &label)?;
            Ok(Change {
                phase: text(input.get("phase"), &format!("{label}.phase"))?,
                task: text(input.get("task"), &format!("{label}.task"))?,
                status: status(input.get("status"), &format!("{label}.status"))?,
            })
        })
        .collect()
}

fn status(value: Option<&Value>, label: &str) -> Result<Status, String> {
    let name = value.and_then(Value::as_str);
    Status::ALL
        .into_iter()
        .find(|status| Some(status.as_str()) == name)
        .ok_or_else(|| {
            let names = Status::ALL.map(Status::as_str).join(", ");
            format!("{label} must be one of: {names}.")
        })
}

fn text(value: Option<&Value>, label: &str) -> Result<String, String> {
    let text = value.and_then(Value::as_str).unwrap_or_default();
    let trimmed = trim(text);
    if trimmed.is_empty() {
        return Err(format!("{label} must be a non-empty string."));
    }
    if trimmed != text {
        return Err(format!(
            "{label} must not have leading or trailing whitespace."
        ));
    }
    Ok(text.to_owned())
}

fn object<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{label} must be an object."))
}

fn array<'a>(value: Option<&'a Value>, label: &str) -> Result<&'a Vec<Value>, String> {
    value
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{label} must be an array."))
}

fn only_fields(input: &Map<String, Value>, allowed: &[&str], label: &str) -> Result<(), String> {
    match input.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(format!("{label} does not accept field: {key}.")),
        None => Ok(()),
    }
}

fn unique<'a>(
    names: impl Iterator<Item = &'a String>,
    message: impl Fn(&str) -> String,
) -> Result<(), String> {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            return Err(message(name));
        }
    }
    Ok(())
}
