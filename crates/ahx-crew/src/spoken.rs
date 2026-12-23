//! 子代理说过的话里，哪些写进报告。

use ahx_core::{AssistantMessage, StopReason};

/// 写在两段之间。
const BREAK: &str = "\n\n---\n\n";

/// 一次运行里说过的、要交给派活一方的话：每次停下来时说的那段，没做完时再加上最后说的。
///
/// 停下来通常只有一次。有时它刚交完报告，又有话送到，于是接着回答：只取最后一段的话，
/// 交回去的就只剩那句回答，前面整份报告丢了。
#[derive(Clone, Debug, Default)]
pub struct Spoken {
    closings: Vec<String>,
    /// 上次停下之后说的，后面还跟着工具调用，或者出了错。
    since: String,
}

impl Spoken {
    pub fn add(&mut self, reply: &AssistantMessage) {
        let text = reply.text();
        if text.trim().is_empty() {
            return;
        }
        let stopped = matches!(reply.stop_reason, StopReason::Stop | StopReason::Length);
        if stopped && reply.tool_calls().next().is_none() {
            self.closings.push(text);
            self.since.clear();
        } else {
            self.since = text;
        }
    }

    /// 写进报告的话；`completed` 是做完了。
    pub fn text(&self, completed: bool) -> String {
        let since = (!completed && !self.since.is_empty()).then_some(self.since.as_str());
        let closings = self.closings.iter().map(String::as_str);
        let parts: Vec<&str> = closings.chain(since).collect();
        parts.join(BREAK)
    }
}
