//! grep 与 find 的原生实现：用 `ignore` 遍历并遵循 .gitignore，用 `globset` 与 `regex` 匹配。
//! 参数语义照 Pi 传给 rg/fd 的参数；期望文本取自 Pi 1.9.0（见测试夹具）。

use crate::truncate::{self, MAX_BYTES, format_size};
use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) struct Output {
    pub(crate) content: String,
    pub(crate) details: Option<Value>,
}

pub(crate) struct GrepRequest<'a> {
    pub(crate) pattern: &'a str,
    pub(crate) glob: Option<&'a str>,
    pub(crate) ignore_case: bool,
    pub(crate) literal: bool,
    pub(crate) context: Option<f64>,
    pub(crate) limit: Option<f64>,
}

pub(crate) struct FindRequest<'a> {
    pub(crate) pattern: &'a str,
    pub(crate) limit: Option<f64>,
}

fn not_found(resolved: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("Path not found: {}", resolved.display()),
    )
}

fn invalid_glob(error: globset::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
}

/// rg 的 `--glob`：含 `/` 的模式按相对路径匹配，否则匹配任意深度的文件名；`!` 开头是排除。
struct GlobFilter {
    include: Vec<(GlobMatcher, bool)>,
    exclude: Vec<(GlobMatcher, bool)>,
}

impl GlobFilter {
    fn new(pattern: &str) -> Result<Self, io::Error> {
        let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
        let (negated, body) = match pattern.strip_prefix('!') {
            Some(body) => (true, body),
            None => (false, pattern),
        };
        let matcher = GlobBuilder::new(body)
            .literal_separator(true)
            .build()
            .map_err(invalid_glob)?
            .compile_matcher();
        let by_path = body.contains('/');
        Ok(if negated {
            Self {
                include: Vec::new(),
                exclude: vec![(matcher, by_path)],
            }
        } else {
            Self {
                include: vec![(matcher, by_path)],
                exclude: Vec::new(),
            }
        })
    }

    fn matches(&self, relative: &str, name: &str) -> bool {
        let is_match = |(matcher, by_path): &(GlobMatcher, bool)| {
            matcher.is_match(if *by_path { relative } else { name })
        };
        let included = self.include.is_empty() || self.include.iter().any(is_match);
        included && !self.exclude.iter().any(is_match)
    }
}

pub(crate) fn grep(resolved: &Path, request: GrepRequest<'_>) -> io::Result<Output> {
    if !resolved.exists() {
        return Err(not_found(resolved));
    }
    let is_directory = resolved.is_dir();
    let context = request
        .context
        .filter(|value| *value > 0.0)
        .map_or(0usize, |value| value.floor().max(0.0) as usize);
    let limit = request
        .limit
        .map_or(100usize, |value| value.floor().max(1.0) as usize);
    let mut pattern = request.pattern.to_owned();
    if request.literal {
        pattern = regex::escape(&pattern);
    }
    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(request.ignore_case)
        .build()
        .map_err(|error| io::Error::other(format!("regex parse error: {error}")))?;
    let filter = match request.glob {
        Some(glob) => Some(GlobFilter::new(glob)?),
        None => None,
    };

    let mut output_lines: Vec<String> = Vec::new();
    let mut output_bytes = 0usize;
    let mut output_line_count = 0usize;
    let mut match_count = 0usize;
    let mut match_limit_reached = false;
    let mut lines_truncated = false;
    let mut limit_hit = false;
    let mut trailing_context_end = 0usize;

    let mut push_line = |display: &str, line_number: usize, raw: &str, is_match: bool| {
        let (line_text, was_truncated) = truncate::truncate_line(raw);
        if was_truncated {
            lines_truncated = true;
        }
        let line = if is_match {
            format!("{display}:{line_number}: {line_text}")
        } else {
            format!("{display}-{line_number}- {line_text}")
        };
        // 字节上限之后的行只计数，不再保存。
        if output_bytes.saturating_sub(1) <= MAX_BYTES {
            output_lines.push(line.clone());
        }
        output_bytes += line.len() + 1;
        output_line_count += 1;
    };

    'outer: for file in collect_files(resolved, filter.as_ref())? {
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        // rg 默认把含 NUL 的文件当二进制跳过。
        if bytes.iter().take(8192).any(|byte| *byte == 0) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let mut lines: Vec<&str> = text.split('\n').collect();
        if text.ends_with('\n') {
            lines.pop();
        }
        let matches: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| regex.is_match(line))
            .map(|(index, _)| index)
            .collect();
        if matches.is_empty() {
            continue;
        }
        let display = display_path(resolved, &file, is_directory);

        // 每条匹配行连同其上下文合成一次事件；同一行既是匹配又在上下文里时按匹配算。
        let mut events: Vec<(usize, bool)> = Vec::new();
        for index in matches {
            let start = index.saturating_sub(context);
            let end = (index + context).min(lines.len().saturating_sub(1));
            for line_index in start..=end {
                let is_match = line_index == index;
                match events
                    .iter()
                    .position(|(existing, _)| *existing == line_index)
                {
                    Some(position) => {
                        if is_match {
                            events[position].1 = true;
                        }
                    }
                    None => events.push((line_index, is_match)),
                }
            }
        }
        events.sort_by_key(|(line_index, _)| *line_index);

        for (line_index, is_match) in events {
            let line_number = line_index + 1;
            let raw = lines[line_index].trim_end_matches('\r');
            if !limit_hit {
                push_line(&display, line_number, raw, is_match);
                if !is_match {
                    continue;
                }
                match_count += 1;
                if match_count >= limit {
                    limit_hit = true;
                    trailing_context_end = line_number + context;
                }
                continue;
            }

            // 最后一条匹配的尾部上下文照常显示；再出现匹配就说明被限额截断了。
            let in_window = line_number <= trailing_context_end;
            if in_window {
                push_line(&display, line_number, raw, false);
            }
            if is_match {
                match_limit_reached = true;
            }
            if match_limit_reached && !(in_window && line_number < trailing_context_end) {
                break 'outer;
            }
        }
    }

    if match_count == 0 {
        return Ok(Output {
            content: "No matches found".into(),
            details: None,
        });
    }

    let raw = output_lines.join("\n");
    let mut truncation = truncate::truncate_head(&raw, usize::MAX);
    truncation.total_lines = output_line_count;
    truncation.total_bytes = output_bytes.saturating_sub(1);
    let mut content = truncation.content.clone();
    let mut details = serde_json::Map::new();
    let mut notices = Vec::new();
    if match_limit_reached {
        notices.push(format!(
            "{limit} matches limit reached. Use limit={} for more, or refine pattern",
            limit * 2
        ));
        details.insert("matchLimitReached".into(), json!(limit));
    }
    if truncation.truncated {
        notices.push(format!("{} limit reached", format_size(MAX_BYTES)));
        details.insert("truncation".into(), json!(truncation));
    }
    if lines_truncated {
        notices.push(format!(
            "Some lines truncated to {} chars. Use read tool to see full lines",
            truncate::GREP_MAX_LINE_LENGTH
        ));
        details.insert("linesTruncated".into(), json!(true));
    }
    if !notices.is_empty() {
        content.push_str(&format!("\n\n[{}]", notices.join(". ")));
    }
    Ok(Output {
        content,
        details: (!details.is_empty()).then_some(Value::Object(details)),
    })
}

/// 搜索目标里的文件清单：单个文件就是它自己，目录按排序后的遍历顺序给出。
fn collect_files(resolved: &Path, filter: Option<&GlobFilter>) -> io::Result<Vec<PathBuf>> {
    if resolved.is_file() {
        return Ok(vec![resolved.to_path_buf()]);
    }
    let mut files = Vec::new();
    for entry in WalkBuilder::new(resolved)
        // rg 传了 --hidden：保留隐藏文件，仍按 .gitignore 过滤。
        .hidden(false)
        // rg 只在 git 仓库里应用 .gitignore。
        .require_git(true)
        .sort_by_file_path(|left, right| left.cmp(right))
        .build()
    {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Some(filter) = filter {
            let relative = relative_path(resolved, path);
            if !filter.matches(&relative, name) {
                continue;
            }
        }
        files.push(path.to_path_buf());
    }
    Ok(files)
}

fn display_path(resolved: &Path, file: &Path, is_directory: bool) -> String {
    if is_directory {
        relative_path(resolved, file)
    } else {
        file.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| file.to_string_lossy().into_owned())
    }
}

fn relative_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn find(resolved: &Path, request: FindRequest<'_>) -> io::Result<Output> {
    if !resolved.is_dir() {
        // Pi 把搜索目录原样交给 fd，非目录时就得到这两行报错。
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "[fd error]: Search path '{}' is not a directory.\n[fd error]: No valid search paths given.",
                resolved.display()
            ),
        ));
    }
    let limit = request
        .limit
        .map_or(1000usize, |value| value.floor().max(1.0) as usize);
    // fd 丢掉开头的 "./"；含 "/" 的模式按相对路径匹配，否则匹配任意深度的文件名。
    let pattern = request.pattern.trim_start_matches("./");
    let by_path = pattern.contains('/');
    // fd 的 smart case：全小写的模式不区分大小写。
    let ignore_case = pattern == pattern.to_lowercase();
    let glob = GlobBuilder::new(pattern)
        .literal_separator(true)
        .case_insensitive(ignore_case)
        .build()
        .map_err(invalid_glob)?
        .compile_matcher();

    // fd 在仓库内默认需要 git；Pi 在仓库外加 --no-require-git。
    let inside_git = resolved
        .ancestors()
        .any(|directory| directory.join(".git").exists());

    let mut result_count = 0usize;
    let mut output_bytes = 0usize;
    let mut stored: Vec<String> = Vec::new();
    let mut result_limit_reached = false;
    for entry in WalkBuilder::new(resolved)
        .hidden(false)
        .require_git(inside_git)
        .sort_by_file_path(|left, right| left.cmp(right))
        .build()
    {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path == resolved {
            continue;
        }
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        let mut relative = relative_path(resolved, path);
        if file_type.is_dir() {
            relative.push('/');
        }
        let matched = if by_path {
            glob.is_match(relative.trim_end_matches('/'))
        } else {
            path.file_name()
                .is_some_and(|name| glob.is_match(name.to_string_lossy().as_ref()))
        };
        if !matched {
            continue;
        }
        if result_count == limit {
            result_limit_reached = true;
            break;
        }
        result_count += 1;
        if output_bytes.saturating_sub(1) <= MAX_BYTES {
            stored.push(relative.clone());
        }
        output_bytes += relative.len() + 1;
    }

    if result_count == 0 {
        return Ok(Output {
            content: "No files found matching pattern".into(),
            details: None,
        });
    }

    let mut truncation = truncate::truncate_head(&stored.join("\n"), usize::MAX);
    truncation.total_lines = result_count;
    truncation.total_bytes = output_bytes.saturating_sub(1);
    let mut content = truncation.content.clone();
    let mut details = serde_json::Map::new();
    let mut notices = Vec::new();
    if result_limit_reached {
        notices.push(format!(
            "{limit} results limit reached. Use limit={} for more, or refine pattern",
            limit * 2
        ));
        details.insert("resultLimitReached".into(), json!(limit));
    }
    if truncation.truncated {
        notices.push(format!("{} limit reached", format_size(MAX_BYTES)));
        details.insert("truncation".into(), json!(truncation));
    }
    if !notices.is_empty() {
        content.push_str(&format!("\n\n[{}]", notices.join(". ")));
    }
    Ok(Output {
        content,
        details: (!details.is_empty()).then_some(Value::Object(details)),
    })
}
