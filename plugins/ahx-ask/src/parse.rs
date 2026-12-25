//! 从工具参数取出问题并检查。形状有偏差但看得懂时照常接受，省得模型重写一遍。

use ahx_core::ToolError;
use ahx_view::question::{Question, QuestionOption};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::HashSet;

const MAX_QUESTIONS: usize = 4;
const MIN_OPTIONS: usize = 2;

/// 选项不能叫这些名字：后两个是对话框自己加的行，`Other` 是模型爱写、与它们重复的一项。
const RESERVED: [&str; 3] = ["Other", "Type something.", "Next"];

/// 问题不能拿给用户看的原因：写进 `details` 的代号，和给模型的说明。
pub(crate) struct Problem {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

#[derive(Deserialize)]
struct Arguments {
    questions: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WrittenQuestion {
    question: String,
    header: Option<String>,
    options: Value,
    multi_select: Option<bool>,
}

#[derive(Deserialize)]
struct WrittenOption {
    label: String,
    description: Option<String>,
    preview: Option<String>,
}

pub(crate) fn questions(input: &Value) -> Result<Vec<Question>, ToolError> {
    let arguments: Arguments = read(input.clone(), "arguments")?;
    items(arguments.questions, "questions")?
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let place = format!("questions.{index}");
            let written: WrittenQuestion = read(item, &place)?;
            let place = format!("{place}.options");
            let options = items(written.options, &place)?.into_iter().enumerate();
            Ok(Question {
                header: clean(written.header.unwrap_or_default()),
                text: clean(written.question),
                options: options
                    .map(|(index, item)| {
                        let option: WrittenOption = read(item, &format!("{place}.{index}"))?;
                        Ok(QuestionOption {
                            label: clean(option.label),
                            description: clean(option.description.unwrap_or_default()),
                            preview: option
                                .preview
                                .map(clean)
                                .filter(|preview| !preview.is_empty()),
                        })
                    })
                    .collect::<Result<_, ToolError>>()?,
                multiple: written.multi_select.unwrap_or_default(),
            })
        })
        .collect()
}

pub(crate) fn problem(questions: &[Question]) -> Option<Problem> {
    let found = |code, message: String| Some(Problem { code, message });
    if questions.is_empty() {
        return found(
            "no_questions",
            "Error: At least one question is required".into(),
        );
    }
    if questions.len() > MAX_QUESTIONS {
        return found(
            "too_many_questions",
            format!("Error: At most {MAX_QUESTIONS} questions are allowed per invocation"),
        );
    }
    let mut seen = HashSet::new();
    if !questions.iter().all(|question| seen.insert(&question.text)) {
        return found(
            "duplicate_question",
            "Error: Question text must be unique within an invocation".into(),
        );
    }
    for question in questions {
        if question.options.len() < MIN_OPTIONS {
            return found(
                "empty_options",
                format!("Error: Each question requires at least {MIN_OPTIONS} options"),
            );
        }
        let mut seen = HashSet::new();
        for option in &question.options {
            if RESERVED.contains(&option.label.as_str()) {
                let names = RESERVED.join(", ");
                return found(
                    "reserved_label",
                    format!("Error: Option label is reserved ({names})"),
                );
            }
            if !seen.insert(&option.label) {
                return found(
                    "duplicate_option_label",
                    "Error: Option labels must be unique within a question".into(),
                );
            }
        }
    }
    None
}

fn read<T: DeserializeOwned>(value: Value, place: &str) -> Result<T, ToolError> {
    serde_json::from_value(decoded(value))
        .map_err(|error| ToolError::InvalidInput(format!("{place}: {error}")))
}

fn items(value: Value, place: &str) -> Result<Vec<Value>, ToolError> {
    match decoded(value) {
        Value::Array(items) => Ok(items),
        _ => Err(ToolError::InvalidInput(format!(
            "{place}: expected an array"
        ))),
    }
}

/// 有的模型把嵌套的数组、对象写成 JSON 字符串，例如 `"[{\"question\": …}]"`，还原成本来的样子。
pub(crate) fn decoded(value: Value) -> Value {
    let inner = value
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok());
    match inner {
        Some(inner @ (Value::Array(_) | Value::Object(_))) => inner,
        _ => value,
    }
}

/// 有的模型会在词中间写出单独的 `\r`，显示时会让后面的字盖住前面的。
fn clean(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "")
    } else {
        text
    }
}
