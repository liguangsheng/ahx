//! jsdiff 8.0.4 的行级 diff，照 Pi 1.9.0 依赖的 `diff` 包逐条移植。
//! 只保留 edit 用到的 diffLines：对齐方式决定输出的每一行，例如重复行先删还是先加，
//! 所以不换成别的 LCS 实现。

use std::{collections::HashMap, rc::Rc};

/// diffLines 的一段：连续的新增、删除或相同行。value 含行尾换行，例如 "a\nb\n"。
pub(crate) struct Change {
    pub(crate) value: String,
    pub(crate) added: bool,
    pub(crate) removed: bool,
}

/// Myers 编辑路径上的一段，链表从最后一段指回第一段。
struct Component {
    count: usize,
    added: bool,
    removed: bool,
    previous: Option<Rc<Component>>,
}

// 链表可能很长，逐个释放，避免递归 drop 把栈用完。
impl Drop for Component {
    fn drop(&mut self) {
        let mut next = self.previous.take();
        while let Some(component) = next {
            match Rc::try_unwrap(component) {
                Ok(mut component) => next = component.previous.take(),
                Err(_) => break,
            }
        }
    }
}

#[derive(Clone)]
struct PathState {
    old_pos: isize,
    last: Option<Rc<Component>>,
}

/// 按行比较两段文本，同 `Diff.diffLines(old, new)`。
pub(crate) fn diff_lines(old: &str, new: &str) -> Vec<Change> {
    let old_tokens = tokenize(old);
    let new_tokens = tokenize(new);
    let last = myers(&old_tokens, &new_tokens);
    build_values(last, &new_tokens, &old_tokens)
}

/// 按 `\n` 或 `\r\n` 切行，分隔符留在行尾；末尾的空串丢弃。例如 "a\nb" → ["a\n", "b"]。
fn tokenize(value: &str) -> Vec<&str> {
    let bytes = value.as_bytes();
    let mut tokens = Vec::new();
    let (mut start, mut index) = (0, 0);
    while index < bytes.len() {
        let separator = match bytes[index] {
            b'\n' => 1,
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => 2,
            _ => 0,
        };
        if separator == 0 {
            index += 1;
            continue;
        }
        index += separator;
        tokens.push(&value[start..index]);
        start = index;
    }
    if start < value.len() {
        tokens.push(&value[start..]);
    }
    tokens
}

fn myers(old: &[&str], new: &[&str]) -> Option<Rc<Component>> {
    let (old_len, new_len) = (old.len() as isize, new.len() as isize);
    let mut seed = PathState {
        old_pos: -1,
        last: None,
    };
    let new_pos = extract_common(&mut seed, new, old, 0);
    if seed.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
        return seed.last;
    }

    let mut best_path = HashMap::from([(0, seed)]);
    let (mut min_diagonal, mut max_diagonal) = (isize::MIN, isize::MAX);
    let mut edit_length = 1;
    while edit_length <= old_len + new_len {
        let mut diagonal = min_diagonal.max(-edit_length);
        while diagonal <= max_diagonal.min(edit_length) {
            // 读过的删除路径不会再用，同 jsdiff 置空。
            let remove_path = best_path.remove(&(diagonal - 1));
            let add_path = best_path.get(&(diagonal + 1)).cloned();
            let can_add = add_path.as_ref().is_some_and(|path| {
                let new_pos = path.old_pos - diagonal;
                (0..new_len).contains(&new_pos)
            });
            let can_remove = remove_path
                .as_ref()
                .is_some_and(|path| path.old_pos + 1 < old_len);
            if !can_add && !can_remove {
                best_path.remove(&diagonal);
                diagonal += 2;
                continue;
            }

            let mut base_path = match (&remove_path, &add_path) {
                (Some(remove), Some(add))
                    if !can_remove || (can_add && remove.old_pos < add.old_pos) =>
                {
                    add_to_path(add, true, false, 0)
                }
                (None, Some(add)) => add_to_path(add, true, false, 0),
                (Some(remove), _) => add_to_path(remove, false, true, 1),
                (None, None) => unreachable!("one path can extend"),
            };
            let new_pos = extract_common(&mut base_path, new, old, diagonal);
            if base_path.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                return base_path.last;
            }
            if base_path.old_pos + 1 >= old_len {
                max_diagonal = max_diagonal.min(diagonal - 1);
            }
            if new_pos + 1 >= new_len {
                min_diagonal = min_diagonal.max(diagonal + 1);
            }
            best_path.insert(diagonal, base_path);
            diagonal += 2;
        }
        edit_length += 1;
    }
    None
}

fn add_to_path(path: &PathState, added: bool, removed: bool, old_pos_inc: isize) -> PathState {
    let component = match &path.last {
        Some(last) if last.added == added && last.removed == removed => Component {
            count: last.count + 1,
            added,
            removed,
            previous: last.previous.clone(),
        },
        _ => Component {
            count: 1,
            added,
            removed,
            previous: path.last.clone(),
        },
    };
    PathState {
        old_pos: path.old_pos + old_pos_inc,
        last: Some(Rc::new(component)),
    }
}

fn extract_common(path: &mut PathState, new: &[&str], old: &[&str], diagonal: isize) -> isize {
    let (new_len, old_len) = (new.len() as isize, old.len() as isize);
    let mut old_pos = path.old_pos;
    let mut new_pos = old_pos - diagonal;
    let mut common = 0;
    while new_pos + 1 < new_len
        && old_pos + 1 < old_len
        && old[(old_pos + 1) as usize] == new[(new_pos + 1) as usize]
    {
        new_pos += 1;
        old_pos += 1;
        common += 1;
    }
    if common > 0 {
        path.last = Some(Rc::new(Component {
            count: common,
            added: false,
            removed: false,
            previous: path.last.take(),
        }));
    }
    path.old_pos = old_pos;
    new_pos
}

fn build_values(last: Option<Rc<Component>>, new: &[&str], old: &[&str]) -> Vec<Change> {
    let mut components = Vec::new();
    let mut next = last;
    while let Some(component) = next {
        next = component.previous.clone();
        components.push(component);
    }
    components.reverse();

    let (mut new_pos, mut old_pos) = (0, 0);
    let mut changes = Vec::with_capacity(components.len());
    for component in &components {
        let value = if component.removed {
            let value = old[old_pos..old_pos + component.count].concat();
            old_pos += component.count;
            value
        } else {
            // 相同的行取新文本一侧，同 jsdiff。
            let value = new[new_pos..new_pos + component.count].concat();
            new_pos += component.count;
            if !component.added {
                old_pos += component.count;
            }
            value
        };
        changes.push(Change {
            value,
            added: component.added,
            removed: component.removed,
        });
    }
    changes
}
