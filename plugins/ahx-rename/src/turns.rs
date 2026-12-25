//! 最近几轮：用户说了什么，模型每一轮最后答了什么。

use ahx_core::{Entry, EntryPayload, Message};
use std::collections::VecDeque;

/// 留几轮。
const RECENT: usize = 5;

/// 新会话还没有名字时，用户的话最多看这么多字符。
const SAID: usize = 4_000;

/// 重新起名时，每一段话最多看这么多。
const PART: usize = 1_000;

#[derive(Debug, Default)]
struct Turn {
    said: String,
    answer: String,
}

#[derive(Debug, Default)]
pub(crate) struct Turns {
    recent: VecDeque<Turn>,
    /// 用户一共说过几句。
    heard: usize,
}

impl Turns {
    /// `said` 是这一条里用户说的话。返回他是不是真的说了什么。
    pub(crate) fn note(&mut self, entry: &Entry, said: Option<&str>) -> bool {
        if let Some(said) = said.map(str::trim).filter(|said| !said.is_empty()) {
            self.heard += 1;
            self.begin(Turn {
                said: excerpt(said, SAID),
                ..Turn::default()
            });
            return true;
        }
        match &entry.payload {
            EntryPayload::Message(Message::Assistant(reply)) => {
                let text = reply.text();
                if !text.trim().is_empty() {
                    if self.recent.is_empty() {
                        self.begin(Turn::default());
                    }
                    if let Some(turn) = self.recent.back_mut() {
                        turn.answer = excerpt(text.trim(), PART);
                    }
                }
            }
            // 更早的都在摘要里，开头就写着在做什么。
            EntryPayload::Compaction(compaction) => self.begin(Turn {
                answer: excerpt(compaction.summary.trim(), PART),
                ..Turn::default()
            }),
            _ => {}
        }
        false
    }

    fn begin(&mut self, turn: Turn) {
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(turn);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.recent.is_empty()
    }

    pub(crate) fn heard(&self) -> usize {
        self.heard
    }

    /// 用户说过的话，不带答复。
    pub(crate) fn said(&self) -> String {
        let said = self.recent.iter().map(|turn| turn.said.as_str());
        let said: Vec<&str> = said.filter(|said| !said.is_empty()).collect();
        excerpt(&said.join("\n\n"), SAID)
    }

    /// 一问一答，例如 `User: 看看会话树\nAssistant: 编号按创建次序排。`，各轮之间空一行。
    pub(crate) fn exchanges(&self) -> String {
        let turns = self.recent.iter().map(|turn| {
            let parts = [("User", &turn.said), ("Assistant", &turn.answer)];
            let parts = parts.into_iter().filter(|(_, text)| !text.is_empty());
            let parts = parts.map(|(who, text)| format!("{who}: {}", excerpt(text, PART)));
            parts.collect::<Vec<_>>().join("\n")
        });
        turns.collect::<Vec<_>>().join("\n\n")
    }
}

/// 太长时只留 `room` 个字符，开头四分之三，结尾四分之一：要做什么多半写在那里，中间是贴进来的日志。
fn excerpt(text: &str, room: usize) -> String {
    let count = text.chars().count();
    if count <= room {
        return text.to_owned();
    }
    let tail = room / 4;
    let head: String = text.chars().take(room - tail).collect();
    let tail: String = text.chars().skip(count - tail).collect();
    format!("{head}\n…\n{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_words_keep_both_ends() {
        assert_eq!(excerpt("短的", 8), "短的");
        let whole = "日".repeat(8);
        assert_eq!(excerpt(&whole, 8), whole);
        assert_eq!(excerpt("一二三四五六七八九", 8), "一二三四五六\n…\n八九");
    }
}
