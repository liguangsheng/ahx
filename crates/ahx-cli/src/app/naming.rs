//! 会话名：新会话自动起的，`/rename` 重新起的，和用户自己写的。

use super::*;
use ahx_core::Naming;
use ahx_host::names::News;

impl App {
    /// `/rename`：照最近几轮重新起；后面写了名字的，和 `/name` 一样。
    pub(super) async fn rename_command(&mut self, name: &str) {
        if !name.is_empty() {
            self.name_command(name).await;
            return;
        }
        let Some(rename) = &self.rename else {
            return;
        };
        let text = if rename.again().await {
            "Renaming…"
        } else {
            "Nothing to name yet"
        };
        self.main.transcript.status(text);
    }

    /// 起名有了结果：先显示，随后才记进会话。有变化时返回 true。
    pub(crate) fn poll_name(&mut self) -> bool {
        let Some(news) = self.rename.as_ref().and_then(Rename::news) else {
            return false;
        };
        match news {
            News::Named(name) => self.session_name = Some(name),
            News::Renamed(Ok(name)) => {
                self.session_name = Some(name);
                self.announce_name();
            }
            News::Renamed(Err(error)) => {
                let item = Item::error(format!("没能起名：{error}"));
                self.main.transcript.push(item);
            }
        }
        true
    }

    /// 用户自己写了名字：正在起的停下。忙时也可以，下一次请求之前记进会话。
    pub(crate) async fn set_session_name(&mut self, name: String) {
        if let Some(rename) = &self.rename {
            rename.leave().await;
        }
        self.agent_queue.name(Naming {
            name: Some(name.clone()),
            asked: Vec::new(),
        });
        self.session_name = Some(name);
        self.settle_notices().await;
    }

    pub(super) fn announce_name(&mut self) {
        let name = self.session_name.as_deref().unwrap_or_default();
        let text = format!("Session name set: {name}");
        self.main.transcript.status(text);
    }

    /// 要换会话了：正在起的停下，花掉的记在原来的会话里。
    pub(super) async fn leave_name(&self, agent: &mut Agent) {
        if let Some(rename) = &self.rename {
            rename.leave().await;
            agent.settle_notices(|_| {});
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::subagent_tests::{app_with, until},
        *,
    };
    use crate::test_support::{self, Screen, last_notice, submit, user};
    use ahx_core::EntryPayload;

    /// 记进会话的名字，从前往后。
    async fn recorded(app: &App) -> Vec<String> {
        let agent = app.agent.lock().await;
        let entries = agent.entries().iter();
        let names = entries.filter_map(|entry| match &entry.payload {
            EntryPayload::SessionInfo { name, .. } => name.clone(),
            _ => None,
        });
        names.collect()
    }

    #[tokio::test]
    async fn renaming_shows_the_new_name_and_writes_it_down() {
        let (mut app, _root) = app_with(|body| {
            let name = if body.contains("看看会话树") {
                "会话树的编号"
            } else {
                "-"
            };
            Some(name.into())
        })
        .await;
        submit(&mut app, "/rename").await;
        assert_eq!(last_notice(&app), "Nothing to name yet");

        app.agent.lock().await.record_message(user("你好"));
        submit(&mut app, "/rename").await;
        until(|| app.poll_name()).await;
        assert_eq!(last_notice(&app), "没能起名：模型没有给出名字");
        assert_eq!(app.session_name, None);

        app.agent.lock().await.record_message(user("看看会话树"));
        submit(&mut app, "/rename").await;
        assert_eq!(last_notice(&app), "Renaming…");
        until(|| app.poll_name()).await;
        assert_eq!(last_notice(&app), "Session name set: 会话树的编号");
        let screen = Screen::of(&mut app, 80, 12);
        assert!(screen.contains("─ 会话树的编号"), "{}", screen.text());
        app.settle_notices().await;
        assert_eq!(recorded(&app).await, ["会话树的编号"]);

        submit(&mut app, "/rename 我的名字").await;
        assert_eq!(last_notice(&app), "Session name set: 我的名字");
        assert_eq!(recorded(&app).await, ["会话树的编号", "我的名字"]);
    }

    /// 忙时也能改，先显示，空下来或者下一次请求之前记进会话。
    #[tokio::test]
    async fn a_busy_session_can_be_renamed() {
        let mut app = test_support::app();
        app.begin_work();
        for (command, name) in [("/name 一", "一"), ("/rename 二", "二")] {
            submit(&mut app, command).await;
            assert_eq!(last_notice(&app), format!("Session name set: {name}"));
            assert_eq!(app.session_name.as_deref(), Some(name));
        }
        assert!(recorded(&app).await.is_empty());
        app.finish();
        app.settle_notices().await;
        assert_eq!(recorded(&app).await, ["二"]);
    }
}
