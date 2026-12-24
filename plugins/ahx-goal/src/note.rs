//! 目标的事在会话里留下的记录：设下、每次评估、停下来、去掉。写在消息的 `details` 里，
//! 状态由它们重建，界面也照着它们画。

use crate::audit::Audit;
use ahx_core::{CustomMessage, ReplyUsage, Usage};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// 这些消息的来源标识。
pub const KIND: &str = "goal";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Event {
    Set,
    /// 正在评估；只给界面看，不写进会话。
    Checking,
    /// 评估说达成了，正在派子代理复核；同上。
    Auditing,
    /// 用户问目标现在怎么样；同上。
    Status,
    NotYet,
    /// 没达成，在等后台的事。
    Waiting,
    Met,
    /// 到了条件里写的上限。
    Limit,
    Impossible,
    /// 停下来等用户，目标还在。
    Paused,
    /// 请求一直失败，没有评估成，过一阵自己再试。
    Unchecked,
    /// 停了一阵，自己再试。
    Resumed,
    /// 等后台等得太久，让模型去看一眼。
    CheckIn,
    /// 压缩之后再说一遍目标。
    Reminder,
    Cleared,
}

/// 从设下到现在花了多少。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spent {
    /// 评估过几次。
    pub turns: u64,
    pub time: Duration,
    pub tokens: u64,
    /// 美元；一条配了价格的回复都没有时为 None。
    pub cost: Option<f64>,
}

#[derive(Clone, Debug)]
pub(crate) struct Note {
    pub(crate) event: Event,
    /// 哪一个目标的事；旧目标的记录可能在换上新的之后才送到。
    pub(crate) goal: String,
    pub(crate) condition: String,
    /// 还差什么、在等什么、依据是什么，或者为什么停下。
    pub(crate) reason: String,
    /// 停下来等用户时，评估说还差什么；没有问到结论时为空。
    pub(crate) missing: String,
    /// 到这时为止，评估本身也算。
    pub(crate) spent: Spent,
    /// 评估说达成之后的复核。
    pub(crate) audit: Option<Audit>,
    /// 为评估另发的请求。
    pub(crate) asked: Vec<ReplyUsage>,
    /// 用户的原话，只有设下目标时有。
    pub(crate) text: Option<String>,
}

/// `details` 的写法。用量的字段名同会话里的回复。
#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct Saved {
    event: Option<Event>,
    goal: String,
    condition: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    reason: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    missing: String,
    turns: u64,
    time_ms: u64,
    tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audit: Option<Audit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    asked: Vec<SavedReply>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct SavedReply {
    provider: Option<String>,
    model: Option<String>,
    usage: SavedUsage,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct SavedUsage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    total_tokens: u64,
}

impl Note {
    pub(crate) fn new(event: Event, goal: &str, condition: &str, spent: Spent) -> Self {
        Self {
            event,
            goal: goal.into(),
            condition: condition.into(),
            reason: String::new(),
            missing: String::new(),
            spent,
            audit: None,
            asked: Vec::new(),
            text: None,
        }
    }

    /// 写成消息，`content` 是给模型看的。
    pub(crate) fn message(&self, content: String) -> CustomMessage {
        let saved = Saved {
            event: Some(self.event),
            goal: self.goal.clone(),
            condition: self.condition.clone(),
            reason: self.reason.clone(),
            missing: self.missing.clone(),
            turns: self.spent.turns,
            time_ms: self.spent.time.as_millis() as u64,
            tokens: self.spent.tokens,
            cost: self.spent.cost,
            audit: self.audit.clone(),
            asked: self.asked.iter().map(SavedReply::from).collect(),
            text: self.text.clone(),
        };
        CustomMessage {
            custom_type: KIND.into(),
            content,
            display: self.event != Event::Reminder,
            details: Some(serde_json::to_value(saved).expect("都是普通的值")),
        }
    }

    /// 读出会话里的一条；别处来的消息，或者看不懂的，返回 None。
    pub(crate) fn read(message: &CustomMessage) -> Option<Self> {
        let details = message.details.as_ref();
        let details = details.filter(|_| message.custom_type == KIND)?;
        Self::from_details(details)
    }

    pub(crate) fn from_details(details: &serde_json::Value) -> Option<Self> {
        let saved = Saved::deserialize(details).ok()?;
        Some(Self {
            event: saved.event?,
            goal: saved.goal,
            condition: saved.condition,
            reason: saved.reason,
            missing: saved.missing,
            spent: Spent {
                turns: saved.turns,
                time: Duration::from_millis(saved.time_ms),
                tokens: saved.tokens,
                cost: saved.cost,
            },
            audit: saved.audit,
            asked: saved.asked.into_iter().map(ReplyUsage::from).collect(),
            text: saved.text,
        })
    }
}

impl Spent {
    /// 记上一条回复，`price` 是它的费用。
    pub(crate) fn add(&mut self, usage: &Usage, price: Option<f64>) {
        self.tokens += usage.total_tokens;
        if let Some(price) = price {
            *self.cost.get_or_insert_default() += price;
        }
    }
}

impl From<&ReplyUsage> for SavedReply {
    fn from(reply: &ReplyUsage) -> Self {
        let usage = &reply.usage;
        Self {
            provider: reply.provider.clone(),
            model: reply.model.clone(),
            usage: SavedUsage {
                input: usage.input,
                output: usage.output,
                cache_read: usage.cache_read,
                cache_write: usage.cache_write,
                total_tokens: usage.total_tokens,
            },
        }
    }
}

impl From<SavedReply> for ReplyUsage {
    fn from(saved: SavedReply) -> Self {
        let usage = saved.usage;
        Self {
            provider: saved.provider,
            model: saved.model,
            usage: Usage {
                input: usage.input,
                output: usage.output,
                cache_read: usage.cache_read,
                cache_write: usage.cache_write,
                total_tokens: usage.total_tokens,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_note_reads_back_the_same() {
        let mut note = Note::new(
            Event::NotYet,
            "1a2b3c4d",
            "tests pass",
            Spent {
                turns: 3,
                time: Duration::from_millis(61_500),
                tokens: 4_000,
                cost: Some(0.25),
            },
        );
        note.reason = "two tests still fail".into();
        note.asked.push(ReplyUsage {
            provider: Some("main".into()),
            model: Some("big".into()),
            usage: Usage {
                input: 10,
                output: 5,
                cache_read: 900,
                cache_write: 85,
                total_tokens: 1_000,
            },
        });

        let message = note.message("not yet".into());
        let details = message.details.as_ref().unwrap();
        // 用量的写法同会话里的回复。
        assert_eq!(details["asked"][0]["usage"]["cacheRead"], json!(900));
        assert_eq!(details["event"], json!("not_yet"));

        let read = Note::read(&message).unwrap();
        assert_eq!(read.event, Event::NotYet);
        assert_eq!(read.goal, "1a2b3c4d");
        assert_eq!(read.condition, "tests pass");
        assert_eq!(read.reason, "two tests still fail");
        assert_eq!(read.spent, note.spent);
        assert_eq!(read.asked[0].usage, note.asked[0].usage);
        assert_eq!(read.asked[0].model.as_deref(), Some("big"));
    }

    #[test]
    fn other_messages_are_not_notes() {
        let message = |kind: &str, details| CustomMessage {
            custom_type: kind.into(),
            content: String::new(),
            display: true,
            details,
        };
        let known = json!({"event": "set", "condition": "x"});
        assert!(Note::read(&message(KIND, Some(known.clone()))).is_some());
        assert!(Note::read(&message("agent", Some(known))).is_none());
        assert!(Note::read(&message(KIND, None)).is_none());
        // 由更新的版本写入的。
        let newer = json!({"event": "moved", "condition": "x"});
        assert!(Note::read(&message(KIND, Some(newer))).is_none());
    }
}
