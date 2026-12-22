//! 输入框的折行：空格后、中日韩字符前后可以断开，更长的词逐字断开；空格留在行尾。

use super::segment::{Pastes, Segment, segments};
use crate::text::{breaks_anywhere, width};

/// 屏幕上的一行对应哪一行文本的哪一段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) line: usize,
    pub(super) start: usize,
    pub(super) end: usize,
}

pub(super) fn layout(lines: &[String], limit: usize, pastes: &Pastes) -> Vec<Row> {
    lines
        .iter()
        .enumerate()
        .flat_map(|(line, text)| {
            wrap(text, limit, pastes)
                .into_iter()
                .map(move |(start, end)| Row { line, start, end })
        })
        .collect()
}

/// 返回每一段的起止位置，首尾相接。
pub(super) fn wrap(line: &str, limit: usize, pastes: &Pastes) -> Vec<(usize, usize)> {
    let limit = limit.max(1);
    if width(line) <= limit {
        return vec![(0, line.len())];
    }
    let cjk = |segment: &Segment<'_>| {
        !segment.marker && segment.text.chars().next().is_some_and(breaks_anywhere)
    };
    let segments = segments(line, pastes);
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut used = 0;
    // 最近一个可以断行的位置，以及到那里为止的宽度。
    let mut opportunity: Option<(usize, usize)> = None;
    for (index, segment) in segments.iter().enumerate() {
        let size = segment.width();
        if used + size > limit {
            match opportunity.take() {
                Some((at, before)) if used - before + size <= limit => {
                    chunks.push((start, at));
                    start = at;
                    used -= before;
                }
                _ if start < segment.start => {
                    chunks.push((start, segment.start));
                    start = segment.start;
                    used = 0;
                }
                _ => {}
            }
        }
        if segment.marker && size > limit {
            // 窄窗口里放不下的标记拆成几行显示，编辑时仍是一个整体。
            let parts = wrap(segment.text, limit, &Pastes::new());
            for (from, to) in &parts[..parts.len() - 1] {
                chunks.push((segment.start + from, segment.start + to));
            }
            let last = parts[parts.len() - 1];
            start = segment.start + last.0;
            used = width(&segment.text[last.0..]);
            opportunity = None;
            continue;
        }
        used += size;
        if let Some(next) = segments.get(index + 1)
            && !next.blank()
            && (segment.blank() || cjk(segment) || cjk(next))
        {
            opportunity = Some((next.start, used));
        }
    }
    chunks.push((start, line.len()));
    chunks
}
