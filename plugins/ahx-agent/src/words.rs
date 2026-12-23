//! 用户直接对子代理说的话。对模型是一条 user 消息，和派活的一方说的分不开，所以要写明是用户写的。

use ahx_core::CustomMessage;
use ahx_crew::Words;
use serde_json::json;

const DIRECT: &str = "user";

/// 写在用户的话前面。不说清楚的话，做到一半被问了一句，模型常常答完就结束，报告没有交；
/// 或者一直做到最后才回答。
const INTRODUCTION: &str = "The user wrote this to you directly. Reply to them first. Unless you have already given your report, this does not end your task: in the same reply, go on with more tool calls, or with the full report if you are done.";

/// 写成给子代理看的样子，原话记在 `details.text` 里。
pub fn from_user(text: &str) -> Words {
    Words::User {
        text: text.into(),
        message: CustomMessage {
            custom_type: DIRECT.into(),
            content: format!("{INTRODUCTION}\n\n{text}"),
            display: true,
            details: Some(json!({ "text": text })),
        },
    }
}

/// 会话里的这条消息是用户直接说的：返回原话。
pub fn said_by_user(message: &CustomMessage) -> Option<&str> {
    let details = message.details.as_ref()?;
    let text = details["text"].as_str();
    text.filter(|_| message.custom_type == DIRECT)
}
