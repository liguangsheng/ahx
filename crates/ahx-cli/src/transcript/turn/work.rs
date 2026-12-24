//! 并成一行的步骤，以及一轮里改了哪些文件。

use super::{change_counts, counted};
use crate::{
    text::{plain, truncate},
    theme::Token,
    transcript::{
        Env, Item, NoticeKind,
        tool::{Deed, SLOW, ToolStatus, duration},
    },
};
use ratatui::text::{Line, Span};
use std::{collections::HashSet, path::PathBuf, time::Duration};

/// 一段步骤并成的一行；没有并进来的步骤时不显示。
#[derive(Clone, Debug, Default)]
pub(crate) struct Work {
    /// 第几项之前的步骤都并进来了。
    pub(in crate::transcript) until: usize,
    /// 后面已经有别的内容，不会再长。
    pub(super) closed: bool,
    steps: usize,
    thought: Duration,
    /// 做了哪些事，各做在什么上。
    deeds: Vec<(Deed, String)>,
    failed: usize,
    /// 请求出过错，后面又接着做了。同样的错误只留一条，不知道重试了几次。
    retried: bool,
}

impl Work {
    pub(super) fn new(until: usize, closed: bool) -> Self {
        Self {
            until,
            closed,
            ..Self::default()
        }
    }

    pub(super) fn count(&mut self, item: &Item) {
        self.steps += 1;
        match item {
            Item::Thinking(thought) => self.thought += thought.took.unwrap_or_default(),
            Item::Tool(call) => {
                self.deeds.push(call.deed());
                self.failed += usize::from(call.status == ToolStatus::Failed);
            }
            Item::Notice { kind, .. } => self.retried |= *kind == NoticeKind::Error,
            _ => {}
        }
    }

    pub(in crate::transcript) fn is_empty(&self) -> bool {
        self.steps == 0
    }

    /// 例如 `Thought for 3.2s, read src/main.rs, ran 2 commands · 1 failed`。
    /// 放不下时省略前面的，失败了几步总看得到。
    pub(in crate::transcript) fn line(&self, env: &Env<'_>, width: usize) -> Line<'static> {
        let mut parts = Vec::new();
        if self.thought >= SLOW {
            parts.push(format!("thought for {}", duration(self.thought)));
        }
        let mut kinds = vec![Deed::Read, Deed::Search, Deed::List];
        for (deed, _) in &self.deeds {
            if matches!(deed, Deed::Named { .. }) && !kinds.contains(deed) {
                kinds.push(*deed);
            }
        }
        kinds.extend([Deed::Use, Deed::Run]);
        parts.extend(kinds.into_iter().filter_map(|deed| self.phrase(deed, env)));
        if self.retried {
            parts.push("retried the request".to_owned());
        }
        if parts.is_empty() {
            parts.push(counted(self.steps, "step"));
        }
        let mut text = plain(&parts.join(", ")).replace('\n', " ");
        text[..1].make_ascii_uppercase();

        let failed = match self.failed {
            0 => String::new(),
            count => format!(" · {count} failed"),
        };
        let failed = Span::styled(failed, env.theme.fg(Token::Error));
        let text = Line::styled(text, env.theme.fg(Token::Muted));
        let mut line = truncate(&text, width.saturating_sub(failed.width()), "…");
        line.push_span(failed);
        truncate(&line, width, "…")
    }

    /// 同一类的几步合成一句：只有一个时写出来，多了只写个数。
    fn phrase(&self, deed: Deed, env: &Env<'_>) -> Option<String> {
        let targets = self.deeds.iter().filter(|(kind, _)| *kind == deed);
        let targets: Vec<&String> = targets.map(|(_, target)| target).collect();
        let first = targets.first()?;
        let (verb, unit) = match deed {
            Deed::Read => ("read", "file"),
            Deed::Search => ("searched for", "pattern"),
            Deed::List => ("listed", "folder"),
            Deed::Named { verb, unit } => (verb, unit),
            Deed::Use => ("used", "tool"),
            Deed::Run => ("ran", "command"),
        };
        // 同一个文件读几次算一个；命令跑几次就是几次。
        let count = match deed {
            Deed::Read | Deed::List => places(targets.iter().copied(), env),
            Deed::Search | Deed::Named { .. } | Deed::Use => {
                targets.iter().collect::<HashSet<_>>().len()
            }
            Deed::Run => targets.len(),
        };
        let what = match deed {
            _ if count > 1 || first.is_empty() => counted(count, unit),
            Deed::Read | Deed::List => env.shorten(first),
            _ => (*first).clone(),
        };
        Some(format!("{verb} {what}"))
    }
}

/// 一轮里改过的文件，和一共增删了多少行。
#[derive(Clone, Debug, Default)]
pub(crate) struct Changes {
    /// 模型写的原样，同一个文件可能有几种写法。
    files: Vec<String>,
    added: usize,
    removed: usize,
}

impl Changes {
    pub(super) fn count(&mut self, item: &Item) {
        if let Item::Tool(call) = item
            && let Some(change) = call.change()
        {
            self.files.push(change.path);
            self.added += change.added;
            self.removed += change.removed;
        }
    }

    /// ` · 2 files +14 −1`，没改文件时为空。
    pub(super) fn spans(&self, env: &Env<'_>) -> Vec<Span<'static>> {
        if self.files.is_empty() {
            return Vec::new();
        }
        let files = counted(places(&self.files, env), "file");
        let dim = env.theme.fg(Token::Dim);
        let mut spans = vec![Span::styled(format!(" · {files}"), dim)];
        spans.extend(change_counts(self.added, self.removed, env.theme));
        spans
    }
}

/// 一共几处；`a.rs`、`./a.rs` 和它的绝对路径是同一处。
fn places<'a>(paths: impl IntoIterator<Item = &'a String>, env: &Env<'_>) -> usize {
    let place = |path: &String| env.absolute(path).components().collect::<PathBuf>();
    paths
        .into_iter()
        .map(place)
        .collect::<HashSet<PathBuf>>()
        .len()
}
