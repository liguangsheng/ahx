use serde::Deserialize;
use serde_json::{Value, value::RawValue};

#[derive(Deserialize)]
pub(super) struct Event {
    #[serde(rename = "type", default)]
    pub(super) kind: String,
    pub(super) output_index: Option<usize>,
    pub(super) item: Option<Box<RawValue>>,
    pub(super) response: Option<Box<RawValue>>,
    pub(super) delta: Option<String>,
    pub(super) arguments: Option<String>,
    pub(super) error: Option<Value>,
    pub(super) code: Option<Value>,
    pub(super) message: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Item {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) id: Option<String>,
    pub(super) call_id: Option<String>,
    pub(super) name: Option<String>,
    pub(super) arguments: Option<String>,
    pub(super) phase: Option<String>,
    pub(super) status: Option<String>,
    pub(super) encrypted_content: Option<String>,
    #[serde(default)]
    pub(super) content: Vec<Content>,
    #[serde(default)]
    pub(super) summary: Vec<Content>,
    /// 联网搜索时做了什么，里面有看过的网页。
    #[serde(default)]
    pub(super) action: Value,
}

#[derive(Deserialize)]
pub(super) struct Content {
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) text: Option<String>,
    pub(super) refusal: Option<String>,
    /// 引用的网页等。只有联网搜索用得到，所以写成什么样都收，不能让整条回复读不出来。
    #[serde(default)]
    pub(super) annotations: Value,
}

#[derive(Deserialize)]
pub(super) struct Response {
    pub(super) status: Option<String>,
    pub(super) incomplete_details: Option<IncompleteDetails>,
    pub(super) error: Option<Value>,
    #[serde(default)]
    pub(super) output: Vec<Box<RawValue>>,
    pub(super) usage: Option<Usage>,
}

#[derive(Deserialize)]
pub(super) struct IncompleteDetails {
    pub(super) reason: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Usage {
    pub(super) input_tokens: Option<u64>,
    pub(super) output_tokens: Option<u64>,
    pub(super) total_tokens: Option<u64>,
    pub(super) input_tokens_details: Option<InputTokensDetails>,
}

#[derive(Deserialize)]
pub(super) struct InputTokensDetails {
    pub(super) cached_tokens: Option<u64>,
    pub(super) cache_write_tokens: Option<u64>,
}

pub(super) fn parse_item(raw: &RawValue) -> Result<Item, String> {
    serde_json::from_str(raw.get()).map_err(|error| error.to_string())
}

pub(super) fn encode_text_signature(id: &str, phase: Option<&str>) -> String {
    let id = serde_json::to_string(id).expect("string serialization cannot fail");
    match phase {
        Some(phase @ ("commentary" | "final_answer")) => {
            let phase = serde_json::to_string(phase).expect("string serialization cannot fail");
            format!(r#"{{"v":1,"id":{id},"phase":{phase}}}"#)
        }
        _ => format!(r#"{{"v":1,"id":{id}}}"#),
    }
}

pub(super) fn backfill_encrypted_content(signature: &str, encrypted: &str) -> String {
    let trimmed = signature.trim_end();
    let Some(object) = trimmed.strip_suffix('}') else {
        return signature.to_owned();
    };
    let separator = if object.trim_end().ends_with('{') {
        ""
    } else {
        ","
    };
    let encrypted = serde_json::to_string(encrypted).expect("string serialization cannot fail");
    format!(
        "{object}{separator}\"encrypted_content\":{encrypted}}}{}",
        &signature[trimmed.len()..]
    )
}
