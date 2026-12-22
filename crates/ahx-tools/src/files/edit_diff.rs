//! edit 的匹配、换行恢复与 diff 生成，照 Pi 1.9.0 的 `dist/core/tools/edit-diff.js`。
//! 所有偏移都是字节偏移：只搜索 ASCII 换行，切片边界因此总是字符边界。

use ahx_diff::{Change, diff_lines, diff_lines_within};
use serde_json::{Value, json};
use std::io::{self, Error, ErrorKind};

#[derive(Clone)]
pub(super) struct EditBlock {
    pub(super) old_text: String,
    pub(super) new_text: String,
}

pub(super) struct AppliedEdits {
    pub(super) base_content: String,
    pub(super) new_content: String,
    pub(super) replacements: Vec<Replacement>,
}

#[derive(Clone)]
pub(super) struct Replacement {
    pub(super) match_index: usize,
    pub(super) match_length: usize,
    pub(super) new_text: String,
}

const DIFF_CONTEXT: usize = 4;
const DIFF_WINDOW_MARGIN: usize = 32;
/// 覆盖文件时最多列出这么多行增删。再多读不过来，算起来也慢。
const MAX_OVERWRITTEN_LINES: usize = 2000;

pub(super) fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub(super) fn split_bom(content: &str) -> (&str, &str) {
    match content.strip_prefix('\u{feff}') {
        Some(text) => ("\u{feff}", text),
        None => ("", content),
    }
}

/// 把在 LF 归一化文本里算出的替换落回原文，未触碰的行保留原有换行。
pub(super) fn apply_replacements_to_original(
    original: &str,
    replacements: &[Replacement],
) -> String {
    let bytes = original.as_bytes();
    let mut crlf_before = 0;
    let mut next_crlf = find_from(original, "\r\n", 0);
    let mut to_original = |offset: usize| {
        while let Some(index) = next_crlf {
            if index - crlf_before < offset {
                crlf_before += 1;
                next_crlf = find_from(original, "\r\n", index + 2);
            } else {
                break;
            }
        }
        offset + crlf_before
    };

    let mut parts = String::new();
    let mut ends_with_cr = false;
    let push = |part: &str, parts: &mut String, ends_with_cr: &mut bool| {
        if part.is_empty() {
            return;
        }
        // 接缝两边各一个 CR、LF 会拼成 CRLF，补一个 LF 让它们各成一行。
        if *ends_with_cr && part.starts_with('\n') {
            parts.push('\n');
        }
        parts.push_str(part);
        *ends_with_cr = part.ends_with('\r');
    };

    let mut position = 0;
    for replacement in replacements {
        let start = to_original(replacement.match_index);
        push(&original[position..start], &mut parts, &mut ends_with_cr);
        let ending = line_ending_at(bytes, start);
        let text = if ending == "\n" {
            replacement.new_text.clone()
        } else {
            replacement.new_text.replace('\n', ending)
        };
        push(&text, &mut parts, &mut ends_with_cr);
        position = to_original(replacement.match_index + replacement.match_length);
    }
    push(&original[position..], &mut parts, &mut ends_with_cr);
    parts
}

/// offset 所在行的换行符；最后一行没有换行时取上一行的。只有全文没有 LF 时才认单独的 CR。
fn line_ending_at(bytes: &[u8], offset: usize) -> &'static str {
    let line_feed = bytes[offset.min(bytes.len())..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|index| offset.min(bytes.len()) + index)
        .or_else(|| {
            bytes[..offset.min(bytes.len())]
                .iter()
                .rposition(|byte| *byte == b'\n')
        });
    match line_feed {
        None if bytes.contains(&b'\r') => "\r",
        None => "\n",
        Some(index) if index > 0 && bytes[index - 1] == b'\r' => "\r\n",
        Some(_) => "\n",
    }
}

/// 宽松匹配前的归一化：NFKC、逐行去尾部空白、弯引号/破折号/特殊空格转 ASCII。
fn normalize_for_fuzzy(text: &str) -> String {
    let nfkc = icu_normalizer::ComposingNormalizer::new_nfkc().normalize(text);
    nfkc.split('\n')
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .map(|character| match character {
            '\u{2018}'..='\u{201b}' => '\'',
            '\u{201c}'..='\u{201f}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{00a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
            character => character,
        })
        .collect()
}

fn find_from(haystack: &str, needle: &str, from: usize) -> Option<usize> {
    haystack.get(from..)?.find(needle).map(|index| index + from)
}

/// 同一段文本出现的次数，同 JS 的 `split(sep).length - 1`：空串切出来是 UTF-16 码元个数，
/// 所以空 needle 返回码元数减一（空文本为 -1）。
fn count_occurrences(content: &str, needle: &str) -> i64 {
    if needle.is_empty() {
        return content.encode_utf16().count() as i64 - 1;
    }
    content.matches(needle).count() as i64
}

struct Found {
    index: usize,
    length: usize,
    used_fuzzy: bool,
}

fn fuzzy_find(content: &str, old_text: &str) -> Option<Found> {
    if let Some(index) = content.find(old_text) {
        return Some(Found {
            index,
            length: old_text.len(),
            used_fuzzy: false,
        });
    }
    let fuzzy_content = normalize_for_fuzzy(content);
    let fuzzy_old = normalize_for_fuzzy(old_text);
    let index = fuzzy_content.find(&fuzzy_old)?;
    Some(Found {
        index,
        length: fuzzy_old.len(),
        used_fuzzy: true,
    })
}

fn error(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidInput, message.into())
}

fn not_found_error(path: &str, index: usize, total: usize) -> Error {
    if total == 1 {
        error(format!(
            "Could not find the exact text in {path}. The old text must match exactly including all whitespace and newlines."
        ))
    } else {
        error(format!(
            "Could not find edits[{index}] in {path}. The oldText must match exactly including all whitespace and newlines."
        ))
    }
}

fn duplicate_error(path: &str, index: usize, total: usize, occurrences: i64) -> Error {
    if total == 1 {
        error(format!(
            "Found {occurrences} occurrences of the text in {path}. The text must be unique. Please provide more context to make it unique."
        ))
    } else {
        error(format!(
            "Found {occurrences} occurrences of edits[{index}] in {path}. Each oldText must be unique. Please provide more context to make it unique."
        ))
    }
}

fn empty_old_text_error(path: &str, index: usize, total: usize) -> Error {
    if total == 1 {
        error(format!("oldText must not be empty in {path}."))
    } else {
        error(format!(
            "edits[{index}].oldText must not be empty in {path}."
        ))
    }
}

fn no_change_error(path: &str, total: usize) -> Error {
    if total == 1 {
        error(format!(
            "No changes made to {path}. The replacement produced identical content. This might indicate an issue with special characters or the text not existing as expected."
        ))
    } else {
        error(format!(
            "No changes made to {path}. The replacements produced identical content."
        ))
    }
}

/// 对 LF 归一化的内容做全部替换；任何一段失败都不写盘。
pub(super) fn apply_edits_to_normalized(
    content: &str,
    edits: &[EditBlock],
    path: &str,
) -> io::Result<AppliedEdits> {
    let normalized: Vec<EditBlock> = edits
        .iter()
        .map(|edit| EditBlock {
            old_text: normalize_to_lf(&edit.old_text),
            new_text: normalize_to_lf(&edit.new_text),
        })
        .collect();
    for (index, edit) in normalized.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(empty_old_text_error(path, index, normalized.len()));
        }
    }

    let used_fuzzy = normalized
        .iter()
        .any(|edit| fuzzy_find(content, &edit.old_text).is_some_and(|found| found.used_fuzzy));
    let replacement_base = if used_fuzzy {
        normalize_for_fuzzy(content)
    } else {
        content.to_owned()
    };

    let mut matched = Vec::with_capacity(normalized.len());
    for (index, edit) in normalized.iter().enumerate() {
        let Some(found) = fuzzy_find(&replacement_base, &edit.old_text) else {
            return Err(not_found_error(path, index, normalized.len()));
        };
        let occurrences = count_occurrences(
            &normalize_for_fuzzy(&replacement_base),
            &normalize_for_fuzzy(&edit.old_text),
        );
        if occurrences > 1 {
            return Err(duplicate_error(path, index, normalized.len(), occurrences));
        }
        matched.push(Replacement {
            match_index: found.index,
            match_length: found.length,
            new_text: edit.new_text.clone(),
        });
    }

    let mut ordered: Vec<(usize, Replacement)> = matched.into_iter().enumerate().collect();
    ordered.sort_by_key(|(_, replacement)| replacement.match_index);
    for pair in ordered.windows(2) {
        let (previous_index, previous) = &pair[0];
        let (current_index, current) = &pair[1];
        if previous.match_index + previous.match_length > current.match_index {
            return Err(error(format!(
                "edits[{previous_index}] and edits[{current_index}] overlap in {path}. Merge them into one edit or target disjoint regions."
            )));
        }
    }
    let replacements: Vec<Replacement> = ordered
        .into_iter()
        .map(|(_, replacement)| replacement)
        .collect();

    let base_content = content.to_owned();
    let replacements = if used_fuzzy {
        widen_replacements_to_lines(content, &replacement_base, &replacements)?
    } else {
        replacements
    };
    let new_content = apply_replacements(&base_content, &replacements, 0);
    if base_content == new_content {
        return Err(no_change_error(path, normalized.len()));
    }
    Ok(AppliedEdits {
        base_content,
        new_content,
        replacements,
    })
}

fn apply_replacements(content: &str, replacements: &[Replacement], offset: usize) -> String {
    let mut result = content.to_owned();
    for replacement in replacements.iter().rev() {
        let start = replacement.match_index - offset;
        result.replace_range(
            start..start + replacement.match_length,
            &replacement.new_text,
        );
    }
    result
}

struct Span {
    start: usize,
    end: usize,
}

/// 逐行区间，含行尾换行；同 `content.match(/[^\n]*\n|[^\n]+/g)`。
fn line_spans(content: &str) -> Vec<Span> {
    let bytes = content.as_bytes();
    let mut spans = Vec::new();
    let mut start = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            spans.push(Span {
                start,
                end: index + 1,
            });
            start = index + 1;
        }
    }
    if start < bytes.len() {
        spans.push(Span {
            start,
            end: bytes.len(),
        });
    }
    spans
}

fn replacement_line_range(spans: &[Span], replacement: &Replacement) -> Option<(usize, usize)> {
    let start = replacement.match_index;
    let end = replacement.match_index + replacement.match_length;
    let first = spans
        .iter()
        .position(|span| start >= span.start && start < span.end)?;
    let mut last = first;
    while last < spans.len() && spans[last].end < end {
        last += 1;
    }
    if last >= spans.len() {
        return None;
    }
    Some((first, last + 1))
}

/// 宽松命中后把替换扩大到所触行的整行，未触行的原文一个字节都不改。
fn widen_replacements_to_lines(
    original: &str,
    base: &str,
    replacements: &[Replacement],
) -> io::Result<Vec<Replacement>> {
    let original_spans = line_spans(original);
    let base_spans = line_spans(base);
    if original_spans.len() != base_spans.len() {
        return Err(error(
            "Cannot preserve unchanged lines because the base content has a different line count.",
        ));
    }
    let mut groups: Vec<(usize, usize, Vec<Replacement>)> = Vec::new();
    for replacement in replacements {
        let Some((first, last)) = replacement_line_range(&base_spans, replacement) else {
            return Err(error("Replacement range is outside the base content."));
        };
        match groups.last_mut() {
            Some(group) if first < group.1 => {
                group.1 = group.1.max(last);
                group.2.push(replacement.clone());
            }
            _ => groups.push((first, last, vec![replacement.clone()])),
        }
    }
    let mut widened = Vec::with_capacity(groups.len());
    for (first, last, group) in groups {
        let group_start = base_spans[first].start;
        let group_end = base_spans[last - 1].end;
        let original_start = original_spans[first].start;
        widened.push(Replacement {
            match_index: original_start,
            match_length: original_spans[last - 1].end - original_start,
            new_text: apply_replacements(&base[group_start..group_end], &group, group_start),
        });
    }
    Ok(widened)
}

/// edit 的结构化结果：展示用 diff、unified patch、新文件里第一处改动的行号。
pub(super) fn generate_edit_diff(
    path: &str,
    base: &str,
    new: &str,
    replacements: &[Replacement],
) -> Value {
    let (width, skip) = number_column(base, new);
    let mut output = Vec::new();
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut first_changed: Option<usize> = None;
    for window in diff_windows(base, replacements) {
        let old_text = &base[window.old_start..window.old_end];
        let new_text = &new[window.new_start..window.new_end];
        let (lines, first) = format_display_diff(
            &diff_lines(old_text, new_text),
            window.old_line + 1,
            window.new_line + 1,
            width,
            skip.clone(),
        );
        if first_changed.is_none() {
            first_changed = first;
        }
        let mut lines = lines;
        // 两段都跳过同一段未改动的行时只留一个省略号。
        if output.last().map(String::as_str) == Some(skip.as_str())
            && lines.first().map(String::as_str) == Some(skip.as_str())
        {
            lines.remove(0);
        }
        output.extend(lines);
        for mut hunk in structured_patch(path, old_text, new_text) {
            hunk.old_start += window.old_line;
            hunk.new_start += window.new_line;
            hunks.push(hunk);
        }
    }
    let patch = format_patch(path, &hunks);
    let mut details = json!({
        "diff": output.join("\n"),
        "patch": patch,
    });
    if let Some(line) = first_changed {
        details["firstChangedLine"] = json!(line);
    }
    details
}

/// 整个文件被覆盖时改了哪里，写法同 [`generate_edit_diff`]；换行风格和 BOM 不算改动。
/// 增删太多时返回 None。
pub(super) fn generate_overwrite_diff(old: &str, new: &str) -> Option<Value> {
    let [old, new] = [old, new].map(|text| normalize_to_lf(split_bom(text).1));
    let changes = diff_lines_within(&old, &new, MAX_OVERWRITTEN_LINES)?;
    let (width, skip) = number_column(&old, &new);
    let (lines, _) = format_display_diff(&changes, 1, 1, width, skip);
    Some(json!({ "diff": lines.join("\n") }))
}

/// 行号占几列，以及跳过未改动的行时写的省略号。
fn number_column(old: &str, new: &str) -> (usize, String) {
    let width = count_lines(old).max(count_lines(new)).to_string().len();
    (width, format!("{}...", " ".repeat(width + 2)))
}

fn count_lines(text: &str) -> usize {
    text.as_bytes()
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1
}

fn count_line_feeds(text: &str, start: usize, end: usize) -> usize {
    let end = end.min(text.len());
    if start >= end {
        return 0;
    }
    text.as_bytes()[start..end]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
}

struct Window {
    old_start: usize,
    old_end: usize,
    old_line: usize,
    new_start: usize,
    new_end: usize,
    new_line: usize,
}

fn line_start_before(text: &str, offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    text.as_bytes()[..offset.min(text.len())]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1)
}

fn diff_windows(base: &str, replacements: &[Replacement]) -> Vec<Window> {
    let mut windows: Vec<Window> = Vec::new();
    let (mut offset_delta, mut line_delta) = (0isize, 0isize);
    let (mut cursor_offset, mut cursor_line) = (0usize, 0usize);
    for replacement in replacements {
        let match_end = replacement.match_index + replacement.match_length;
        let mut start = line_start_before(base, replacement.match_index);
        for _ in 0..DIFF_WINDOW_MARGIN {
            if start == 0 {
                break;
            }
            start = line_start_before(base, start - 1);
        }
        let mut end = match_end;
        for index in 0..=DIFF_WINDOW_MARGIN {
            if end >= base.len() {
                break;
            }
            let from = if index == 0 {
                (match_end.saturating_sub(1)).max(replacement.match_index)
            } else {
                end
            };
            end = find_from(base, "\n", from).map_or(base.len(), |index| index + 1);
        }
        let offset_step = replacement.new_text.len() as isize - replacement.match_length as isize;
        let line_step = count_line_feeds(&replacement.new_text, 0, replacement.new_text.len())
            as isize
            - count_line_feeds(base, replacement.match_index, match_end) as isize;
        match windows.last_mut() {
            Some(previous) if start <= previous.old_end => {
                previous.old_end = previous.old_end.max(end);
                previous.new_end =
                    (previous.old_end as isize + offset_delta + offset_step) as usize;
            }
            _ => {
                cursor_line += count_line_feeds(base, cursor_offset, start);
                cursor_offset = start;
                windows.push(Window {
                    old_start: start,
                    old_end: end,
                    old_line: cursor_line,
                    new_start: (start as isize + offset_delta) as usize,
                    new_end: (end as isize + offset_delta + offset_step) as usize,
                    new_line: (cursor_line as isize + line_delta) as usize,
                });
            }
        }
        offset_delta += offset_step;
        line_delta += line_step;
    }
    windows
}

fn format_display_diff(
    parts: &[Change],
    old_start: usize,
    new_start: usize,
    width: usize,
    skip: String,
) -> (Vec<String>, Option<usize>) {
    let mut output = Vec::new();
    let (mut old_line, mut new_line) = (old_start, new_start);
    let mut last_was_change = false;
    let mut first_changed = None;
    for (index, part) in parts.iter().enumerate() {
        let mut raw: Vec<&str> = part.value.split('\n').collect();
        if raw.last() == Some(&"") {
            raw.pop();
        }
        if part.added || part.removed {
            if first_changed.is_none() {
                first_changed = Some(new_line);
            }
            for line in raw {
                if part.added {
                    output.push(format!("+{new_line:>width$} {line}"));
                    new_line += 1;
                } else {
                    output.push(format!("-{old_line:>width$} {line}"));
                    old_line += 1;
                }
            }
            last_was_change = true;
            continue;
        }

        let has_leading = last_was_change;
        let has_trailing =
            index + 1 < parts.len() && (parts[index + 1].added || parts[index + 1].removed);
        let context = DIFF_CONTEXT;
        match (has_leading, has_trailing) {
            (true, true) if raw.len() <= context * 2 => {
                for line in raw {
                    output.push(format!(" {old_line:>width$} {line}"));
                    old_line += 1;
                    new_line += 1;
                }
            }
            (true, true) => {
                let skipped = raw.len() - context * 2;
                for line in &raw[..context] {
                    output.push(format!(" {old_line:>width$} {line}"));
                    old_line += 1;
                    new_line += 1;
                }
                output.push(skip.clone());
                old_line += skipped;
                new_line += skipped;
                for line in &raw[raw.len() - context..] {
                    output.push(format!(" {old_line:>width$} {line}"));
                    old_line += 1;
                    new_line += 1;
                }
            }
            (true, false) => {
                for line in raw.iter().take(context) {
                    output.push(format!(" {old_line:>width$} {line}"));
                    old_line += 1;
                    new_line += 1;
                }
                let skipped = raw.len().saturating_sub(context);
                if skipped > 0 {
                    output.push(skip.clone());
                    old_line += skipped;
                    new_line += skipped;
                }
            }
            (false, true) => {
                let skipped = raw.len().saturating_sub(context);
                if skipped > 0 {
                    output.push(skip.clone());
                    old_line += skipped;
                    new_line += skipped;
                }
                for line in &raw[skipped..] {
                    output.push(format!(" {old_line:>width$} {line}"));
                    old_line += 1;
                    new_line += 1;
                }
            }
            (false, false) => {
                old_line += raw.len();
                new_line += raw.len();
            }
        }
        last_was_change = false;
    }
    (output, first_changed)
}

pub(super) struct Hunk {
    pub(super) old_start: usize,
    pub(super) old_lines: usize,
    pub(super) new_start: usize,
    pub(super) new_lines: usize,
    pub(super) lines: Vec<String>,
}

/// 每行带换行符，末尾为空串时去掉，末行缺换行时补回再裁掉。
fn split_lines_with_endings(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.split('\n').map(|line| format!("{line}\n")).collect();
    if text.ends_with('\n') {
        lines.pop();
    } else {
        let last = lines.pop().unwrap_or_default();
        lines.push(last.trim_end_matches('\n').to_owned());
    }
    lines
}

fn structured_patch(_path: &str, old: &str, new: &str) -> Vec<Hunk> {
    let mut diff = diff_lines(old, new);
    diff.push(Change {
        value: String::new(),
        added: false,
        removed: false,
    });
    // 末尾那条空值按 JS 的 `{value: '', lines: []}` 处理：只用来收尾，不贡献上下文行。
    let mut entries: Vec<(bool, bool, Vec<String>)> = diff
        .iter()
        .map(|change| {
            (
                change.added,
                change.removed,
                split_lines_with_endings(&change.value),
            )
        })
        .collect();
    if let Some(last) = entries.last_mut() {
        last.2.clear();
    }
    let context = DIFF_CONTEXT;
    let mut hunks = Vec::new();
    let (mut old_range_start, mut new_range_start) = (0usize, 0usize);
    let mut current: Vec<String> = Vec::new();
    let (mut old_line, mut new_line) = (1usize, 1usize);
    for index in 0..entries.len() {
        let (added, removed, lines) = entries[index].clone();
        if added || removed {
            if old_range_start == 0 {
                old_range_start = old_line;
                new_range_start = new_line;
                if index > 0 {
                    let previous = &entries[index - 1].2;
                    current = if context > 0 {
                        previous
                            .iter()
                            .skip(previous.len().saturating_sub(context))
                            .map(|line| format!(" {line}"))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    old_range_start -= current.len();
                    new_range_start -= current.len();
                }
            }
            for line in &lines {
                current.push(format!("{}{line}", if added { '+' } else { '-' }));
            }
            if added {
                new_line += lines.len();
            } else {
                old_line += lines.len();
            }
            continue;
        }

        if old_range_start != 0 {
            if lines.len() <= context * 2 && index + 2 < entries.len() {
                for line in &lines {
                    current.push(format!(" {line}"));
                }
            } else {
                let context_size = lines.len().min(context);
                for line in lines.iter().take(context_size) {
                    current.push(format!(" {line}"));
                }
                hunks.push(Hunk {
                    old_start: old_range_start,
                    old_lines: old_line - old_range_start + context_size,
                    new_start: new_range_start,
                    new_lines: new_line - new_range_start + context_size,
                    lines: std::mem::take(&mut current),
                });
                old_range_start = 0;
                new_range_start = 0;
            }
        }
        old_line += lines.len();
        new_line += lines.len();
    }

    for hunk in &mut hunks {
        let mut index = 0;
        while index < hunk.lines.len() {
            if let Some(stripped) = hunk.lines[index].strip_suffix('\n') {
                hunk.lines[index] = stripped.to_owned();
                index += 1;
            } else {
                hunk.lines
                    .insert(index + 1, "\\ No newline at end of file".to_owned());
                index += 2;
            }
        }
    }
    hunks
}

fn format_patch(path: &str, hunks: &[Hunk]) -> String {
    let mut lines = vec![format!("--- {path}"), format!("+++ {path}")];
    for hunk in hunks {
        let mut old_start = hunk.old_start;
        let mut new_start = hunk.new_start;
        if hunk.old_lines == 0 {
            old_start -= 1;
        }
        if hunk.new_lines == 0 {
            new_start -= 1;
        }
        lines.push(format!(
            "@@ -{old_start},{} +{new_start},{} @@",
            hunk.old_lines, hunk.new_lines
        ));
        lines.extend(hunk.lines.iter().cloned());
    }
    lines.join("\n") + "\n"
}
