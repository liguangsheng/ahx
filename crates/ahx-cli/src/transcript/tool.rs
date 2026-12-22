//! 工具调用。平时一步一行，写做了什么、结果如何；展开后下面接完整的内容。
//!
//! ```text
//! Read src/main.rs:5-7
//! Edit src/config.rs  +1 −1
//! $ cargo test  test result: ok. 12 passed        8.2s
//! ```

mod body;
mod title;

use super::{
    Env, Place, Presence,
    block::{Block, Gutter},
    item::{Drawn, lit, rail},
};
use crate::{
    text::{line_width, plain, width},
    theme::{Theme, Token},
};
use ahx_host::{
    tool_view,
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

/// 一次调用改了哪个文件、增删各多少行。
pub(super) struct Change {
    pub(super) path: String,
    pub(super) added: usize,
    pub(super) removed: usize,
}

impl ToolCall {
    pub(crate) fn fail(&mut self, reason: &str) {
        self.status = ToolStatus::Failed;
        self.output = Some(ToolOutput {
            text: reason.to_owned(),
            details: Value::Null,
        });
    }

    pub(super) fn presence(&self) -> Presence {
        let Some(view) = tool_view(&self.name) else {
            return Presence::Shown;
        };
        match view(&self.call(false)) {
            None => Presence::Empty,
            Some(record) if record.stage == Stage::Answered => Presence::Lasting,
            Some(_) => Presence::Shown,
        }
    }

    /// 正在执行；停下来等用户的不算。
    pub(super) fn running(&self) -> bool {
        let waiting = |view: ahx_host::view::ToolView| {
            view(&self.call(false)).is_some_and(|record| record.stage == Stage::Waiting)
        };
        self.status == ToolStatus::Running && !tool_view(&self.name).is_some_and(waiting)
    }

    /// 改文件的工具成功后改了多少。
    pub(super) fn change(&self) -> Option<Change> {
        if self.status != ToolStatus::Done {
            return None;
        }
        let (added, removed) = match self.name.as_str() {
            "write" => {
                let content = self.argument("content")?.trim_end_matches('\n');
                let lines = content.split('\n').count();
                (if content.is_empty() { 0 } else { lines }, 0)
            }
            "edit" => {
                let diff = self.detail("diff").as_str()?;
                let count = |sign| diff.lines().filter(|line| line.starts_with(sign)).count();
                (count('+'), count('-'))
            }
            _ => return None,
        };
        Some(Change {
            path: self.argument("path")?.to_owned(),
            added,
            removed,
        })
    }

    pub(super) fn draw(&self, env: &Env<'_>, place: Place) -> Drawn {
        let theme = env.theme;
        let mut block = Block::new(theme, env.width);
        let painter = Painter { call: self, env };
        let record = match tool_view(&self.name) {
            Some(view) => match view(&self.call(env.expanded)) {
                Some(record) => Some(record),
                None => return Drawn::default(),
            },
            None => None,
        };

        // 等用户花的时间不算工具的。
        let own = |record: &Record| record.stage == Stage::Step;
        let time = self.time().filter(|_| record.as_ref().is_none_or(own));
        // 用时和前面的字至少隔两列。
        let reserved = time.as_ref().map_or(0, |time| width(time) + 2);
        let room = block.width().saturating_sub(reserved).max(1);
        let title = painter.title(record.as_ref());
        let mut rows = title.rows(room, env.expanded, theme).into_iter();
        let first = rows.next().unwrap_or_default();
        let lit = lit(&first);
        let first = with_time(first, time, block.width(), theme);
        block.rows([first]).rows(rows);

        block.nested(|inner| match &record {
            Some(record) => painter.given(inner, &record.rows[1..]),
            None if env.expanded => painter.body(inner),
            None => {}
        });
        let gutter = match self.status {
            _ if !place.railed => Gutter::blank(),
            ToolStatus::Failed => Gutter::rail(theme.fg(Token::Error)),
            _ => Gutter::rail(rail(theme)),
        };
        lit.over(block, &gutter)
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

struct Painter<'a> {
    call: &'a ToolCall,
    env: &'a Env<'a>,
}

impl Painter<'_> {
    /// 标题平时比回答暗一档，展开后与下面的内容区分开。
    fn tone(&self) -> Token {
        if self.env.expanded {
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
            Role::Title => theme.bold(self.tone()),
            Role::Plain | Role::Accent => theme.fg(self.tone()),
            Role::Output => theme.fg(Token::ToolOutput),
            Role::Muted | Role::Dim => theme.fg(Token::Dim),
            Role::Success | Role::Error => theme.role(role),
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
