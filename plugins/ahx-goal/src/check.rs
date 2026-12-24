//! 评估一次：接着现在的对话另问模型，问和答都不留在对话里。

use crate::{
    verdict::{self, Verdict},
    wording,
};
use ahx_core::{
    AssistantMessage, Message, ReplyUsage, Stop, ToolCall, ToolResultMessage, Unanswered,
    UserMessage,
};

/// 回答不能用时，最多问几次。
const TRIES: usize = 2;

/// 问不到结论时返回原因。每得到一条回复就告诉 `count`。
pub(crate) async fn ask(
    stop: &Stop<'_>,
    question: String,
    count: impl Fn(ReplyUsage) + Send + Sync,
) -> Result<Verdict, Unanswered> {
    let mut tail = vec![user(question)];
    for _ in 0..TRIES {
        let reply = stop.ask(&tail, &count).await?;
        if let Some(verdict) = verdict::read(&reply.text()) {
            return Ok(verdict);
        }
        tail.extend(correction(reply));
    }
    // 答了，但不能用。
    Err(Unanswered {
        message: wording::NO_VERDICT.into(),
        costly: true,
    })
}

/// 不能用的回答，和指出哪里不对的话。工具不能关掉，也不能不发：那样前面的缓存就用不上了，
/// 所以有的模型会顺手接着调用。
fn correction(reply: AssistantMessage) -> Vec<Message> {
    let refusals: Vec<Message> = reply.tool_calls().map(refusal).collect();
    // 只有思考、没有说话的回答有的服务端不收，不带上它，再问一遍就行。
    if refusals.is_empty() && reply.text().trim().is_empty() {
        return Vec::new();
    }
    let answer = match refusals.as_slice() {
        [] => vec![user(wording::NOT_JSON.into())],
        _ => refusals,
    };
    std::iter::once(Message::Assistant(reply))
        .chain(answer)
        .collect()
}

fn refusal(call: &ToolCall) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        content: wording::NO_TOOLS.into(),
        details: None,
        is_error: true,
        asked: Vec::new(),
    })
}

fn user(content: String) -> Message {
    Message::User(UserMessage { content })
}
