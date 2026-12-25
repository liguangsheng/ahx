# ahx-diff

按行、按词比较两段文本，照 Pi 依赖的 jsdiff 8.0.4 移植。不依赖别的 crate。

结果要和 Pi 一字不差：对齐方式决定输出的每一段，例如重复的行先删还是先加。所以不换成别的 LCS 实现，那些只保证差异最少，不保证选的是同一种。

`ahx-tools` 用它写 `edit`、`write` 返回的 diff，`ahx-cli` 用它在改过的行里标出是哪几个字变了。

## 用法

```rust
use ahx_diff::{Change, diff_lines, diff_lines_within, diff_words};

fn shown(changes: &[Change]) -> Vec<String> {
    let sign = |change: &Change| match (change.added, change.removed) {
        (true, _) => '+',
        (_, true) => '-',
        _ => ' ',
    };
    changes
        .iter()
        .map(|change| format!("{}{}", sign(change), change.value))
        .collect()
}

let lines = diff_lines("a\nb\n", "a\nc\n");
assert_eq!(shown(&lines), [" a\n", "-b\n", "+c\n"]);

let words = diff_words("let x = 1;", "let y = 1;", 100).unwrap();
assert_eq!(shown(&words), [" let ", "-x", "+y", "  = 1;"]);

// 差得太多就放弃，调用的一方改用别的写法。
assert!(diff_lines_within("a\nb\n", "c\nd\n", 2).is_none());
```

## 接口

| 函数 | 同 jsdiff 的 | 说明 |
| --- | --- | --- |
| `diff_lines` | `diffLines` | 没有上限，差得多时很慢 |
| `diff_lines_within` | `diffLines` | 增删一共超过 `most` 行时返回 `None` |
| `diff_words` | `diffWords` | 忽略空白的差异；增删一共超过 `most` 个词时返回 `None` |

用时随差异的多少按平方涨：2000 行全部换掉约 0.2 秒，两万行约 20 秒。拿不准有多大时，用带上限的。

按行比较时，`Change::value` 带着行尾的换行；末尾没有换行的那一行，和有换行的算不同。

## 文件

| 文件 | 内容 |
| --- | --- |
| `src/myers.rs` | 找最短编辑路径，按行按词共用 |
| `src/lines.rs` | 切行 |
| `src/words.rs` | 切词，和比较之后整理空白 |

`tests/words.json` 是 jsdiff 算出来的期望值，由 `node scripts/pi_ui_fixtures.mjs <Pi 的 node_modules 目录>` 生成。按行比较的结果由 `ahx-tools` 的 `tests/fixtures/pi_edit.json` 对照。
