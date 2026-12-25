//! 把用户的回答写成给模型看的一句话，和存进会话的 `details`。

use crate::parse::Problem;
use ahx_core::ToolOutput;
use ahx_view::question::{Answer, Question, Reply};
use serde_json::{Value, json};

const DECLINED: &str = "User declined to answer questions";
const NOTHING: &str = "(no input)";

pub(crate) fn rejected(problem: &Problem) -> ToolOutput {
    let details = json!({ "answers": [], "cancelled": true, "error": problem.code });
    output(problem.message.clone(), details)
}

/// 放弃回答，或者交上来的全是空白，对模型都是同一句“没有回答”。
pub(crate) fn answered(questions: &[Question], reply: &Reply) -> ToolOutput {
    let (mut segments, mut answers, mut unanswered) = (Vec::new(), Vec::new(), Vec::new());
    for (index, question) in questions.iter().enumerate() {
        match reply.answers.get(index).and_then(Option::as_ref) {
            Some(answer) => {
                segments.push(segment(question, answer));
                answers.push(detail(index, question, answer));
            }
            None => unanswered.push(index),
        }
    }
    let note = reply.note.as_deref().filter(|note| !note.is_empty());
    let declined = reply.cancelled || (segments.is_empty() && note.is_none());

    let mut details = json!({ "answers": answers, "cancelled": declined });
    if let Some(note) = note {
        details["globalNote"] = note.into();
    }
    if declined {
        return output(DECLINED.into(), details);
    }
    if !unanswered.is_empty() {
        let blank: Vec<String> = unanswered
            .iter()
            .map(|index: &usize| format!("\"{}\"", questions[*index].text))
            .collect();
        segments.push(format!("unanswered: {}.", blank.join(", ")));
        details["unanswered"] = unanswered.into();
    }
    if let Some(note) = note {
        segments.push(format!("global note: {note}."));
    }
    let text = format!(
        "User has answered your questions: {} You can now continue with the user's answers in mind.",
        segments.join(" ")
    );
    output(text, details)
}

/// 例如 `"用哪种缓存？"="LRU". user notes: 只在开发环境.`
fn segment(question: &Question, answer: &Answer) -> String {
    let mut chosen = labels(question, answer);
    chosen.extend(own_words(answer));
    let said = if chosen.is_empty() {
        NOTHING.into()
    } else {
        chosen.join(", ")
    };
    let mut segment = format!("\"{}\"=\"{said}\"", question.text);
    if let Some(preview) = preview(question, answer) {
        segment.push_str(&format!(". selected preview: {preview}"));
    }
    if let Some(note) = &answer.note {
        segment.push_str(&format!(". user notes: {note}"));
    }
    segment + "."
}

fn detail(index: usize, question: &Question, answer: &Answer) -> Value {
    let labels = labels(question, answer);
    let mut detail = json!({ "questionIndex": index, "question": question.text });
    if question.multiple {
        detail["kind"] = "multi".into();
        detail["answer"] = answer.text.clone().into();
        detail["selected"] = labels.into();
    } else if let Some(text) = &answer.text {
        detail["kind"] = "custom".into();
        detail["answer"] = text.as_str().into();
    } else {
        detail["kind"] = "option".into();
        detail["answer"] = labels.first().copied().into();
    }
    if let Some(preview) = preview(question, answer) {
        detail["preview"] = preview.into();
    }
    if let Some(note) = &answer.note {
        detail["notes"] = note.as_str().into();
    }
    detail
}

fn labels<'a>(question: &'a Question, answer: &Answer) -> Vec<&'a str> {
    let options = &question.options;
    let chosen = answer.chosen.iter().filter_map(|index| options.get(*index));
    chosen.map(|option| option.label.as_str()).collect()
}

fn own_words(answer: &Answer) -> Option<&str> {
    answer.text.as_deref().filter(|text| !text.is_empty())
}

/// 单选时用户看着预览选的，连同预览一起告诉模型。
fn preview<'a>(question: &'a Question, answer: &Answer) -> Option<&'a str> {
    if question.multiple || answer.text.is_some() {
        return None;
    }
    question
        .options
        .get(*answer.chosen.first()?)?
        .preview
        .as_deref()
}

fn output(content: String, details: Value) -> ToolOutput {
    ToolOutput {
        content,
        images: Vec::new(),
        details: Some(details),
    }
}
