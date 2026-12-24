//! 一步的标题：工具名、做在什么上、增删数和结果。

use super::super::turn::change_counts;
use super::*;
use crate::text::{clip_path, truncate, wrap};
use ratatui::style::Stylize;

/// 放不下时结果至少留这么多列，再少就不写。
const MIN_RESULT: usize = 8;
/// 结果和前面的字隔几列。
const RESULT_GAP: usize = 2;

#[derive(Default)]
pub(super) struct Title {
    name: Vec<Span<'static>>,
    target: Target,
    counts: Vec<Span<'static>>,
    result: Option<Span<'static>>,
}

/// 做在什么上，放不下时截短。
enum Target {
    /// 从头部省略，保住文件名。
    Path(String, Style),
    /// 从末尾省略。
    Text(Vec<Span<'static>>),
}

impl Default for Target {
    fn default() -> Self {
        Self::Text(Vec::new())
    }
}

impl Target {
    fn into_spans(self) -> Vec<Span<'static>> {
        match self {
            Self::Path(path, style) => vec![Span::styled(path, style)],
            Self::Text(spans) => spans,
        }
    }

    fn width(&self) -> usize {
        match self {
            Self::Path(path, _) => width(path),
            Self::Text(spans) => spans_width(spans),
        }
    }

    fn clipped(self, room: usize) -> Vec<Span<'static>> {
        match self {
            Self::Path(path, style) => vec![Span::styled(clip_path(&path, room), style)],
            Self::Text(spans) => truncate(&Line::from(spans), room, "…").spans,
        }
    }
}

impl Title {
    /// 平时只占一行；展开时写全，放不下就折行。
    pub(super) fn rows(self, room: usize, expanded: bool, theme: &Theme) -> Vec<Line<'static>> {
        if expanded {
            self.whole(room)
        } else {
            vec![self.one_line(room, theme)]
        }
    }

    /// 只有工具名和做在什么上，不带样式。
    pub(super) fn brief(self) -> String {
        let target = one_row(self.target.into_spans());
        let text = |spans: &[Span<'_>]| -> String {
            spans.iter().map(|span| span.content.as_ref()).collect()
        };
        let text = format!("{} {}", text(&self.name), text(&target));
        text.trim_end().to_owned()
    }

    fn one_line(self, width: usize, theme: &Theme) -> Line<'static> {
        let fixed = spans_width(&self.name) + 1 + spans_width(&self.counts);
        let room = width.saturating_sub(fixed);
        let wanted = self.result.as_ref();
        let wanted = wanted.map_or(0, |result| line_width(&result.clone().into()) + RESULT_GAP);
        // 都放得下时各写各的；放不下时结果最多占四成，其余留给前面。
        let spare = room.saturating_sub(self.target.width());
        let mut for_result = wanted.min(spare.max(room * 2 / 5));
        if for_result < wanted.min(MIN_RESULT + RESULT_GAP) {
            for_result = 0;
        }

        let mut spans = self.name;
        let target = one_row(self.target.clipped(room - for_result));
        if spans_width(&target) > 0 {
            spans.push(Span::raw(" "));
            spans.extend(target);
        }
        spans.extend(self.counts);
        if let Some(result) = self.result.filter(|_| for_result > 0) {
            let result = truncate(&result.into(), for_result - RESULT_GAP, "…");
            spans.push(Span::raw(" ".repeat(RESULT_GAP)));
            spans.extend(result.spans);
        }
        // 窗口窄到连工具名都放不下。
        let line = truncate(&Line::from(spans), width, "…");
        dim_ellipsis(line, theme)
    }

    /// 折出来的行对齐到工具名后面；命令里的换行照样换行。
    fn whole(self, width: usize) -> Vec<Line<'static>> {
        let indent = spans_width(&self.name) + 1;
        let mut spans = self.target.into_spans();
        spans.extend(self.counts);
        let room = width.saturating_sub(indent).max(1);
        let mut lead = Some(self.name);
        crate::text::wrap_spans(&spans, room)
            .into_iter()
            .map(|row| {
                let mut line = Line::default();
                match lead.take() {
                    Some(name) => {
                        line.spans.extend(name);
                        line.push_span(" ");
                    }
                    None => line.push_span(" ".repeat(indent)),
                }
                line.spans.extend(row.spans);
                line
            })
            .flat_map(|line| wrap(&line, width))
            .collect()
    }
}

/// 搜索词之类的参数里可能有换行，写在一行里时换成空格。
fn one_row(mut spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    for span in &mut spans {
        if span.content.contains('\n') {
            span.content = span.content.replace('\n', " ").into();
        }
    }
    spans
}

/// 省略号不带样式，跟着正文会显得太亮。
fn dim_ellipsis(mut line: Line<'static>, theme: &Theme) -> Line<'static> {
    for span in &mut line.spans {
        if span.content == "…" {
            span.style = theme.fg(Token::Dim);
        }
    }
    line
}

fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| width(&span.content)).sum()
}

impl Painter<'_> {
    pub(super) fn title(&self, record: Option<&Record>) -> Title {
        if let Some(record) = record {
            return self.given_title(record);
        }
        let mut title = match self.call.name.as_str() {
            "bash" => self.command(),
            "read" => self.read(),
            "write" => self.on_path("Write", ""),
            "edit" => self.on_path("Edit", ""),
            "grep" => self.search("Grep", ("matchLimitReached", "match")),
            "find" => self.search("Find", ("resultLimitReached", "file")),
            "ls" => self.list(),
            _ => self.other(),
        };
        if let Some(change) = self.call.change() {
            title.counts = change_counts(change.added, change.removed, self.env.theme);
            title.counts.insert(0, Span::raw(" "));
        }
        if self.failed() && title.result.is_none() {
            title.result = self
                .first_line()
                .map(|reason| self.span(reason, Token::Error));
        }
        title
    }

    fn named(&self, name: &str, target: Target) -> Title {
        Title {
            name: vec![Span::styled(plain(name), self.env.theme.bold(self.tone()))],
            target,
            ..Title::default()
        }
    }

    fn text(&self, text: impl Into<String>) -> Span<'static> {
        self.span(text, self.tone())
    }

    fn invalid(&self) -> Target {
        Target::Text(vec![self.span("[invalid arg]", Token::Error)])
    }

    /// 参数里的路径，后面接 `suffix`，例如 `:5-7`。
    fn path(&self, suffix: &str) -> Target {
        match self.call.argument("path") {
            None => self.invalid(),
            Some("") => Target::Text(vec![self.text("...")]),
            Some(path) => {
                let path = plain(&self.env.shorten(path)).replace('\n', " ");
                Target::Path(path + suffix, self.env.theme.fg(self.tone()))
            }
        }
    }

    fn on_path(&self, name: &str, suffix: &str) -> Title {
        self.named(name, self.path(suffix))
    }

    fn output(&self) -> &str {
        self.call.output.as_ref().map_or("", |output| &output.text)
    }

    fn first_line(&self) -> Option<String> {
        let mut lines = self.output().lines().map(plain);
        lines.find(|line| !line.trim().is_empty())
    }
}

// 各个工具
impl Painter<'_> {
    /// `$ cargo test`，结果取输出的最后一行。
    fn command(&self) -> Title {
        let mut target = match self.call.argument("command") {
            None => vec![self.span("[invalid arg]", Token::Error)],
            Some("") => vec![self.text("...")],
            Some(command) if self.env.open() => vec![self.text(command.trim_end())],
            Some(command) => vec![self.text(first_line(command.trim()))],
        };
        let timeout = number(&self.call.arguments["timeout"]).filter(|seconds| *seconds != 0.0);
        if self.env.open()
            && let Some(seconds) = timeout
        {
            target.push(self.span(format!(" (timeout {seconds}s)"), Token::Dim));
        }
        Title {
            name: vec![self.text("$")],
            target: Target::Text(target),
            result: self.command_result(),
            ..Title::default()
        }
    }

    fn command_result(&self) -> Option<Span<'static>> {
        // 等到一半用户插了话，它转到后台接着跑，输出里是对模型的说明。
        if self.call.detail("state") == "background" {
            return Some(self.span("in background", Token::Dim));
        }
        let (output, status) = if self.failed() {
            split_status(self.output())
        } else {
            (self.output(), None)
        };
        let last = output.lines().rev().map(plain).find(|line| {
            let line = line.trim();
            !line.is_empty() && line != "(no output)" && !line.starts_with("[Showing ")
        });
        let last = last.map(|line| line.trim().to_owned());
        let token = if self.failed() {
            Token::Error
        } else {
            Token::Dim
        };
        let parts: Vec<String> = status.into_iter().chain(last).collect();
        (!parts.is_empty()).then(|| self.span(parts.join(" · "), token))
    }

    fn read(&self) -> Title {
        let mut title = match self.skill() {
            Some(name) => self.named("Skill", Target::Text(vec![self.text(name)])),
            None => self.on_path("Read", &self.line_range()),
        };
        // 图片写类型，例如 `image/png`。
        let image = self.output().strip_prefix("Read image file [");
        title.result = image
            .and_then(|rest| rest.split(']').next())
            .map(|kind| self.span(kind, Token::Dim));
        title
    }

    /// 读的是技能时写技能名，例如 `skills/review/SKILL.md` 写成 `review`；展开后写路径。
    fn skill(&self) -> Option<String> {
        if self.env.open() {
            return None;
        }
        let path = self.call.argument("path").filter(|path| !path.is_empty())?;
        let path = self.env.absolute(path);
        let name = path.parent()?.file_name()?.to_str()?;
        (path.file_name()? == "SKILL.md").then(|| name.to_owned())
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

    /// `Grep /foo/ in src (*.rs)`；没写目录时就是工作区。
    fn search(&self, name: &str, (capped, unit): (&str, &str)) -> Title {
        let grep = name == "Grep";
        let mut target = vec![match self.call.argument("pattern") {
            Some(pattern) if grep => self.text(format!("/{pattern}/")),
            Some(pattern) => self.text(pattern),
            None => self.span("[invalid arg]", Token::Error),
        }];
        let given = |key| self.call.argument(key).filter(|text| !text.is_empty());
        if let Some(path) = given("path") {
            target.push(self.text(format!(" in {}", self.env.shorten(path))));
        }
        if let Some(glob) = given("glob") {
            target.push(self.text(format!(" ({glob})")));
        }
        if self.env.open()
            && let Some(limit) = number(&self.call.arguments["limit"])
        {
            target.push(self.span(format!(" limit {limit}"), Token::Dim));
        }
        let mut title = self.named(name, Target::Text(target));
        title.result = self.found(capped, unit);
        title
    }

    fn list(&self) -> Title {
        let mut title = match self.call.argument("path") {
            Some("") => self.named("List", Target::Text(vec![self.text(".")])),
            _ => self.on_path("List", ""),
        };
        title.result = self.found("entryLimitReached", "entry");
        title
    }

    /// 找到多少条，例如 `2 matches`；碰到上限时写 `100+ matches`。
    fn found(&self, capped: &str, unit: &str) -> Option<Span<'static>> {
        if self.call.status != ToolStatus::Done {
            return None;
        }
        // 碰到上限之类的说明和结果之间隔一个空行。
        let output = self.output().split("\n\n[").next().unwrap_or_default();
        let lines = output.lines().filter(|line| !line.trim().is_empty());
        let count = match unit {
            "match" => lines.filter(|line| is_match(line)).count(),
            _ if output.starts_with("No files found") || output == "(empty directory)" => 0,
            _ => lines.count(),
        };
        let more = if self.call.detail(capped).is_null() {
            ""
        } else {
            "+"
        };
        let units = match unit {
            _ if count == 1 && more.is_empty() => unit.to_owned(),
            "match" => "matches".to_owned(),
            "entry" => "entries".to_owned(),
            _ => format!("{unit}s"),
        };
        let text = match count {
            0 => format!("no {units}"),
            _ => format!("{count}{more} {units}"),
        };
        Some(self.span(text, Token::Dim))
    }

    /// 工具名加参数，例如 `fetch url="https://a.b"`，结果取输出的第一行；展开后参数写在下面。
    fn other(&self) -> Title {
        let pairs: Vec<String> = match &self.call.arguments {
            _ if self.env.open() => Vec::new(),
            Value::Null => Vec::new(),
            Value::Object(fields) => {
                let fields = fields.iter();
                fields
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect()
            }
            other => vec![format!("args={other}")],
        };
        let mut title = self.named(
            &self.call.name,
            Target::Text(vec![self.text(pairs.join(" "))]),
        );
        if self.call.status == ToolStatus::Done {
            let first = self.first_line();
            title.result = first.map(|line| self.span(line.trim(), Token::Dim));
        }
        title
    }

    /// 插件给的第一行：第一段是名字，其余接在后面。
    fn given_title(&self, record: &Record) -> Title {
        let parts = record.rows.first().map_or(&[][..], |row| &row.text);
        let mut parts = parts.iter().map(|part| self.part(part));
        let name = parts.next().map(|name| match self.remark {
            true => name.bold(),
            false => name,
        });
        Title {
            name: name.into_iter().collect(),
            target: Target::Text(parts.collect()),
            result: record.result.as_ref().map(|part| self.part(part)),
            ..Title::default()
        }
    }
}

/// grep 的匹配行形如 `src/a.rs:12: 内容`，上下文行用 `-` 隔开。
fn is_match(line: &str) -> bool {
    line.match_indices(':').any(|(at, _)| {
        let rest = &line[at + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && rest[digits..].starts_with(": ")
    })
}

/// 命令失败时输出末尾有一句状态，拆出来写短：`Command exited with code 3` 写成 `exit 3`。
pub(super) fn split_status(text: &str) -> (&str, Option<String>) {
    let (output, last) = text.rsplit_once("\n\n").unwrap_or(("", text));
    let status = last.strip_prefix("Command ").and_then(|status| {
        let code = status.strip_prefix("exited with code ");
        match code {
            Some(code) => Some(format!("exit {code}")),
            None if status.starts_with("aborted") || status.starts_with("timed out") => {
                Some(status.to_owned())
            }
            None => None,
        }
    });
    match status {
        Some(status) => (output, Some(status)),
        None => (text, None),
    }
}

/// 数字，或者写成字符串的数字；模型两种都会给。
fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|number: &f64| number.is_finite())
}
