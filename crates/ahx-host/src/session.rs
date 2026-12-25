mod directory;
mod ending;
mod log;
mod subagent;

pub use directory::{SavedBranch, SavedModel};
pub use ending::{
    CANCELLED, DONE, FAILED, STOPPED, local_timestamp, local_timestamp_at, record_ending,
};
pub(crate) use ending::{ROUND_LIMIT, TRUNCATED, local_time, record};
pub use log::SessionLog;

use ahx_core::{Entry, EntryPayload, Message, ReplyUsage};
use anyhow::Context;
use directory::{Directory, Head, copy_all, field};
use log::Lines;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
};

fn default_dir(home: &Path, cwd: &Path) -> PathBuf {
    let text = cwd.to_string_lossy();
    let relative = text
        .strip_prefix('/')
        .or_else(|| text.strip_prefix('\\'))
        .unwrap_or(&text);
    let safe: String = relative
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' => '-',
            character => character,
        })
        .collect();
    home.join("sessions").join(format!("--{safe}--"))
}

fn expand_tilde(path: &Path) -> PathBuf {
    let value = path.to_string_lossy();
    let Some(home) = dirs::home_dir() else {
        return path.to_path_buf();
    };
    if value == "~" {
        return home;
    }
    value
        .strip_prefix("~/")
        .map_or_else(|| path.to_path_buf(), |suffix| home.join(suffix))
}

#[derive(Clone, Debug)]
pub struct SessionSummary {
    pub path: PathBuf,
    pub id: String,
    pub cwd: String,
    pub name: Option<String>,
    pub first_message: String,
    pub search_text: String,
    pub message_count: usize,
    pub modified: std::time::SystemTime,
}

/// 打开的会话。条目还在记录里，用 [`branch`](Self::branch) 取出要接着往下的那一支。
pub struct LoadedSession {
    pub header: Value,
    pub id: uuid::Uuid,
    pub cwd: PathBuf,
    pub name: Option<String>,
    pub log: SessionLog,
    directory: Directory,
}

impl LoadedSession {
    pub(crate) fn read(log: SessionLog) -> anyhow::Result<Self> {
        let directory = Directory::read(&log)?;
        log.add_ids(directory.ids());
        let header = directory.header.clone();
        let id = header["id"].as_str().context("Session header has no id")?;
        Ok(Self {
            id: uuid::Uuid::parse_str(id)?,
            cwd: header["cwd"].as_str().unwrap_or_default().into(),
            header,
            name: directory.name.clone(),
            log,
            directory,
        })
    }

    /// 最后写入的条目所在的分支。`plugin_marks` 见 [`SessionLog::branch`]。
    pub fn branch(&self, plugin_marks: &[String]) -> anyhow::Result<SavedBranch> {
        self.directory.branch(self.directory.last(), plugin_marks)
    }

    /// 最后写入的条目，续接时从这里往下。
    pub(crate) fn last(&self) -> Option<&str> {
        self.directory.last()
    }

    /// 全部回复的用量，包括别的分支、已经压缩掉的，以及派出的子代理。
    pub fn replies(&self) -> Vec<ReplyUsage> {
        let own = self.directory.replies().cloned();
        own.chain(self.log.subagent_replies()).collect()
    }
}

#[derive(Clone)]
pub struct SessionStore {
    home: PathBuf,
    cwd: PathBuf,
    custom_dir: Option<PathBuf>,
    read_only: bool,
}

impl SessionStore {
    pub fn new(
        home: impl Into<PathBuf>,
        cwd: impl Into<PathBuf>,
        custom_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            home: home.into(),
            cwd: cwd.into(),
            custom_dir: custom_dir.map(|path| expand_tilde(&path)),
            read_only: false,
        }
    }

    /// 只读已有的会话文件，新内容都留在内存里（`--no-session`）。
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn current_dir(&self) -> PathBuf {
        self.custom_dir
            .clone()
            .unwrap_or_else(|| default_dir(&self.home, &self.cwd))
    }

    /// 以后重新打开这个会话要加的参数，例如 `--session 01a29c68-…`；还没写进文件的会话没有。
    pub fn resume_arguments(&self, path: &Path) -> Option<Vec<String>> {
        if !path.is_file() {
            return None;
        }
        let mut arguments = Vec::new();
        if let Some(directory) = &self.custom_dir {
            arguments.extend(["--session-dir".into(), directory.display().to_string()]);
        }
        // 编号只在会话目录里找，别处的文件要写路径。
        let id = path
            .file_stem()
            .and_then(|name| name.to_str()?.rsplit_once('_'))
            .filter(|_| path.parent() == Some(self.current_dir().as_path()))
            .map(|(_, id)| id.to_owned());
        let session = id.unwrap_or_else(|| path.display().to_string());
        arguments.extend(["--session".into(), session]);
        Some(arguments)
    }

    pub fn list_current(&self) -> Vec<SessionSummary> {
        list_dir(&self.current_dir(), Some(&self.cwd))
    }

    pub fn list_all(&self) -> Vec<SessionSummary> {
        let root = self
            .custom_dir
            .clone()
            .unwrap_or_else(|| self.home.join("sessions"));
        let mut dirs = vec![root.clone()];
        let mut summaries = Vec::new();
        while let Some(directory) = dirs.pop() {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if !subagent::is_directory(&path) {
                        dirs.push(path);
                    }
                } else if path
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
                    && let Some(summary) = summarize(&path)
                    && !summaries
                        .iter()
                        .any(|known: &SessionSummary| known.path == summary.path)
                {
                    summaries.push(summary);
                }
            }
        }
        sort_summaries(&mut summaries);
        summaries
    }

    pub fn resolve(&self, argument: &str) -> anyhow::Result<PathBuf> {
        let raw = expand_tilde(Path::new(argument));
        if raw.is_absolute()
            || argument.contains('/')
            || argument.contains('\\')
            || argument.ends_with(".jsonl")
        {
            let path = if raw.is_absolute() {
                raw
            } else {
                std::env::current_dir()?.join(raw)
            };
            let path = path.canonicalize().unwrap_or(path);
            if !path.is_file() {
                anyhow::bail!("No session found at {}", path.display());
            }
            return Ok(path);
        }

        let current = self.list_current();
        if let Some(session) = current.iter().find(|session| session.id == argument) {
            return Ok(session.path.clone());
        }
        if let Some(session) = current
            .iter()
            .find(|session| session.id.starts_with(argument))
        {
            return Ok(session.path.clone());
        }
        let all = self.list_all();
        if let Some(session) = all.iter().find(|session| session.id == argument) {
            return Ok(session.path.clone());
        }
        if let Some(session) = all.iter().find(|session| session.id.starts_with(argument)) {
            return Ok(session.path.clone());
        }
        anyhow::bail!("No session found matching '{argument}'")
    }

    pub fn open(&self, path: &Path) -> anyhow::Result<LoadedSession> {
        LoadedSession::read(SessionLog::open(path, self.read_only)?)
    }

    /// 会话文件里记的工作目录；只读开头，不必打开整个会话。
    pub fn cwd_of(&self, path: &Path) -> anyhow::Result<PathBuf> {
        let mut lines = Lines::new(BufReader::new(File::open(path)?));
        let header = read_header(&mut lines)?;
        Ok(header["cwd"].as_str().unwrap_or_default().into())
    }

    /// 新会话，同时返回它的 header。第一次对话之前不建文件。
    pub fn create(&self, id: uuid::Uuid) -> (Value, SessionLog) {
        self.create_from(id, None)
    }

    fn create_from(&self, id: uuid::Uuid, parent: Option<&Path>) -> (Value, SessionLog) {
        let mut header = crate::json::session_header(id, &self.cwd.display().to_string());
        if let Some(parent) = parent {
            header["parentSession"] = json!(parent.display().to_string());
        }
        let started = header["timestamp"].as_str().unwrap_or_default();
        let filename = format!("{}_{id}.jsonl", started.replace([':', '.'], "-"));
        let path = (!self.read_only).then(|| self.current_dir().join(filename));
        let log = SessionLog::new(path, &header);
        (header, log)
    }

    /// 把 `source` 到 `leaf` 为止的一条分支抄成新会话。
    pub fn fork_branch(
        &self,
        source: &SessionLog,
        leaf: Option<&str>,
    ) -> anyhow::Result<LoadedSession> {
        let (_, log) = self.create_from(uuid::Uuid::now_v7(), source.path());
        Directory::read(source)?.copy_branch(leaf, &log)?;
        LoadedSession::read(log)
    }

    /// Fork 完整复制 source 条目，写入新 header 并将 source 路径记为 parentSession。
    pub fn fork(&self, source: &Path) -> anyhow::Result<LoadedSession> {
        let (_, log) = self.create_from(uuid::Uuid::now_v7(), Some(source));
        copy_all(&SessionLog::open(source, true)?, &log)?;
        LoadedSession::read(log)
    }
}

/// 开头第一条能认出来的记录，应当是会话的 header。
fn read_header(lines: &mut Lines<'_>) -> anyhow::Result<Value> {
    while let Some((_, line)) = lines.next()? {
        if let Ok(header) = serde_json::from_slice::<Value>(line) {
            anyhow::ensure!(header["type"] == "session", "Invalid session data");
            return Ok(header);
        }
    }
    anyhow::bail!("Invalid session data")
}

/// 换成一条 `session_info` 里的会话名，写着空的就是去掉名字；没有写的不变，例如自动起名没有起成。
fn rename(name: &mut Option<String>, raw: &Value) {
    if let Some(given) = raw["name"].as_str().map(str::trim) {
        *name = (!given.is_empty()).then(|| given.to_owned());
    }
}

pub(crate) fn entry_value(entry: &Entry) -> Value {
    let mut value = json!({
        "id": entry.id,
        "parentId": entry.parent_id,
        "timestamp": entry.timestamp,
    });
    match &entry.payload {
        // 同 Pi：插件消息是单独的条目类型，字段不包在 message 里。
        EntryPayload::Message(Message::Custom(custom)) => {
            value["type"] = json!("custom_message");
            value["customType"] = json!(custom.custom_type);
            value["content"] = json!(custom.content);
            value["display"] = json!(custom.display);
            if let Some(details) = &custom.details {
                value["details"] = details.clone();
            }
        }
        EntryPayload::Message(message) => {
            value["type"] = json!("message");
            value["message"] = message_value(message, entry.timestamp_ms);
        }
        EntryPayload::ModelChange {
            provider,
            model_id,
            alias,
        } => {
            value["type"] = json!("model_change");
            value["provider"] = json!(provider);
            value["modelId"] = json!(model_id);
            if let Some(alias) = alias {
                value["alias"] = json!(alias);
            }
        }
        EntryPayload::ThinkingLevelChange { level } => {
            value["type"] = json!("thinking_level_change");
            value["thinkingLevel"] = json!(level.as_str());
        }
        EntryPayload::SessionInfo { name, asked } => {
            value["type"] = json!("session_info");
            if let Some(name) = name {
                value["name"] = json!(name);
            }
            if !asked.is_empty() {
                value["usage"] = usage_value(&combined(asked));
                value["asked"] = asked_value(asked);
            }
        }
        EntryPayload::Compaction(compaction) => {
            value["type"] = json!("compaction");
            value["summary"] = json!(compaction.summary);
            value["firstKeptEntryId"] = json!(compaction.first_kept_entry_id);
            value["tokensBefore"] = json!(compaction.tokens_before);
            if !compaction.asked.is_empty() {
                value["usage"] = usage_value(&combined(&compaction.asked));
                value["asked"] = asked_value(&compaction.asked);
            }
            if let Some(details) = &compaction.details {
                value["details"] = details.clone();
            }
            if let Some(from_hook) = compaction.from_hook {
                value["fromHook"] = json!(from_hook);
            }
            if let Some(system) = &compaction.system_message {
                value["systemMessage"] = json!({
                    "role": "system",
                    "content": system.content,
                    "timestamp": entry.timestamp_ms
                });
            }
        }
        EntryPayload::ContextOmission { target_id } => {
            value["type"] = json!("context_edit");
            value["targetId"] = json!(target_id);
            value["replacement"] = Value::Null;
        }
        EntryPayload::CompactionFailure {
            reason,
            error_message,
            asked,
        } => {
            value["type"] = json!("compaction_failure");
            value["reason"] = json!(reason.as_str());
            value["errorMessage"] = json!(error_message);
            if !asked.is_empty() {
                value["asked"] = asked_value(asked);
            }
        }
        EntryPayload::TurnStatus {
            outcome,
            ended_at,
            duration_ms,
            total_tokens,
            rounds,
        } => {
            value["type"] = json!("turn_status");
            value["outcome"] = json!(outcome);
            value["endedAt"] = json!(ended_at);
            value["durationMs"] = json!(duration_ms);
            value["totalTokens"] = json!(total_tokens);
            value["rounds"] = json!(rounds);
        }
    }
    value
}

fn message_value(message: &Message, timestamp_ms: u64) -> Value {
    match message {
        Message::System(system) => {
            json!({"role":"system", "content":system.content, "timestamp":timestamp_ms})
        }
        Message::User(user) => {
            json!({"role":"user", "content":user.content, "timestamp":timestamp_ms})
        }
        Message::UserWithImages { content, images } => {
            let mut blocks = Vec::new();
            if !content.is_empty() {
                blocks.push(json!({"type":"text", "text":content, "timestamp":timestamp_ms}));
            }
            blocks.extend(images.iter().map(|image| {
                json!({
                    "type":"image", "data":image.data, "mimeType":image.mime_type
                })
            }));
            json!({"role":"user", "content":blocks, "timestamp":timestamp_ms})
        }
        Message::Assistant(assistant) => {
            let content: Vec<Value> = assistant
                .content
                .iter()
                .map(|block| match block {
                    ahx_core::ContentBlock::Text {
                        text,
                        text_signature,
                    } => {
                        let mut value = json!({"type":"text", "text":text});
                        if let Some(signature) = text_signature {
                            value["textSignature"] = json!(signature);
                        }
                        value
                    }
                    ahx_core::ContentBlock::Thinking {
                        thinking,
                        thinking_signature,
                        redacted,
                    } => {
                        let mut value = json!({"type":"thinking", "thinking":thinking});
                        if let Some(signature) = thinking_signature {
                            value["thinkingSignature"] = json!(signature);
                        }
                        if *redacted {
                            value["redacted"] = json!(true);
                        }
                        value
                    }
                    ahx_core::ContentBlock::ToolCall(call) => {
                        let mut value = json!({"type":"toolCall", "id":call.id, "name":call.name, "arguments":call.arguments});
                        if let Some(signature) = &call.thought_signature {
                            value["thoughtSignature"] = json!(signature);
                        }
                        value
                    }
                })
                .collect();
            let mut value = json!({
                "role":"assistant", "content":content,
                "usage":{"input":assistant.usage.input, "output":assistant.usage.output,
                    "cacheRead":assistant.usage.cache_read, "cacheWrite":assistant.usage.cache_write, "totalTokens":assistant.usage.total_tokens,
                    "cost":{"input":0.0,"output":0.0,"cacheRead":0.0,"cacheWrite":0.0,"total":0.0}},
                "stopReason": stop_reason(assistant.stop_reason), "timestamp":timestamp_ms
            });
            if let Some(api) = &assistant.api {
                value["api"] = json!(api);
            }
            if let Some(provider) = &assistant.provider {
                value["provider"] = json!(provider);
            }
            if let Some(model) = &assistant.model {
                value["model"] = json!(model);
            }
            if let Some(error) = &assistant.error_message {
                value["errorMessage"] = json!(error);
            }
            value
        }
        Message::ToolResult(result) => {
            let mut value = json!({
                "role":"toolResult", "toolCallId":result.tool_call_id, "toolName":result.tool_name,
                "content":[{"type":"text", "text":result.content}], "isError":result.is_error,
                "timestamp":timestamp_ms
            });
            if let Some(details) = &result.details {
                value["details"] = details.clone();
            }
            if !result.asked.is_empty() {
                value["asked"] = asked_value(&result.asked);
            }
            value
        }
        Message::ToolResultWithImages { result, images } => {
            let mut content = vec![json!({
                "type":"text", "text":result.content, "timestamp":timestamp_ms
            })];
            content.extend(images.iter().map(|image| {
                json!({
                    "type":"image", "data":image.data, "mimeType":image.mime_type
                })
            }));
            let mut value = json!({
                "role":"toolResult", "toolCallId":result.tool_call_id, "toolName":result.tool_name,
                "content":content, "isError":result.is_error, "timestamp":timestamp_ms,
                "details":result.details
            });
            if !result.asked.is_empty() {
                value["asked"] = asked_value(&result.asked);
            }
            value
        }
        Message::BashExecution(bash) => json!({
            "role":"bashExecution", "command":bash.command, "output":bash.output,
            "exitCode":bash.exit_code, "cancelled":bash.cancelled, "truncated":bash.truncated,
            "fullOutputPath":bash.full_output_path, "fullOutputError":bash.full_output_error,
            "excludeFromContext":bash.exclude_from_context, "timestamp":timestamp_ms
        }),
        Message::CompactionSummary {
            summary,
            tokens_before,
        } => json!({
            "role":"compactionSummary", "summary":summary, "tokensBefore":tokens_before,
            "timestamp":timestamp_ms
        }),
        Message::Custom(_) => unreachable!("entry_value 单独写出插件消息"),
    }
}

fn stop_reason(reason: ahx_core::StopReason) -> &'static str {
    match reason {
        ahx_core::StopReason::Stop => "stop",
        ahx_core::StopReason::ToolUse => "toolUse",
        ahx_core::StopReason::Length => "length",
        ahx_core::StopReason::Error => "error",
        ahx_core::StopReason::Aborted => "aborted",
    }
}

fn usage_value(usage: &ahx_core::Usage) -> Value {
    json!({
        "input": usage.input,
        "output": usage.output,
        "cacheRead": usage.cache_read,
        "cacheWrite": usage.cache_write,
        "totalTokens": usage.total_tokens,
        "cost": {"input":0.0,"output":0.0,"cacheRead":0.0,"cacheWrite":0.0,"total":0.0}
    })
}

/// 一条回复的用量，缺的按 0 算。
fn read_usage(usage: &Value) -> ahx_core::Usage {
    ahx_core::Usage {
        cache_read: usage["cacheRead"].as_u64().unwrap_or_default(),
        cache_write: usage["cacheWrite"].as_u64().unwrap_or_default(),
        input: usage["input"].as_u64().unwrap_or_default(),
        output: usage["output"].as_u64().unwrap_or_default(),
        total_tokens: usage["totalTokens"].as_u64().unwrap_or_default(),
    }
}

/// 几条回复一共用了多少。只用来显示：费用按每次请求的大小算，不能照它算。
pub(crate) fn combined(replies: &[ReplyUsage]) -> ahx_core::Usage {
    let mut total = ahx_core::Usage::default();
    for reply in replies {
        total += &reply.usage;
    }
    total
}

/// 压缩或者起名时收到的各条回复。早先的会话只有合计，没写是哪个模型。
fn read_asked(entry: &Value) -> Vec<ReplyUsage> {
    if !entry["asked"].is_array() && entry["usage"].is_object() {
        return vec![ReplyUsage {
            usage: read_usage(&entry["usage"]),
            ..ReplyUsage::default()
        }];
    }
    each_asked(&entry["asked"])
}

/// [`asked_value`] 写下的，没有时为空。
fn each_asked(asked: &Value) -> Vec<ReplyUsage> {
    let read = |reply: &Value| ReplyUsage {
        provider: reply["provider"].as_str().map(str::to_owned),
        model: reply["model"].as_str().map(str::to_owned),
        usage: read_usage(&reply["usage"]),
    };
    asked.as_array().into_iter().flatten().map(read).collect()
}

fn asked_value(asked: &[ReplyUsage]) -> Value {
    let value = |reply: &ReplyUsage| {
        json!({
            "provider": reply.provider,
            "model": reply.model,
            "usage": usage_value(&reply.usage),
        })
    };
    asked.iter().map(value).collect()
}

fn parse_entry(value: &Value) -> Option<Entry> {
    let id = value.get("id")?.as_str()?.to_owned();
    let parent_id = value
        .get("parentId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let timestamp = value.get("timestamp")?.as_str()?.to_owned();
    // 压缩条目里的时间在它带的系统提示词上。
    let timestamp_ms = ["message", "systemMessage"]
        .iter()
        .find_map(|key| value.get(key)?.get("timestamp")?.as_u64())
        .unwrap_or_default();
    let payload = match value.get("type")?.as_str()? {
        "message" => EntryPayload::Message(parse_message(value.get("message")?)?),
        "custom_message" => EntryPayload::Message(Message::Custom(ahx_core::CustomMessage {
            custom_type: value.get("customType")?.as_str()?.to_owned(),
            content: text_content(value.get("content")?),
            display: value
                .get("display")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            details: value
                .get("details")
                .filter(|details| !details.is_null())
                .cloned(),
        })),
        "model_change" => EntryPayload::ModelChange {
            provider: value.get("provider")?.as_str()?.to_owned(),
            model_id: value.get("modelId")?.as_str()?.to_owned(),
            alias: value
                .get("alias")
                .and_then(Value::as_str)
                .map(str::to_owned),
        },
        "thinking_level_change" => EntryPayload::ThinkingLevelChange {
            level: value.get("thinkingLevel")?.as_str()?.parse().ok()?,
        },
        "session_info" => EntryPayload::SessionInfo {
            name: value.get("name").and_then(Value::as_str).map(str::to_owned),
            asked: read_asked(value),
        },
        "compaction" => EntryPayload::Compaction(ahx_core::CompactionEntry {
            summary: value.get("summary")?.as_str()?.to_owned(),
            first_kept_entry_id: value.get("firstKeptEntryId")?.as_str()?.to_owned(),
            tokens_before: value.get("tokensBefore")?.as_u64()?,
            asked: read_asked(value),
            details: value.get("details").cloned(),
            from_hook: value.get("fromHook").and_then(Value::as_bool),
            system_message: value.get("systemMessage").and_then(|message| {
                Some(ahx_core::SystemMessage {
                    content: message.get("content")?.as_str()?.to_owned(),
                })
            }),
        }),
        "context_edit" if value.get("replacement").is_some_and(Value::is_null) => {
            EntryPayload::ContextOmission {
                target_id: value.get("targetId")?.as_str()?.to_owned(),
            }
        }
        "compaction_failure" => EntryPayload::CompactionFailure {
            reason: value.get("reason")?.as_str()?.parse().ok()?,
            error_message: value.get("errorMessage")?.as_str()?.to_owned(),
            asked: read_asked(value),
        },
        "turn_status" => EntryPayload::TurnStatus {
            outcome: value.get("outcome")?.as_str()?.to_owned(),
            ended_at: value.get("endedAt")?.as_str()?.to_owned(),
            duration_ms: value.get("durationMs")?.as_u64()?,
            total_tokens: value.get("totalTokens")?.as_u64()?,
            rounds: value.get("rounds")?.as_u64()?.try_into().ok()?,
        },
        _ => return None,
    };
    Some(Entry {
        id,
        parent_id,
        timestamp,
        timestamp_ms,
        payload,
    })
}

fn image_blocks(value: &Value) -> Vec<ahx_core::ImageContent> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "image")
        .filter_map(|block| {
            Some(ahx_core::ImageContent {
                mime_type: block.get("mimeType")?.as_str()?.to_owned(),
                data: block.get("data")?.as_str()?.to_owned(),
            })
        })
        .collect()
}

fn text_content(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn parse_message(value: &Value) -> Option<Message> {
    let role = value.get("role")?.as_str()?;
    let content = value.get("content").unwrap_or(&Value::Null);
    let message = match role {
        "system" => Message::System(ahx_core::SystemMessage {
            content: text_content(content),
        }),
        "user" => {
            let text = text_content(content);
            let images = image_blocks(content);
            if images.is_empty() {
                Message::User(ahx_core::UserMessage { content: text })
            } else {
                Message::UserWithImages {
                    content: text,
                    images,
                }
            }
        }
        "assistant" => {
            let blocks = content.as_array().cloned().unwrap_or_default();
            let content = blocks
                .iter()
                .filter_map(|block| match block["type"].as_str()? {
                    "text" => Some(ahx_core::ContentBlock::Text {
                        text: block["text"].as_str().unwrap_or_default().to_owned(),
                        text_signature: block
                            .get("textSignature")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    }),
                    "thinking" => Some(ahx_core::ContentBlock::Thinking {
                        thinking: block["thinking"].as_str().unwrap_or_default().to_owned(),
                        thinking_signature: block
                            .get("thinkingSignature")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        redacted: block
                            .get("redacted")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    }),
                    "toolCall" => Some(ahx_core::ContentBlock::ToolCall(ahx_core::ToolCall {
                        id: block["id"].as_str()?.to_owned(),
                        name: block["name"].as_str()?.to_owned(),
                        arguments: block.get("arguments").cloned().unwrap_or_else(|| json!({})),
                        thought_signature: block
                            .get("thoughtSignature")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    })),
                    _ => None,
                })
                .collect();
            let stop_reason = match value["stopReason"].as_str().unwrap_or("stop") {
                "toolUse" => ahx_core::StopReason::ToolUse,
                "length" => ahx_core::StopReason::Length,
                "error" => ahx_core::StopReason::Error,
                "aborted" => ahx_core::StopReason::Aborted,
                _ => ahx_core::StopReason::Stop,
            };
            Message::Assistant(ahx_core::AssistantMessage {
                api: value.get("api").and_then(Value::as_str).map(str::to_owned),
                provider: value
                    .get("provider")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                model: value
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                content,
                usage: read_usage(&value["usage"]),
                stop_reason,
                error_message: value
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            })
        }
        "toolResult" => {
            let result = ahx_core::ToolResultMessage {
                tool_call_id: value.get("toolCallId")?.as_str()?.to_owned(),
                tool_name: value.get("toolName")?.as_str()?.to_owned(),
                content: text_content(content),
                details: value
                    .get("details")
                    .filter(|details| !details.is_null())
                    .cloned(),
                is_error: value
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                asked: each_asked(&value["asked"]),
            };
            let images = image_blocks(content);
            if images.is_empty() {
                Message::ToolResult(result)
            } else {
                Message::ToolResultWithImages { result, images }
            }
        }
        "bashExecution" => Message::BashExecution(ahx_core::BashExecutionMessage {
            command: value.get("command")?.as_str()?.to_owned(),
            output: value.get("output")?.as_str()?.to_owned(),
            exit_code: value
                .get("exitCode")
                .and_then(Value::as_i64)
                .map(|code| code as i32),
            cancelled: value
                .get("cancelled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            truncated: value
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            full_output_path: value
                .get("fullOutputPath")
                .and_then(Value::as_str)
                .map(str::to_owned),
            full_output_error: value
                .get("fullOutputError")
                .and_then(Value::as_str)
                .map(str::to_owned),
            exclude_from_context: value
                .get("excludeFromContext")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        _ => return None,
    };
    Some(message)
}

fn summarize(path: &Path) -> Option<SessionSummary> {
    let mut lines = Lines::new(BufReader::new(File::open(path).ok()?));
    let header = read_header(&mut lines).ok()?;
    let id = header["id"].as_str()?.to_owned();
    let cwd = header["cwd"].as_str().unwrap_or_default().to_owned();
    let mut name = None;
    let mut first_message = None;
    let mut search_text = Vec::new();
    let mut message_count = 0;
    let mut last_activity = 0u64;
    while let Some((_, line)) = lines.next().ok()? {
        let Ok(head) = serde_json::from_slice::<Head>(line) else {
            continue;
        };
        let kind = field::<String>(head.kind);
        if kind.as_deref() == Some("session_info") {
            rename(&mut name, &serde_json::from_slice(line).unwrap_or_default());
        }
        if kind.as_deref() == Some("custom_message")
            && let Some(text) = said_in(line)
        {
            first_message.get_or_insert_with(|| text.clone());
            search_text.push(text);
        }
        let Some(message) = head.message.filter(|_| kind.as_deref() == Some("message")) else {
            continue;
        };
        message_count += 1;
        last_activity = last_activity.max(field(message.timestamp).unwrap_or_default());
        let role = field::<String>(message.role);
        if !matches!(role.as_deref(), Some("user" | "assistant")) {
            continue;
        }
        let text = text_content(&field(message.content).unwrap_or_default());
        if text.is_empty() {
            continue;
        }
        if role.as_deref() == Some("user") && first_message.is_none() {
            first_message = Some(text.clone());
        }
        search_text.push(text);
    }
    let modified = if last_activity > 0 {
        std::time::UNIX_EPOCH + std::time::Duration::from_millis(last_activity)
    } else {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::UNIX_EPOCH)
    };
    Some(SessionSummary {
        path: path.to_path_buf(),
        id,
        cwd,
        name,
        first_message: first_message.unwrap_or_else(|| "(no messages)".into()),
        search_text: search_text.join(" "),
        message_count,
        modified,
    })
}

/// 一条插件消息里用户说的话，例如用 `/goal` 设下的目标。
fn said_in(line: &[u8]) -> Option<String> {
    let entry = parse_entry(&serde_json::from_slice(line).ok()?)?;
    match entry.payload {
        EntryPayload::Message(Message::Custom(message)) => {
            crate::said_by_user(&message).map(str::to_owned)
        }
        _ => None,
    }
}

fn list_dir(directory: &Path, cwd: Option<&Path>) -> Vec<SessionSummary> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut sessions: Vec<SessionSummary> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            path.extension()
                .is_some_and(|extension| extension == "jsonl")
                .then(|| summarize(&path))
                .flatten()
        })
        .filter(|session| {
            cwd.is_none_or(|cwd| {
                PathBuf::from(&session.cwd)
                    .canonicalize()
                    .unwrap_or_else(|_| PathBuf::from(&session.cwd))
                    == cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf())
            })
        })
        .collect();
    sort_summaries(&mut sessions);
    sessions
}

fn sort_summaries(sessions: &mut [SessionSummary]) {
    sessions.sort_by_key(|session| std::cmp::Reverse(session.modified));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ahx_core::EntryLog;

    fn all(log: &SessionLog) -> Vec<Entry> {
        let mut entries = Vec::new();
        log.each(|entry| entries.push(entry)).unwrap();
        entries
    }

    fn ids(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.id.as_str()).collect()
    }

    fn lines(path: &Path) -> Vec<Value> {
        let text = fs::read_to_string(path).unwrap();
        let lines = text.lines();
        lines
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn entry(id: &str, parent_id: Option<&str>, payload: EntryPayload) -> Entry {
        Entry {
            id: id.into(),
            parent_id: parent_id.map(str::to_owned),
            timestamp: "2026-12-16T05:38:39.424Z".into(),
            timestamp_ms: 1,
            payload,
        }
    }

    #[test]
    fn image_messages_round_trip_in_session_entries() {
        let image = ahx_core::ImageContent {
            mime_type: "image/png".into(),
            data: "aGVsbG8=".into(),
        };
        for message in [
            Message::UserWithImages {
                content: "inspect this".into(),
                images: vec![image.clone()],
            },
            Message::ToolResultWithImages {
                result: ahx_core::ToolResultMessage {
                    tool_call_id: "call-image".into(),
                    tool_name: "read".into(),
                    content: "Read image file [image/png]".into(),
                    details: None,
                    is_error: false,
                    asked: Vec::new(),
                },
                images: vec![image.clone()],
            },
        ] {
            let original = entry("c0ffee01", None, EntryPayload::Message(message));
            let decoded = parse_entry(&entry_value(&original)).unwrap();
            assert_eq!(decoded, original);
        }
    }
    #[test]
    fn turn_status_entries_round_trip_as_ui_metadata() {
        let payload = EntryPayload::TurnStatus {
            outcome: "Done".into(),
            ended_at: "2026-06-01 12:00:00 +00:00".into(),
            duration_ms: 1_500,
            total_tokens: 42,
            rounds: 2,
        };
        let mut original = entry("deadbeef", Some("cafebabe"), payload.clone());
        original.timestamp_ms = 0;

        let encoded = entry_value(&original);
        assert_eq!(encoded["type"], "turn_status");
        let decoded = parse_entry(&encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn unknown_entries_are_skipped_without_losing_earlier_history() {
        let user = |id: &str, parent: Option<&str>, text: &str| {
            json!({
                "type":"message", "id":id, "parentId":parent, "timestamp":"2026-12-22T00:00:00.000Z",
                "message":{"role":"user", "content":text}
            })
        };
        // 例如由更新的版本写入：开头一条、中间连续两条都不认识，另有一条已知类型但缺字段。
        let unknown = |id: &str, parent: Option<&str>| {
            json!({
                "type":"future", "id":id, "parentId":parent, "timestamp":"2026-12-22T00:00:00.000Z"
            })
        };
        let records = [
            json!({"type":"session", "id":uuid::Uuid::now_v7().to_string(), "cwd":"/tmp"}),
            unknown("00000001", None),
            user("00000002", Some("00000001"), "first"),
            unknown("00000003", Some("00000002")),
            unknown("00000004", Some("00000003")),
            user("00000005", Some("00000004"), "second"),
            json!({
                "type":"model_change", "id":"00000006", "parentId":"00000005",
                "timestamp":"2026-12-22T00:00:00.000Z"
            }),
            user("00000007", Some("00000006"), "third"),
            unknown("00000008", Some("00000007")),
        ];
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session.jsonl");
        fs::write(&path, records.map(|record| format!("{record}\n")).concat()).unwrap();

        let loaded = SessionStore::new(root.path(), "/tmp", None)
            .open(&path)
            .unwrap();
        let branch = loaded.branch(&[]).unwrap().entries.context;
        let links: Vec<_> = branch
            .iter()
            .map(|entry| (entry.id.as_str(), entry.parent_id.as_deref()))
            .collect();
        assert_eq!(
            links,
            [
                ("00000002", None),
                ("00000005", Some("00000002")),
                ("00000007", Some("00000005")),
            ]
        );
        assert_eq!(all(&loaded.log), branch);
    }

    #[test]
    fn plugin_messages_use_the_pi_entry_shape_and_round_trip() {
        for details in [None, Some(json!({"exitCode":0}))] {
            let mut original = entry(
                "deadbeef",
                Some("cafebabe"),
                EntryPayload::Message(Message::Custom(ahx_core::CustomMessage {
                    custom_type: "background-task".into(),
                    content: "finished".into(),
                    display: false,
                    details: details.clone(),
                })),
            );
            original.timestamp_ms = 0;

            let encoded = entry_value(&original);
            let mut expected = json!({
                "type":"custom_message", "id":"deadbeef", "parentId":"cafebabe",
                "timestamp":original.timestamp, "customType":"background-task",
                "content":"finished", "display":false
            });
            if let Some(details) = details {
                expected["details"] = details;
            }
            assert_eq!(encoded, expected);
            assert_eq!(parse_entry(&encoded).unwrap(), original);
        }
    }

    #[test]
    fn compaction_failures_round_trip_for_every_reason() {
        for reason in [
            ahx_core::CompactionReason::Manual,
            ahx_core::CompactionReason::Threshold,
            ahx_core::CompactionReason::Overflow,
        ] {
            let mut original = entry(
                "deadbeef",
                Some("cafebabe"),
                EntryPayload::CompactionFailure {
                    reason,
                    error_message: "Auto-compaction failed: HTTP 400: rejected".into(),
                    asked: Vec::new(),
                },
            );
            original.timestamp_ms = 0;

            let encoded = entry_value(&original);
            assert_eq!(encoded["type"], "compaction_failure");
            assert_eq!(encoded["reason"], reason.as_str());
            assert_eq!(parse_entry(&encoded).unwrap(), original);
        }
    }

    #[test]
    fn resume_arguments_reopen_the_same_session() {
        let root = tempfile::tempdir().unwrap();
        let store = SessionStore::new(root.path(), "/work", None);
        let (header, log) = store.create(uuid::Uuid::now_v7());
        let path = log.path().unwrap();
        assert_eq!(store.resume_arguments(path), None, "还没有对话");

        fs::create_dir_all(store.current_dir()).unwrap();
        fs::write(path, "").unwrap();
        let id = header["id"].as_str().unwrap();
        assert_eq!(store.resume_arguments(path).unwrap(), ["--session", id]);

        let other = SessionStore::new(root.path(), "/other", Some(root.path().join("mine")));
        assert_eq!(
            other.resume_arguments(path).unwrap(),
            [
                "--session-dir".to_owned(),
                root.path().join("mine").display().to_string(),
                "--session".to_owned(),
                path.display().to_string(),
            ]
        );
    }

    #[test]
    fn default_session_directory_encodes_cwd_like_pi() {
        assert_eq!(
            default_dir(Path::new("/home/test"), Path::new("/tmp/a:b/c")),
            Path::new("/home/test/sessions/--tmp-a-b-c--")
        );
        assert_eq!(
            default_dir(Path::new("/home/test"), Path::new(r"C:\work\x")),
            Path::new("/home/test/sessions/--C--work-x--")
        );
    }

    #[test]
    fn session_file_is_created_on_first_user_message_and_flushes_pending_entries() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cwd = root.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let store = SessionStore::new(&home, &cwd, None);
        let id = uuid::Uuid::now_v7();
        let (header, log) = store.create(id);
        let path = log.path().unwrap();
        assert_eq!(path.parent().unwrap(), default_dir(&home, &cwd));
        let started = header["timestamp"].as_str().unwrap();
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            format!("{}_{id}.jsonl", started.replace([':', '.'], "-"))
        );
        log.append(&entry(
            "00000001",
            None,
            EntryPayload::ModelChange {
                provider: "fixture".into(),
                model_id: "fixture-model".into(),
                alias: None,
            },
        ));
        log.append(&entry(
            "00000002",
            Some("00000001"),
            EntryPayload::SessionInfo {
                name: Some("pending name".into()),
                asked: Vec::new(),
            },
        ));
        assert!(!path.exists());
        assert!(!path.parent().unwrap().exists());
        assert_eq!(all(&log).len(), 2);
        log.append(&entry(
            "abcd1234",
            Some("00000002"),
            EntryPayload::Message(Message::User(ahx_core::UserMessage {
                content: "hi".into(),
            })),
        ));
        let lines = lines(path);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], header);
        assert_eq!(lines[1]["type"], "model_change");
        assert_eq!(lines[2]["type"], "session_info");
        assert_eq!(lines[3]["type"], "message");
        assert_eq!(lines[3]["message"]["role"], "user");
        assert_eq!(all(&log).len(), 3);
        assert_eq!(
            store.open(path).unwrap().name.as_deref(),
            Some("pending name")
        );
    }

    #[test]
    fn text_signature_round_trips_through_session_message_json() {
        let signature = r#"{"v":1,"id":"msg-1","phase":"final_answer"}"#;
        let message = Message::Assistant(ahx_core::AssistantMessage {
            api: Some("openai-responses".into()),
            provider: Some("openai".into()),
            model: Some("gpt-fixture".into()),
            content: vec![ahx_core::ContentBlock::Text {
                text: "answer".into(),
                text_signature: Some(signature.into()),
            }],
            usage: Default::default(),
            stop_reason: ahx_core::StopReason::Stop,
            error_message: None,
        });
        let value = message_value(&message, 1);
        assert_eq!(value["content"][0]["textSignature"], signature);
        let restored = parse_message(&value).unwrap();
        assert_eq!(restored, message);
    }

    #[test]
    fn load_uses_the_active_parent_chain_for_model_and_history() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();
        let store = SessionStore::new(root.path(), &cwd, None);
        let (header, log) = store.create(uuid::Uuid::now_v7());
        let session_info_id = "00000009";
        let entries = [
            entry(
                "00000001",
                None,
                EntryPayload::Message(Message::System(ahx_core::SystemMessage {
                    content: "system".into(),
                })),
            ),
            entry(
                "00000002",
                Some("00000001"),
                EntryPayload::ModelChange {
                    provider: "first".into(),
                    model_id: "model-a".into(),
                    alias: None,
                },
            ),
            entry(
                "00000003",
                Some("00000002"),
                EntryPayload::Message(Message::User(ahx_core::UserMessage {
                    content: "abandoned branch".into(),
                })),
            ),
            entry(
                "00000004",
                Some("00000003"),
                EntryPayload::Message(Message::Assistant(ahx_core::AssistantMessage {
                    api: None,
                    provider: None,
                    model: None,

                    content: vec![ahx_core::ContentBlock::Text {
                        text: "old answer".into(),
                        text_signature: None,
                    }],
                    usage: Default::default(),
                    stop_reason: ahx_core::StopReason::Stop,
                    error_message: None,
                })),
            ),
            entry(
                "00000005",
                Some("00000002"),
                EntryPayload::Message(Message::User(ahx_core::UserMessage {
                    content: "active branch".into(),
                })),
            ),
            entry(
                "00000006",
                Some("00000005"),
                EntryPayload::ModelChange {
                    provider: "active".into(),
                    model_id: "model-b".into(),
                    alias: Some("careful".into()),
                },
            ),
            entry(
                "00000007",
                Some("00000006"),
                EntryPayload::ThinkingLevelChange {
                    level: ahx_core::ThinkingLevel::High,
                },
            ),
            entry(
                session_info_id,
                Some("00000007"),
                EntryPayload::SessionInfo {
                    name: Some("branch name".into()),
                    asked: Vec::new(),
                },
            ),
        ];
        for entry in &entries {
            log.append(entry);
        }

        let loaded = store.open(log.path().unwrap()).unwrap();
        let saved = loaded.branch(&[]).unwrap();
        assert_eq!(loaded.id.to_string(), header["id"].as_str().unwrap());
        assert_eq!(loaded.name.as_deref(), Some("branch name"));
        assert_eq!(
            saved.model,
            Some(SavedModel {
                provider: "active".into(),
                id: "model-b".into(),
                alias: Some("careful".into()),
                api: None,
            })
        );
        assert_eq!(
            saved.entries.thinking_level,
            Some(ahx_core::ThinkingLevel::High)
        );
        assert_eq!(ids(&all(&loaded.log)), ids(&entries));
        let messages: Vec<_> = saved
            .entries
            .context
            .iter()
            .filter_map(|entry| match &entry.payload {
                EntryPayload::Message(Message::User(user)) => Some(user.content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(messages, ["active branch"]);
    }

    #[test]
    fn assistant_identity_cached_usage_and_redacted_thinking_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();
        let store = SessionStore::new(root.path(), &cwd, None);
        let (_, log) = store.create(uuid::Uuid::now_v7());
        log.append(&entry(
            "00000001",
            None,
            EntryPayload::Message(Message::Assistant(ahx_core::AssistantMessage {
                api: Some("anthropic-messages".into()),
                provider: Some("anthropic".into()),
                model: Some("claude-fixture".into()),
                content: vec![
                    ahx_core::ContentBlock::Thinking {
                        thinking: "hidden".into(),
                        thinking_signature: Some("opaque-payload".into()),
                        redacted: true,
                    },
                    ahx_core::ContentBlock::ToolCall(ahx_core::ToolCall {
                        id: "call-1".into(),
                        name: "read".into(),
                        arguments: json!({"path":"a"}),
                        thought_signature: Some("tool-signature".into()),
                    }),
                ],
                usage: ahx_core::Usage {
                    input: 8,
                    output: 2,
                    cache_read: 4,
                    cache_write: 1,
                    total_tokens: 15,
                },
                stop_reason: ahx_core::StopReason::Stop,
                error_message: None,
            })),
        ));
        let raw = &lines(log.path().unwrap())[1];
        assert_eq!(raw["message"]["api"], "anthropic-messages");
        assert_eq!(raw["message"]["provider"], "anthropic");
        assert_eq!(raw["message"]["model"], "claude-fixture");
        assert_eq!(raw["message"]["usage"]["cacheRead"], 4);
        assert_eq!(raw["message"]["usage"]["cacheWrite"], 1);
        assert_eq!(
            raw["message"]["content"][0]["thinkingSignature"],
            "opaque-payload"
        );
        assert_eq!(
            raw["message"]["content"][1]["thoughtSignature"],
            "tool-signature"
        );
        assert_eq!(raw["message"]["content"][0]["redacted"], true);

        let loaded = store.open(log.path().unwrap()).unwrap();
        let saved = loaded.branch(&[]).unwrap();
        assert_eq!(
            saved.model,
            Some(SavedModel {
                provider: "anthropic".into(),
                id: "claude-fixture".into(),
                alias: None,
                api: Some("anthropic-messages".into()),
            })
        );
        let EntryPayload::Message(Message::Assistant(message)) = &saved.entries.context[0].payload
        else {
            panic!("expected assistant entry");
        };
        assert_eq!(
            loaded.replies(),
            [ReplyUsage {
                provider: message.provider.clone(),
                model: message.model.clone(),
                usage: message.usage.clone(),
            }]
        );
        assert_eq!(message.api.as_deref(), Some("anthropic-messages"));
        assert_eq!(message.model.as_deref(), Some("claude-fixture"));
        assert_eq!(message.usage.cache_read, 4);
        assert_eq!(message.usage.cache_write, 1);
        assert!(
            matches!(&message.content[0], ahx_core::ContentBlock::Thinking {
            thinking_signature: Some(signature), redacted: true, ..
        } if signature == "opaque-payload")
        );
        assert!(
            matches!(&message.content[1], ahx_core::ContentBlock::ToolCall(call)
            if call.thought_signature.as_deref() == Some("tool-signature"))
        );
    }

    /// 价格可能按一次请求的大小分档，所以逐条记，读回来都算进合计。
    #[test]
    fn every_request_made_on_the_side_is_kept_one_by_one() {
        let used = |model: &str, input| ReplyUsage {
            provider: Some("p".into()),
            model: Some(model.into()),
            usage: ahx_core::Usage {
                input,
                output: 10,
                total_tokens: input + 10,
                ..ahx_core::Usage::default()
            },
        };
        let mut compaction = entry(
            "00000001",
            None,
            EntryPayload::Compaction(ahx_core::CompactionEntry {
                summary: "checkpoint".into(),
                first_kept_entry_id: "00000001".into(),
                tokens_before: 1_000,
                asked: vec![used("a", 100), used("b", 200)],
                details: None,
                from_hook: None,
                system_message: None,
            }),
        );
        compaction.timestamp_ms = 0;
        let failure = entry(
            "00000002",
            Some("00000001"),
            EntryPayload::CompactionFailure {
                reason: ahx_core::CompactionReason::Threshold,
                error_message: "empty".into(),
                asked: vec![used("a", 300)],
            },
        );

        // 带图片的和不带的两种写法，都有一条。
        let result = |asked| ahx_core::ToolResultMessage {
            tool_call_id: "call".into(),
            tool_name: "asks".into(),
            content: "done".into(),
            details: None,
            is_error: false,
            asked,
        };
        let tool = entry(
            "00000004",
            Some("00000003"),
            EntryPayload::Message(Message::ToolResult(result(vec![
                used("c", 1),
                used("c", 2),
            ]))),
        );
        let picture = entry(
            "00000005",
            Some("00000004"),
            EntryPayload::Message(Message::ToolResultWithImages {
                result: result(vec![used("c", 3)]),
                images: vec![ahx_core::ImageContent {
                    mime_type: "image/png".into(),
                    data: "aGVsbG8=".into(),
                }],
            }),
        );
        for entry in [&tool, &picture] {
            let read = parse_entry(&entry_value(entry)).unwrap();
            assert_eq!(read.payload, entry.payload);
        }

        let mut value = entry_value(&compaction);
        assert_eq!(value["usage"]["input"], 300, "合计同 Pi 的写法");
        assert_eq!(value["usage"]["totalTokens"], 320);
        assert_eq!(parse_entry(&value).unwrap(), compaction);

        let root = tempfile::tempdir().unwrap();
        let store = SessionStore::new(root.path(), root.path(), None);
        let (_, log) = store.create(uuid::Uuid::now_v7());
        log.append(&compaction);
        log.append(&failure);
        log.append(&entry(
            "00000003",
            Some("00000002"),
            EntryPayload::Message(Message::Assistant(ahx_core::AssistantMessage {
                api: None,
                provider: Some("p".into()),
                model: Some("a".into()),
                content: Vec::new(),
                usage: used("a", 400).usage,
                stop_reason: ahx_core::StopReason::Stop,
                error_message: None,
            })),
        ));
        log.append(&tool);
        log.append(&picture);
        let replies = store.open(log.path().unwrap()).unwrap().replies();
        let expected = [
            ("a", 100),
            ("b", 200),
            ("a", 300),
            ("a", 400),
            ("c", 1),
            ("c", 2),
            ("c", 3),
        ];
        assert_eq!(replies, expected.map(|(model, input)| used(model, input)));

        // 早先的会话只有合计，没写是哪个模型。
        value.as_object_mut().unwrap().remove("asked");
        let EntryPayload::Compaction(old) = parse_entry(&value).unwrap().payload else {
            panic!("compaction");
        };
        let [total] = old.asked.as_slice() else {
            panic!("{:?}", old.asked);
        };
        assert_eq!((total.usage.input, &total.model), (300, &None));
    }

    #[test]
    fn fork_branch_copies_only_selected_path_and_rechains_parents() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();
        let store = SessionStore::new(root.path(), &cwd, None);
        let (header, source) = store.create(uuid::Uuid::now_v7());
        let original = vec![
            entry(
                "00000001",
                None,
                EntryPayload::Message(Message::User(ahx_core::UserMessage {
                    content: "root".into(),
                })),
            ),
            entry(
                "00000002",
                Some("00000001"),
                EntryPayload::Message(Message::Assistant(ahx_core::AssistantMessage {
                    api: None,
                    provider: None,
                    model: None,

                    content: vec![ahx_core::ContentBlock::Text {
                        text: "reply".into(),
                        text_signature: None,
                    }],
                    usage: Default::default(),
                    stop_reason: ahx_core::StopReason::Stop,
                    error_message: None,
                })),
            ),
            entry(
                "00000003",
                Some("00000002"),
                EntryPayload::Message(Message::User(ahx_core::UserMessage {
                    content: "other branch".into(),
                })),
            ),
        ];
        for item in &original {
            source.append(item);
        }

        let forked = store.fork_branch(&source, Some("00000002")).unwrap();
        assert_ne!(forked.header["id"], header["id"]);
        let source = source.path().unwrap();
        assert_eq!(forked.header["parentSession"], source.display().to_string());
        assert_eq!(all(&forked.log), original[..2]);
        assert_eq!(lines(source).len(), 4);
        assert_eq!(lines(forked.log.path().unwrap()).len(), 3);
        assert!(store.fork_branch(&forked.log, Some("00000003")).is_err());
    }

    #[test]
    fn compacted_session_round_trips_summary_and_kept_tail() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();
        let store = SessionStore::new(root.path(), &cwd, None);
        let (_, log) = store.create(uuid::Uuid::now_v7());
        let entries = [
            entry(
                "00000001",
                None,
                EntryPayload::Message(Message::System(ahx_core::SystemMessage {
                    content: "system prompt".into(),
                })),
            ),
            entry(
                "00000002",
                Some("00000001"),
                EntryPayload::Message(Message::User(ahx_core::UserMessage {
                    content: "summarized user".into(),
                })),
            ),
            entry(
                "00000003",
                Some("00000002"),
                EntryPayload::Message(Message::Assistant(ahx_core::AssistantMessage {
                    api: None,
                    provider: None,
                    model: None,

                    content: vec![ahx_core::ContentBlock::Text {
                        text: "summarized reply".into(),
                        text_signature: None,
                    }],
                    usage: Default::default(),
                    stop_reason: ahx_core::StopReason::Stop,
                    error_message: None,
                })),
            ),
            entry(
                "00000004",
                Some("00000003"),
                EntryPayload::Message(Message::User(ahx_core::UserMessage {
                    content: "kept tail".into(),
                })),
            ),
            entry(
                "00000005",
                Some("00000004"),
                EntryPayload::Compaction(ahx_core::CompactionEntry {
                    summary: "checkpoint".into(),
                    first_kept_entry_id: "00000004".into(),
                    tokens_before: 32_000,
                    asked: Vec::new(),
                    details: Some(json!({"readFiles":["README.md"],"modifiedFiles":[]})),
                    from_hook: None,
                    system_message: Some(ahx_core::SystemMessage {
                        content: "system prompt".into(),
                    }),
                }),
            ),
        ];
        for entry in &entries {
            log.append(entry);
        }

        let loaded = store.open(log.path().unwrap()).unwrap();
        let context = loaded.branch(&[]).unwrap().entries.context;
        assert_eq!(context, entries[3..]);
        let projected = ahx_core::project_entries(&context);
        assert_eq!(projected.len(), 2);
        assert!(
            matches!(&projected[0], Message::User(user) if user.content.contains("<summary>\ncheckpoint"))
        );
        assert!(matches!(&projected[1], Message::User(user) if user.content == "kept tail"));
        let compaction = context
            .iter()
            .find_map(|entry| match &entry.payload {
                EntryPayload::Compaction(compaction) => Some(compaction),
                _ => None,
            })
            .unwrap();
        assert_eq!(compaction.first_kept_entry_id, "00000004");
        assert_eq!(compaction.tokens_before, 32_000);
    }
}
