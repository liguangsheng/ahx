//! 鼠标选择文字：按字拖选，双击选词，三击选行。

use crate::{
    text::{line_width, width},
    transcript::Position,
};
use ratatui::text::Line;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// 双击时与相邻的词连成一体，整个路径或选项一次选中，例如 `src/main.rs`、`--no-motion`。
const JOINERS: [&str; 7] = ["/", "-", "+", "\\", "~", "_", "."];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Point {
    pub(crate) at: Position,
    pub(crate) column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Character,
    Word,
    Line,
}

/// 从按下的那个单位到指针所在的单位，左闭右开。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    unit: Unit,
    first: (Point, Point),
    last: (Point, Point),
}

impl Selection {
    pub(crate) fn new(at: Position, column: usize, line: &Line<'_>, unit: Unit) -> Self {
        let range = range(at, column, line, unit);
        Self {
            unit,
            first: range,
            last: range,
        }
    }

    pub(crate) fn extend(&mut self, at: Position, column: usize, line: &Line<'_>) {
        self.last = range(at, column, line, self.unit);
    }

    /// 按字选择时，只点了一下不算选中。
    pub(crate) fn is_empty(&self) -> bool {
        self.unit == Unit::Character && self.first == self.last
    }

    pub(crate) fn bounds(&self) -> (Point, Point) {
        (self.first.0.min(self.last.0), self.first.1.max(self.last.1))
    }

    /// 某一行里选中的列；`width` 是这一行的宽度。
    pub(crate) fn columns(&self, at: Position, width: usize) -> Option<Range<usize>> {
        let (from, to) = self.bounds();
        if self.is_empty() || at < from.at || at > to.at {
            return None;
        }
        let start = if at == from.at { from.column } else { 0 };
        let end = if at == to.at { to.column } else { width };
        (start < end.min(width)).then(|| start..end.min(width))
    }
}

fn range(at: Position, column: usize, line: &Line<'_>, unit: Unit) -> (Point, Point) {
    let text = line.to_string();
    let columns = match unit {
        Unit::Character => cell(&text, column),
        Unit::Word => word(&text, column),
        Unit::Line => 0..line_width(line),
    };
    let point = |column| Point { at, column };
    (point(columns.start), point(columns.end))
}

/// 指针下的字占哪几列；汉字占两列，点在哪一列都算。
fn cell(text: &str, column: usize) -> Range<usize> {
    let mut start = 0;
    for grapheme in text.graphemes(true) {
        let end = start + width(grapheme);
        if column < end {
            return start..end;
        }
        start = end;
    }
    column..column + 1
}

fn word(text: &str, column: usize) -> Range<usize> {
    struct Piece {
        columns: Range<usize>,
        joiner: bool,
        selectable: bool,
    }
    let mut start = 0;
    let pieces: Vec<Piece> = text
        .split_word_bounds()
        // `main.rs` 在 Unicode 规则里是一个词，`a/b` 不是，统一拆开再按规则连。
        .map(|text| {
            let columns = start..start + width(text);
            start = columns.end;
            let joiner = JOINERS.contains(&text);
            Piece {
                columns,
                joiner,
                selectable: joiner || text.chars().any(char::is_alphanumeric),
            }
        })
        .collect();
    let Some(index) = pieces
        .iter()
        .position(|piece| piece.columns.contains(&column))
    else {
        return cell(text, column);
    };
    let joined = |left: &Piece, right: &Piece| {
        left.selectable && right.selectable && (left.joiner || right.joiner)
    };
    let mut first = index;
    while first > 0 && joined(&pieces[first - 1], &pieces[first]) {
        first -= 1;
    }
    let mut last = index;
    while last + 1 < pieces.len() && joined(&pieces[last], &pieces[last + 1]) {
        last += 1;
    }
    pieces[first].columns.start..pieces[last].columns.end
}

/// 一行里某几列的文字。
pub(crate) fn slice(line: &Line<'_>, columns: Range<usize>) -> String {
    let text = line.to_string();
    let mut start = 0;
    text.graphemes(true)
        .filter(|grapheme| {
            let from = start;
            start += width(grapheme);
            from >= columns.start && from < columns.end
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(row: usize) -> Position {
        Position { entry: 0, row }
    }

    fn picked(text: &str, column: usize, unit: Unit) -> String {
        let line = Line::from(text.to_owned());
        let selection = Selection::new(at(0), column, &line, unit);
        let (from, to) = selection.bounds();
        slice(&line, from.column..to.column)
    }

    #[test]
    fn double_click_takes_whole_paths_and_words() {
        for (text, column, expected) in [
            ("see src/main.rs now", 8, "src/main.rs"),
            ("run --no-motion", 6, "--no-motion"),
            ("a (word) b", 4, "word"),
            ("a (word) b", 2, "("),
            ("one two", 3, " "),
        ] {
            assert_eq!(
                picked(text, column, Unit::Word),
                expected,
                "{text}@{column}"
            );
        }
        assert_eq!(picked("中文 abc", 1, Unit::Character), "中");
        assert_eq!(picked(" whole line ", 3, Unit::Line), " whole line ");
    }

    #[test]
    fn dragging_covers_rows_in_either_direction() {
        let line = Line::from("0123456789");
        let mut selection = Selection::new(at(2), 4, &line, Unit::Character);
        assert!(selection.is_empty());
        assert_eq!(selection.columns(at(2), 10), None);
        selection.extend(at(4), 2, &line);
        assert_eq!(selection.columns(at(1), 10), None);
        assert_eq!(selection.columns(at(2), 10), Some(4..10));
        assert_eq!(selection.columns(at(3), 10), Some(0..10));
        assert_eq!(selection.columns(at(4), 10), Some(0..3));
        selection.extend(at(1), 7, &line);
        assert_eq!(selection.columns(at(1), 10), Some(7..10));
        assert_eq!(selection.columns(at(2), 10), Some(0..5));
    }

    #[test]
    fn dragging_after_a_double_click_extends_by_words() {
        let line = Line::from("one two three");
        let mut selection = Selection::new(at(0), 5, &line, Unit::Word);
        assert!(!selection.is_empty());
        selection.extend(at(0), 9, &line);
        assert_eq!(selection.columns(at(0), 13), Some(4..13));
        selection.extend(at(0), 0, &line);
        assert_eq!(selection.columns(at(0), 13), Some(0..7));
    }
}
