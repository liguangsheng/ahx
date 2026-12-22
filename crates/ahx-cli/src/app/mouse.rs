//! 鼠标：滚轮、拖选复制、点击展开、滚动条。

use super::*;
use crate::{
    selection::{Unit, slice},
    text::line_width,
    transcript::{GUTTER, Target},
};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::text::Line;
use std::ops::Range;

const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// 对话区下面的几行（输入框、菜单、状态栏等）在 [`Position`] 里用这个编号，行号从对话区下沿数起。
const DOCK: usize = usize::MAX;

pub(super) enum Drag {
    /// 选择文字，记下指针现在的位置。
    Select {
        column: u16,
        row: u16,
        /// 从对话区下面开始选的，只在那几行里选。
        docked: bool,
    },
    /// 按在滑块顶端往下第几行。
    Scrollbar { grab: usize },
}

pub(super) struct Click {
    at: Instant,
    column: u16,
    row: u16,
    count: u8,
}

/// 滚轮拨一格滚几行：慢慢拨一格一行，拨得越快越多，最多六行。
#[derive(Default)]
pub(super) struct Wheel {
    last: Option<(Instant, isize)>,
    /// 最近几格的平均间隔，单位毫秒。
    gap: Option<f64>,
    /// 不足一行的零头，留给下一格。
    carry: f64,
}

impl Wheel {
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn rows(&mut self, direction: isize, now: Instant) -> isize {
        let gap = self
            .last
            .replace((now, direction))
            .filter(|(_, last)| *last == direction)
            .map(|(at, _)| now.duration_since(at).as_secs_f64() * 1000.0)
            .filter(|gap| *gap <= 200.0);
        let Some(gap) = gap else {
            self.gap = None;
            self.carry = 0.0;
            return 1;
        };
        // 挨得极近的几个事件是同一格，macOS 自己也已经按速度加过倍。
        if gap < 5.0 || cfg!(target_os = "macos") {
            return 1;
        }
        let average = self.gap.map_or(gap, |average| (average + gap) / 2.0);
        self.gap = Some(average);
        let rows = (100.0 / average).clamp(1.0, 6.0) + self.carry;
        self.carry = rows.fract();
        rows.trunc() as isize
    }
}

/// 对话区下面的一行，文字从第几列开始。前三列只有记号或者空着时，例如 ` › 草稿`，从第 3 列起；
/// 边线和插件面板只空出最左一列。
fn dock_margin(line: &Line<'_>) -> usize {
    let blank = |column| slice(line, column..column + 1) == " ";
    match (blank(0), blank(GUTTER - 1)) {
        (true, true) => GUTTER,
        (true, false) => 1,
        (false, _) => 0,
    }
}

impl App {
    /// 返回是否需要重画；指针只是经过时不需要。
    pub(super) async fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        let (column, row) = (mouse.column, mouse.row);
        let before = self.hovered();
        self.pointer = Some((column, row));
        let fast = mouse.modifiers.contains(KeyModifiers::ALT);
        match mouse.kind {
            MouseEventKind::ScrollUp => self.turn_wheel(column, row, -1, fast),
            MouseEventKind::ScrollDown => self.turn_wheel(column, row, 1, fast),
            MouseEventKind::Down(MouseButton::Left) => self.press(column, row),
            MouseEventKind::Drag(MouseButton::Left) => self.drag_to(column, row),
            MouseEventKind::Up(MouseButton::Left) => self.release(column, row).await,
            MouseEventKind::Moved => {
                // 没按着键才有这个事件。在窗口外松开时收不到松开，拖选到这里也算结束。
                self.drag = None;
                let chat = self.regions.chat;
                let hovering = chat.contains((column, row).into()) && column + 1 == chat.right();
                let scrollbar = std::mem::replace(&mut self.hovering, hovering) != hovering;
                return scrollbar || self.hovered() != before;
            }
            _ => return false,
        }
        true
    }

    /// 指针下面点一下有反应的地方；正在拖选时不算。
    pub(crate) fn hovered(&self) -> Option<Target> {
        if self.drag.is_some() || self.scrollbar_active() {
            return None;
        }
        let (column, row) = self.pointer?;
        self.target_at(column, row)
    }

    /// 点对话流的这个位置会点到什么，与悬停时亮的范围一致。
    fn target_at(&self, column: u16, row: u16) -> Option<Target> {
        let chat = self.regions.chat;
        if !chat.contains((column, row).into()) {
            return None;
        }
        let at = *self.visible.get(usize::from(row - chat.y))?;
        let (target, columns) = self.transcript.target(at)?;
        columns
            .contains(&usize::from(column - chat.x))
            .then_some(target)
    }

    fn turn_wheel(&mut self, column: u16, row: u16, direction: isize, fast: bool) {
        let rows = self.wheel.rows(direction, Instant::now());
        let asking = matches!(self.dialog, Some(Dialog::Ask(_)));
        if self.dialog.is_some() && !asking {
            self.dialog_wheel(direction);
        } else if self.regions.menu.contains((column, row).into())
            && let Some(menu) = &mut self.completion
        {
            menu.step(direction);
        } else {
            self.scroll(direction * rows * if fast { 5 } else { 1 });
        }
    }

    fn press(&mut self, column: u16, row: u16) {
        self.selection = None;
        self.drag = None;
        let point = (column, row).into();
        if self.regions.jump.contains(point) {
            self.transcript.scroll_to_end();
            return;
        }
        if self.regions.scrollbar.contains(point) {
            self.grab_scrollbar(row);
            return;
        }
        if self.regions.menu.contains(point) {
            self.click_completion(usize::from(row - self.regions.menu.y));
            return;
        }
        let count = self.count_click(column, row);
        let unit = match count {
            1 => Unit::Character,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let docked = !self.regions.chat.contains(point);
        if let Some((at, column)) = self.pointed(column, row, docked)
            && let Some(line) = self.line_at(at)
        {
            self.selection = Some(Selection::new(at, column, line, unit));
        }
        self.drag = Some(Drag::Select {
            column,
            row,
            docked,
        });
    }

    /// 同一处连点几下；第四下重新从一开始数。
    fn count_click(&mut self, column: u16, row: u16) -> u8 {
        let now = Instant::now();
        let count = match &self.last_click {
            Some(last)
                if (last.column, last.row) == (column, row)
                    && now.duration_since(last.at) < DOUBLE_CLICK =>
            {
                last.count % 3 + 1
            }
            _ => 1,
        };
        self.last_click = Some(Click {
            at: now,
            column,
            row,
            count,
        });
        count
    }

    fn drag_to(&mut self, column: u16, row: u16) {
        match &mut self.drag {
            Some(Drag::Scrollbar { grab }) => {
                let grab = *grab;
                self.drag_scrollbar(row, grab);
            }
            Some(Drag::Select {
                column: x, row: y, ..
            }) => {
                (*x, *y) = (column, row);
                self.last_click = None;
                self.extend_selection();
            }
            None => {}
        }
    }

    /// 让选择跟到指针处。
    fn extend_selection(&mut self) {
        let Some(Drag::Select {
            column,
            row,
            docked,
        }) = self.drag
        else {
            return;
        };
        let Some((at, column)) = self.pointed(column, row, docked) else {
            return;
        };
        let Some(line) = self.line_at(at).cloned() else {
            return;
        };
        if let Some(selection) = &mut self.selection {
            selection.extend(at, column, &line);
        }
    }

    /// 拖到对话区上下边缘之外时自动滚动，每次重画调用一次。
    pub(crate) fn auto_scroll(&mut self) {
        let Some(Drag::Select {
            row, docked: false, ..
        }) = self.drag
        else {
            return;
        };
        if self.last_click.is_some() {
            return;
        }
        let chat = self.regions.chat;
        if row <= chat.top() {
            self.scroll(-1);
        } else if row >= chat.bottom().saturating_sub(1) {
            self.scroll(1);
        } else {
            return;
        }
        self.extend_selection();
    }

    async fn release(&mut self, column: u16, row: u16) {
        let Some(Drag::Select { docked, .. }) = self.drag.take() else {
            return;
        };
        let clicked = self
            .last_click
            .as_ref()
            .is_some_and(|click| (click.column, click.row, click.count) == (column, row, 1));
        if clicked {
            self.selection = None;
            if docked {
                self.click_editor(column, row);
            } else if let Some(target) = self.target_at(column, row) {
                self.transcript
                    .click(target, self.expand_tools, self.hide_thinking);
            }
            return;
        }
        let text = self.selected_text();
        if !text.trim().is_empty() {
            self.copy(&text).await;
        }
    }

    /// 屏幕位置是哪一行的哪一列；指针离开起点所在的区域时取最近的一行。
    fn pointed(&self, column: u16, row: u16, docked: bool) -> Option<(Position, usize)> {
        let chat = self.regions.chat;
        let (rows, top) = if docked {
            (self.dock.len(), chat.bottom())
        } else {
            (self.visible.len(), chat.y)
        };
        let row = usize::from(row.saturating_sub(top)).min(rows.checked_sub(1)?);
        let at = if docked {
            Position { entry: DOCK, row }
        } else {
            self.visible[row]
        };
        let column = column.min(chat.width.saturating_sub(1));
        Some((at, usize::from(column)))
    }

    fn line_at(&self, at: Position) -> Option<&Line<'static>> {
        if at.entry == DOCK {
            self.dock.get(at.row)
        } else {
            self.transcript.line(at)
        }
    }

    /// 对话区下面第几行里选中了哪几列。
    pub(crate) fn docked_selection(&self, row: usize, width: usize) -> Option<Range<usize>> {
        let at = Position { entry: DOCK, row };
        self.selection.as_ref()?.columns(at, width)
    }

    pub(super) fn selected_text(&self) -> String {
        let Some(selection) = &self.selection else {
            return String::new();
        };
        let (from, to) = selection.bounds();
        let copy = |at: Position, line: &Line<'_>| {
            let mut columns = selection.columns(at, line_width(line)).unwrap_or(0..0);
            // 左边的记号和缩进不是内容，不带进去。
            let margin = if at.entry == DOCK {
                dock_margin(line)
            } else {
                self.transcript.text_start(at)
            };
            columns.start = columns.start.max(margin).min(columns.end);
            slice(line, columns).trim_end().to_owned()
        };
        let lines: Vec<String> = if from.at.entry == DOCK {
            (from.at.row..=to.at.row)
                .map(|row| Position { entry: DOCK, row })
                .filter_map(|at| Some(copy(at, self.line_at(at)?)))
                .collect()
        } else {
            self.transcript
                .lines_between(from.at, to.at)
                .map(|(at, line)| copy(at, line))
                .collect()
        };
        lines.join("\n")
    }

    /// 按在滑块上时从原处拖动；按在别处时滑块中点先跳过去。
    fn grab_scrollbar(&mut self, row: u16) {
        let chat = self.regions.chat;
        let Some(thumb) = self.transcript.thumb(usize::from(chat.width)) else {
            return;
        };
        let pointer = usize::from(row - chat.y);
        let grab = if thumb.contains(&pointer) {
            pointer - thumb.start
        } else {
            thumb.len() / 2
        };
        self.drag = Some(Drag::Scrollbar { grab });
        if !thumb.contains(&pointer) {
            self.drag_scrollbar(row, grab);
        }
    }

    fn drag_scrollbar(&mut self, row: u16, grab: usize) {
        let chat = self.regions.chat;
        let top = usize::from(row.saturating_sub(chat.y)).saturating_sub(grab);
        self.transcript.drag_thumb(top, usize::from(chat.width));
        self.scrolled_at = Some(self.motion.now);
    }

    /// 在输入框里点击移动光标。
    fn click_editor(&mut self, column: u16, row: u16) {
        let editor = self.regions.editor;
        if !editor.contains((column, row).into()) {
            return;
        }
        let row = usize::from(row - editor.y);
        // 第一行开头的 `!` 画在左边的提示符位置，正文少了这几个字。
        let hidden = if row == 0 { self.regions.sign } else { 0 };
        self.editor
            .click(row, usize::from(column - editor.x) + hidden);
        if self.completion.is_some() {
            self.refresh_completion();
        }
    }
}
