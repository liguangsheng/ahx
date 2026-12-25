//! 全屏界面的绘制：上面是滚动的对话区，下面依次是插件面板、后台的名单、排队消息、
//! 输入框或选择器、状态栏。

mod ask;
mod chat;
mod composer;
mod dialogs;
mod footer;
pub(crate) mod light;
mod menu;
#[cfg(test)]
mod random_tests;
mod roster;
mod ruler;
#[cfg(test)]
mod tests;
pub(crate) mod tree;
pub(crate) mod trust;

use crate::{
    app::{App, Dialog},
    text::{line_width, plain, truncate, width as text_width},
    theme::Token,
    transcript::GUTTER,
};
use dialogs::{Panel, Sources};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use std::path::Path;

pub(crate) fn draw(frame: &mut Frame, app: &mut App) {
    let screen = frame.area();
    app.cursor = None;
    app.spots.clear();
    if screen.width < 20 || screen.height < 6 {
        frame.render_widget(Paragraph::new("ahx · 终端太小"), screen);
        return;
    }
    app.auto_scroll();
    let (share, now, animated) = (ruler::share(app), app.motion.now, !app.motion.reduced);
    app.here_mut().meter.follow(share, now, animated);
    let width = usize::from(screen.width);
    let footer = footer::line(app, width);
    let queue = queue_lines(app, width);
    let limit = usize::from(screen.height / 3);
    let widgets = widget_lines(app, width, limit);
    let members = roster::entries(app, limit).len();

    // 对话区至少留一行；放不下时先压缩插件面板，再压缩排队消息。
    let mut room = screen.height - 1;
    let mut take = |want: usize, least: u16| {
        let size = (want as u16).max(least).min(room);
        room -= size;
        size
    };
    let footer_height = take(1, 1);
    let (input, menu) = input_lines(app, screen, screen.height - 1 - footer_height);
    let input_height = take(input.height(), 3);
    let menu_height = take(menu.len(), 0);
    let queue_height = take(queue.len(), 0);
    let roster_height = take(members, 0);
    let widget_height = take(widgets.len(), 0);

    let [
        chat,
        widget_area,
        roster_area,
        queue_area,
        input_area,
        menu_area,
        footer_area,
    ] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(widget_height),
        Constraint::Length(roster_height),
        Constraint::Length(queue_height),
        Constraint::Length(input_height),
        Constraint::Length(menu_height),
        Constraint::Length(footer_height),
    ])
    .areas(screen);
    chat::draw(frame, chat, app);
    draw_lines(frame, queue_area, queue);
    draw_lines(frame, widget_area, widgets);
    roster::draw(frame, roster_area, app, limit);
    match input {
        Input::Editor(_) => composer::draw(frame, input_area, app),
        Input::Panel(panel) => {
            app.regions.editor = Rect::ZERO;
            app.cursor = panel
                .cursor
                .map(|(row, column)| (input_area.x + column as u16, input_area.y + row as u16));
            draw_lines(frame, input_area, panel.lines);
        }
    }
    app.regions.menu = menu_area;
    draw_lines(frame, menu_area, menu);
    draw_lines(frame, footer_area, vec![footer]);
    uncover_cursor(frame, app);
    let dock = Rect::new(
        0,
        chat.bottom(),
        screen.width,
        screen.height - chat.bottom(),
    );
    select_docked(frame, dock, app);
    draw_flash(frame, screen, app);
}

/// 选择器和提问对话框把光标画成反色的一格；屏幕上用的是终端自己的光标，那一格恢复原样。
fn uncover_cursor(frame: &mut Frame, app: &App) {
    if let Some(at) = app.cursor
        && let Some(cell) = frame.buffer_mut().cell_mut(at)
    {
        cell.modifier.remove(Modifier::REVERSED);
    }
}

/// 记下对话区下面各行的文字，并标出其中选中的部分。
fn select_docked(frame: &mut Frame, area: Rect, app: &mut App) {
    let buffer = frame.buffer_mut();
    app.dock = area
        .rows()
        .map(|row| {
            let mut text = String::new();
            let mut x = row.x;
            while x < row.right() {
                let symbol = buffer[(x, row.y)].symbol();
                text.push_str(symbol);
                // 汉字占两格，后一格是空的占位。
                x += (crate::text::width(symbol) as u16).max(1);
            }
            Line::raw(text)
        })
        .collect();
    for (index, row) in area.rows().enumerate() {
        if let Some(columns) = app.docked_selection(index, usize::from(area.width)) {
            let columns = Rect::new(columns.start as u16, row.y, columns.len() as u16, 1);
            buffer.set_style(columns, Style::new().add_modifier(Modifier::REVERSED));
        }
    }
}

/// 输入框，或者占用它位置的选择器。
enum Input {
    Editor(u16),
    Panel(Panel),
}

impl Input {
    fn height(&self) -> usize {
        match self {
            Self::Editor(height) => usize::from(*height),
            Self::Panel(panel) => panel.lines.len(),
        }
    }
}

/// 选择器和补全菜单的内容；两者不会同时出现。`room` 是最多能占的行数。
fn input_lines(app: &mut App, screen: Rect, room: u16) -> (Input, Vec<Line<'static>>) {
    let width = usize::from(screen.width);
    // 列表按屏幕高度收缩，标题、搜索框和边线占去约 10 行。
    let rows = usize::from(screen.height / 2).saturating_sub(5).max(3);
    let mut dialog = app.here_mut().dialog.take();
    let panel = match &mut dialog {
        Some(Dialog::Model(picker)) => {
            let sources = Sources {
                theme: &app.theme,
                catalog: &app.catalog,
                current_model: app.current_model,
            };
            dialogs::model(picker, &sources, width)
        }
        Some(Dialog::Thinking(picker)) => dialogs::thinking(picker, app, width),
        Some(Dialog::Sessions(picker)) => {
            let current = app.log.path();
            dialogs::sessions(picker, &app.theme, current, width, rows)
        }
        Some(Dialog::Tree(picker)) => {
            // 会话树占窗口的八成高。
            let height = usize::from(screen.height) * 4 / 5;
            tree::panel(picker, &app.theme, width, height)
        }
        Some(Dialog::Ask(ask)) => ask::panel(ask, &app.theme, screen, room),
        None => {
            let height = composer::height(app, screen.width, screen.height);
            let menu = app
                .completion
                .as_ref()
                .map(|menu| menu::lines(menu, width, app.here().tone(), &app.theme));
            return (Input::Editor(height), menu.unwrap_or_default());
        }
    };
    app.here_mut().dialog = dialog;
    (Input::Panel(panel), Vec::new())
}

fn draw_lines(frame: &mut Frame, area: Rect, lines: Vec<Line<'static>>) {
    for (line, row) in lines.iter().zip(area.rows()) {
        draw_line(frame, row, line);
    }
}

/// ratatui 画空行时不铺底色，块上下的留白会断开，所以先铺一遍。
fn draw_line(frame: &mut Frame, area: Rect, line: &Line<'_>) {
    frame.buffer_mut().set_style(area, line.style);
    frame.render_widget(line, area);
}

/// 排队的消息紧贴在输入框上方，右端写它什么时候送达：下一步之前，还是这一轮结束之后。
fn queue_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let queued = &app.here().queued_messages;
    let steering = queued.steering.iter().map(|text| (text, "steering"));
    let follow_up = queued.follow_up.iter().map(|text| (text, "follow-up"));
    let dim = app.theme.fg(Token::Dim);
    let line = |(text, kind): (&String, &str)| {
        // 右边与边线对齐，和正文至少隔两列。
        let room = width.saturating_sub(GUTTER + 1 + text_width(kind) + 2);
        let text = Line::from(plain(text).replace('\n', " "));
        let text = truncate(&text, room, "…");
        let between = room.saturating_sub(line_width(&text)) + 2;
        Line::from(vec![
            Span::raw(" "),
            Span::styled("↳ ", dim),
            Span::styled(text.to_string(), app.theme.fg(Token::Muted)),
            Span::raw(" ".repeat(between)),
            Span::styled(kind.to_owned(), dim),
        ])
    };
    steering.chain(follow_up).map(line).collect()
}

/// 输入框上方恒有一行空行，然后是插件面板；面板太长时写明省略了多少。
/// 面板说的是主会话的事，进到子代理或者命令里时不显示。
fn widget_lines(app: &App, width: usize, limit: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    if app.inside().is_some() {
        return lines;
    }
    let panel: Vec<_> = app
        .plugin_views
        .iter()
        .flat_map(|view| &view.panel)
        .collect();
    let shown = if panel.len() > limit {
        limit.saturating_sub(1)
    } else {
        panel.len()
    };
    lines.extend(panel[..shown].iter().map(|line| {
        let text = Span::styled(
            format!(" {}", plain(&line.text).replace('\n', " ")),
            app.theme.role(line.role),
        );
        truncate(&Line::from(text), width.saturating_sub(1), "…")
    }));
    if shown < panel.len() {
        lines.push(Line::styled(
            format!(" … 还有 {} 行", panel.len() - shown),
            app.theme.fg(Token::Dim),
        ));
    }
    lines
}

/// 右上角短暂显示的一句话，例如 `Copied!`。
fn draw_flash(frame: &mut Frame, screen: Rect, app: &App) {
    let Some((text, _)) = &app.flash else {
        return;
    };
    let line = Line::from(format!(" {} ", plain(text)));
    let line = truncate(&line, usize::from(screen.width), "");
    let width = crate::text::line_width(&line) as u16;
    let area = Rect::new(screen.right() - width, screen.y, width, 1);
    frame.render_widget(Clear, area);
    let style = Style::new().add_modifier(Modifier::REVERSED);
    frame.render_widget(line.style(style), area);
}

/// 家目录缩写成 `~`，例如 `/home/me/Projects/ahx` 写成 `~/Projects/ahx`。
pub(crate) fn home_path(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// `950`、`8.4k`、`293k`、`1.0M`。
#[allow(clippy::cast_precision_loss)]
pub(crate) fn format_tokens(value: u64) -> String {
    match value {
        0..1_000 => value.to_string(),
        1_000..10_000 => format!("{:.1}k", value as f64 / 1_000.0),
        10_000..1_000_000 => format!("{}k", (value + 500) / 1_000),
        1_000_000..10_000_000 => format!("{:.1}M", value as f64 / 1_000_000.0),
        _ => format!("{}M", (value + 500_000) / 1_000_000),
    }
}
