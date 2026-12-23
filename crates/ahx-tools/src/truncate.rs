//! 工具输出的截断规则，照 Pi 1.9.0 的 `dist/core/tools/truncate.js`。

use serde::Serialize;

pub(crate) const MAX_LINES: usize = 2_000;
pub(crate) const MAX_BYTES: usize = 50 * 1024;
/// grep 每行最多保留的字符数。
pub(crate) const GREP_MAX_LINE_LENGTH: usize = 500;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Truncation {
    pub(crate) content: String,
    pub(crate) truncated: bool,
    #[serde(rename = "truncatedBy")]
    pub(crate) truncated_by: Option<&'static str>,
    #[serde(rename = "totalLines")]
    pub(crate) total_lines: usize,
    #[serde(rename = "totalBytes")]
    pub(crate) total_bytes: usize,
    #[serde(rename = "outputLines")]
    pub(crate) output_lines: usize,
    #[serde(rename = "outputBytes")]
    pub(crate) output_bytes: usize,
    #[serde(rename = "lastLinePartial")]
    pub(crate) last_line_partial: bool,
    #[serde(rename = "firstLineExceedsLimit")]
    pub(crate) first_line_exceeds_limit: bool,
    #[serde(rename = "maxLines")]
    pub(crate) max_lines: usize,
    #[serde(rename = "maxBytes")]
    pub(crate) max_bytes: usize,
}

fn split_lines_for_counting(content: &str) -> Vec<&str> {
    if content.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = content.split('\n').collect();
    if content.ends_with('\n') {
        lines.pop();
    }
    lines
}

/// `512B`、`1.5KB`、`2.0MB`。
pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// 从头部保留若干行或若干字节，先到者为准；不返回半行。
pub(crate) fn truncate_head(content: &str, max_lines: usize) -> Truncation {
    let max_bytes = MAX_BYTES;
    let total_bytes = content.len();
    let lines = split_lines_for_counting(content);
    let total_lines = lines.len();

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return Truncation {
            content: content.to_owned(),
            truncated: false,
            truncated_by: None,
            total_lines,
            total_bytes,
            output_lines: total_lines,
            output_bytes: total_bytes,
            last_line_partial: false,
            first_line_exceeds_limit: false,
            max_lines,
            max_bytes,
        };
    }

    let first_line_bytes = lines.first().map_or(0, |line| line.len());
    if first_line_bytes > max_bytes {
        return Truncation {
            content: String::new(),
            truncated: true,
            truncated_by: Some("bytes"),
            total_lines,
            total_bytes,
            output_lines: 0,
            output_bytes: 0,
            last_line_partial: false,
            first_line_exceeds_limit: true,
            max_lines,
            max_bytes,
        };
    }

    let mut output: Vec<&str> = Vec::new();
    let mut bytes = 0;
    let mut truncated_by = "lines";
    for (index, line) in lines.iter().enumerate().take(max_lines) {
        let line_bytes = line.len() + usize::from(index > 0);
        if bytes + line_bytes > max_bytes {
            truncated_by = "bytes";
            break;
        }
        output.push(line);
        bytes += line_bytes;
    }
    if output.len() == max_lines && bytes <= max_bytes {
        truncated_by = "lines";
    }
    let result = output.join("\n");
    Truncation {
        output_lines: output.len(),
        output_bytes: result.len(),
        content: result,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
        last_line_partial: false,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}

fn is_blank_line(line: &str) -> bool {
    line.trim().is_empty()
}

fn truncate_string_to_bytes_from_end(text: &str, max_bytes: isize) -> String {
    let bytes = text.as_bytes();
    if max_bytes <= 0 || bytes.len() as isize <= max_bytes {
        return if max_bytes <= 0 && !text.is_empty() {
            String::new()
        } else {
            text.to_owned()
        };
    }
    let mut start = bytes.len() - max_bytes as usize;
    while start < bytes.len() && (bytes[start] & 0xc0) == 0x80 {
        start += 1;
    }
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// 保留最后若干行或若干字节，先到者为准；可能留下最后那一行的尾部片段。
pub(crate) fn truncate_tail(content: &str) -> Truncation {
    let max_lines = MAX_LINES;
    let max_bytes = MAX_BYTES;
    let total_bytes = content.len();
    let lines = split_lines_for_counting(content);
    let total_lines = lines.len();

    if total_lines <= max_lines && total_bytes <= max_bytes {
        return Truncation {
            content: content.to_owned(),
            truncated: false,
            truncated_by: None,
            total_lines,
            total_bytes,
            output_lines: total_lines,
            output_bytes: total_bytes,
            last_line_partial: false,
            first_line_exceeds_limit: false,
            max_lines,
            max_bytes,
        };
    }

    let mut output: Vec<String> = Vec::new();
    let mut output_bytes = 0usize;
    let mut truncated_by = "lines";
    let mut last_line_partial = false;
    for line in lines.iter().rev() {
        if output.len() >= max_lines {
            break;
        }
        let line_bytes = line.len() + usize::from(!output.is_empty());
        if output_bytes + line_bytes > max_bytes {
            truncated_by = "bytes";
            let remaining =
                max_bytes as isize - output_bytes as isize - isize::from(!output.is_empty());
            if output.is_empty()
                || (!is_blank_line(line)
                    && output.iter().all(|item| is_blank_line(item))
                    && remaining > 0)
            {
                let piece = truncate_string_to_bytes_from_end(line, remaining);
                output_bytes += line_bytes - line.len() + piece.len();
                output.insert(0, piece);
                last_line_partial = true;
            }
            break;
        }
        output.insert(0, (*line).to_owned());
        output_bytes += line_bytes;
    }
    if output.len() >= max_lines && output_bytes <= max_bytes {
        truncated_by = "lines";
    }

    let result = output.join("\n");
    Truncation {
        output_bytes: result.len(),
        output_lines: output.len(),
        content: result,
        truncated: true,
        truncated_by: Some(truncated_by),
        total_lines,
        total_bytes,
        last_line_partial,
        first_line_exceeds_limit: false,
        max_lines,
        max_bytes,
    }
}

/// 单行截到 `max_chars` 个 UTF-16 码元，超出时加 `... [truncated]`；不切开代理对。
pub(crate) fn truncate_line(line: &str) -> (String, bool) {
    let units: Vec<u16> = line.encode_utf16().collect();
    if units.len() <= GREP_MAX_LINE_LENGTH {
        return (line.to_owned(), false);
    }
    let mut end = GREP_MAX_LINE_LENGTH;
    let is_high = |unit: u16| (0xd800..=0xdbff).contains(&unit);
    let is_low = |unit: u16| (0xdc00..=0xdfff).contains(&unit);
    if end > 0 && is_high(units[end - 1]) && is_low(units[end]) {
        end -= 1;
    }
    (
        format!("{}... [truncated]", String::from_utf16_lossy(&units[..end])),
        true,
    )
}
