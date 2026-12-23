//! 会话的目录：有哪些条目、怎么连成分支、各在什么位置，不含正文。

use super::{
    log::{Place, SessionLog},
    parse_entry, read_header, read_usage, session_name,
};
use ahx_core::{
    AssistantMessage, Branch, Entry, EntryPayload, Message, ThinkingLevel, Usage, context_start,
};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, value::RawValue};
use std::{
    collections::{HashMap, HashSet},
    io,
};

/// 一条回复的用量；各条回复用的模型可能不同，费用要分开算。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReplyUsage {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
}

impl From<&AssistantMessage> for ReplyUsage {
    fn from(reply: &AssistantMessage) -> Self {
        Self {
            provider: reply.provider.clone(),
            model: reply.model.clone(),
            usage: reply.usage.clone(),
        }
    }
}

/// 从记录里取出来、准备接着往下的一条分支。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedBranch {
    /// 交给 Agent 的部分。
    pub entries: Branch,
    /// 这条分支最后使用的模型：provider 和模型 ID。
    pub model: Option<(String, String)>,
}

/// 一条分支的末尾用的模型和思考档位；没有记录时为 None。
pub(crate) struct Settings {
    pub(crate) thinking_level: Option<ThinkingLevel>,
    /// provider 和模型 ID。
    pub(crate) model: Option<(String, String)>,
}

pub(super) struct Directory {
    log: SessionLog,
    pub(super) header: Value,
    /// 会话最后的名字。
    pub(super) name: Option<String>,
    items: Vec<Item>,
    /// 编号重复时是后写的那条。
    by_id: HashMap<String, usize>,
}

struct Item {
    id: String,
    parent: Option<String>,
    place: Place,
    kind: Kind,
}

enum Kind {
    User,
    Reply(ReplyUsage),
    ToolResult {
        tool: String,
    },
    Compaction {
        first_kept: String,
    },
    Thinking(ThinkingLevel),
    Model {
        provider: String,
        id: String,
    },
    Other,
    /// 不认识的，例如由更新的版本写入。跳过它，但沿着它还能找到更早的条目。
    Unknown,
}

impl Directory {
    pub(super) fn read(log: &SessionLog) -> anyhow::Result<Self> {
        let mut name = None;
        let mut items = Vec::new();
        let state = log.state();
        let mut lines = state.lines()?;
        let header = read_header(&mut lines)?;
        while let Some((place, line)) = lines.next()? {
            if let Some(item) = message_item(place, line) {
                items.push(item);
                continue;
            }
            let Ok(raw) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if raw["type"] == "session_info" {
                name = session_name(&raw);
            }
            let Some(id) = raw["id"].as_str() else {
                continue;
            };
            items.push(Item {
                id: id.to_owned(),
                parent: raw["parentId"].as_str().map(str::to_owned),
                place,
                kind: parse_entry(&raw).map_or(Kind::Unknown, |entry| Kind::of(entry.payload)),
            });
        }
        let by_id = items.iter().enumerate();
        Ok(Self {
            log: log.clone(),
            header,
            name,
            by_id: by_id
                .map(|(index, item)| (item.id.clone(), index))
                .collect(),
            items,
        })
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = String> {
        self.by_id.keys().cloned()
    }

    /// 最后写入的条目，续接时从这里往下。
    pub(super) fn last(&self) -> Option<&str> {
        let mut known = self.items.iter().rev();
        let last = known.find(|item| !matches!(item.kind, Kind::Unknown));
        last.map(|item| item.id.as_str())
    }

    /// 全部回复的用量，各条分支都算。
    pub(super) fn replies(&self) -> impl Iterator<Item = &ReplyUsage> {
        self.items.iter().filter_map(|item| match &item.kind {
            Kind::Reply(reply) => Some(reply),
            _ => None,
        })
    }

    pub(super) fn entry(&self, id: &str) -> io::Result<Option<Entry>> {
        match self.by_id.get(id) {
            Some(index) => self.load(&self.items[*index]),
            None => Ok(None),
        }
    }

    /// 见 [`SessionLog::branch`]。
    pub(super) fn branch(
        &self,
        leaf: Option<&str>,
        plugin_tools: &[String],
    ) -> anyhow::Result<SavedBranch> {
        let path = self.path(leaf)?;
        let start = context_start(
            &path,
            |item| &item.id,
            |item| match &item.kind {
                Kind::Compaction { first_kept } => Some(first_kept),
                _ => None,
            },
        );
        let (earlier, context) = path.split_at(start);

        let mut parent = earlier.last().map(|item| item.id.clone());
        let mut entries = Vec::with_capacity(context.len());
        for item in context {
            if let Some(mut entry) = self.load(item)? {
                entry.parent_id = parent.replace(entry.id.clone());
                entries.push(entry);
            }
        }
        let mut earlier_results = Vec::new();
        for item in earlier {
            if matches!(&item.kind, Kind::ToolResult { tool } if plugin_tools.contains(tool)) {
                earlier_results.extend(self.load(item)?);
            }
        }

        let Settings {
            thinking_level,
            model,
        } = settings(&path);
        Ok(SavedBranch {
            entries: Branch {
                context: entries,
                earlier_results,
                thinking_level,
            },
            model,
        })
    }

    /// 最后写入的条目那里用的是什么模型、哪个思考档位。
    pub(super) fn current_settings(&self) -> anyhow::Result<Settings> {
        Ok(settings(&self.path(self.last())?))
    }

    /// 把到 `leaf` 为止的一条分支抄进 `target`，重新首尾相接。
    pub(super) fn copy_branch(
        &self,
        leaf: Option<&str>,
        target: &SessionLog,
    ) -> anyhow::Result<()> {
        let mut parent = None;
        for item in self.path(leaf)? {
            if let Some(mut entry) = self.load(item)? {
                entry.parent_id = parent.replace(entry.id.clone());
                ahx_core::EntryLog::append(target, &entry);
            }
        }
        Ok(())
    }

    /// 从头到 `leaf`；None 是还没有任何内容的开头。
    fn path(&self, leaf: Option<&str>) -> anyhow::Result<Vec<&Item>> {
        if let Some(id) = leaf
            && !self.by_id.contains_key(id)
        {
            anyhow::bail!("Entry {id} not found");
        }
        let mut path = Vec::new();
        let mut seen = HashSet::new();
        let mut current = leaf;
        while let Some(id) = current
            && let Some(index) = self.by_id.get(id)
            && seen.insert(id)
        {
            let item = &self.items[*index];
            if !matches!(item.kind, Kind::Unknown) {
                path.push(item);
            }
            current = item.parent.as_deref();
        }
        path.reverse();
        Ok(path)
    }

    fn load(&self, item: &Item) -> io::Result<Option<Entry>> {
        let line = self.log.state().read(item.place)?;
        let raw = serde_json::from_slice::<Value>(&line).ok();
        Ok(raw.as_ref().and_then(parse_entry))
    }
}

fn settings(path: &[&Item]) -> Settings {
    let (mut thinking_level, mut provider, mut model) = (None, None, None);
    for item in path {
        match &item.kind {
            Kind::Thinking(level) => thinking_level = Some(*level),
            Kind::Model { provider: name, id } => {
                provider = Some(name);
                model = Some(id);
            }
            Kind::Reply(reply) => {
                provider = reply.provider.as_ref().or(provider);
                model = reply.model.as_ref().or(model);
            }
            _ => {}
        }
    }
    Settings {
        thinking_level,
        model: provider.cloned().zip(model.cloned()),
    }
}

impl Kind {
    fn of(payload: EntryPayload) -> Self {
        match payload {
            EntryPayload::Message(message) => match message {
                Message::User(_) | Message::UserWithImages { .. } => Self::User,
                Message::Assistant(reply) => Self::Reply((&reply).into()),
                Message::ToolResult(result) | Message::ToolResultWithImages { result, .. } => {
                    Self::ToolResult {
                        tool: result.tool_name,
                    }
                }
                _ => Self::Other,
            },
            EntryPayload::Compaction(compaction) => Self::Compaction {
                first_kept: compaction.first_kept_entry_id,
            },
            EntryPayload::ThinkingLevelChange { level } => Self::Thinking(level),
            EntryPayload::ModelChange { provider, model_id } => Self::Model {
                provider,
                id: model_id,
            },
            _ => Self::Other,
        }
    }
}

/// 把 header 之后的每一行原样抄进 `target`，不认识的也抄。
pub(super) fn copy_all(source: &SessionLog, target: &SessionLog) -> anyhow::Result<()> {
    let state = source.state();
    let mut lines = state.lines()?;
    read_header(&mut lines)?;
    while let Some((place, line)) = lines.next()? {
        let speaks = match message_item(place, line) {
            Some(item) => matches!(item.kind, Kind::User | Kind::Reply(_)),
            None if serde_json::from_slice::<IgnoredAny>(line).is_ok() => false,
            None => continue,
        };
        let mut line = line.trim_ascii_end().to_vec();
        line.push(b'\n');
        target.append_line(line, speaks);
    }
    Ok(())
}

/// 一行里不看正文就能知道的部分。
///
/// 文件大半是工具输出和 thinking。这里只跳过它们，不解析，几百 MB 的文件也只要零点几秒。
#[derive(Deserialize)]
pub(super) struct Head<'a> {
    #[serde(borrow, rename = "type")]
    pub(super) kind: Option<&'a RawValue>,
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    #[serde(borrow, rename = "parentId")]
    parent: Option<&'a RawValue>,
    #[serde(borrow)]
    timestamp: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(super) message: Option<MessageHead<'a>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MessageHead<'a> {
    #[serde(borrow)]
    pub(super) role: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(super) content: Option<&'a RawValue>,
    #[serde(borrow)]
    pub(super) timestamp: Option<&'a RawValue>,
    #[serde(borrow)]
    provider: Option<&'a RawValue>,
    #[serde(borrow)]
    model: Option<&'a RawValue>,
    #[serde(borrow)]
    usage: Option<&'a RawValue>,
    #[serde(borrow)]
    tool_call_id: Option<&'a RawValue>,
    #[serde(borrow)]
    tool_name: Option<&'a RawValue>,
}

/// 字段的值；没有，或者类型不对时为 None。
pub(super) fn field<T: serde::de::DeserializeOwned>(raw: Option<&RawValue>) -> Option<T> {
    serde_json::from_str(raw?.get()).ok()
}

/// 常见的消息直接认出来；认不出的返回 None，由调用方完整解析。
fn message_item(place: Place, line: &[u8]) -> Option<Item> {
    let head: Head = serde_json::from_slice(line).ok()?;
    let text = field::<String>;
    if text(head.kind)? != "message" {
        return None;
    }
    text(head.timestamp)?;
    let message = head.message?;
    let kind = match text(message.role)?.as_str() {
        "user" => Kind::User,
        "assistant" => Kind::Reply(ReplyUsage {
            provider: text(message.provider),
            model: text(message.model),
            usage: read_usage(&field(message.usage).unwrap_or_default()),
        }),
        "toolResult" => {
            text(message.tool_call_id)?;
            Kind::ToolResult {
                tool: text(message.tool_name)?,
            }
        }
        _ => return None,
    };
    Some(Item {
        id: text(head.id)?,
        parent: text(head.parent),
        place,
        kind,
    })
}
