//! 流式输出累积器，照 Pi 1.9.0 的 `dist/core/tools/output-accumulator.js`。
//! 只保留工具需要的尾部快照与临时全文；完整输出读取（structuredContent）不在 ahx 工具接口里。

use crate::truncate::{self, Truncation};
use std::{io::Write, path::PathBuf};

/// 最后一行最多取这么多字节。
const LAST_LINE: usize = 1024;

pub(crate) enum FullOutputFile {
    Saved(PathBuf),
    Failed(String),
}

pub(crate) struct Snapshot {
    pub(crate) content: String,
    pub(crate) truncation: Truncation,
    pub(crate) full_output_file: Option<FullOutputFile>,
}

enum TempFile {
    Open {
        file: tempfile::NamedTempFile,
        path: PathBuf,
    },
    Saved(PathBuf),
    Failed(String),
}

/// 同 `new TextDecoder()`：非致命，流式解码，开头的 BOM 被吞掉。
pub(crate) struct Decoder {
    pending: Vec<u8>,
    started: bool,
}

impl Decoder {
    pub(crate) fn new() -> Self {
        Self {
            pending: Vec::new(),
            started: false,
        }
    }

    pub(crate) fn decode(&mut self, data: &[u8], stream: bool) -> String {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(data);
        let mut out = String::new();
        let mut index = 0;
        while index < bytes.len() {
            match std::str::from_utf8(&bytes[index..]) {
                Ok(text) => {
                    out.push_str(text);
                    index = bytes.len();
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    if valid > 0 {
                        out.push_str(
                            std::str::from_utf8(&bytes[index..index + valid]).unwrap_or_default(),
                        );
                        index += valid;
                    }
                    match error.error_len() {
                        Some(length) => {
                            out.push('\u{fffd}');
                            index += length;
                        }
                        None if stream => {
                            self.pending.extend_from_slice(&bytes[index..]);
                            index = bytes.len();
                        }
                        None => {
                            out.push('\u{fffd}');
                            index = bytes.len();
                        }
                    }
                }
            }
        }
        if !self.started && (!stream || !out.is_empty()) {
            self.started = true;
            if out.starts_with('\u{feff}') {
                out.drain(..'\u{feff}'.len_utf8());
            }
        }
        out
    }
}

pub(crate) struct OutputAccumulator {
    max_lines: usize,
    max_bytes: usize,
    max_rolling_bytes: usize,
    prefix: String,
    decoder: Decoder,
    raw_chunks: Vec<Vec<u8>>,
    tail_text: String,
    tail_bytes: usize,
    tail_starts_at_line_boundary: bool,
    total_raw_bytes: usize,
    total_decoded_bytes: usize,
    completed_lines: usize,
    total_lines: usize,
    current_line_bytes: usize,
    has_open_line: bool,
    finished: bool,
    temp_file: Option<TempFile>,
}

impl OutputAccumulator {
    pub(crate) fn new(prefix: &str) -> Self {
        let max_lines = truncate::MAX_LINES;
        let max_bytes = truncate::MAX_BYTES;
        Self {
            max_lines,
            max_bytes,
            max_rolling_bytes: (max_bytes * 2).max(1),
            prefix: prefix.to_owned(),
            decoder: Decoder::new(),
            raw_chunks: Vec::new(),
            tail_text: String::new(),
            tail_bytes: 0,
            tail_starts_at_line_boundary: true,
            total_raw_bytes: 0,
            total_decoded_bytes: 0,
            completed_lines: 0,
            total_lines: 0,
            current_line_bytes: 0,
            has_open_line: false,
            finished: false,
            temp_file: None,
        }
    }

    pub(crate) fn append(&mut self, data: &[u8]) {
        if self.finished {
            return;
        }
        self.total_raw_bytes += data.len();
        let text = self.decoder.decode(data, true);
        self.append_decoded_text(&text);
        if self.temp_file.is_some() || self.should_use_temp_file() {
            self.ensure_temp_file();
            self.write_temp(data);
        } else if !data.is_empty() {
            self.raw_chunks.push(data.to_vec());
        }
    }

    pub(crate) fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let text = self.decoder.decode(&[], false);
        self.append_decoded_text(&text);
        if self.should_use_temp_file() {
            self.ensure_temp_file();
        }
    }

    pub(crate) fn snapshot(&mut self, persist_if_truncated: bool) -> Snapshot {
        let tail_truncation = truncate::truncate_tail(&self.get_retained_text());
        let truncated =
            self.total_lines > self.max_lines || self.total_decoded_bytes > self.max_bytes;
        let truncated_by = if truncated {
            tail_truncation
                .truncated_by
                .or(Some(if self.total_decoded_bytes > self.max_bytes {
                    "bytes"
                } else {
                    "lines"
                }))
        } else {
            None
        };
        let truncation = Truncation {
            truncated,
            truncated_by,
            total_lines: self.total_lines,
            total_bytes: self.total_decoded_bytes,
            max_lines: self.max_lines,
            max_bytes: self.max_bytes,
            ..tail_truncation
        };
        if persist_if_truncated && truncation.truncated {
            self.ensure_temp_file();
        }
        let content = truncation.content.clone();
        let full_output_file = self.temp_result();
        Snapshot {
            content,
            truncation,
            full_output_file,
        }
    }

    pub(crate) fn last_line_bytes(&self) -> usize {
        self.current_line_bytes
    }

    /// 一共收到多少字节。
    pub(crate) fn size(&self) -> usize {
        self.total_raw_bytes
    }

    /// 最后一行有字的输出，太长的只取末尾。进度条用 `\r` 盖掉的部分不算。
    pub(crate) fn last_line(&self) -> &str {
        let mut start = self.tail_text.len().saturating_sub(LAST_LINE);
        while !self.tail_text.is_char_boundary(start) {
            start += 1;
        }
        let end = self.tail_text[start..].trim_end();
        let last = end.rsplit(['\n', '\r']).next().unwrap_or_default();
        last.trim_start()
    }

    /// 不等输出变长就开始写完整输出，返回写在哪个文件；写不了时返回原因。
    pub(crate) fn save(&mut self) -> Result<PathBuf, String> {
        self.ensure_temp_file();
        match self.temp_result() {
            Some(FullOutputFile::Saved(path)) => Ok(path),
            Some(FullOutputFile::Failed(error)) => Err(error),
            None => Err("no file".into()),
        }
    }

    /// 关闭临时文件：成功则保留文件并记下路径，失败记为错误。
    pub(crate) fn close_temp_file(&mut self) {
        let Some(temp) = self.temp_file.take() else {
            return;
        };
        self.temp_file = Some(match temp {
            TempFile::Open { file, path } => match file.into_temp_path().keep() {
                Ok(_) => TempFile::Saved(path),
                Err(error) => TempFile::Failed(error.to_string()),
            },
            other => other,
        });
    }

    fn temp_result(&self) -> Option<FullOutputFile> {
        match &self.temp_file {
            None => None,
            Some(TempFile::Open { path, .. }) | Some(TempFile::Saved(path)) => {
                Some(FullOutputFile::Saved(path.clone()))
            }
            Some(TempFile::Failed(error)) => Some(FullOutputFile::Failed(error.clone())),
        }
    }

    fn ensure_temp_file(&mut self) {
        if self.temp_file.is_some() {
            return;
        }
        let created = tempfile::Builder::new()
            .prefix(&format!("{}-", self.prefix))
            .suffix(".log")
            .tempfile();
        let temp = match created {
            Ok(file) => {
                let path = file.path().to_path_buf();
                TempFile::Open { file, path }
            }
            Err(error) => TempFile::Failed(error.to_string()),
        };
        self.temp_file = Some(temp);
        let chunks = std::mem::take(&mut self.raw_chunks);
        for chunk in chunks {
            self.write_temp(&chunk);
        }
    }

    fn write_temp(&mut self, data: &[u8]) {
        let failure = match &mut self.temp_file {
            Some(TempFile::Open { file, .. }) => file
                .as_file_mut()
                .write_all(data)
                .err()
                .map(|error| error.to_string()),
            _ => None,
        };
        if let Some(message) = failure {
            self.temp_file = Some(TempFile::Failed(message));
        }
    }

    fn append_decoded_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let bytes = text.len();
        self.total_decoded_bytes += bytes;
        self.tail_text.push_str(text);
        self.tail_bytes += bytes;
        if self.tail_bytes > self.max_rolling_bytes * 2 {
            self.trim_tail();
        }
        let newlines = text.bytes().filter(|byte| *byte == b'\n').count();
        if newlines == 0 {
            self.current_line_bytes += bytes;
            self.has_open_line = true;
        } else {
            self.completed_lines += newlines;
            let last = text.rfind('\n').map_or("", |index| &text[index + 1..]);
            self.current_line_bytes = last.len();
            self.has_open_line = !last.is_empty();
        }
        self.total_lines = self.completed_lines + usize::from(self.has_open_line);
    }

    fn trim_tail(&mut self) {
        let bytes = self.tail_text.as_bytes();
        if bytes.len() <= self.max_rolling_bytes {
            self.tail_bytes = bytes.len();
            return;
        }
        let mut start = bytes.len() - self.max_rolling_bytes;
        while start < bytes.len() && (bytes[start] & 0xc0) == 0x80 {
            start += 1;
        }
        if start > 0 {
            self.tail_starts_at_line_boundary = bytes[start - 1] == b'\n';
        }
        self.tail_text = String::from_utf8_lossy(&bytes[start..]).into_owned();
        self.tail_bytes = self.tail_text.len();
    }

    fn get_snapshot_text(&self) -> String {
        if self.tail_starts_at_line_boundary {
            return self.tail_text.clone();
        }
        match self.tail_text.find('\n') {
            Some(index) => self.tail_text[index + 1..].to_owned(),
            None => self.tail_text.clone(),
        }
    }

    fn get_retained_text(&self) -> String {
        let clipped = self.get_snapshot_text();
        if clipped.trim().is_empty() {
            self.tail_text.clone()
        } else {
            clipped
        }
    }

    fn should_use_temp_file(&self) -> bool {
        self.total_raw_bytes > self.max_bytes
            || self.total_decoded_bytes > self.max_bytes
            || self.total_lines > self.max_lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn decodes_invalid_bytes_as_replacement_characters() {
        let mut accumulator = OutputAccumulator::new("test");
        accumulator.append(b"a\xffb\xfe\nnext\n");
        accumulator.finish();
        let snapshot = accumulator.snapshot(false);
        assert_eq!(snapshot.content, "a\u{fffd}b\u{fffd}\nnext\n");
        assert!(!snapshot.truncation.truncated);
    }

    #[test]
    fn decodes_multibyte_split_across_chunks_and_drops_leading_bom() {
        let mut accumulator = OutputAccumulator::new("test");
        let bytes = "\u{feff}中文".as_bytes();
        for part in [&bytes[..1], &bytes[1..3], &bytes[3..5], &bytes[5..]] {
            accumulator.append(part);
        }
        accumulator.finish();
        assert_eq!(accumulator.snapshot(false).content, "中文");
    }

    #[test]
    fn keeps_only_the_tail_and_writes_full_output_to_temp_file() {
        let mut accumulator = OutputAccumulator::new("ahx-bash-test");
        let text = (1..=2100).map(|n| format!("{n}\n")).collect::<String>();
        accumulator.append(text.as_bytes());
        accumulator.finish();
        accumulator.close_temp_file();
        let snapshot = accumulator.snapshot(true);
        assert_eq!(snapshot.truncation.total_lines, 2100);
        assert_eq!(snapshot.truncation.output_lines, 2000);
        assert!(snapshot.content.starts_with("101\n"));
        let Some(FullOutputFile::Saved(path)) = snapshot.full_output_file else {
            panic!("expected saved temp file");
        };
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(saved, text);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn trims_partial_first_line_but_keeps_an_overlong_single_line() {
        let mut accumulator = OutputAccumulator::new("ahx-bash-test");
        let overlong = format!("{}\ntail\n", "x".repeat(60_000));
        accumulator.append(overlong.as_bytes());
        accumulator.finish();
        let snapshot = accumulator.snapshot(false);
        assert_eq!(snapshot.content, "tail");
        assert!(snapshot.truncation.truncated);
        assert_eq!(snapshot.truncation.truncated_by, Some("bytes"));
    }

    #[test]
    fn the_last_line_is_what_a_terminal_would_show_last() {
        let last = |text: &str| {
            let mut accumulator = OutputAccumulator::new("test");
            accumulator.append(text.as_bytes());
            accumulator.last_line().to_owned()
        };
        assert_eq!(last(""), "");
        assert_eq!(last("one\ntwo\n\n"), "two");
        assert_eq!(last("one\n  two"), "two");
        assert_eq!(last("10%\r 20%\r"), "20%");
        // 截断处正好在一个字中间。
        let long = "字".repeat(1000);
        let kept = last(&long);
        assert!(long.ends_with(&kept) && kept.len() > 1000, "{}", kept.len());
    }

    #[test]
    fn empty_output_has_zero_lines() {
        let mut accumulator = OutputAccumulator::new("ahx-bash-test");
        accumulator.finish();
        let snapshot = accumulator.snapshot(false);
        assert_eq!(snapshot.content, "");
        assert_eq!(snapshot.truncation.total_lines, 0);
        assert!(!snapshot.truncation.truncated);
    }

    #[test]
    fn temp_file_failure_is_reported() {
        let mut accumulator = OutputAccumulator::new("ahx-bash-test");
        accumulator.append(&[b'x'; 60_000]);
        accumulator.finish();
        accumulator.temp_file = Some(TempFile::Failed("disk full".into()));
        let snapshot = accumulator.snapshot(true);
        assert!(matches!(
            snapshot.full_output_file,
            Some(FullOutputFile::Failed(ref message)) if message == "disk full"
        ));
    }

    #[test]
    fn saved_file_is_reopened_with_exact_bytes() {
        let mut accumulator = OutputAccumulator::new("ahx-bash-test");
        accumulator.append(&vec![b'\xff'; 60_000]);
        accumulator.finish();
        accumulator.close_temp_file();
        let snapshot = accumulator.snapshot(true);
        let Some(FullOutputFile::Saved(path)) = snapshot.full_output_file else {
            panic!("expected saved temp file");
        };
        let file = File::open(&path).unwrap();
        let metadata = file.metadata().unwrap();
        assert_eq!(metadata.len(), 60_000);
        let _ = std::fs::remove_file(path);
    }
}
