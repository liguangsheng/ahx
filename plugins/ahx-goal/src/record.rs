//! 在对话流里的记录：每次评估一行，一直显示，展开后是全部理由。
//!
//! ```text
//! ○ Not yet  net::timeout 还没过，改动也没有提交
//! ● Goal met  680 项全部通过，git status 没有输出        2h 14m
//! ```

use crate::{
    audit::{Audit, Outcome},
    note::{Event, Note},
    wording::facts,
};
use ahx_view::{Call, Inside, Lead, Part, Record, Role, Row, Stage};

/// 会话里的一条目标消息，或者正在做的评估。
pub fn record(call: &Call<'_>) -> Option<Record> {
    let note = Note::from_details(call.output.as_ref()?.details)?;
    if note.event == Event::Status {
        return Some(status(&note));
    }
    let (mark, tone, name) = look(note.event)?;
    // 还要接着跑的只是路上的消息，结束了的才醒目。
    let over = tone != Role::Muted;
    let words = if over { Role::Plain } else { Role::Muted };

    let said = match note.event {
        Event::Checking => "checking".into(),
        Event::Auditing => "double-checking in a subagent".into(),
        Event::CheckIn => format!("for {}, taking a look", note.reason),
        Event::Resumed => format!("after {}", note.reason),
        Event::Cleared => note.condition.clone(),
        _ => note.reason.clone(),
    };
    let mut rows = vec![Row::clipped(Lead::None, [Part::new(name_role(over), name)])];
    if call.expanded {
        // 意见是子代理查出来的，写在意见前面；别的结果写在最后。
        let (found, other) = match &note.audit {
            Some(audit) if audit.outcome == Outcome::Failed => (Some(audited(audit)), None),
            audit => (None, audit.as_ref().map(audited)),
        };
        rows.extend(found);
        rows.extend(lines(&said, Role::Plain));
        if !note.missing.is_empty() {
            rows.extend(lines(
                &format!("Still missing: {}", note.missing),
                Role::Plain,
            ));
        }
        if over {
            rows.push(blank());
            rows.extend(lines(&note.condition, Role::Dim));
            rows.push(numbers(&note));
            rows.extend(other);
        }
    }
    let ended = matches!(note.event, Event::Met | Event::Limit | Event::Impossible);
    Some(Record {
        result: Some(Part::new(words, one_line(&said))),
        took: ended.then_some(note.spent.time),
        ..Record::new(Stage::Remark { mark, role: tone }, rows)
    })
}

/// 目标现在怎么样，不用展开就全列出来。
fn status(note: &Note) -> Record {
    let mark = Stage::Remark {
        mark: "◎",
        role: Role::Accent,
    };
    let mut rows = vec![Row::clipped(Lead::None, [Part::new(Role::Title, "Goal")])];
    rows.extend(lines(&note.condition, Role::Plain));
    rows.push(blank());
    rows.extend(lines(&note.reason, Role::Muted));
    rows.push(numbers(note));
    Record::new(mark, rows)
}

/// 复核得怎么样；点它进到那个子代理里，看它是怎么查的。
fn audited(audit: &Audit) -> Row {
    let text = match &audit.outcome {
        Outcome::Passed => "double-checked by a subagent".into(),
        Outcome::Failed => "A subagent checked the workspace:".into(),
        Outcome::Skipped(why) => format!("not double-checked: {}", one_line(why)),
    };
    Row {
        inside: audit.agent.clone().map(Inside::Subagent),
        ..Row::clipped(Lead::None, [Part::new(Role::Dim, text)])
    }
}

fn numbers(note: &Note) -> Row {
    let facts = facts(&note.spent).join(" · ");
    Row::wrapped(Lead::None, [Part::new(Role::Dim, facts)])
}

/// 记号、颜色和名字；不显示的返回 None。
fn look(event: Event) -> Option<(&'static str, Role, &'static str)> {
    Some(match event {
        // 设下目标那条显示成用户说的话。
        Event::Set | Event::Reminder | Event::Status => return None,
        Event::Checking | Event::Auditing => ("◎", Role::Muted, "Goal"),
        Event::NotYet => ("○", Role::Muted, "Not yet"),
        Event::Waiting | Event::CheckIn => ("○", Role::Muted, "Waiting"),
        Event::Met => ("●", Role::Success, "Goal met"),
        Event::Limit => ("●", Role::Warning, "Goal stopped"),
        Event::Impossible => ("×", Role::Error, "Goal can’t be met"),
        Event::Paused => ("◎", Role::Warning, "Goal paused"),
        Event::Unchecked => ("○", Role::Muted, "Check failed"),
        Event::Resumed => ("○", Role::Muted, "Trying again"),
        Event::Cleared => ("◎", Role::Muted, "Goal removed"),
    })
}

fn name_role(over: bool) -> Role {
    if over { Role::Title } else { Role::Muted }
}

fn blank() -> Row {
    Row::clipped(Lead::None, [])
}

fn lines(text: &str, role: Role) -> impl Iterator<Item = Row> {
    text.lines()
        .map(move |line| Row::wrapped(Lead::None, [Part::new(role, line)]))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
