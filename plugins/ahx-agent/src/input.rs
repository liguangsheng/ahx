//! 模型写的参数。形状可能不对，能认的尽量认。

use crate::{
    ModelChoice,
    role::{self, Role},
};
use ahx_crew::Order;
use serde_json::{Value, json};

/// 没写任务名时，取任务开头这么多个字。
const LABEL_CHARS: usize = 40;

pub(crate) struct Request {
    pub(crate) order: Order,
    pub(crate) background: bool,
}

pub(crate) fn request(input: &Value, roles: &[Role]) -> Result<Request, String> {
    let task = text(input, "prompt").ok_or("prompt is required")?;
    let name = text(input, "subagent_type").unwrap_or("general");
    let role = role::find(roles, name).ok_or_else(|| {
        let names: Vec<&str> = roles.iter().map(|role| role.name.as_str()).collect();
        format!(
            "Unknown subagent type \"{name}\". Available: {}",
            names.join(", ")
        )
    })?;
    let label = match text(input, "description") {
        Some(label) => label.replace('\n', " "),
        None => {
            let line = task.lines().next().unwrap_or_default();
            line.chars().take(LABEL_CHARS).collect()
        }
    };
    Ok(Request {
        order: Order {
            label,
            role: role.name.clone(),
            instructions: role.instructions.clone(),
            tools: role.tools.clone(),
            model: text(input, "model")
                .map(str::to_owned)
                .or_else(|| role.model.clone()),
            thinking: role.thinking,
            task: task.to_owned(),
        },
        background: background(input),
    })
}

/// 要不要放到后台，没写时要。
pub(crate) fn background(input: &Value) -> bool {
    flag(&input["run_in_background"]).unwrap_or(true)
}

/// 去掉首尾空白；没写或者只有空白时为 None。
pub(crate) fn text<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    let text = input[key].as_str()?.trim();
    (!text.is_empty()).then_some(text)
}

/// 布尔值，有的模型会写成字符串 `"false"`。
fn flag(value: &Value) -> Option<bool> {
    value
        .as_bool()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

/// `background` 为假时没有后台这个选项；只有一个模型时没有模型这个选项。
pub(crate) fn schema(roles: &[Role], models: &[ModelChoice], background: bool) -> Value {
    let names: Vec<&str> = roles.iter().map(|role| role.name.as_str()).collect();
    let about: Vec<String> = roles
        .iter()
        .map(|role| format!("{}: {}", role.name, role.description))
        .collect();
    let mut properties = json!({
        "description": {
            "type": "string",
            "description": "A 3-5 word name for the task, shown to the user."
        },
        "prompt": {
            "type": "string",
            "description": "The complete task. This is all the subagent knows."
        },
        "subagent_type": {
            "type": "string",
            "enum": names,
            "description": format!("Defaults to general. {}", about.join(". "))
        }
    });
    if models.len() > 1 {
        properties["model"] = model(models);
    }
    if background {
        properties["run_in_background"] = in_background();
    }
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["description", "prompt"],
        "properties": properties
    })
}

/// 列出能读图的：主会话的模型看不了图时，常常为此派活。
fn model(models: &[ModelChoice]) -> Value {
    let names = |models: &mut dyn Iterator<Item = &ModelChoice>| -> Vec<String> {
        models.map(|model| model.name.clone()).collect()
    };
    let all = names(&mut models.iter());
    let sighted = names(&mut models.iter().filter(|model| model.reads_images));
    let mut about = "Defaults to the model you are running on. Set it only when the user asks for a model, or when the task needs something yours cannot do.".to_owned();
    if !sighted.is_empty() && sighted.len() < all.len() {
        about.push_str(&format!(" These can read images: {}.", sighted.join(", ")));
    }
    json!({ "type": "string", "enum": all, "description": about })
}

pub(crate) fn in_background() -> Value {
    json!({
        "type": "boolean",
        "description": "Defaults to true. Set to false only when you can do nothing useful until the report is in."
    })
}
