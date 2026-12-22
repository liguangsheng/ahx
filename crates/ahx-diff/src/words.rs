use crate::{Change, changes, myers::runs};

/// 按词比较两段文本，忽略空白差异，同 `Diff.diffWords(old, new)`。
/// 增删一共超过 `most` 个词时放弃。
pub fn diff_words(old: &str, new: &str, most: usize) -> Option<Vec<Change>> {
    let (old, new) = (tokenize(old), tokenize(new));
    let runs = runs(&old, &new, most, |a, b| trim(a) == trim(b))?;
    let mut changes = changes(runs, &old, &new, join);
    tidy(&mut changes);
    Some(changes)
}

/// JS 正则 `\s` 认的空白。
fn is_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

fn is_word(c: char) -> bool {
    matches!(c,
        'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '\u{ad}'
        | '\u{c0}'..='\u{d6}' | '\u{d8}'..='\u{f6}' | '\u{f8}'..='\u{2c6}'
        | '\u{2c8}'..='\u{2d7}' | '\u{2de}'..='\u{2ff}' | '\u{1e00}'..='\u{1eff}')
}

fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

fn leading(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches(is_space).len()]
}

fn trailing(text: &str) -> &str {
    &text[text.trim_end_matches(is_space).len()..]
}

/// 每个单元是一个词或一个符号，带上两侧的空白；相邻单元共享中间那段。
/// 例如 "foo bar" → ["foo ", " bar"]。空白单独成为单元时，每隔一个就是空格，对齐会很差。
fn tokenize(value: &str) -> Vec<String> {
    let mut parts: Vec<&str> = Vec::new();
    let mut rest = value;
    while let Some(first) = rest.chars().next() {
        let run = |same: fn(char) -> bool| rest.find(|c| !same(c)).unwrap_or(rest.len());
        let end = if is_space(first) {
            run(is_space)
        } else if is_word(first) {
            run(is_word)
        } else {
            first.len_utf8()
        };
        parts.push(&rest[..end]);
        rest = &rest[end..];
    }

    let mut tokens: Vec<String> = Vec::new();
    let mut previous = "";
    for part in parts {
        let after_space = previous.starts_with(is_space);
        match tokens.last_mut() {
            Some(last) if part.starts_with(is_space) => last.push_str(part),
            Some(last) if after_space && last == previous => last.push_str(part),
            _ if after_space => tokens.push(format!("{previous}{part}")),
            _ => tokens.push(part.to_owned()),
        }
        previous = part;
    }
    tokens
}

/// 拼回原文：除第一个外去掉前导空白，那一段已经在前一个单元末尾。
fn join(tokens: &[&str]) -> String {
    let mut text = String::new();
    for (index, token) in tokens.iter().enumerate() {
        text.push_str(if index == 0 {
            token
        } else {
            token.trim_start_matches(is_space)
        });
    }
    text
}

/// 相邻两段会各带一份中间的空白，去掉重复的那份。
fn tidy(changes: &mut [Change]) {
    let mut keep = None;
    let (mut insertion, mut deletion) = (None, None);
    for index in 0..=changes.len() {
        match changes.get(index) {
            Some(change) if change.added => insertion = Some(index),
            Some(change) if change.removed => deletion = Some(index),
            next => {
                let end = next.map(|_| index);
                if insertion.is_some() || deletion.is_some() {
                    dedupe(changes, keep, deletion.take(), insertion.take(), end);
                }
                keep = end;
            }
        }
    }
}

fn dedupe(
    changes: &mut [Change],
    start: Option<usize>,
    deletion: Option<usize>,
    insertion: Option<usize>,
    end: Option<usize>,
) {
    let value = |changes: &[Change], at: usize| changes[at].value.clone();
    match (deletion, insertion) {
        (Some(deletion), Some(insertion)) => {
            let (old, new) = (value(changes, deletion), value(changes, insertion));
            if let Some(start) = start {
                let common = common_prefix(leading(&old), leading(&new));
                replace_suffix(&mut changes[start].value, leading(&new), common);
                remove_prefix(&mut changes[deletion].value, common);
                remove_prefix(&mut changes[insertion].value, common);
            }
            if let Some(end) = end {
                let common = common_suffix(trailing(&old), trailing(&new));
                replace_prefix(&mut changes[end].value, trailing(&new), common);
                remove_suffix(&mut changes[deletion].value, common);
                remove_suffix(&mut changes[insertion].value, common);
            }
        }
        // 空白都来自新文本，每段保留尾部的，去掉开头重复的。
        (None, Some(insertion)) => {
            for at in [start.map(|_| insertion), end].into_iter().flatten() {
                let text = value(changes, at);
                remove_prefix(&mut changes[at].value, leading(&text));
            }
        }
        (Some(deletion), None) => {
            let removed = value(changes, deletion);
            match (start, end) {
                // 两边都有的空白归前后两段，其余留在删除段。
                (Some(start), Some(end)) => {
                    let after = value(changes, end);
                    let full = leading(&after);
                    let head = common_prefix(full, leading(&removed));
                    remove_prefix(&mut changes[deletion].value, head);
                    let tail = common_suffix(&full[head.len()..], trailing(&removed));
                    remove_suffix(&mut changes[deletion].value, tail);
                    replace_prefix(&mut changes[end].value, full, tail);
                    replace_suffix(
                        &mut changes[start].value,
                        full,
                        &full[..full.len() - tail.len()],
                    );
                }
                (None, Some(end)) => {
                    let after = value(changes, end);
                    let overlap = overlap(trailing(&removed), leading(&after));
                    remove_suffix(&mut changes[deletion].value, overlap);
                }
                (Some(start), None) => {
                    let before = value(changes, start);
                    let overlap = overlap(trailing(&before), leading(&removed));
                    remove_prefix(&mut changes[deletion].value, overlap);
                }
                (None, None) => {}
            }
        }
        (None, None) => {}
    }
}

fn common_prefix<'a>(a: &'a str, b: &str) -> &'a str {
    let length = a
        .chars()
        .zip(b.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    &a[..length]
}

fn common_suffix<'a>(a: &'a str, b: &str) -> &'a str {
    let length: usize = a
        .chars()
        .rev()
        .zip(b.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    &a[a.len() - length..]
}

/// a 的结尾与 b 的开头最长能重合多少，返回 b 的那一段。
fn overlap<'a>(a: &str, b: &'a str) -> &'a str {
    b.char_indices()
        .map(|(index, c)| &b[..index + c.len_utf8()])
        .rev()
        .find(|prefix| a.ends_with(prefix))
        .unwrap_or("")
}

fn replace_prefix(text: &mut String, old: &str, new: &str) {
    if let Some(rest) = text.strip_prefix(old) {
        *text = format!("{new}{rest}");
    }
}

fn replace_suffix(text: &mut String, old: &str, new: &str) {
    if let Some(rest) = text.strip_suffix(old) {
        *text = format!("{rest}{new}");
    }
}

fn remove_prefix(text: &mut String, prefix: &str) {
    replace_prefix(text, prefix, "");
}

fn remove_suffix(text: &mut String, suffix: &str) {
    replace_suffix(text, suffix, "");
}

#[cfg(test)]
mod tests {
    use super::diff_words;
    use serde_json::Value;

    /// 样本由 jsdiff 8.0.4 生成；每段写成 "=相同"、"-删除" 或 "+新增"。
    #[test]
    fn word_changes_match_jsdiff() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../tests/words.json")).unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let (before, after) = (
                case["before"].as_str().unwrap(),
                case["after"].as_str().unwrap(),
            );
            let changes = diff_words(before, after, usize::MAX).unwrap();
            let actual: Vec<String> = changes
                .into_iter()
                .map(|change| {
                    let mark = match (change.added, change.removed) {
                        (true, _) => '+',
                        (_, true) => '-',
                        _ => '=',
                    };
                    format!("{mark}{}", change.value)
                })
                .collect();
            let expected: Vec<&str> = case["changes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|change| change.as_str().unwrap())
                .collect();
            assert_eq!(actual, expected, "{before} → {after}");
        }
    }
}
