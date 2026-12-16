//! 会话落盘：目录、header 与条目格式照 Pi 1.9.0 的 `session-manager.js` 与 `docs/session-format.md`。
//! 每个条目写完立即刷盘，进程被杀时前面的行仍然完整。

use ahx_core::{Entry, EntryPayload, Message, StopReason};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub(crate) struct Recorder {
    inner: Arc<Inner>,
}

struct Inner {
    path: PathBuf,
    file: Mutex<Option<File>>,
}

impl Recorder {
    pub(crate) fn path(&self) -> &Path {
        &self.inner.path
    }

    pub(crate) fn append(&self, entry: &Entry) {
        let Ok(line) = serde_json::to_string(&entry_value(entry)) else {
            return;
        };
        let mut guard = self.inner.file.lock().expect("session file lock");
        let Some(file) = guard.as_mut() else {
            return;
        };
        let failed = file.write_all(line.as_bytes()).is_err()
            || file.write_all(b"\n").is_err()
            || file.flush().is_err();
        if failed {
            eprintln!(
                "Warning: 会话写入失败（{}），后续条目不再写入",
                self.inner.path.display()
            );
            *guard = None;
        }
    }
}

/// 打开会话文件并写 header。`header` 同时用于 JSON 模式的首行，保证两者一致。
pub(crate) fn start(
    cwd: &Path,
    home: &Path,
    session_dir: Option<&Path>,
    header: &Value,
) -> io::Result<Recorder> {
    let directory = match session_dir {
        Some(directory) => expand_tilde(directory),
        None => default_dir(home, cwd),
    };
    fs::create_dir_all(&directory)?;
    let timestamp = header["timestamp"].as_str().unwrap_or_default();
    let id = header["id"].as_str().unwrap_or_default();
    let name = format!("{}_{}.jsonl", timestamp.replace([':', '.'], "-"), id);
    let path = directory.join(name);
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    serde_json::to_writer(&mut file, header)?;
    file.write_all(b"\n")?;
    file.flush()?;
    Ok(Recorder {
        inner: Arc::new(Inner {
            path,
            file: Mutex::new(Some(file)),
        }),
    })
}

/// 同 Pi 的 getDefaultSessionDirPath：`--<去掉开头分隔符，/ \\ : 换成 ->--`。
pub(crate) fn default_dir(home: &Path, cwd: &Path) -> PathBuf {
    home.join("sessions")
        .join(format!("--{}--", encode_cwd(cwd)))
}

pub(crate) fn encode_cwd(cwd: &Path) -> String {
    let text = cwd.to_string_lossy();
    let trimmed = text
        .strip_prefix('/')
        .or_else(|| text.strip_prefix('\\'))
        .unwrap_or(&text);
    trimmed
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' => '-',
            character => character,
        })
        .collect()
}

fn expand_tilde(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let Some(home) = dirs::home_dir() else {
        return path.to_path_buf();
    };
    if text == "~" {
        return home;
    }
    match text.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => path.to_path_buf(),
    }
}

/// 一条日志条目，字段同 docs/session-format.md。
pub(crate) fn entry_value(entry: &Entry) -> Value {
    let mut value = json!({
        "id": entry.id,
        "parentId": entry.parent_id,
        "timestamp": entry.timestamp,
    });
    match &entry.payload {
        EntryPayload::Message(message) => {
            value["type"] = json!("message");
            value["message"] = message_value(message, entry.timestamp_ms);
        }
        EntryPayload::ModelChange { provider, model_id } => {
            value["type"] = json!("model_change");
            value["provider"] = json!(provider);
            value["modelId"] = json!(model_id);
        }
        EntryPayload::ThinkingLevelChange { level } => {
            value["type"] = json!("thinking_level_change");
            value["thinkingLevel"] = json!(level.as_str());
        }
    }
    value
}

fn message_value(message: &Message, timestamp_ms: u64) -> Value {
    match message {
        Message::System(system) => json!({
            "role": "system",
            "content": system.content,
            "timestamp": timestamp_ms,
        }),
        Message::User(user) => json!({
            "role": "user",
            "content": user.content,
            "timestamp": timestamp_ms,
        }),
        Message::Assistant(assistant) => {
            let content: Vec<Value> = assistant
                .content
                .iter()
                .map(|block| match block {
                    ahx_core::ContentBlock::Text { text } => json!({"type": "text", "text": text}),
                    ahx_core::ContentBlock::Thinking { thinking } => {
                        json!({"type": "thinking", "thinking": thinking})
                    }
                    ahx_core::ContentBlock::ToolCall(call) => json!({
                        "type": "toolCall",
                        "id": call.id,
                        "name": call.name,
                        "arguments": call.arguments,
                    }),
                })
                .collect();
            let mut value = json!({
                "role": "assistant",
                "content": content,
                "usage": {
                    "input": assistant.usage.input,
                    "output": assistant.usage.output,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "totalTokens": assistant.usage.total_tokens,
                    "cost": {"input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0, "total": 0.0},
                },
                "stopReason": stop_reason(assistant.stop_reason),
                "timestamp": timestamp_ms,
            });
            if let Some(error) = &assistant.error_message {
                value["errorMessage"] = json!(error);
            }
            value
        }
        Message::ToolResult(result) => {
            let mut value = json!({
                "role": "toolResult",
                "toolCallId": result.tool_call_id,
                "toolName": result.tool_name,
                "content": [{"type": "text", "text": result.content}],
                "isError": result.is_error,
                "timestamp": timestamp_ms,
            });
            if let Some(details) = &result.details {
                value["details"] = details.clone();
            }
            value
        }
        Message::BashExecution(bash) => json!({
            "role": "bashExecution",
            "command": bash.command,
            "output": bash.output,
            "exitCode": bash.exit_code,
            "cancelled": bash.cancelled,
            "truncated": bash.truncated,
            "fullOutputPath": bash.full_output_path,
            "fullOutputError": bash.full_output_error,
            "excludeFromContext": bash.exclude_from_context,
            "timestamp": timestamp_ms,
        }),
    }
}

fn stop_reason(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Stop => "stop",
        StopReason::ToolUse => "toolUse",
        StopReason::Length => "length",
        StopReason::Error => "error",
        StopReason::Aborted => "aborted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_cwd_like_pi() {
        assert_eq!(encode_cwd(Path::new("/tmp/a:b/c")), "tmp-a-b-c");
        assert_eq!(encode_cwd(Path::new("C:\\work\\x")), "C--work-x");
    }

    #[test]
    fn writes_header_and_flushes_entries_immediately() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cwd = root.path().join("repo");
        fs::create_dir_all(&cwd).unwrap();
        let header = json!({
            "type": "session",
            "version": 3,
            "id": "018f-test",
            "timestamp": "2026-12-16T05:38:39.424Z",
            "cwd": cwd.display().to_string(),
        });
        let recorder = start(&cwd, &home, None, &header).unwrap();
        let path = recorder.path().to_path_buf();
        assert_eq!(
            path.parent().unwrap(),
            home.join("sessions")
                .join(format!("--{}--", encode_cwd(&cwd)))
        );
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("2026-12-16T05-38-39-424Z_")
        );
        let entry = Entry {
            id: "abcd1234".into(),
            parent_id: None,
            timestamp: "2026-12-16T05:38:39.424Z".into(),
            timestamp_ms: 1,
            payload: EntryPayload::Message(Message::User(ahx_core::UserMessage {
                content: "hi".into(),
            })),
        };
        recorder.append(&entry);
        let lines: Vec<String> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(lines.len(), 2);
        let header: Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(header["type"], "session");
        assert_eq!(header["version"], 3);
        let message: Value = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(message["type"], "message");
        assert_eq!(message["message"]["role"], "user");
    }
}
