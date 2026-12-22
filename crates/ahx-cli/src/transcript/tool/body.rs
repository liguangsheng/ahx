//! 展开后接在标题下面的内容，以及插件给的几行。

use super::{title::split_status, *};
use crate::text::{Highlighter, language_of, render_diff, truncate, wrap_spans};
use ahx_host::view::{Lead, Row};

const DEFAULT_LIMIT_BYTES: u64 = 50 * 1024;

impl Painter<'_> {
    pub(super) fn body(&self, block: &mut Block<'_>) {
        match self.call.name.as_str() {
            "bash" => self.command_output(block),
            "read" => self.file(block),
            "write" => self.written(block),
            "edit" => self.edited(block),
            "grep" => self.results(block, ("matchLimitReached", "matches")),
            "find" => self.results(block, ("resultLimitReached", "results")),
            "ls" => self.results(block, ("entryLimitReached", "entries")),
            _ => self.anything(block),
        }
    }

    fn all_output(&self) -> String {
        let output = self.call.output.as_ref();
        output.map(|output| plain(&output.text)).unwrap_or_default()
    }

    fn output_lines(&self, block: &mut Block<'_>, text: &str) {
        if !text.is_empty() {
            block.text(text, Token::ToolOutput);
        }
    }

    fn truncated_by_size(&self) -> Option<String> {
        let truncation = self.call.detail("truncation");
        (truncation["truncated"] == true).then(|| {
            let bytes = truncation["maxBytes"]
                .as_u64()
                .unwrap_or(DEFAULT_LIMIT_BYTES);
            format!("{} limit", size(bytes))
        })
    }

    fn command_output(&self, block: &mut Block<'_>) {
        let output = self.all_output();
        let (output, status) = if self.failed() {
            split_status(&output)
        } else {
            (output.as_str(), None)
        };
        let mut output = output.trim_end().trim_start_matches('\n');
        let file = self.call.detail("fullOutputPath").as_str();
        let error = self.call.detail("fullOutputError").as_str();
        // 给模型看的末尾说明与下面的提醒重复，去掉。
        if self.call.status != ToolStatus::Running
            && self.call.detail("truncation")["truncated"] == true
            && let Some(marker) = file.or(error)
            && output.ends_with(']')
            && let Some(start) = output.rfind("\n\n[")
            && output[start..].contains(marker)
        {
            output = output[..start].trim_end();
        }
        self.output_lines(block, output);

        let truncation = self.call.detail("truncation");
        if truncation["truncated"] == true {
            let shown = &truncation["outputLines"];
            let warning = if truncation["truncatedBy"] == "lines" {
                let total = &truncation["totalLines"];
                format!("Truncated: showing {shown} of {total} lines")
            } else {
                let limit = self.truncated_by_size().unwrap_or_default();
                format!("Truncated: {shown} lines shown ({limit})")
            };
            block.text(&warning, Token::Warning);
        }
        if let Some(path) = file {
            block.text(&format!("Full output: {path}"), Token::Warning);
        } else if let Some(error) = error {
            let warning = format!("Could not save the full output: {error}");
            block.text(&warning, Token::Warning);
        }
        if let Some(status) = status {
            block.text(&status, Token::Error);
        }
    }

    fn file(&self, block: &mut Block<'_>) {
        let output = self.all_output();
        if self.failed() {
            block.text(output.trim_end(), Token::Error);
            return;
        }
        if self.call.output.is_none() {
            return;
        }
        let language = self.call.argument("path").and_then(language_of);
        self.code(block, output.trim_end_matches('\n'), language.as_deref());
        let truncation = self.call.detail("truncation");
        if truncation["truncated"] != true {
            return;
        }
        let limit = self.truncated_by_size().unwrap_or_default();
        let (shown, total) = (&truncation["outputLines"], &truncation["totalLines"]);
        let warning = if truncation["firstLineExceedsLimit"] == true {
            format!("First line exceeds {limit}")
        } else if truncation["truncatedBy"] == "lines" {
            let limit = truncation["maxLines"].as_u64().unwrap_or(2000);
            format!("Truncated: showing {shown} of {total} lines ({limit} line limit)")
        } else {
            format!("Truncated: {shown} lines shown ({limit})")
        };
        block.text(&warning, Token::Warning);
    }

    fn written(&self, block: &mut Block<'_>) {
        match self.call.argument("content") {
            None => {
                let message = "[invalid content arg - expected string]";
                block.text(message, Token::Error);
            }
            Some("") => {}
            Some(content) => {
                let language = self.call.argument("path").and_then(language_of);
                let content = plain(content);
                self.code(block, content.trim_end_matches('\n'), language.as_deref());
            }
        }
        self.error_text(block);
    }

    fn edited(&self, block: &mut Block<'_>) {
        if let Some(diff) = self.call.detail("diff").as_str() {
            block.lines(render_diff(&plain(diff), self.env.theme));
        }
        self.error_text(block);
    }

    fn error_text(&self, block: &mut Block<'_>) {
        let output = self.all_output();
        if self.failed() && !output.is_empty() {
            block.text(output.trim_end(), Token::Error);
        }
    }

    /// 按语言上色；认不出语言时用工具输出的颜色。
    fn code(&self, block: &mut Block<'_>, source: &str, language: Option<&str>) {
        let Some(language) = language else {
            self.output_lines(block, source);
            return;
        };
        let theme = self.env.theme;
        block.lines(Highlighter::default().highlight(source, language, theme));
    }
}

impl Painter<'_> {
    /// 搜索类工具：全部结果，以及碰到了哪些上限。
    fn results(&self, block: &mut Block<'_>, (reached, unit): (&str, &str)) {
        let output = self.all_output();
        if self.failed() {
            block.text(output.trim_end(), Token::Error);
            return;
        }
        self.output_lines(block, output.trim_matches('\n'));
        let mut warnings = Vec::new();
        if let Some(count) = self.call.detail(reached).as_u64() {
            warnings.push(format!("{count} {unit} limit"));
        }
        warnings.extend(self.truncated_by_size());
        if self.call.detail("linesTruncated") == true {
            warnings.push("some lines truncated".into());
        }
        if !warnings.is_empty() {
            let warning = format!("Truncated: {}", warnings.join(", "));
            block.text(&warning, Token::Warning);
        }
    }

    /// 没有专门写法的工具：参数一项一行，然后是输出。
    fn anything(&self, block: &mut Block<'_>) {
        let arguments: Vec<(&str, &Value)> = match &self.call.arguments {
            Value::Null => Vec::new(),
            Value::Object(fields) => fields.iter().map(|(k, v)| (k.as_str(), v)).collect(),
            other => vec![("args", other)],
        };
        for (key, value) in arguments {
            let text = match value.as_str() {
                Some(text) => text.to_owned(),
                None => serde_json::to_string_pretty(value).unwrap_or_default(),
            };
            let text = plain(&text).replace('\n', "\n  ");
            block.text(&format!("{key}: {text}"), Token::Dim);
        }
        let output = self.all_output();
        let token = if self.failed() {
            Token::Error
        } else {
            Token::ToolOutput
        };
        if !output.is_empty() {
            block.text(output.trim_end(), token);
        }
    }

    /// 插件给的几行文字，在这里折行、对齐和上色。
    pub(super) fn given(&self, block: &mut Block<'_>, rows: &[Row]) {
        let room = block.width();
        let labels = rows.iter().map(|row| match &row.lead {
            Lead::Label(part) => line_width(&self.part(part).into()),
            _ => 0,
        });
        let label_width = labels.max().unwrap_or(0);
        let blank = |columns| Line::raw(" ".repeat(columns));

        let mut indent = 0;
        for row in rows {
            let lead = match &row.lead {
                Lead::None => Line::default(),
                Lead::Mark(part) => self.part(part).into(),
                Lead::Label(part) => {
                    let label = self.part(part);
                    let missing = label_width - line_width(&label.clone().into());
                    Line::from(vec![label, Span::raw(" ".repeat(missing + 2))])
                }
                Lead::Under => blank(indent),
            };
            indent = line_width(&lead);

            let text: Vec<_> = row.text.iter().map(|part| self.part(part)).collect();
            let lines = if row.wraps {
                wrap_spans(&text, room.saturating_sub(indent).max(1))
            } else {
                vec![Line::from(text)]
            };
            let mut lead = Some(lead);
            block.rows(lines.into_iter().map(|text| {
                let mut line = lead.take().unwrap_or_else(|| blank(indent));
                line.spans.extend(text.spans);
                truncate(&line, room, "…")
            }));
        }
    }
}

/// `512B`、`50.0KB`、`1.5MB`。
#[allow(clippy::cast_precision_loss)]
fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes}B"),
        1024..1_048_576 => format!("{:.1}KB", bytes as f64 / 1024.0),
        _ => format!("{:.1}MB", bytes as f64 / 1_048_576.0),
    }
}
