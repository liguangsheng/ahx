//! 持久记忆：偏好、约定和决定跨会话留下来，按项目分开放，和 Pi 的扩展共用一套文件。
//!
//! 没有工具，模型用现成的读写工具管理；这里只把写法和索引放进系统提示词。

mod store;
mod wording;

pub use store::Entry;

use ahx_core::{Plugin, PluginManifest, SessionId, Tool};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use store::Store;

/// 一个项目的记忆；克隆出来的是同一份。
#[derive(Clone)]
pub struct Memory(Arc<Shared>);

struct Shared {
    root: PathBuf,
    store: Store,
}

impl Memory {
    /// `root` 下面每个项目一个目录，`workspace` 决定是哪个项目。
    pub fn new(root: PathBuf, workspace: &Path) -> Self {
        let store = Store::new(&root, workspace);
        Self(Arc::new(Shared { root, store }))
    }

    /// 放在哪个目录；还没有记过时它不存在。
    pub fn directory(&self) -> &Path {
        &self.0.store.directory
    }

    /// `MEMORY.md` 的原文，链接补成绝对路径；还没有时为 None。
    pub fn index(&self) -> io::Result<Option<String>> {
        let store = &self.0.store;
        let index = store.read()?.index;
        Ok(index.map(|index| store.absolute_links(&index)))
    }

    /// 记着的各条，按名字排。给了词时只留有这些词的，有得多的在前。
    pub fn list(&self, words: &str) -> io::Result<Vec<Entry>> {
        let contents = self.0.store.read()?;
        Ok(store::matching(contents.entries, words))
    }
}

impl Plugin for Memory {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "memory".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Keeps notes across sessions".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }

    fn system_prompt(&self, session: SessionId) -> Option<String> {
        let store = &self.0.store;
        Some(match store.read() {
            Ok(contents) => wording::section(store, session, &contents),
            Err(error) => wording::unreadable(&self.0.root, &error),
        })
    }
}
