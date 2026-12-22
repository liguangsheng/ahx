//! 提问和回答在对话流里的记录，写法照 Pi 的扩展。

use crate::parse::decoded;
use ahx_view::{Call, Lead, Output, Part, Record, Role, Row, Stage};
use serde_json::Value;

/// 参数里的一个问题，只取要显示的部分。
struct Asked {
    header: String,
    text: String,
}

/// 标题写各题的标签，例如 `Ask Format · Migration`；下面是回答，它是用户做的决定，过程收起后也留着。
pub fn record(call: &Call<'_>) -> Option<Record> {
    let asked = asked(call.arguments);
    let headers: Vec<&str> = asked
        .iter()
        .map(|question| question.header.as_str())
        .filter(|header| !header.is_empty())
        .collect();
    let mut title = vec![Part::new(Role::Title, "Ask")];
    if !headers.is_empty() {
        title.push(Part::new(Role::Accent, headers.join(" · ")));
    }
    let mut rows = vec![Row::clipped(Lead::None, title)];
    let stage = match &call.output {
        Some(output) => {
            rows.extend(replied(call, output, &asked));
            if answered(call, output) {
                Stage::Answered
            } else {
                Stage::Step
            }
        }
        None => Stage::Waiting,
    };
    Some(Record { stage, rows })
}

/// 用户回答了，而不是取消或者提问本身有误。
fn answered(call: &Call<'_>, output: &Output<'_>) -> bool {
    let details = output.details;
    let cancelled = details["cancelled"] == true || details["error"].is_string();
    !call.failed && !cancelled && details["answers"].is_array()
}

fn replied(call: &Call<'_>, output: &Output<'_>, asked: &[Asked]) -> Vec<Row> {
    let only = |role, text: &str| vec![Row::clipped(Lead::None, [Part::new(role, text)])];
    let details = output.details;
    if call.failed || details["error"].is_string() {
        let reason = output.text.split('\n').next().unwrap_or_default();
        return only(Role::Error, &format!("✗ {reason}"));
    }
    let Some(answers) = details["answers"].as_array() else {
        return only(Role::Success, "✓");
    };
    if details["cancelled"] == true {
        return only(Role::Dim, "✗ no answer");
    }

    let mut rows = Vec::new();
    for (index, question) in asked.iter().enumerate() {
        let (lead, answer) = if asked.len() == 1 {
            let mark = Part::new(Role::Success, "✓ ");
            (Lead::Mark(mark), answers.first())
        } else {
            let header = Part::new(Role::Muted, &question.header);
            let mut answers = answers.iter();
            let answer = answers.find(|answer| answer["questionIndex"] == index);
            (Lead::Label(header), answer)
        };
        rows.push(Row::wrapped(lead, [said(answer)]));
        rows.extend(more(answer, question, call.expanded));
    }
    if let Some(text) = details["globalNote"].as_str() {
        rows.push(note(text, Lead::None));
    }
    rows
}

/// 选了什么；自己写的加引号，与选项区别开。
fn said(answer: Option<&Value>) -> Part {
    let Some(answer) = answer else {
        return Part::new(Role::Dim, "not answered");
    };
    let written = answer["answer"].as_str().filter(|text| !text.is_empty());
    let mut parts: Vec<String> = match answer["kind"].as_str() {
        Some("option") => written
            .map(|label| short(label).to_owned())
            .into_iter()
            .collect(),
        Some("multi") => {
            let labels = answer["selected"].as_array().into_iter().flatten();
            let labels = labels.filter_map(Value::as_str);
            labels.map(|label| short(label).to_owned()).collect()
        }
        _ => Vec::new(),
    };
    if answer["kind"] != "option" {
        parts.extend(written.map(|text| format!("\"{text}\"")));
    }
    let text = parts.join(", ");
    let text = if text.is_empty() {
        "(no input)".into()
    } else {
        text
    };
    Part::new(Role::Output, text)
}

/// 回答下面的内容：展开时有问题原文和选中的预览，备注总是显示。
fn more(answer: Option<&Value>, question: &Asked, expanded: bool) -> Vec<Row> {
    let answer = answer.unwrap_or(&Value::Null);
    let mut rows = Vec::new();
    if expanded && !question.text.is_empty() {
        let text = Part::new(Role::Dim, &question.text);
        rows.push(Row::wrapped(Lead::Under, [text]));
        let preview = answer["preview"].as_str().unwrap_or_default();
        let preview = preview.lines().filter(|line| !line.starts_with("```"));
        rows.extend(preview.map(|line| {
            let text = Part::new(Role::Dim, format!("│ {line}"));
            Row::clipped(Lead::Under, [text])
        }));
    }
    let text = answer["notes"].as_str();
    rows.extend(text.map(|text| note(text, Lead::Under)));
    rows
}

fn note(text: &str, lead: Lead) -> Row {
    Row::wrapped(lead, [Part::new(Role::Dim, format!("✎ {text}"))])
}

/// 形状不对也不能出错；回答按下标对应问题，所以每项都要占位。
fn asked(arguments: &Value) -> Vec<Asked> {
    let questions = decoded(arguments["questions"].clone());
    let questions = questions.as_array().map_or(&[][..], Vec::as_slice);
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    questions
        .iter()
        .map(|question| {
            let question = decoded(question.clone());
            Asked {
                header: text(&question["header"]),
                text: text(&question["question"]),
            }
        })
        .collect()
}

/// 去掉推荐标记，例如 `LRU (Recommended)` 写成 `LRU`。
fn short(label: &str) -> &str {
    label
        .strip_suffix("(Recommended)")
        .map_or(label, str::trim_end)
}
