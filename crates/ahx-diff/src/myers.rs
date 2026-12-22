//! 编辑路径的选择，照 jsdiff 的 `diff/base.js`。

use std::{collections::HashMap, rc::Rc};

/// 连续若干个新增、删除或相同的单元。
pub(crate) struct Run {
    pub(crate) count: usize,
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

/// 比较两串单元；`same` 决定两个单元是否算相同。
/// 增删一共超过 `most` 个单元时放弃，即 jsdiff 的 `maxEditLength`；用时随增删个数的平方增长。
pub(crate) fn runs<T>(
    old: &[T],
    new: &[T],
    most: usize,
    same: impl Fn(&T, &T) -> bool,
) -> Option<Vec<Run>> {
    let mut runs = Vec::new();
    let mut next = shortest_path(old, new, most, &same)?.last;
    while let Some(component) = next {
        next = component.previous.clone();
        runs.push(Run {
            count: component.count,
            added: component.added,
            removed: component.removed,
        });
    }
    runs.reverse();
    Some(runs)
}

fn shortest_path<T>(
    old: &[T],
    new: &[T],
    most: usize,
    same: &impl Fn(&T, &T) -> bool,
) -> Option<PathState> {
    let (old_len, new_len) = (old.len() as isize, new.len() as isize);
    let mut seed = PathState {
        old_pos: -1,
        last: None,
    };
    let new_pos = extract_common(&mut seed, new, old, 0, same);
    if seed.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
        return Some(seed);
    }

    let mut best_path = HashMap::from([(0, seed)]);
    let (mut min_diagonal, mut max_diagonal) = (isize::MIN, isize::MAX);
    let most = isize::try_from(most).unwrap_or(isize::MAX);
    let mut edit_length = 1;
    while edit_length <= most.min(old_len + new_len) {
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
            let new_pos = extract_common(&mut base_path, new, old, diagonal, same);
            if base_path.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                return Some(base_path);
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

fn extract_common<T>(
    path: &mut PathState,
    new: &[T],
    old: &[T],
    diagonal: isize,
    same: &impl Fn(&T, &T) -> bool,
) -> isize {
    let (new_len, old_len) = (new.len() as isize, old.len() as isize);
    let mut old_pos = path.old_pos;
    let mut new_pos = old_pos - diagonal;
    let mut common = 0;
    while new_pos + 1 < new_len
        && old_pos + 1 < old_len
        && same(&old[(old_pos + 1) as usize], &new[(new_pos + 1) as usize])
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
