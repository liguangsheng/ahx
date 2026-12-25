//! 展开后接在标题下面的内容，以及插件给的几行。

use super::{title::split_status, *};
use crate::text::{Highlighter, language_of, render_diff, truncate, wrap_spans};
use ahx_host::view::{Inside, Lead, Row};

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
        block.lines(self.code(output.trim_end_matches('\n')));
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
            _ if self.diff(block) => {}
            None => {
                let message = "[invalid content arg - expected string]";
                block.text(message, Token::Error);
            }
            Some(content) => {
                block.lines(self.code(plain(content).trim_end_matches('\n')));
            }
        }
        self.error_text(block);
    }

    fn edited(&self, block: &mut Block<'_>) {
        self.diff(block);
        self.error_text(block);
    }

    /// 列出改了哪里；没有 diff 时返回 false。
    fn diff(&self, block: &mut Block<'_>) -> bool {
        let Some(diff) = self.call.detail("diff").as_str() else {
            return false;
        };
        let diff = plain(without_outer_gaps(diff));
        if !diff.is_empty() {
            let width = block.width();
            block.rows(render_diff(&diff, width, self.env.theme));
        }
        true
    }

    /// 改动平时列出的内容：diff 全部列出，新建的文件只列开头。
    /// 返回末尾有没有说明省略了多少的一行。
    pub(super) fn glance(&self, block: &mut Block<'_>) -> bool {
        let Some(Written::Whole(content)) = self.call.written() else {
            self.diff(block);
            return false;
        };
        let total = lines_of(content).count();
        let head = lines_of(content).take(HEAD_LINES + 1).map(plain);
        let head = self.code(&head.collect::<Vec<_>>().join("\n"));
        block.head(&head, total, HEAD_LINES)
    }

    fn error_text(&self, block: &mut Block<'_>) {
        let output = self.all_output();
        if self.failed() && !output.is_empty() {
            block.text(output.trim_end(), Token::Error);
        }
    }

    /// 文件内容按语言上色；认不出语言时用工具输出的颜色。
    fn code(&self, source: &str) -> Vec<Line<'static>> {
        let theme = self.env.theme;
        if source.is_empty() {
            return Vec::new();
        }
        match self.call.argument("path").and_then(language_of) {
            Some(language) => Highlighter::default().highlight(source, &language, theme),
            None => {
                let style = theme.fg(Token::ToolOutput);
                let lines = source.split('\n');
                lines
                    .map(|line| Line::styled(line.to_owned(), style))
                    .collect()
            }
        }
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
    /// 返回点哪一行进到哪里去看。
    pub(super) fn given(&self, block: &mut Block<'_>, rows: &[Row]) -> Option<(usize, Inside)> {
        let room = block.width();
        let mut inside = None;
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

            if let Some(there) = &row.inside {
                inside = Some((block.len(), there.clone()));
            }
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
        inside
    }
}

/// 去掉 diff 头尾的省略号，有行号就知道是哪一段；中间的隔开相距较远的几处，留着。
fn without_outer_gaps(diff: &str) -> &str {
    let gap = |line: &str| line.trim_start() == "...";
    let diff = match diff.split_once('\n') {
        Some((first, rest)) if gap(first) => rest,
        _ => diff,
    };
    match diff.rsplit_once('\n') {
        Some((rest, last)) if gap(last) => rest,
        _ => diff,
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
