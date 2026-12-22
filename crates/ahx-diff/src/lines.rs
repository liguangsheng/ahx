use crate::{Change, changes, myers::runs};

/// 按行比较两段文本，同 `Diff.diffLines(old, new)`。
pub fn diff_lines(old: &str, new: &str) -> Vec<Change> {
    let (old, new) = (tokenize(old), tokenize(new));
    changes(runs(&old, &new, |a, b| a == b), &old, &new, |lines| {
        lines.concat()
    })
}

/// 按 `\n` 或 `\r\n` 切行，分隔符留在行尾；末尾的空串丢弃。例如 "a\nb" → ["a\n", "b"]。
fn tokenize(value: &str) -> Vec<&str> {
    value.split_inclusive('\n').collect()
}
