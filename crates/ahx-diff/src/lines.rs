use crate::{Change, changes, myers::runs};

/// 按行比较两段文本，同 `Diff.diffLines(old, new)`。
pub fn diff_lines(old: &str, new: &str) -> Vec<Change> {
    // 没有上限就总有结果。
    diff_lines_within(old, new, usize::MAX).unwrap_or_default()
}

/// 同 [`diff_lines`]，增删一共超过 `most` 行时放弃：
/// 2000 行全部换掉要比较约 0.2 秒，两万行约 20 秒。
pub fn diff_lines_within(old: &str, new: &str, most: usize) -> Option<Vec<Change>> {
    let (old, new) = (tokenize(old), tokenize(new));
    let runs = runs(&old, &new, most, |a, b| a == b)?;
    Some(changes(runs, &old, &new, |lines| lines.concat()))
}

/// 按 `\n` 或 `\r\n` 切行，分隔符留在行尾；末尾的空串丢弃。例如 "a\nb" → ["a\n", "b"]。
fn tokenize(value: &str) -> Vec<&str> {
    value.split_inclusive('\n').collect()
}

#[cfg(test)]
mod tests {
    use super::{diff_lines, diff_lines_within};

    #[test]
    fn a_comparison_gives_up_after_too_many_changed_lines() {
        let (old, new) = ("a\nb\nc\n", "a\nx\nc\ny\n");
        let changes = diff_lines(old, new);
        let texts: Vec<_> = changes.iter().map(|change| change.value.as_str()).collect();
        assert_eq!(texts, ["a\n", "b\n", "x\n", "c\n", "y\n"]);
        assert_eq!(diff_lines_within(old, new, 3), Some(changes));
        assert_eq!(diff_lines_within(old, new, 2), None);

        // 没有改动时不算超过。
        assert_eq!(diff_lines_within("", "", 0), Some(Vec::new()));
        assert_eq!(diff_lines_within(old, old, 0), Some(diff_lines(old, old)));
        assert_eq!(diff_lines("", "a"), diff_lines_within("", "a", 1).unwrap());
    }
}
