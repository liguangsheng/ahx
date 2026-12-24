//! 带回去的历史里，推理的密文和各项的编号只有当初的那个上游认得。网关换了上游或者账号，
//! 整个请求就会被拒，原样重发多少次都一样。所以把被拒的那次带过的都记下，以后不再带：
//! 推理去掉，编号换成本地的；说过的话和工具的结果都不动。

use super::request::{parse_text_signature, split_tool_call_id};
use ahx_core::{ContentBlock, Message};
use serde_json::Value;
use std::{collections::HashSet, sync::Mutex};

/// 对方不认的那些项的编号。只记在内存里：重新打开会话后最多再被拒一次。
#[derive(Default)]
pub(super) struct Refused(Mutex<HashSet<String>>);

impl Refused {
    pub(super) fn has(&self, id: &str) -> bool {
        self.0.lock().expect("refused items poisoned").contains(id)
    }

    /// 这次带过的都不再带；没有新的可去掉时返回 false，说明再发也是一样。
    pub(super) fn learn(&self, messages: &[Message]) -> bool {
        let blocks = messages.iter().filter_map(|message| match message {
            Message::Assistant(reply) => Some(&reply.content),
            _ => None,
        });
        let ids: Vec<String> = blocks.flatten().filter_map(item_id).collect();
        let mut refused = self.0.lock().expect("refused items poisoned");
        let known = refused.len();
        refused.extend(ids);
        refused.len() > known
    }
}

/// 这一段在服务端的编号。
fn item_id(block: &ContentBlock) -> Option<String> {
    match block {
        ContentBlock::Thinking {
            thinking_signature, ..
        } => {
            let item: Value = serde_json::from_str(thinking_signature.as_deref()?).ok()?;
            item["id"].as_str().map(str::to_owned)
        }
        ContentBlock::Text { text_signature, .. } => {
            parse_text_signature(text_signature.as_deref()).map(|(id, _)| id)
        }
        ContentBlock::ToolCall(call) => split_tool_call_id(&call.id).1.map(str::to_owned),
    }
}

/// 错误说的是不是带回去的旧东西，例如：
///
/// ```text
/// The encrypted content for item rs_1 could not be verified.
/// The requested item was created under a different Azure OpenAI resource.
/// Item with id 'rs_1' not found.
/// Item 'msg_1' of type 'message' was provided without its required 'reasoning' item: 'rs_1'.
/// Invalid 'input[73].id': 'item_1'. Expected an ID that begins with 'msg'.
/// ```
pub(super) fn is_stale(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    let says = |parts: &[&str]| parts.iter().all(|part| error.contains(part));
    [
        &["invalid_encrypted_content"][..],
        &["encrypted content", "could not be"],
        &["item was created under a different"],
        &["item with id", "not found"],
        &["was provided without its required"],
        &["invalid 'input[", "].id'"],
    ]
    .iter()
    .any(|parts| says(parts))
}
