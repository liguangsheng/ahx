//! 一段对话看过什么：没看过的不能整个覆盖，自己改的不用再告诉它。

use crate::{index, store::Page};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(crate) struct Seen {
    /// 它知道的索引，只算放得进对话的部分；还没看过时为空。
    pub(crate) index: String,
    /// 完整读过或者自己写下的文件，和当时内容的摘要。
    pages: HashMap<PathBuf, u64>,
}

impl Seen {
    pub(crate) fn new(index: String) -> Self {
        Self {
            index,
            pages: HashMap::new(),
        }
    }

    /// 完整读过 `path`，而且之后没有变过。
    pub(crate) fn knows(&self, path: &Path, text: &str) -> bool {
        self.pages.get(path) == Some(&digest(text))
    }

    /// 完整读了一遍。
    pub(crate) fn read(&mut self, page: Page, path: &Path, text: &str) {
        self.pages.insert(path.to_owned(), digest(text));
        if page == Page::Index {
            self.index = index::fitting(text).to_owned();
        }
    }

    /// 把 `old` 改成了 `new`。改之前就不知道全文的，改完仍然不知道。
    pub(crate) fn wrote(&mut self, page: Page, path: &Path, old: Option<&str>, new: &str) {
        let known = old.is_none_or(|old| self.knows(path, old));
        // 索引在对话里看过，也算知道。
        let shown = page == Page::Index && index::fitting(old.unwrap_or_default()) == self.index;
        if known {
            self.pages.insert(path.to_owned(), digest(new));
        }
        if page == Page::Index && (known || shown) {
            self.index = index::fitting(new).to_owned();
        }
    }
}

fn digest(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}
