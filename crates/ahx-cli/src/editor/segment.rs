//! 把一行切成光标能停的最小单位：字形，或者整个粘贴标记。

use crate::text::width;
use std::{collections::BTreeMap, sync::Arc};
use unicode_segmentation::UnicodeSegmentation;

/// 粘贴标记的编号和原文。每条撤销记录都带着一份，原文可能很大，所以共用。
pub(super) type Pastes = BTreeMap<usize, Arc<str>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Segment<'a> {
    pub(super) start: usize,
    pub(super) text: &'a str,
    /// 粘贴标记，例如 `[paste #1 +123 lines]`，编辑时当作一个字。
    pub(super) marker: bool,
}

impl Segment<'_> {
    pub(super) fn end(&self) -> usize {
        self.start + self.text.len()
    }

    pub(super) fn width(&self) -> usize {
        width(self.text)
    }

    pub(super) fn blank(&self) -> bool {
        !self.marker && self.text.chars().all(char::is_whitespace)
    }
}

/// 从 `line` 的 `from` 处开始找下一个标记，返回起止位置和编号。
pub(super) fn next_marker(line: &str, from: usize) -> Option<(usize, usize, usize)> {
    const OPEN: &str = "[paste #";
    let mut at = from;
    loop {
        let start = at + line.get(at..)?.find(OPEN)?;
        at = start + OPEN.len();
        let rest = &line[at..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let Ok(id) = rest[..digits].parse() else {
            continue;
        };
        let close = rest.find(']')?;
        if is_size(&rest[digits..close]) {
            return Some((start, at + close + 1, id));
        }
    }
}

/// 编号后面的部分：` +123 lines`、` 1234 chars`，或者没有。
fn is_size(text: &str) -> bool {
    let number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    text.is_empty()
        || text
            .strip_prefix(" +")
            .and_then(|text| text.strip_suffix(" lines"))
            .is_some_and(number)
        || text
            .strip_prefix(' ')
            .and_then(|text| text.strip_suffix(" chars"))
            .is_some_and(number)
}

/// 按字形切分，已登记的标记合成一段。
pub(super) fn segments<'a>(line: &'a str, pastes: &Pastes) -> Vec<Segment<'a>> {
    split(line, pastes, |text| text.graphemes(true).collect())
}

/// 按单词切分；连续的空白和标点各自成段。
fn words<'a>(line: &'a str, pastes: &Pastes) -> Vec<Segment<'a>> {
    split(line, pastes, |text| text.split_word_bounds().collect())
}

fn split<'a>(
    line: &'a str,
    pastes: &Pastes,
    cut: impl Fn(&'a str) -> Vec<&'a str>,
) -> Vec<Segment<'a>> {
    let mut output = Vec::new();
    let plain = |from: usize, to: usize, output: &mut Vec<Segment<'a>>| {
        let mut start = from;
        for text in cut(&line[from..to]) {
            output.push(Segment {
                start,
                text,
                marker: false,
            });
            start += text.len();
        }
    };
    let mut done = 0;
    let mut search = 0;
    while !pastes.is_empty()
        && let Some((start, end, id)) = next_marker(line, search)
    {
        search = end;
        if !pastes.contains_key(&id) {
            continue;
        }
        plain(done, start, &mut output);
        output.push(Segment {
            start,
            text: &line[start..end],
            marker: true,
        });
        done = end;
    }
    plain(done, line.len(), &mut output);
    output
}

fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
}

fn is_word(segment: &Segment<'_>) -> bool {
    segment.text.chars().any(char::is_alphanumeric)
}

/// 光标左移一个词后的位置：先跳过空白，再跳过一个词或一串标点。
pub(super) fn word_left(line: &str, cursor: usize, pastes: &Pastes) -> usize {
    let mut segments = words(&line[..cursor], pastes);
    while segments.last().is_some_and(Segment::blank) {
        segments.pop();
    }
    let Some(last) = segments.last() else {
        return 0;
    };
    if last.marker {
        return last.start;
    }
    if is_word(last) {
        // `foo.bar` 可能是一段，停在最后一个标点之后。
        return last
            .text
            .rfind(is_punctuation)
            .map_or(last.start, |at| last.start + at + 1);
    }
    let run = segments
        .iter()
        .rev()
        .take_while(|segment| !segment.marker && !segment.blank() && !is_word(segment))
        .last();
    run.map_or(last.start, |segment| segment.start)
}

/// 光标右移一个词后的位置。
pub(super) fn word_right(line: &str, cursor: usize, pastes: &Pastes) -> usize {
    let rest = &line[cursor..];
    let segments = words(rest, pastes);
    let mut segments = segments.iter().skip_while(|segment| segment.blank());
    let Some(first) = segments.next() else {
        return line.len();
    };
    if first.marker {
        return cursor + first.end();
    }
    if is_word(first) {
        let length = first.text.find(is_punctuation).unwrap_or(first.text.len());
        return cursor + first.start + length;
    }
    let end = segments
        .take_while(|segment| !segment.marker && !segment.blank() && !is_word(segment))
        .last()
        .map_or(first.end(), Segment::end);
    cursor + end
}
