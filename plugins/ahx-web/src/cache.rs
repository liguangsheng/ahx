//! 近来抓过的网页留一阵：接着往下读、换个问题再问时，不用重抓。

use crate::fetch::Page;
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::time::Instant;

const KEEP: Duration = Duration::from_secs(15 * 60);

/// 全部网页的文字加起来最多这么多字节。
const ROOM: usize = 20 << 20;

struct Kept {
    since: Instant,
    url: String,
    page: Arc<Page>,
}

/// 先抓的在前。
#[derive(Default)]
pub(crate) struct Cache(Mutex<Vec<Kept>>);

impl Cache {
    pub(crate) fn get(&self, url: &str) -> Option<Arc<Page>> {
        let kept = self.fresh();
        let found = kept.iter().find(|kept| kept.url == url);
        found.map(|kept| Arc::clone(&kept.page))
    }

    pub(crate) fn put(&self, url: &str, page: Arc<Page>) {
        let mut kept = self.fresh();
        kept.retain(|kept| kept.url != url);
        kept.push(Kept {
            since: Instant::now(),
            url: url.to_owned(),
            page,
        });
        let size = |kept: &[Kept]| kept.iter().map(|kept| kept.page.text.len()).sum::<usize>();
        while size(&kept) > ROOM {
            kept.remove(0);
        }
    }

    /// 去掉过期的。
    fn fresh(&self) -> MutexGuard<'_, Vec<Kept>> {
        let mut kept = self.0.lock().expect("web cache poisoned");
        kept.retain(|kept| kept.since.elapsed() < KEEP);
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: String) -> Arc<Page> {
        Arc::new(Page {
            url: "https://a.example/".parse().unwrap(),
            bytes: text.len(),
            text,
            converted: false,
        })
    }

    #[tokio::test(start_paused = true)]
    async fn pages_are_kept_for_a_while() {
        let cache = Cache::default();
        cache.put("a", page("first".into()));
        tokio::time::advance(KEEP - Duration::from_secs(1)).await;
        assert_eq!(cache.get("a").unwrap().text, "first");
        assert!(cache.get("b").is_none());

        // 重抓过的重新算时间。
        cache.put("a", page("second".into()));
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(cache.get("a").unwrap().text, "second");
        tokio::time::advance(KEEP).await;
        assert!(cache.get("a").is_none());
    }

    #[tokio::test]
    async fn the_oldest_pages_make_room() {
        let cache = Cache::default();
        for name in ["a", "b", "c"] {
            cache.put(name, page("x".repeat(ROOM / 2)));
        }
        assert!(cache.get("a").is_none());
        assert!(cache.get("b").is_some() && cache.get("c").is_some());
        // 一页就放不下的不留，也不把别的都挤掉之后还占着。
        cache.put("huge", page("x".repeat(ROOM + 1)));
        assert!(cache.get("huge").is_none());
    }
}
