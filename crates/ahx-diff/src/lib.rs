//! 按行、按词比较文本，照 Pi 依赖的 jsdiff 8.0.4 移植。
//!
//! 对齐方式决定输出的每一段，例如重复行先删还是先加，所以不换成别的 LCS 实现。

mod lines;
mod myers;
mod words;

pub use lines::{diff_lines, diff_lines_within};
pub use words::diff_words;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// 一段连续的新增、删除或相同内容。按行比较时含行尾换行，例如 "a\nb\n"。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub value: String,
    pub added: bool,
    pub removed: bool,
}

/// 把编辑路径换成文本；相同的单元取新文本一侧，同 jsdiff。
fn changes(
    runs: Vec<myers::Run>,
    old: &[impl AsRef<str>],
    new: &[impl AsRef<str>],
    join: impl Fn(&[&str]) -> String,
) -> Vec<Change> {
    let (mut old_at, mut new_at) = (0, 0);
    runs.into_iter()
        .map(|run| {
            let value = if run.removed {
                text(&old[old_at..old_at + run.count], &join)
            } else {
                text(&new[new_at..new_at + run.count], &join)
            };
            if !run.added {
                old_at += run.count;
            }
            if !run.removed {
                new_at += run.count;
            }
            Change {
                value,
                added: run.added,
                removed: run.removed,
            }
        })
        .collect()
}

fn text(units: &[impl AsRef<str>], join: impl Fn(&[&str]) -> String) -> String {
    let units: Vec<&str> = units.iter().map(AsRef::as_ref).collect();
    join(&units)
}
