//! 按终端列宽换行，断行规则同 Pi 的 `wrapTextWithAnsi`：在空格处断开，中日韩字符之间也可断开，
//! 比整行还长的词逐字断开；断行处的空格丢弃。

use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// 占用的列数，按字形逐个相加，与 ratatui 写入字符格时的算法一致。
pub(crate) fn width(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum()
}

pub(crate) fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|span| width(&span.content)).sum()
}

#[derive(Clone, Copy)]
struct Cell<'a> {
    text: &'a str,
    width: usize,
    style: Style,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Space,
    Word,
    /// 单个中日韩字符，前后都能断行。
    Wide,
}

fn kind(text: &str) -> Kind {
    match text.chars().next() {
        Some(' ') => Kind::Space,
        Some(c) if breaks_anywhere(c) => Kind::Wide,
        _ => Kind::Word,
    }
}

/// 汉字、假名、谚文、注音及其专用标点（Unicode Script_Extensions）。
pub(crate) fn breaks_anywhere(c: char) -> bool {
    matches!(u32::from(c),
        0x2e80..=0x2fff | 0x3001..=0x3003 | 0x3005..=0x3011 | 0x3013..=0x3035
        | 0x3037..=0x3247 | 0x3260..=0x327e | 0x3280..=0x33fe | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff | 0xa960..=0xa97c | 0xac00..=0xd7fb | 0x1100..=0x11ff
        | 0xf900..=0xfad9 | 0xfe45..=0xfe46 | 0xff61..=0xffdc
        | 0x16fe2..=0x16ff6 | 0x1aff0..=0x1b167 | 0x1f200..=0x1f251
        | 0x20000..=0x33479)
}

fn cells<'a>(line: &'a Line<'_>) -> Vec<Cell<'a>> {
    line.spans
        .iter()
        .flat_map(|span| {
            span.content.graphemes(true).map(|text| Cell {
                text,
                width: text.width(),
                style: span.style,
            })
        })
        .collect()
}

/// 相邻同样式的字合成一段。
fn build(cells: &[Cell<'_>], like: &Line<'_>) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for cell in cells {
        match spans.last_mut() {
            Some(last) if last.style == cell.style => last.content.to_mut().push_str(cell.text),
            _ => spans.push(Span::styled(cell.text.to_owned(), cell.style)),
        }
    }
    Line {
        spans,
        ..Line::default().style(like.style)
    }
}

fn without_trailing_space<'a, 'b>(cells: &'a [Cell<'b>]) -> &'a [Cell<'b>] {
    let end = cells
        .iter()
        .rposition(|cell| !cell.text.chars().all(char::is_whitespace))
        .map_or(0, |last| last + 1);
    &cells[..end]
}

/// 把一行折成若干行，每行不超过 `limit` 列。放得下时原样返回，不去掉尾部空格。
pub(crate) fn wrap(line: &Line<'_>, limit: usize) -> Vec<Line<'static>> {
    let limit = limit.max(1);
    let cells = cells(line);
    if cells.iter().map(|cell| cell.width).sum::<usize>() <= limit {
        return vec![build(&cells, line)];
    }

    let mut rows = Vec::new();
    let mut current: Vec<Cell<'_>> = Vec::new();
    let mut used = 0;
    let mut rest = cells.as_slice();
    while let Some(first) = rest.first() {
        let token_kind = kind(first.text);
        let length = if token_kind == Kind::Wide {
            1
        } else {
            rest.iter()
                .position(|cell| kind(cell.text) != token_kind)
                .unwrap_or(rest.len())
        };
        let (token, after) = rest.split_at(length);
        rest = after;
        let size: usize = token.iter().map(|cell| cell.width).sum();
        let space = token_kind == Kind::Space;

        if size > limit && !space {
            if !current.is_empty() {
                rows.push(build(without_trailing_space(&current), line));
                current.clear();
            }
            used = 0;
            for cell in token {
                if used + cell.width > limit {
                    rows.push(build(&current, line));
                    current.clear();
                    used = 0;
                }
                current.push(*cell);
                used += cell.width;
            }
            continue;
        }
        if used + size > limit && used > 0 {
            rows.push(build(without_trailing_space(&current), line));
            current.clear();
            used = 0;
            // 断行处的空格不带到下一行。
            if space {
                continue;
            }
        }
        current.extend_from_slice(token);
        used += size;
    }
    if !current.is_empty() {
        rows.push(build(without_trailing_space(&current), line));
    }
    rows
}

/// 写满一行就折，不管词在哪里断，空格也不丢，和终端自己折的一样。
pub(crate) fn wrap_anywhere(line: &Line<'_>, limit: usize) -> Vec<Line<'static>> {
    let cells = cells(line);
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, 0);
    for (at, cell) in cells.iter().enumerate() {
        if used + cell.width > limit && at > start {
            rows.push(build(&cells[start..at], line));
            (start, used) = (at, 0);
        }
        used += cell.width;
    }
    rows.push(build(&cells[start..], line));
    rows
}

/// 同 [`wrap`]，折出来的行从第 `indent` 列开始，与第一行里那一列的字对齐，
/// 例如 diff 对齐到行号后面。窗口窄到剩不下几列时不缩进。
pub(crate) fn wrap_hanging(line: &Line<'_>, indent: usize, limit: usize) -> Vec<Line<'static>> {
    if line_width(line) <= limit || limit < indent * 2 {
        return wrap(line, limit);
    }
    let cells = cells(line);
    let mut used = 0;
    let before = |cell: &&Cell<'_>| {
        used += cell.width;
        used <= indent
    };
    let (lead, rest) = cells.split_at(cells.iter().take_while(before).count());
    let mut lead = Some(build(lead, line));
    let blank = Line::raw(" ".repeat(indent)).style(line.style);
    wrap(&build(rest, line), limit - indent)
        .into_iter()
        .map(|row| {
            let mut line = lead.take().unwrap_or_else(|| blank.clone());
            line.spans.extend(row.spans);
            line
        })
        .collect()
}

/// 折行放下一段可能带 `\n` 的文字，每个 `\n` 都另起一行。
pub(crate) fn wrap_spans(spans: &[Span<'static>], limit: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    for span in spans {
        for (index, part) in span.content.split('\n').enumerate() {
            if index > 0 {
                lines.push(Line::default());
            }
            let last = lines.last_mut().expect("starts with one line");
            last.push_span(Span::styled(part.to_owned(), span.style));
        }
    }
    lines.iter().flat_map(|line| wrap(line, limit)).collect()
}

/// 超宽时截断并接上 `ellipsis`；省略号不带样式，同 Pi。
pub(crate) fn truncate(line: &Line<'_>, limit: usize, ellipsis: &'static str) -> Line<'static> {
    let cells = cells(line);
    if cells.iter().map(|cell| cell.width).sum::<usize>() <= limit {
        return build(&cells, line);
    }
    let room = limit.saturating_sub(width(ellipsis));
    let mut used = 0;
    let kept = cells
        .iter()
        .take_while(|cell| {
            used += cell.width;
            used <= room
        })
        .count();
    let mut result = build(&cells[..kept], line);
    if !ellipsis.is_empty() && width(ellipsis) <= limit {
        result.spans.push(Span::raw(ellipsis));
    }
    result
}

/// 从头部省略目录，例如 `…/transcript/item.rs`；连文件名都放不下时截断它。
pub(crate) fn clip_path(path: &str, room: usize) -> String {
    if width(path) <= room {
        return path.to_owned();
    }
    let mut name = path;
    while let Some((_, rest)) = name.split_once('/') {
        name = rest;
        let short = format!("…/{rest}");
        if width(&short) <= room {
            return short;
        }
    }
    truncate(&Line::raw(name), room, "…").to_string()
}
