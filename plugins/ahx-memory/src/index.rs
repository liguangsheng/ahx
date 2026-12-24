//! 索引放多少进对话，和两版之间差了什么。上限同 Claude Code。

use std::collections::HashSet;

pub(crate) const MAX_LINES: usize = 200;
/// 按字符数，不按字节：中文一个字也算一个。
pub(crate) const MAX_CHARS: usize = 25_000;

/// 索引有多大。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Size {
    pub(crate) lines: usize,
    pub(crate) chars: usize,
}

impl Size {
    pub(crate) fn of(index: &str) -> Self {
        let index = index.trim_end();
        Self {
            lines: index.lines().count(),
            chars: index.chars().count(),
        }
    }

    pub(crate) fn is_over(self) -> bool {
        self.lines > MAX_LINES || self.chars > MAX_CHARS
    }

    /// 到了上限的八成。
    pub(crate) fn is_near(self) -> bool {
        self.lines * 5 >= MAX_LINES * 4 || self.chars * 5 >= MAX_CHARS * 4
    }
}

/// 放得进对话的部分：前面的整行。一行就超过时，留下它的开头。
pub(crate) fn fitting(index: &str) -> &str {
    let index = index.trim_end();
    let (mut lines, mut chars, mut end) = (0, 0, 0);
    for line in index.split_inclusive('\n') {
        lines += 1;
        chars += line.chars().count();
        if lines > MAX_LINES || chars > MAX_CHARS {
            break;
        }
        end += line.len();
    }
    if end == 0 {
        let cut = index.char_indices().nth(MAX_CHARS);
        return &index[..cut.map_or(index.len(), |(at, _)| at)];
    }
    index[..end].trim_end()
}

/// `text` 里有、`other` 里没有的行；空行不算。
pub(crate) fn missing_from<'a>(other: &str, text: &'a str) -> Vec<&'a str> {
    let other: HashSet<&str> = other.lines().collect();
    let lines = text.lines().filter(|line| !line.trim().is_empty());
    lines.filter(|line| !other.contains(line)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_lines_up_to_either_limit_are_loaded() {
        let rows = |count: usize, width: usize| (format!("{}\n", "字".repeat(width))).repeat(count);
        assert_eq!(fitting(""), "");
        assert_eq!(fitting("- 一\n- 二\n\n"), "- 一\n- 二");
        assert_eq!(fitting(&rows(200, 1)), rows(200, 1).trim_end());
        assert_eq!(fitting(&rows(201, 1)), rows(200, 1).trim_end());
        // 每行连同换行 250 个字符，100 行正好放下。
        assert_eq!(fitting(&rows(100, 249)).lines().count(), 100);
        assert_eq!(fitting(&rows(101, 249)).lines().count(), 100);
        let exact = rows(99, 249) + &"字".repeat(250);
        assert_eq!(fitting(&exact), exact);
        let over = rows(99, 249) + &"字".repeat(251);
        assert_eq!(fitting(&over).lines().count(), 99);
        assert_eq!(
            fitting(&"字".repeat(MAX_CHARS + 1)).chars().count(),
            MAX_CHARS
        );
    }

    #[test]
    fn size_tells_near_and_over() {
        let size = |lines: usize, chars: usize| Size { lines, chars };
        assert_eq!(Size::of("- 一\n- 二\n\n"), size(2, 7));
        for (size, near, over) in [
            (size(159, 19_999), false, false),
            (size(160, 0), true, false),
            (size(1, 20_000), true, false),
            (size(200, 25_000), true, false),
            (size(201, 0), true, true),
            (size(1, 25_001), true, true),
        ] {
            assert_eq!((size.is_near(), size.is_over()), (near, over), "{size:?}");
        }
    }

    #[test]
    fn changed_lines_are_told_in_order() {
        let (old, new) = ("- 一\n- 二\n\n- 三", "- 三\n- 四\n- 一\n- 五\n");
        assert_eq!(missing_from(new, old), ["- 二"]);
        assert_eq!(missing_from(old, new), ["- 四", "- 五"]);
        assert!(missing_from("- 二\n- 一", "- 一\n\n- 二\n").is_empty());
    }
}
