//! 提问和回答在对话流里的记录，写法照 Pi 的扩展 @juicesharp/rpiv-ask-user-question。

use super::*;
use crate::text::{line_width, truncate, wrap_spans};
use std::borrow::Cow;

const INDENT: &str = "  ";

/// 参数里的一个问题，只取要显示的部分。
struct Asked {
    header: String,
    text: String,
}

impl Painter<'_, '_> {
    /// 第一行是各题的标签，例如 `Ask Format · Migration`；下面是回答。
    pub(super) fn ask(&mut self) {
        let asked = asked(&self.call.arguments);
        let headers: Vec<&str> = asked
            .iter()
            .map(|question| question.header.as_str())
            .collect();
        let headers: Vec<&str> = headers
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect();
        let mut title = vec![self.title("Ask")];
        if !headers.is_empty() {
            title.push(Span::raw(" "));
            title.push(self.span(headers.join(" · "), Token::Accent));
        }
        let mut lines = vec![Line::from(title)];
        if self.call.output.is_some() {
            lines.extend(self.replied(&asked));
        }
        let width = self.block.width();
        self.block
            .rows(lines.iter().map(|line| truncate(line, width, "…")));
    }

    fn replied(&self, asked: &[Asked]) -> Vec<Line<'static>> {
        let details = self.call.output.as_ref().map(|output| &output.details);
        let details = details.unwrap_or(&Value::Null);
        if self.failed() || details["error"].is_string() {
            let output = self.output();
            let reason = output.split('\n').next().unwrap_or_default();
            return vec![self.span(format!("✗ {reason}"), Token::Error).into()];
        }
        let Some(answers) = details["answers"].as_array() else {
            return vec![self.span("✓", Token::Success).into()];
        };
        if details["cancelled"] == true {
            return vec![self.span("✗ no answer", Token::Dim).into()];
        }

        let mut lines = Vec::new();
        if let [question] = asked {
            let answer = answers.first();
            let lead = vec![self.span("✓", Token::Success), Span::raw(" ")];
            lines.extend(self.hanging(lead, self.answer(answer)));
            lines.extend(self.more(answer, question, INDENT.len()));
        } else {
            let widths = asked
                .iter()
                .map(|question| crate::text::width(&question.header));
            let header_width = widths.max().unwrap_or(0);
            for (index, question) in asked.iter().enumerate() {
                let answer = answers
                    .iter()
                    .find(|answer| answer["questionIndex"] == index);
                let missing = header_width - crate::text::width(&question.header);
                let header = format!("{}{}", question.header, " ".repeat(missing));
                let lead = vec![
                    Span::raw(INDENT),
                    self.span(header, Token::Muted),
                    Span::raw(INDENT),
                ];
                let indent = INDENT.len() * 2 + header_width;
                lines.extend(self.hanging(lead, self.answer(answer)));
                lines.extend(self.more(answer, question, indent));
            }
        }
        if let Some(note) = details["globalNote"].as_str() {
            lines.extend(self.note(note, INDENT.len()));
        }
        lines
    }

    /// 选了什么；自己写的加引号，与选项区别开。
    fn answer(&self, answer: Option<&Value>) -> Span<'static> {
        let Some(answer) = answer else {
            return self.span("not answered", Token::Dim);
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
        self.span(text, Token::ToolOutput)
    }

    /// 回答下面的内容：展开时有问题原文和选中的预览，备注总是显示。
    fn more(&self, answer: Option<&Value>, question: &Asked, indent: usize) -> Vec<Line<'static>> {
        let answer = answer.unwrap_or(&Value::Null);
        let lead = || vec![Span::raw(" ".repeat(indent))];
        let mut lines = Vec::new();
        if self.expanded && !question.text.is_empty() {
            lines.extend(self.hanging(lead(), self.span(question.text.as_str(), Token::Dim)));
            let preview = answer["preview"].as_str().unwrap_or_default();
            let preview = preview.lines().filter(|line| !line.starts_with("```"));
            lines.extend(preview.map(|line| {
                let mut spans = lead();
                spans.push(self.span(format!("│ {line}"), Token::Dim));
                Line::from(spans)
            }));
        }
        if let Some(note) = answer["notes"].as_str() {
            lines.extend(self.note(note, indent));
        }
        lines
    }

    fn note(&self, note: &str, indent: usize) -> Vec<Line<'static>> {
        let lead = vec![Span::raw(" ".repeat(indent))];
        self.hanging(lead, self.span(format!("✎ {note}"), Token::Dim))
    }

    /// 折行后与第一行的文字对齐。
    fn hanging(&self, lead: Vec<Span<'static>>, text: Span<'static>) -> Vec<Line<'static>> {
        let indent = line_width(&Line::from(lead.clone()));
        let room = self.block.width().saturating_sub(indent).max(1);
        let mut lead = Some(lead);
        wrap_spans(&[text], room)
            .into_iter()
            .map(|mut line| {
                let lead = lead.take();
                let lead = lead.unwrap_or_else(|| vec![Span::raw(" ".repeat(indent))]);
                line.spans.splice(0..0, lead);
                line
            })
            .collect()
    }
}

/// 会话里记的是模型原样的参数，形状不对也不能出错；回答按下标对应问题，所以每项都要占位。
fn asked(arguments: &Value) -> Vec<Asked> {
    let questions = decoded(&arguments["questions"]);
    let questions = questions.as_array().map_or(&[][..], Vec::as_slice);
    let text = |value: &Value| plain(value.as_str().unwrap_or_default());
    questions
        .iter()
        .map(|question| {
            let question = decoded(question);
            Asked {
                header: text(&question["header"]),
                text: text(&question["question"]),
            }
        })
        .collect()
}

/// 有的模型把数组、对象写成 JSON 字符串。
fn decoded(value: &Value) -> Cow<'_, Value> {
    let inner = value
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok());
    inner.map_or(Cow::Borrowed(value), Cow::Owned)
}

/// 去掉推荐标记，例如 `LRU (Recommended)` 写成 `LRU`。
fn short(label: &str) -> &str {
    label
        .strip_suffix("(Recommended)")
        .map_or(label, str::trim_end)
}
