use ahx_core::{Entry, EntryLog};
use std::sync::{Arc, Mutex};

/// 会话的全部条目，压缩之后也留着。
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<Entry>>>);

impl Log {
    pub fn entries(&self) -> Vec<Entry> {
        self.0.lock().unwrap().clone()
    }
}

impl EntryLog for Log {
    fn append(&self, entry: &Entry) {
        self.0.lock().unwrap().push(entry.clone());
    }

    fn contains(&self, id: &str) -> bool {
        self.0.lock().unwrap().iter().any(|entry| entry.id == id)
    }
}
