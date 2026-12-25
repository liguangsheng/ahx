//! 输入框上方的名单：用户设下的目标，在后台跑的子代理和命令，和做完了、结果还没送到的，每个一行。
//! 名字点了进到里面；指着在跑的一行时右端出现 `×`，点它停掉那一个，目标那行是去掉目标。
//! 在里面时第一行是主会话，点它回去。
//!
//! ```text
//!  ◎ 测试全部通过，改动都已提交 · 2h 14m · 12 turns                                ×
//!  main · 9s
//!  explore  Map the entry point · 1m 20s · 12 tools · 45k tokens · Read src/main.rs   ×
//!  general  Fix the flaky retry · waiting for a slot
//!  $  Full test suite · 2m 10s · test agent::retries ... ok
//! ```

use super::{composer::format_elapsed, format_tokens};
use crate::{
    app::{App, Dialog, GoalLine, Member, MemberState, Spot, window},
    text::{line_width, plain, truncate, width},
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

/// 目标在跑的时候，记号每隔这么多秒明暗一次。
const BREATH: f64 = 2.8;

pub(super) enum Entry<'a> {
    /// 主会话的目标，在子代理或者命令里时不显示。
    Goal(&'a GoalLine),
    Main,
    Member(&'a Member),
    /// 放不下，省略了几个。
    More(usize),
}

/// 最多占 `limit` 行；放不下时留住正在看的那个。
pub(super) fn entries(app: &App, limit: usize) -> Vec<Entry<'_>> {
    let roster = &app.roster;
    let inside = app.inside();
    let first = match inside {
        Some(_) => Some(Entry::Main),
        None => app.goal_line.as_ref().map(Entry::Goal),
    };
    let mut entries: Vec<Entry<'_>> = first.into_iter().collect();
    let room = limit.max(3) - entries.len();
    if roster.len() <= room {
        entries.extend(roster.iter().map(Entry::Member));
        return entries;
    }
    let current = roster.iter().position(|member| Some(&*member.id) == inside);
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
        let room = usize::from(row.width.saturating_sub(STOP + 1));
        let name = Line::from(name(entry, app, room));
        // 左右各多一列，和对话流里能点的标题一样。
        let title = Rect {
            width: (line_width(&name) as u16 + 2).min(stop.x.saturating_sub(row.x)),
            ..row
        };
        let mut line = Line::raw(" ");
        line.spans.extend(name.spans);
        line.spans.extend(notes(entry, app));
        frame.render_widget(truncate(&line, room, "…"), row);

        let mut lit = |place: Rect, spot: Spot| {
            if pointer.is_some_and(|at| place.contains(at)) {
                light_up(frame, place, &app.theme);
            }
            spots.push((place, spot));
        };
        let ends = match entry {
            Entry::Main => {
                lit(title, Spot::Enter(None));
                None
            }
            Entry::Goal(_) => Some(Spot::RemoveGoal),
            Entry::Member(member) => {
                lit(title, Spot::Enter(Some(member.id.clone())));
                member.running().then(|| Spot::Stop(member.id.clone()))
            }
            Entry::More(_) => None,
        };
        let pointed = pointer.is_some_and(|at| row.contains(at));
        if let Some(spot) = ends.filter(|_| pointed) {
            lit(stop, spot);
            let over = pointer.is_some_and(|at| stop.contains(at));
            let token = if over { Token::Error } else { Token::Muted };
            let style = app.theme.fg(token);
            let buffer = frame.buffer_mut();
            buffer.set_string(stop.x + 1, stop.y, "×", style);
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

/// `explore  Map the entry point`；正在看的那个是亮的。一行一共 `room` 列。
fn name(entry: &Entry<'_>, app: &App, room: usize) -> Vec<Span<'static>> {
    let theme = &app.theme;
    match entry {
        Entry::Goal(goal) => {
            // 用时和轮数总写得下，放不下的是条件。
            let rest: usize = notes(entry, app)
                .iter()
                .map(|note| width(&note.content))
                .sum();
            let condition = Span::styled(one_line(&goal.condition), theme.fg(Token::Muted));
            let condition = truncate(&condition.into(), room.saturating_sub(3 + rest), "…");
            let mut name = vec![Span::styled("◎ ", mark(goal, app))];
            name.extend(condition.spans);
            name
        }
        Entry::Main => vec![Span::styled("main", theme.fg(Token::Muted))],
        Entry::More(hidden) => vec![Span::styled(
            format!("… {hidden} more"),
            theme.fg(Token::Dim),
        )],
        Entry::Member(member) => {
            let here = app.inside() == Some(&member.id);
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

/// 目标的记号：在跑时慢慢明暗，等后台时不动，等用户说话时换成警告色。
fn mark(goal: &GoalLine, app: &App) -> Style {
    let theme = &app.theme;
    if goal.paused {
        return theme.fg(Token::Warning);
    }
    let phase = app.motion.now.as_secs_f64() / BREATH * std::f64::consts::TAU;
    let breath = match app.main.busy && !app.motion.reduced {
        true => (1.0 + phase.sin()) / 2.0,
        false => 1.0,
    };
    // 画不出中间色的终端以一半为界，不能越过去，否则会一闪一闪。
    let (dim, tone) = (theme.color(Token::Dim), theme.color(app.main.tone()));
    Style::new().fg(theme.blend(dim, tone, 0.55 + 0.45 * breath))
}

/// 名字后面的情况。正在做什么放在最后，窗口窄时先截掉它。
fn notes(entry: &Entry<'_>, app: &App) -> Vec<Span<'static>> {
    let (notes, token) = match entry {
        Entry::Goal(goal) => {
            let paused = goal.paused.then(|| "paused".to_owned());
            let notes = paused.into_iter().chain(goal.progress.clone());
            let token = if goal.paused {
                Token::Warning
            } else {
                Token::Dim
            };
            (notes.collect(), token)
        }
        Entry::Main => {
            if matches!(app.main.dialog, Some(Dialog::Ask(_))) {
                (vec!["waiting for you".to_owned()], Token::Warning)
            } else if app.main.busy {
                (vec![clock(app.main_elapsed().as_secs())], Token::Dim)
            } else {
                (Vec::new(), Token::Dim)
            }
        }
        Entry::Member(member) => {
            // 正看着这条命令时，最后一行输出就在上面。
            let viewed = app.viewed.as_ref().is_some_and(|view| view.id == member.id);
            (about(member, !viewed), Token::Dim)
        }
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

/// `doing` 是要不要写正在做什么。
fn about(member: &Member, doing: bool) -> Vec<String> {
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
    let doing = member.doing.as_deref().filter(|_| doing).map(one_line);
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
