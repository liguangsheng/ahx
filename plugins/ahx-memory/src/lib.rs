//! 持久记忆：偏好、约定和决定跨会话留下来，按项目分开放。机制和文件格式同 Claude Code。
//!
//! 没有工具，模型用现成的读写工具管理。怎么记写在系统提示词里；记着什么（索引）从对话里送，
//! 索引变了，前面的缓存还能用。

mod front;
mod index;
mod seen;
mod store;
mod wording;

pub use store::Entry;

use ahx_core::{
    Boundary, CustomMessage, EntryPayload, History, Message, Plugin, PluginManifest, SessionId,
    Tool,
};
use ahx_tools::{FileRules, Revision};
use seen::Seen;
use serde_json::json;
use std::{
    collections::HashMap,
    fs, io,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use store::{Page, Store};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// 送索引的消息的来源标识。
const KIND: &str = "memory";

/// 这么多天没改过的，读到时要提醒。
const OLD_DAYS: u64 = 2;

/// 一个项目的记忆；克隆出来的是同一份。
#[derive(Clone)]
pub struct Memory(Arc<Shared>);

struct Shared {
    store: Store,
    /// 每段对话各看过什么。
    seen: Mutex<HashMap<SessionId, Seen>>,
}

impl Memory {
    /// `root` 下面每个项目一个目录，`workspace` 决定是哪个项目。
    pub fn new(root: &Path, workspace: &Path) -> Self {
        Self(Arc::new(Shared {
            store: Store::new(root, workspace),
            seen: Mutex::default(),
        }))
    }

    /// 主会话的插件：知道怎么记，也看得到索引。
    pub fn plugin(&self) -> impl Plugin + use<> {
        Recall::new(self.clone(), true)
    }

    /// 子代理的插件：只看得到索引，要不要记由派活的一方决定。
    pub fn for_subagent(&self) -> impl Plugin + use<> {
        Recall::new(self.clone(), false)
    }

    /// 放在哪个目录；还没有记过时它不存在。
    pub fn directory(&self) -> &Path {
        &self.0.store.directory
    }

    /// `MEMORY.md` 的原文；还没有时为 None。
    pub fn index(&self) -> io::Result<Option<String>> {
        self.0.store.index()
    }

    /// 记着的各条，按名字排。给了词时只留有这些词的，有得多的在前。
    pub fn list(&self, words: &str) -> io::Result<Vec<Entry>> {
        Ok(store::matching(self.0.store.entries()?, words))
    }

    /// 启动时要告诉用户的：读不了，或者索引太长、后面的模型看不到。
    pub fn problem(&self) -> Option<String> {
        let path = self.directory().join(store::INDEX);
        let path = path.display();
        let index = match self.index() {
            Ok(index) => index?,
            Err(error) => return Some(format!("读不了持久记忆 {path}：{error}")),
        };
        let size = index::Size::of(&index);
        let shown = index::fitting(&index).lines().count();
        size.is_over().then(|| {
            format!(
                "持久记忆的索引太长，{} 行里只有前 {shown} 行给模型看：{path}",
                size.lines
            )
        })
    }

    fn seen(&self) -> MutexGuard<'_, HashMap<SessionId, Seen>> {
        self.0.seen.lock().expect("memory poisoned")
    }

    /// 索引里 `session` 还没看到的；已经看过的就不再说。
    fn news(&self, session: SessionId) -> Option<CustomMessage> {
        // 读不了时当作没有变；启动时宿主已经告诉过用户。
        let text = self.index().ok()?.unwrap_or_default();
        let now = index::fitting(&text);
        let mut seen = self.seen();
        let seen = seen.entry(session).or_default();
        let before = std::mem::replace(&mut seen.index, now.to_owned());

        let removed = index::missing_from(now, &before);
        let added = index::missing_from(&before, now);
        if removed.is_empty() && added.is_empty() {
            return None;
        }
        let whole = wording::whole(self.directory(), &text);
        let changed = wording::changed(self.directory(), &removed, &added);
        let content = if now.is_empty() {
            wording::gone(self.directory())
        } else if before.is_empty() || changed.len() > whole.len() {
            whole
        } else {
            changed
        };
        Some(CustomMessage {
            custom_type: KIND.into(),
            content,
            display: false,
            // 续接时据此知道它看到的是哪一版。
            details: Some(json!({ "index": now })),
        })
    }
}

impl FileRules for Memory {
    fn on_read(&self, session: SessionId, path: &Path, text: Option<&str>) -> Option<String> {
        let page = self.0.store.page(path)?;
        if let Some(text) = text {
            let mut seen = self.seen();
            seen.entry(session).or_default().read(page, path, text);
        }
        let modified = fs::metadata(path).ok()?.modified().ok()?;
        let days = modified.elapsed().ok()?.as_secs() / (24 * 60 * 60);
        (page == Page::Note && days >= OLD_DAYS).then(|| wording::aged(days))
    }

    fn on_write(
        &self,
        session: SessionId,
        path: &Path,
        text: &str,
        whole: bool,
    ) -> Result<Option<Revision>, String> {
        let Some(page) = self.0.store.page(path) else {
            return Ok(None);
        };
        let old = fs::read(path).ok();
        let old = old.map(|old| String::from_utf8_lossy(&old).into_owned());
        let mut seen = self.seen();
        let seen = seen.entry(session).or_default();
        if whole && old.as_deref().is_some_and(|old| !seen.knows(path, old)) {
            return Err(wording::unread(path));
        }

        let stamped = match page {
            Page::Index => None,
            Page::Note => front::stamp(text, session, &ahx_core::now_iso8601()),
        };
        let text = stamped.unwrap_or_else(|| text.to_owned());
        seen.wrote(page, path, old.as_deref(), &text);
        let remark = match page {
            Page::Index => wording::crowded(index::Size::of(&text)),
            Page::Note => None,
        };
        Ok(Some(Revision { text, remark }))
    }
}

/// 一段对话里的记忆。
struct Recall {
    memory: Memory,
    /// 告诉它怎么记。
    keeper: bool,
    session: Mutex<SessionId>,
}

impl Recall {
    fn new(memory: Memory, keeper: bool) -> Self {
        let session = Mutex::default();
        Self {
            memory,
            keeper,
            session,
        }
    }

    /// 换到 `session`，之前那个看过什么不用再记。
    fn follow(&self, session: SessionId, seen: Seen) {
        let mut current = self.session.lock().expect("memory poisoned");
        let mut all = self.memory.seen();
        all.remove(&*current);
        all.insert(session, seen);
        *current = session;
    }

    fn session(&self) -> SessionId {
        *self.session.lock().expect("memory poisoned")
    }
}

impl Drop for Recall {
    fn drop(&mut self) {
        let session = self.session();
        self.memory.seen().remove(&session);
    }
}

impl Plugin for Recall {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: KIND.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Keeps notes across sessions".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }

    fn system_prompt(&self) -> Option<String> {
        let directory = self.memory.directory();
        self.keeper.then(|| wording::guide(directory))
    }

    /// 只认最近一次压缩之后送过的：压缩之后总会再送一份。
    fn load_branch(&self, history: History<'_>) {
        let recent = history.context.iter().rev();
        let mut recent =
            recent.take_while(|entry| !matches!(entry.payload, EntryPayload::Compaction(_)));
        let index = recent.find_map(|entry| match &entry.payload {
            EntryPayload::Message(Message::Custom(message)) if message.custom_type == KIND => {
                let details = message.details.as_ref()?;
                Some(details["index"].as_str()?.to_owned())
            }
            _ => None,
        });
        let seen = Seen::new(index.unwrap_or_default());
        self.follow(history.session, seen);
    }

    /// 每句用户的话之前看一次，一轮当中不看。
    fn on_boundary(&self, boundary: &Boundary) -> Vec<CustomMessage> {
        let Boundary::Request {
            round, compacted, ..
        } = *boundary;
        let session = self.session();
        if compacted {
            self.follow(session, Seen::default());
        } else if round > 1 {
            return Vec::new();
        }
        self.memory.news(session).into_iter().collect()
    }
}
