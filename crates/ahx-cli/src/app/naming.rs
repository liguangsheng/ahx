//! 新会话的名字：没有起的，照用户说的话自动起一个。

use super::*;

impl App {
    /// 用户说了一句话。
    pub(super) fn name_after(&self, words: &str) {
        if let Some(namer) = &self.namer
            && self.session_name.is_none()
        {
            namer.heard(words, self.current_model);
        }
    }

    /// 起好了就显示，随后才记进会话。有变化时返回 true。
    pub(crate) fn poll_name(&mut self) -> bool {
        if self.session_name.is_none() {
            self.session_name = self.namer.as_ref().and_then(Namer::name);
            return self.session_name.is_some();
        }
        false
    }

    /// 要换会话了：正在起的停下，花掉的记在原来的会话里。
    pub(super) async fn leave_name(&self, agent: &mut Agent, fresh: bool) {
        if let Some(namer) = &self.namer {
            namer.restart(fresh).await;
            agent.settle_notices(|_| {});
        }
    }

    /// 用户自己起了名字。
    pub(crate) async fn set_session_name(&mut self, name: Option<String>) {
        if let Some(namer) = &self.namer {
            namer.restart(false).await;
        }
        self.session_name = self.agent.lock().await.record_session_name(name);
    }
}
