//! 用上下键翻看发过的消息。

use super::Content;

const LIMIT: usize = 100;

#[derive(Default)]
pub(super) struct History {
    /// 新的在后。
    prompts: Vec<String>,
    /// 正在看第几条，以及开始翻之前没发出去的内容。
    browsing: Option<(usize, Content)>,
}

impl History {
    /// 已有的同一句移到最后。
    pub(super) fn add(&mut self, prompt: &str) {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return;
        }
        self.prompts.retain(|old| old != prompt);
        self.prompts.push(prompt.to_owned());
        if self.prompts.len() > LIMIT {
            self.prompts.remove(0);
        }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn browsing(&self) -> bool {
        self.browsing.is_some()
    }

    pub(super) fn leave(&mut self) {
        self.browsing = None;
    }

    /// 上一条；已经是最早的一条时返回 None。
    pub(super) fn older(&mut self, draft: &Content) -> Option<&str> {
        let index = match &mut self.browsing {
            Some((0, _)) => return None,
            Some((index, _)) => {
                *index -= 1;
                *index
            }
            None => {
                let last = self.prompts.len().checked_sub(1)?;
                self.browsing = Some((last, draft.clone()));
                last
            }
        };
        Some(&self.prompts[index])
    }

    /// 下一条；翻过最新一条后回到原来没发出去的内容。
    pub(super) fn newer(&mut self) -> Option<Result<&str, Content>> {
        let (index, draft) = self.browsing.take()?;
        if index + 1 < self.prompts.len() {
            self.browsing = Some((index + 1, draft));
            Some(Ok(&self.prompts[index + 1]))
        } else {
            Some(Err(draft))
        }
    }
}
