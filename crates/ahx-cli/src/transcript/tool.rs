//! 工具调用块：标题、输出和状态底色，各工具的写法同 Pi 的 renderers。

use super::{
    Env,
    block::{Block, EXPAND_KEY},
};
use crate::{
    text::{Highlighter, language_of, line_width, plain, render_diff, truncate, wrap_spans},
    theme::{Theme, Token},
};
use ahx_host::{
    tool_view,
    view::{Call, Lead, Output, Part, Role, Row},
};
use ratatui::text::{Line, Span};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// 读这些文件时只写文件名，不当作普通读取。
const RESOURCE_FILES: [&str; 5] = [
    "AGENTS.override.md",
    "AGENTS.md",
    "AGENTS.MD",
    "CLAUDE.md",
    "CLAUDE.MD",
];

const DEFAULT_LIMIT_BYTES: u64 = 50 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolStatus {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug)]
pub(crate) struct ToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: Value,
    pub(crate) status: ToolStatus,
    /// 结果，执行中时是到目前为止的输出。
    pub(crate) output: Option<ToolOutput>,
    /// 从历史恢复的调用没有开始时间。
    pub(crate) started: Option<Instant>,
    pub(crate) took: Option<Duration>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ToolOutput {
    pub(crate) text: String,
    pub(crate) details: Value,
}

impl ToolCall {
    /// 需要每秒刷新用时。
    pub(super) fn ticking(&self) -> bool {
        self.status == ToolStatus::Running && self.name == "bash" && self.started.is_some()
    }

    pub(super) fn render(&self, env: &Env<'_>) -> Vec<Line<'static>> {
        let mut block = Block::new(env.theme, env.width);
        let mut painter = Painter {
            call: self,
            env,
            expanded: env.expanded,
            block: &mut block,
        };
        match self.name.as_str() {
            "bash" => painter.bash(),
            "read" => painter.read(),
            "write" => painter.write(),
            "edit" => painter.edit(),
            "grep" => painter.grep(),
            "find" => painter.find(),
            "ls" => painter.ls(),
            name => match tool_view(name).map(|view| view(&self.call(env.expanded))) {
                Some(Some(rows)) => painter.given(&rows),
                Some(None) => return Vec::new(),
                None => painter.other(),
            },
        }
        block.filled(match self.status {
            ToolStatus::Running => Token::ToolPendingBg,
            ToolStatus::Done => Token::ToolSuccessBg,
            ToolStatus::Failed => Token::ToolErrorBg,
        })
    }

    /// 交给插件看的样子。
    fn call(&self, expanded: bool) -> Call<'_> {
        Call {
            arguments: &self.arguments,
            output: self.output.as_ref().map(|output| Output {
                text: &output.text,
                details: &output.details,
            }),
            failed: self.status == ToolStatus::Failed,
            expanded,
        }
    }

    /// 参数里的字符串；没写时为空串，类型不对时为 None。
    fn argument(&self, key: &str) -> Option<&str> {
        match self.arguments.get(key) {
            None | Some(Value::Null) => Some(""),
            Some(value) => value.as_str(),
        }
    }

    fn detail(&self, key: &str) -> &Value {
        self.output
            .as_ref()
            .map_or(&Value::Null, |output| &output.details[key])
    }
}

struct Painter<'a, 'b> {
    call: &'a ToolCall,
    env: &'a Env<'a>,
    expanded: bool,
    block: &'a mut Block<'b>,
}

impl Painter<'_, '_> {
    fn theme(&self) -> &Theme {
        self.env.theme
    }

    fn span(&self, text: impl Into<String>, token: Token) -> Span<'static> {
        Span::styled(plain(&text.into()), self.theme().fg(token))
    }

    fn title(&self, text: &str) -> Span<'static> {
        Span::styled(plain(text), self.theme().bold(Token::ToolTitle))
    }

    fn invalid(&self) -> Span<'static> {
        self.span("[invalid arg]", Token::Error)
    }

    /// 路径，家目录写成 `~`；没给时用 `fallback`，也没有就写 `...`。
    fn path(&self, fallback: &str) -> Span<'static> {
        match self.call.argument("path") {
            None => self.invalid(),
            Some("") if fallback.is_empty() => self.span("...", Token::ToolOutput),
            Some("") => self.span(fallback, Token::Accent),
            Some(path) => self.span(self.env.shorten(path), Token::Accent),
        }
    }

    fn output(&self) -> String {
        self.call
            .output
            .as_ref()
            .map(|output| plain(&output.text))
            .unwrap_or_default()
    }

    fn failed(&self) -> bool {
        self.call.status == ToolStatus::Failed
    }

    fn warning(&mut self, parts: &[String], separator: &str) {
        if !parts.is_empty() {
            let text = format!("[{}]", parts.join(separator));
            self.block.text(&text, Token::Warning);
        }
    }

    /// 输出的前 `limit` 行；展开时全部列出。
    fn first_lines(&mut self, text: &str, limit: usize) {
        let lines: Vec<&str> = text.split('\n').collect();
        let shown = if self.expanded {
            lines.len()
        } else {
            lines.len().min(limit)
        };
        let styled = lines[..shown]
            .iter()
            .map(|line| Line::from(self.span(*line, Token::ToolOutput)))
            .collect();
        self.block.head(styled, lines.len() - shown, None);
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

    fn bash(&mut self) {
        let mut lines: Vec<Line<'static>> = match self.call.argument("command") {
            None => vec![Line::from(vec![self.title("$ "), self.invalid()])],
            Some("") => vec![Line::from(vec![
                self.title("$ "),
                self.span("...", Token::ToolOutput),
            ])],
            Some(command) => format!("$ {command}")
                .split('\n')
                .map(|line| Line::from(self.title(line)))
                .collect(),
        };
        if let Some(timeout) = number(&self.call.arguments["timeout"]).filter(|value| *value != 0.0)
            && let Some(last) = lines.last_mut()
        {
            last.push_span(self.span(format!(" (timeout {timeout}s)"), Token::Muted));
        }
        self.block.lines(lines);
        if self.call.output.is_none() {
            return;
        }

        let output = self.output();
        let mut output = output.trim();
        let file = self.call.detail("fullOutputPath").as_str();
        let error = self.call.detail("fullOutputError").as_str();
        // 给模型看的末尾说明与下面的警告重复，去掉。
        if self.call.status != ToolStatus::Running
            && self.call.detail("truncation")["truncated"] == true
            && let Some(marker) = file.or(error)
            && output.ends_with(']')
            && let Some(start) = output.rfind("\n\n[")
            && output[start..].contains(marker)
        {
            output = output[..start].trim_end();
        }
        if !output.is_empty() {
            let lines = output
                .split('\n')
                .map(|line| Line::from(self.span(line, Token::ToolOutput)))
                .collect();
            let limit = if self.expanded { None } else { Some(5) };
            self.block.gap().tail(lines, limit);
        }
        let mut warnings = Vec::new();
        if let Some(path) = file {
            warnings.push(format!("Full output: {path}"));
        } else if let Some(error) = error {
            warnings.push(format!("Could not save the full output: {error}"));
        }
        let truncation = self.call.detail("truncation");
        if truncation["truncated"] == true {
            let shown = &truncation["outputLines"];
            warnings.push(if truncation["truncatedBy"] == "lines" {
                let total = &truncation["totalLines"];
                format!("Truncated: showing {shown} of {total} lines")
            } else {
                let limit = self.truncated_by_size().unwrap_or_default();
                format!("Truncated: {shown} lines shown ({limit})")
            });
        }
        if !warnings.is_empty() {
            self.block.gap();
            self.warning(&warnings, ". ");
        }
        let timer = match (self.call.took, self.call.started) {
            (Some(took), _) => format!("Took {}", duration(took)),
            (None, Some(started)) if self.call.status == ToolStatus::Running => {
                format!("Elapsed {}", duration(started.elapsed()))
            }
            _ => return,
        };
        self.block.gap().text(&timer, Token::Muted);
    }
}

// 文件和搜索工具
impl Painter<'_, '_> {
    fn read(&mut self) {
        let range = self.span(self.line_range(), Token::Warning);
        let title = match self.compact_read() {
            Some((label, name)) => {
                let hint = self.span(format!(" ({EXPAND_KEY} to expand)"), Token::Dim);
                vec![label, Span::raw(" "), name, range, hint]
            }
            None => vec![self.title("read"), Span::raw(" "), self.path(""), range],
        };
        self.block.line(title);
        if self.call.output.is_none() || !(self.expanded || self.failed()) {
            return;
        }

        let output = self.output();
        self.block.gap();
        let language = self
            .call
            .argument("path")
            .filter(|_| !self.failed())
            .and_then(language_of);
        self.code(
            output.trim_end_matches('\n'),
            language.as_deref(),
            10,
            false,
        );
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
        self.warning(&[warning], "");
    }

    /// 技能和约定文件只写名字，例如 `[skill] review`、`read resource AGENTS.md`。
    fn compact_read(&self) -> Option<(Span<'static>, Span<'static>)> {
        if self.expanded {
            return None;
        }
        let path = self
            .env
            .absolute(self.call.argument("path").filter(|p| !p.is_empty())?);
        let name = path.file_name()?.to_str()?;
        if name == "SKILL.md" {
            let skill = path.parent()?.file_name()?.to_str()?;
            let label = super::block::label(self.theme(), "skill");
            return Some((label, self.span(skill, Token::CustomMessageText)));
        }
        RESOURCE_FILES.contains(&name).then(|| {
            let shown = path.strip_prefix(self.env.workspace).unwrap_or(&path);
            let shown = self.span(shown.display().to_string(), Token::Accent);
            (self.title("read resource"), shown)
        })
    }

    /// `:起始行-结束行`，没有写 offset 和 limit 时为空。
    fn line_range(&self) -> String {
        let [offset, limit] = ["offset", "limit"].map(|key| &self.call.arguments[key]);
        if offset.is_null() && limit.is_null() {
            return String::new();
        }
        let start = if offset.is_null() {
            Some(1.0)
        } else {
            number(offset)
        };
        match (start, number(limit)) {
            (Some(start), None) if limit.is_null() => format!(":{start}"),
            (Some(start), Some(count)) => format!(":{start}-{}", start + count - 1.0),
            _ => String::new(),
        }
    }

    fn write(&mut self) {
        self.block
            .line(vec![self.title("write"), Span::raw(" "), self.path("")]);
        match self.call.argument("content") {
            None => {
                let message = "[invalid content arg - expected string]";
                self.block.gap().text(message, Token::Error);
            }
            Some("") => {}
            Some(content) => {
                let language = self.call.argument("path").and_then(language_of);
                let content = plain(content);
                self.block.gap();
                self.code(
                    content.trim_end_matches('\n'),
                    language.as_deref(),
                    10,
                    true,
                );
            }
        }
        self.error_text();
    }

    fn edit(&mut self) {
        self.block
            .line(vec![self.title("edit"), Span::raw(" "), self.path("")]);
        if let Some(diff) = self.call.detail("diff").as_str() {
            let lines = render_diff(&plain(diff), self.theme());
            self.block.gap().lines(lines);
        }
        self.error_text();
    }

    fn error_text(&mut self) {
        let output = self.output();
        if self.failed() && !output.is_empty() {
            self.block.gap().text(&output, Token::Error);
        }
    }

    /// 按语言上色的前 `limit` 行；认不出语言时用工具输出的颜色。只处理要显示的部分，大文件也不慢。
    fn code(&mut self, source: &str, language: Option<&str>, limit: usize, total: bool) {
        let lines: Vec<&str> = source.split('\n').collect();
        let shown = if self.expanded {
            lines.len()
        } else {
            lines.len().min(limit)
        };
        let styled = match language {
            Some(language) => {
                let source = lines[..shown].join("\n");
                Highlighter::default().highlight(&source, language, self.theme())
            }
            None => lines[..shown]
                .iter()
                .map(|line| Line::from(self.span(*line, Token::ToolOutput)))
                .collect(),
        };
        let count = lines.len();
        self.block
            .head(styled, count - shown, total.then_some(count));
    }

    fn grep(&mut self) {
        let pattern = match self.call.argument("pattern") {
            Some(pattern) => self.span(format!("/{pattern}/"), Token::Accent),
            None => self.invalid(),
        };
        let mut place = vec![self.span(" in ", Token::ToolOutput), self.directory()];
        if let Some(glob) = self.call.argument("glob").filter(|glob| !glob.is_empty()) {
            place.push(self.span(format!(" ({glob})"), Token::ToolOutput));
        }
        if let Some(limit) = shown_number(&self.call.arguments["limit"]) {
            place.push(self.span(format!(" limit {limit}"), Token::ToolOutput));
        }
        self.search("grep", pattern, place, 15, ("matchLimitReached", "matches"));
    }

    fn find(&mut self) {
        let pattern = match self.call.argument("pattern") {
            Some(pattern) => self.span(pattern, Token::Accent),
            None => self.invalid(),
        };
        let mut place = vec![self.span(" in ", Token::ToolOutput), self.directory()];
        place.extend(self.limit_note());
        self.search(
            "find",
            pattern,
            place,
            20,
            ("resultLimitReached", "results"),
        );
    }

    fn ls(&mut self) {
        let place = self.limit_note().into_iter().collect();
        self.search(
            "ls",
            self.path("."),
            place,
            20,
            ("entryLimitReached", "entries"),
        );
    }

    fn directory(&self) -> Span<'static> {
        match self.call.argument("path") {
            None => self.invalid(),
            Some("") => self.span(".", Token::ToolOutput),
            Some(path) => self.span(self.env.shorten(path), Token::ToolOutput),
        }
    }

    fn limit_note(&self) -> Option<Span<'static>> {
        let limit = shown_number(&self.call.arguments["limit"])?;
        Some(self.span(format!(" (limit {limit})"), Token::ToolOutput))
    }

    /// 搜索类工具：标题、前几行结果，以及碰到了哪些上限。
    fn search(
        &mut self,
        name: &str,
        subject: Span<'static>,
        rest: Vec<Span<'static>>,
        limit: usize,
        (reached, unit): (&str, &str),
    ) {
        let mut title = vec![self.title(name), Span::raw(" "), subject];
        title.extend(rest);
        self.block.line(title);

        let output = self.output();
        let output = output.trim();
        if !output.is_empty() {
            self.block.gap();
            self.first_lines(output, limit);
        }
        let mut warnings = Vec::new();
        if let Some(count) = self.call.detail(reached).as_u64() {
            warnings.push(format!("Truncated: {count} {unit} limit"));
        }
        warnings.extend(self.truncated_by_size());
        if self.call.detail("linesTruncated") == true {
            warnings.push("some lines truncated".into());
        }
        if let Some(first) = warnings.first_mut()
            && !first.starts_with("Truncated")
        {
            first.insert_str(0, "Truncated: ");
        }
        if output.is_empty() && !warnings.is_empty() {
            self.block.gap();
        }
        self.warning(&warnings, ", ");
    }
}

// 插件给的内容和没有专门写法的工具
impl Painter<'_, '_> {
    /// 插件给的几行文字，在这里折行、对齐和上色。
    fn given(&mut self, rows: &[Row]) {
        let width = self.block.width();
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
                    Line::from(vec![
                        Span::raw("  "),
                        label,
                        Span::raw(" ".repeat(missing + 2)),
                    ])
                }
                Lead::Under => blank(indent),
            };
            indent = line_width(&lead);

            let text: Vec<_> = row.text.iter().map(|part| self.part(part)).collect();
            let lines = if row.wraps {
                wrap_spans(&text, width.saturating_sub(indent).max(1))
            } else {
                vec![Line::from(text)]
            };
            let mut lead = Some(lead);
            self.block.rows(lines.into_iter().map(|text| {
                let mut line = lead.take().unwrap_or_else(|| blank(indent));
                line.spans.extend(text.spans);
                truncate(&line, width, "…")
            }));
        }
    }

    fn part(&self, part: &Part) -> Span<'static> {
        let token = match part.role {
            Role::Plain => return Span::raw(plain(&part.text)),
            Role::Title => return self.title(&part.text),
            Role::Accent => Token::Accent,
            Role::Muted => Token::Muted,
            Role::Dim => Token::Dim,
            Role::Output => Token::ToolOutput,
            Role::Success => Token::Success,
            Role::Error => Token::Error,
        };
        self.span(part.text.as_str(), token)
    }

    /// 工具名加参数，例如 `fetch url="https://a.b"`；展开时每个参数一行。
    fn other(&mut self) {
        let name = self.title(&self.call.name);
        let arguments: Vec<(String, &Value)> = match &self.call.arguments {
            Value::Null => Vec::new(),
            Value::Object(fields) => fields.iter().map(|(k, v)| (k.clone(), v)).collect(),
            other => vec![("args".into(), other)],
        };
        if self.expanded {
            self.block.line(vec![name]);
            for (key, value) in arguments {
                let text = match value.as_str() {
                    Some(text) => text.to_owned(),
                    None => serde_json::to_string_pretty(value).unwrap_or_default(),
                };
                let text = plain(&text).replace('\n', "\n    ");
                self.block.text(&format!("  {key}: {text}"), Token::Muted);
            }
        } else if arguments.is_empty() {
            self.block.line(vec![name]);
        } else {
            let pairs: Vec<String> = arguments
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect();
            let mut pairs = pairs.join(" ");
            if pairs.chars().count() > 100 {
                pairs = pairs.chars().take(97).collect::<String>() + "...";
            }
            let pairs = self.span(format!(" {pairs}"), Token::Muted);
            self.block.line(vec![name, pairs]);
        }
        let output = self.output();
        if !output.is_empty() {
            self.first_lines(&output, 10);
        }
    }
}

/// 数字，或者写成字符串的数字；模型两种都会给。
fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|number: &f64| number.is_finite())
}

fn shown_number(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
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

/// 一分钟内写 `4.2s`，之后写 `1m 30s`、`2h 3m 4s`。
pub(crate) fn duration(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    if seconds < 60 {
        format!("{:.1}s", time.as_secs_f64())
    } else if hours == 0 {
        format!("{minutes}m {}s", seconds % 60)
    } else {
        format!("{hours}h {minutes}m {}s", seconds % 60)
    }
}

/// 家目录写成 `~`。
pub(super) fn shorten(path: &str, home: Option<&Path>) -> String {
    match home.and_then(|home| Path::new(path).strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.to_owned(),
    }
}
