//! 子代理：换会话时跟着换，退出时收尾，用量计入合计，`/stop` 全部停下。
//! 它们在对话流和输入框上方显示什么由插件给。

use super::*;

impl App {
    pub(crate) fn set_subagents(&mut self, subagents: Subagents) {
        self.subagents = Some(subagents);
    }

    /// 把它们新用掉的计入合计；有变化时返回 true。
    pub(crate) fn poll_subagents(&mut self) -> bool {
        let replies = self.subagents.as_ref().map(Subagents::take_replies);
        let replies = replies.unwrap_or_default();
        for reply in &replies {
            self.add_usage(reply);
        }
        !replies.is_empty()
    }

    /// 主会话换到了别的会话：之后派出的写在新会话旁边，还没计入的用量属于原来那个。
    pub(super) fn move_subagents(&self) {
        if let Some(subagents) = &self.subagents {
            subagents.take_replies();
            subagents.follow(&self.log);
        }
    }

    pub(super) fn running_subagents(&self) -> usize {
        self.subagents.as_ref().map_or(0, Subagents::running)
    }

    /// 换会话或分支时跟着停了几个，接在操作结果后面；`before` 是换之前在跑的。
    pub(super) fn stopped_subagents(&self, before: usize) -> String {
        match before.saturating_sub(self.running_subagents()) {
            0 => String::new(),
            count => format!(" · stopped {}", counted(count)),
        }
    }

    /// `/stop`
    pub(super) fn stop_subagents(&mut self) {
        let running = self.running_subagents();
        if running == 0 {
            self.transcript.status("No subagents running");
            return;
        }
        if let Some(subagents) = &self.subagents {
            subagents.stop_all();
        }
        // 是用户自己停的，不必马上起一轮告诉模型。
        self.quiet = true;
        self.transcript
            .status(format!("Stopped {}", counted(running)));
    }
}

fn counted(count: usize) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} subagent{plural}")
}
