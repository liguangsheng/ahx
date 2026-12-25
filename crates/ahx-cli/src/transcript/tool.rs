//! 工具调用。平时一步一行，写做了什么、结果如何；展开后下面接完整的内容。
//! 改动不用展开就列出来，点一下标题收起。
//!
//! ```text
//! Read src/main.rs:5-7
//! Edit src/config.rs  +1 −1
//!    7 fn retries(text: &str) -> u32 {
//!   -8     text.parse().unwrap()
//!   +8     text.parse().unwrap_or(0)
//!    9 }
//! $ cargo test  test result: ok. 12 passed        8.2s
//! ```

mod body;
mod title;

use super::{
    Env, Fold, Place,
    block::{Block, Gutter},
    item::{Drawn, lit},
};
use crate::{
    text::{line_width, plain, width},
    theme::{Theme, Token},
};
use ahx_host::{
    CustomMessage, tool_view,
    view::{Call, Output, Part, Record, Role, Stage},
};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// 新建的文件平时列出开头几行，同 Claude Code。
const HEAD_LINES: usize = 10;

/// 用时不到这么久的不写。
pub(super) const SLOW: Duration = Duration::from_secs(1);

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

/// 步骤的种类，并成一行时分开数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Deed {
    Read,
    Search,
    List,
    /// 插件说了怎么写，见 [`Stage::Named`]。
    Named {
        verb: &'static str,
        unit: &'static str,
    },
    /// 其余工具。
    Use,
    Run,
}

/// 改动成功后能列出来的内容。
enum Written<'a> {
    /// 改了哪里，每行形如 `-12 旧内容`。
    Diff(&'a str),
    /// 新建的文件，或者看不出原来是什么样的，只有新内容。
    Whole(&'a str),
}

/// 一次调用改了哪个文件、增删各多少行。
pub(super) struct Change {
    pub(super) path: String,
    pub(super) added: usize,
    pub(super) removed: usize,
}

impl ToolCall {
    /// 还没有结果的一次调用。
    pub(crate) fn new(name: String, arguments: Value) -> Self {
        Self {
            id: String::new(),
            name,
            arguments,
            status: ToolStatus::Running,
            output: None,
            started: None,
            took: None,
        }
    }

    pub(crate) fn fail(&mut self, reason: &str) {
        self.status = ToolStatus::Failed;
        self.output = Some(ToolOutput {
            text: reason.to_owned(),
            details: Value::Null,
        });
    }

    /// 插件可以让某次调用不显示。
    pub(super) fn has_content(&self) -> bool {
        tool_view(&self.name).is_none_or(|view| view(&self.call(false)).is_some())
    }

    /// 平时怎么写，由插件给出；自带的工具没有。
    fn record(&self) -> Option<Record> {
        tool_view(&self.name)?(&self.call(false))
    }

    /// 插件说它现在算什么。
    fn stage(&self) -> Option<Stage> {
        self.record().map(|record| record.stage)
    }

    /// 正在执行；停下来等用户的不算。
    pub(super) fn running(&self) -> bool {
        self.status == ToolStatus::Running && self.stage() != Some(Stage::Waiting)
    }

    /// 旁人对前面这些事说的话。
    pub(super) fn remarks(&self) -> bool {
        matches!(self.stage(), Some(Stage::Remark { .. }))
    }

    /// 一直显示，不并进一行：改了文件，或者在向用户提问。
    pub(super) fn stays(&self) -> bool {
        let step = |stage| matches!(stage, Stage::Step | Stage::Command | Stage::Named { .. });
        self.edits() || self.stage().is_some_and(|stage| !step(stage))
    }

    /// 是改文件的工具。
    pub(super) fn edits(&self) -> bool {
        matches!(self.name.as_str(), "edit" | "write")
    }

    /// 并成一行时算哪一类，以及做在什么上；路径是模型写的原样。
    pub(super) fn deed(&self) -> (Deed, String) {
        if let Some(record) = self.record()
            && let Some(deed) = match record.stage {
                Stage::Command => Some(Deed::Run),
                Stage::Named { verb, unit } => Some(Deed::Named { verb, unit }),
                _ => None,
            }
        {
            let title = record.rows.first().map_or(&[][..], |row| &row.text);
            let subject = title.iter().skip(1).map(|part| part.text.as_str());
            return (deed, subject.collect());
        }
        let given = |key| self.argument(key).unwrap_or_default().trim();
        match self.name.as_str() {
            "read" => (Deed::Read, given("path").into()),
            "grep" if given("pattern").is_empty() => (Deed::Search, String::new()),
            "grep" => (Deed::Search, format!("/{}/", given("pattern"))),
            "find" => (Deed::Search, given("pattern").into()),
            "ls" if given("path").is_empty() => (Deed::List, ".".into()),
            "ls" => (Deed::List, given("path").into()),
            "bash" => (Deed::Run, first_line(given("command"))),
            name => (Deed::Use, name.into()),
        }
    }

    fn written(&self) -> Option<Written<'_>> {
        if self.status != ToolStatus::Done {
            return None;
        }
        let diff = self.detail("diff").as_str().map(Written::Diff);
        match self.name.as_str() {
            "edit" => diff,
            "write" => diff.or_else(|| self.argument("content").map(Written::Whole)),
            _ => None,
        }
    }

    /// 改文件的工具成功后改了多少；写进去的和原来一样时不算。
    pub(super) fn change(&self) -> Option<Change> {
        let (added, removed) = match self.written()? {
            Written::Diff("") => return None,
            Written::Diff(diff) => {
                let count = |sign| diff.lines().filter(|line| line.starts_with(sign)).count();
                (count('+'), count('-'))
            }
            Written::Whole(content) => (lines_of(content).count(), 0),
        };
        Some(Change {
            path: self.argument("path")?.to_owned(),
            added,
            removed,
        })
    }

    /// 平时就列出内容：改动不用点开就看得到。
    pub(super) fn starts_open(&self) -> bool {
        self.written().is_some() && !self.wrote_nothing()
    }

    /// 写了个空文件，或者写进去的和原来一样，没有内容可列。
    pub(super) fn wrote_nothing(&self) -> bool {
        self.written().is_some_and(|written| match written {
            Written::Diff(text) | Written::Whole(text) => lines_of(text).next().is_none(),
        })
    }

    /// 平时大致占多少行，内容一行按 40 个字节算。
    pub(super) fn estimated_rows(&self) -> usize {
        match self.written() {
            // 前面还空一行。
            Some(Written::Diff(diff)) => 2 + diff.len() / 40,
            Some(Written::Whole(content)) => 2 + (content.len() / 40).min(HEAD_LINES),
            None => 1,
        }
    }

    /// 写成一行字，例如 `Read src/main.rs`、`$ cargo test`。
    pub(crate) fn brief(&self, env: &Env<'_>) -> String {
        Painter::new(self, env, None).title(None).brief()
    }

    pub(super) fn draw(&self, env: &Env<'_>, place: Place) -> Drawn {
        let theme = env.theme;
        let mut block = Block::new(theme, env.width);
        let record = match tool_view(&self.name) {
            Some(view) => match view(&self.call(env.open())) {
                Some(record) => Some(record),
                None => return Drawn::default(),
            },
            None => None,
        };
        let painter = Painter::new(self, env, record.as_ref());

        // 等用户花的时间不算工具的。
        let own = |record: &Record| !matches!(record.stage, Stage::Waiting | Stage::Answered);
        let given = record.as_ref().and_then(|record| record.took);
        let time = match given {
            Some(took) => (took >= SLOW).then(|| duration(took)),
            None => self.time().filter(|_| record.as_ref().is_none_or(own)),
        };
        // 用时和前面的字至少隔两列。
        let reserved = time.as_ref().map_or(0, |time| width(time) + 2);
        let room = block.width().saturating_sub(reserved).max(1);
        let title = painter.title(record.as_ref());
        let mut rows = title.rows(room, env.open(), theme).into_iter();
        let first = rows.next().unwrap_or_default();
        let lit = lit(&first);
        let first = with_time(first, time, block.width(), theme);
        block.rows([first]).rows(rows);

        let mut cut = false;
        let mut inside = None;
        block.nested(|inner| match &record {
            Some(record) => inside = painter.given(inner, &record.rows[1..]),
            None if env.open() => painter.body(inner),
            None if painter.open() => cut = painter.glance(inner),
            None => {}
        });
        let more = cut.then(|| block.len() - 1);
        let nested = block.nested_from().unwrap_or_default();
        // 晚到的结果本身不会失败，做没做成看插件怎么写。
        let result = record.as_ref().and_then(|record| record.result.as_ref());
        let failed = painter.failed() || result.is_some_and(|result| result.role == Role::Error);
        let gutter = match (failed, record.as_ref().map(|record| record.stage)) {
            (_, Some(Stage::Remark { mark, role })) => {
                Gutter::marked_rail(mark, theme.role(role), theme.rule())
            }
            _ if !place.railed => Gutter::blank(),
            (true, _) => Gutter::rail(theme.fg(Token::Error)),
            (false, _) => Gutter::rail(theme.rule()),
        };
        Drawn {
            more,
            inside: inside.map(|(row, there)| (nested + row, there)),
            ..lit.over(block, &gutter)
        }
    }

    fn time(&self) -> Option<String> {
        match (self.took, self.started) {
            (Some(took), _) => (took >= SLOW).then(|| duration(took)),
            (None, Some(started)) if self.status == ToolStatus::Running => {
                ticking(started.elapsed())
            }
            _ => None,
        }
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

/// 旁注写成一行字，例如 `Not yet  还差什么`；不是旁注时为 None。
pub(crate) fn remark(message: &CustomMessage) -> Option<String> {
    let call = Call {
        arguments: &Value::Null,
        output: Some(Output {
            text: &message.content,
            details: message.details.as_ref()?,
        }),
        failed: false,
        expanded: false,
    };
    let record = tool_view(&message.custom_type)?(&call)?;
    if !matches!(record.stage, Stage::Remark { .. }) {
        return None;
    }
    let name = record.rows.first()?.text.first()?;
    let result = record.result.map(|result| result.text);
    Some(format!("{}  {}", name.text, result.unwrap_or_default()))
}

/// 文件内容的各行，末尾的空行不算。
fn lines_of(content: &str) -> impl Iterator<Item = &str> {
    content.trim_end_matches('\n').lines()
}

/// 命令的第一行，后面还有时加省略号。
fn first_line(command: &str) -> String {
    match command.split_once('\n') {
        Some((first, _)) => format!("{} …", first.trim_end()),
        None => command.to_owned(),
    }
}

struct Painter<'a> {
    call: &'a ToolCall,
    env: &'a Env<'a>,
    /// 是旁注：颜色照插件给的，不随折叠变暗。
    remark: bool,
}

impl<'a> Painter<'a> {
    fn new(call: &'a ToolCall, env: &'a Env<'a>, record: Option<&Record>) -> Self {
        let stage = record.map(|record| record.stage);
        let remark = matches!(stage, Some(Stage::Remark { .. }));
        Self { call, env, remark }
    }
}

impl Painter<'_> {
    /// 标题下面列着内容。
    fn open(&self) -> bool {
        self.env.open() || self.env.fold == Fold::Usual && self.call.starts_open()
    }

    /// 标题平时比回答暗一档，下面列着内容时与它区分开。
    fn tone(&self) -> Token {
        if self.open() {
            Token::Text
        } else {
            Token::Muted
        }
    }

    fn span(&self, text: impl Into<String>, token: Token) -> Span<'static> {
        Span::styled(plain(&text.into()), self.env.theme.fg(token))
    }

    fn failed(&self) -> bool {
        self.call.status == ToolStatus::Failed
    }

    /// 插件给的一段文字。
    fn part(&self, part: &Part) -> Span<'static> {
        Span::styled(plain(&part.text), self.role(part.role))
    }

    fn role(&self, role: Role) -> Style {
        let theme = self.env.theme;
        match role {
            _ if self.remark => theme.role(role),
            Role::Title => theme.bold(self.tone()),
            Role::Plain | Role::Accent => theme.fg(self.tone()),
            Role::Output => theme.fg(Token::ToolOutput),
            Role::Muted | Role::Dim => theme.fg(Token::Dim),
            Role::Success | Role::Warning | Role::Error => theme.role(role),
        }
    }
}

/// 在最右边写上用时。
pub(super) fn with_time(
    mut line: Line<'static>,
    time: Option<String>,
    room: usize,
    theme: &Theme,
) -> Line<'static> {
    if let Some(time) = time {
        let missing = room.saturating_sub(line_width(&line) + width(&time));
        line.push_span(Span::raw(" ".repeat(missing)));
        line.push_span(Span::styled(time, theme.fg(Token::Dim)));
    }
    line
}

/// 执行到现在多久，写到整秒；刚开始时不写。
pub(super) fn ticking(elapsed: Duration) -> Option<String> {
    let seconds = elapsed.as_secs();
    match seconds {
        _ if elapsed < SLOW => None,
        0..60 => Some(format!("{seconds}s")),
        _ => Some(duration(elapsed)),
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

/// 工作区里的写相对路径，家目录写成 `~`。
pub(super) fn shorten(path: &str, workspace: &Path, home: Option<&Path>) -> String {
    let full = Path::new(path);
    let under = |root: &Path| {
        let rest = full.strip_prefix(root).ok()?;
        Some(rest.display().to_string())
    };
    match (under(workspace), home.and_then(under)) {
        (Some(rest), _) if rest.is_empty() => ".".into(),
        (Some(rest), _) => rest,
        (None, Some(rest)) if rest.is_empty() => "~".into(),
        (None, Some(rest)) => format!("~/{rest}"),
        (None, None) => path.to_owned(),
    }
}
