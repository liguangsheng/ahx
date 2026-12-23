//! 输入框上方的名单：在后台跑的子代理和命令，和做完了、结果还没送到的，每个一行。
//! 子代理的名字点了进到里面；指着在跑的一行时右端出现 `×`，点它停掉那一个。
//! 在里面时第一行是主会话，点它回去。
//!
//! ```text
//!  main · 9s
//!  explore  Map the entry point · 1m 20s · 12 tools · 45k tokens · Read src/main.rs   ×
//!  general  Fix the flaky retry · waiting for a slot
//!  $  Full test suite · 2m 10s · test agent::retries ... ok
//! ```

use super::{composer::format_elapsed, format_tokens};
use crate::{
    app::{App, Dialog, Member, MemberKind, MemberState, Spot, window},
    text::{line_width, plain, truncate},
    theme::{Theme, Token},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::time::Duration;

/// 右端给 `×` 留的列数。
const STOP: u16 = 3;

pub(super) enum Entry<'a> {
    Main,
    Member(&'a Member),
    /// 放不下，省略了几个。
    More(usize),
}

/// 最多占 `limit` 行；放不下时留住正在看的那个。
pub(super) fn entries(app: &App, limit: usize) -> Vec<Entry<'_>> {
    let roster = &app.roster;
    let visited = app.visit.as_ref().map(|visit| &visit.id);
    let mut entries: Vec<Entry<'_>> = visited.map(|_| Entry::Main).into_iter().collect();
    let room = limit.max(3) - entries.len();
    if roster.len() <= room {
        entries.extend(roster.iter().map(Entry::Member));
        return entries;
    }
    let current = roster.iter().position(|member| Some(&member.id) == visited);
    let shown = window(current.unwrap_or(0), roster.len(), room - 1);
    let hidden = roster.len() - shown.len();
    entries.extend(roster[shown].iter().map(Entry::Member));
    entries.push(Entry::More(hidden));
    entries
}

pub(super) fn draw(frame: &mut Frame, area: Rect, app: &mut App, limit: usize) {
    let mut spots = Vec::new();
    let pointer = app.pointer();
    for (entry, row) in entries(app, limit).iter().zip(area.rows()) {
        let stop = Rect {
            x: row.right().saturating_sub(STOP),
            width: STOP.min(row.width),
            ..row
        };
        let name = Line::from(name(entry, app));
        // 左右各多一列，和对话流里能点的标题一样。
        let title = Rect {
            width: (line_width(&name) as u16 + 2).min(stop.x.saturating_sub(row.x)),
            ..row
        };
        let mut line = Line::raw(" ");
        line.spans.extend(name.spans);
        line.spans.extend(notes(entry, app));
        let room = usize::from(row.width.saturating_sub(STOP + 1));
        frame.render_widget(truncate(&line, room, "…"), row);

        let mut lit = |place: Rect, spot: Spot| {
            if pointer.is_some_and(|at| place.contains(at)) {
                light_up(frame, place, &app.theme);
            }
            spots.push((place, spot));
        };
        match entry {
            Entry::Main => lit(title, Spot::Enter(None)),
            Entry::Member(member) => {
                if member.kind == MemberKind::Subagent {
                    lit(title, Spot::Enter(Some(member.id.clone())));
                }
                let pointed = pointer.is_some_and(|at| row.contains(at));
                if pointed && member.running() {
                    lit(stop, Spot::Stop(member.id.clone()));
                    let over = pointer.is_some_and(|at| stop.contains(at));
                    let token = if over { Token::Error } else { Token::Muted };
                    let style = app.theme.fg(token);
                    let buffer = frame.buffer_mut();
                    buffer.set_string(stop.x + 1, stop.y, "×", style);
                }
            }
            Entry::More(_) => {}
        }
    }
    app.regions.roster = area;
    app.spots = spots;
}

/// 取不到配色的终端没有底色可用，给字加下划线。
fn light_up(frame: &mut Frame, place: Rect, theme: &Theme) {
    let (place, style) = if theme.color(Token::SelectedBg) == Color::Reset {
        let text = Rect {
            x: place.x + 1,
            width: place.width.saturating_sub(2),
            ..place
        };
        (text, Style::new().add_modifier(Modifier::UNDERLINED))
    } else {
        (place, theme.bg(Token::SelectedBg))
    };
    frame.buffer_mut().set_style(place, style);
}

/// `explore  Map the entry point`；正在看的那个是亮的。
fn name(entry: &Entry<'_>, app: &App) -> Vec<Span<'static>> {
    let theme = &app.theme;
    match entry {
        Entry::Main => vec![Span::styled("main", theme.fg(Token::Muted))],
        Entry::More(hidden) => vec![Span::styled(
            format!("… {hidden} more"),
            theme.fg(Token::Dim),
        )],
        Entry::Member(member) => {
            let here = app
                .visit
                .as_ref()
                .is_some_and(|visit| visit.id == member.id);
            let style = |token: Token| -> Style {
                if here {
                    theme.fg(Token::Text).add_modifier(Modifier::BOLD)
                } else {
                    theme.fg(token)
                }
            };
            let role = format!("{}  ", one_line(&member.role));
            vec![
                Span::styled(role, style(Token::Dim)),
                Span::styled(one_line(&member.label), style(Token::Muted)),
            ]
        }
    }
}

/// 名字后面的情况。正在做什么放在最后，窗口窄时先截掉它。
fn notes(entry: &Entry<'_>, app: &App) -> Vec<Span<'static>> {
    let (notes, token) = match entry {
        Entry::Main => {
            if matches!(app.main.dialog, Some(Dialog::Ask(_))) {
                (vec!["waiting for you".to_owned()], Token::Warning)
            } else if app.main.busy {
                (vec![clock(app.main_elapsed().as_secs())], Token::Dim)
            } else {
                (Vec::new(), Token::Dim)
            }
        }
        Entry::Member(member) => (about(member), Token::Dim),
        Entry::More(_) => (Vec::new(), Token::Dim),
    };
    let notes = notes.into_iter().flat_map(|note| {
        [
            Span::styled(" · ", app.theme.fg(Token::Dim)),
            Span::styled(note, app.theme.fg(token)),
        ]
    });
    notes.collect()
}

fn about(member: &Member) -> Vec<String> {
    let state = match member.state {
        MemberState::Waiting => "waiting for a slot".into(),
        MemberState::Running(seconds) => clock(seconds),
        MemberState::Stopping => "stopping".into(),
        MemberState::Ended(how) => how.into(),
    };
    let plural = if member.tools == 1 { "" } else { "s" };
    let tools = (member.tools > 0).then(|| format!("{} tool{plural}", member.tools));
    let tokens = (member.tokens > 0).then(|| format!("{} tokens", format_tokens(member.tokens)));
    let model = member.model.as_deref().map(one_line);
    let doing = member.doing.as_deref().map(one_line);
    let notes = model.into_iter().chain([state]).chain(tools).chain(tokens);
    notes.chain(doing).collect()
}

fn one_line(text: &str) -> String {
    plain(text).replace('\n', " ")
}

/// `45s`、`2m 10s`。
fn clock(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        _ => format_elapsed(Duration::from_secs(seconds)),
    }
}
