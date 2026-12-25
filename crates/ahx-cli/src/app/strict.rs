//! `/strict`：把更严的约定放进对话。

use super::*;
use ahx_host::strict_message;

impl App {
    /// 空闲时马上记进会话，忙时随下一次请求送达。
    pub(super) async fn strict_command(&mut self) {
        match strict_message(&self.strict_rules) {
            Ok(message) => {
                self.agent_queue.leave(message);
                self.settle_notices().await;
            }
            Err(error) => {
                let path = self.strict_rules.display();
                let item = Item::error(format!("读不了 {path}：{error}"));
                self.main.transcript.push(item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::{self, Screen, last_notice, submit};

    #[tokio::test]
    async fn the_rules_are_shown_in_one_line() {
        let home = tempfile::tempdir().unwrap();
        let mut app = test_support::app();
        app.strict_rules = home.path().join("AGENTS.strict.md");
        let path = app.strict_rules.display().to_string();
        submit(&mut app, "/strict").await;
        assert!(last_notice(&app).starts_with(&format!("读不了 {path}：")));

        std::fs::write(&app.strict_rules, "先问再做").unwrap();
        submit(&mut app, "/strict").await;
        let line = format!(" ● Strict  {path}");
        let screen = Screen::of(&mut app, 100, 16);
        assert!(screen.contains(&line) && !screen.contains("先问再做"));
        app.expand_tools = true;
        assert!(Screen::of(&mut app, 100, 24).contains("先问再做"));

        // 忙时等下一次请求，或者空下来再记。
        app.main.transcript.clear();
        app.expand_tools = false;
        app.begin_work();
        submit(&mut app, "/strict").await;
        assert!(!Screen::of(&mut app, 100, 16).contains(&line));
        app.finish();
        app.settle_notices().await;
        assert!(Screen::of(&mut app, 100, 16).contains(&line));
    }
}
