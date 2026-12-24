//! 会话的目录：有哪些条目、怎么连成分支、各在什么位置，不含正文。

use super::{
    each_asked,
    log::{Place, SessionLog},
    parse_entry, read_header, read_usage, rename,
};
use ahx_core::{Branch, Entry, EntryPayload, Message, ReplyUsage, ThinkingLevel, context_start};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, value::RawValue};
use std::{
    collections::{HashMap, HashSet},
    fmt, io,
};

/// 会话里记着的模型。provider 和 ID 总有；后两项用来分清同一个 ID 的几种配法。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SavedModel {
    pub provider: String,
    pub id: String,
    /// 在设置里的名字；和 ID 相同时，以及早先的会话里没有。
    pub alias: Option<String>,
    /// 最后一条回复走的协议；换成它之后还没有回复时没有。
    pub api: Option<String>,
}

impl fmt::Display for SavedModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider, self.id)
    }
}

/// 从记录里取出来、准备接着往下的一条分支。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedBranch {
    /// 交给 Agent 的部分。
    pub entries: Branch,
    /// 这条分支最后使用的模型。
    pub model: Option<SavedModel>,
}

/// 一条分支的末尾用的模型和思考档位；没有记录时为 None。
pub(crate) struct Settings {
    pub(crate) thinking_level: Option<ThinkingLevel>,
    pub(crate) model: Option<SavedModel>,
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
        /// 见 [`ahx_core::ToolResultMessage::asked`]。
        asked: Vec<ReplyUsage>,
    },
    /// 插件的消息。
    Plugin {
        source: String,
        /// 见 [`crate::asked`]。
        asked: Vec<ReplyUsage>,
    },
    Compaction {
        first_kept: String,
        /// 见 [`ahx_core::CompactionEntry::asked`]。
        asked: Vec<ReplyUsage>,
    },
    /// 不留在上下文里的，例如压缩失败、起会话名，为它们另发过的请求。
    Aside {
        asked: Vec<ReplyUsage>,
    },
    Thinking(ThinkingLevel),
    Model {
        provider: String,
        id: String,
        alias: Option<String>,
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
                rename(&mut name, &raw);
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

    /// 全部回复的用量，各条分支都算，压缩、起名、工具和插件另发的请求也算。
    pub(super) fn replies(&self) -> impl Iterator<Item = &ReplyUsage> {
        self.items.iter().flat_map(|item| match &item.kind {
            Kind::Reply(reply) => std::slice::from_ref(reply),
            Kind::ToolResult { asked, .. }
            | Kind::Plugin { asked, .. }
            | Kind::Compaction { asked, .. }
            | Kind::Aside { asked } => asked,
            _ => &[],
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
        plugin_marks: &[String],
    ) -> anyhow::Result<SavedBranch> {
        let path = self.path(leaf)?;
        let start = context_start(
            &path,
            |item| &item.id,
            |item| match &item.kind {
                Kind::Compaction { first_kept, .. } => Some(first_kept),
                _ => None,
            },
        );
        let (marked, context) = path.split_at(start);

        let mut parent = marked.last().map(|item| item.id.clone());
        let mut entries = Vec::with_capacity(context.len());
        for item in context {
            if let Some(mut entry) = self.load(item)? {
                entry.parent_id = parent.replace(entry.id.clone());
                entries.push(entry);
            }
        }
        let mut earlier = Vec::new();
        for item in marked {
            if let Kind::ToolResult { tool: mark, .. } | Kind::Plugin { source: mark, .. } =
                &item.kind
                && plugin_marks.contains(mark)
            {
                earlier.extend(self.load(item)?);
            }
        }

        let Settings {
            thinking_level,
            model,
        } = self.settings(&path)?;
        Ok(SavedBranch {
            entries: Branch {
                context: entries,
                earlier,
                thinking_level,
            },
            model,
        })
    }

    /// 最后写入的条目那里用的是什么模型、哪个思考档位。
    pub(super) fn current_settings(&self) -> anyhow::Result<Settings> {
        Ok(self.settings(&self.path(self.last())?)?)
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

    /// 走到 `path` 末尾时用的是什么模型、哪个思考档位。
    fn settings(&self, path: &[&Item]) -> io::Result<Settings> {
        let mut thinking_level = None;
        let (mut provider, mut id, mut alias, mut last_reply) = (None, None, None, None);
        for item in path {
            match &item.kind {
                Kind::Thinking(level) => thinking_level = Some(*level),
                Kind::Model {
                    provider: name,
                    id: model,
                    alias: named,
                } => {
                    (provider, id) = (Some(name), Some(model));
                    alias = named.as_ref();
                    last_reply = None;
                }
                Kind::Reply(reply) => {
                    let used = (reply.provider.as_ref(), reply.model.as_ref());
                    let used = (used.0.or(provider), used.1.or(id));
                    // 换了模型却没有记切换，例如续接时用 --model 指定了别的。
                    if used != (provider, id) {
                        alias = None;
                    }
                    (provider, id) = used;
                    last_reply = Some(item);
                }
                _ => {}
            }
        }
        let Some((provider, id)) = provider.zip(id) else {
            return Ok(Settings {
                thinking_level,
                model: None,
            });
        };

        // 协议不在目录里，只有这一处要用，从记录里读。
        let reply = last_reply.map(|item| self.load(item)).transpose()?;
        let api = reply.flatten().and_then(|entry| match entry.payload {
            EntryPayload::Message(Message::Assistant(reply)) => reply.api,
            _ => None,
        });
        Ok(Settings {
            thinking_level,
            model: Some(SavedModel {
                provider: provider.clone(),
                id: id.clone(),
                alias: alias.cloned(),
                api,
            }),
        })
    }

    fn load(&self, item: &Item) -> io::Result<Option<Entry>> {
        let line = self.log.state().read(item.place)?;
        let raw = serde_json::from_slice::<Value>(&line).ok();
        Ok(raw.as_ref().and_then(parse_entry))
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
                        asked: result.asked,
                    }
                }
                Message::Custom(message) => Self::Plugin {
                    asked: crate::asked(&message),
                    source: message.custom_type,
                },
                _ => Self::Other,
            },
            EntryPayload::Compaction(compaction) => Self::Compaction {
                first_kept: compaction.first_kept_entry_id,
                asked: compaction.asked,
            },
            EntryPayload::CompactionFailure { asked, .. }
            | EntryPayload::SessionInfo { asked, .. } => Self::Aside { asked },
            EntryPayload::ThinkingLevelChange { level } => Self::Thinking(level),
            EntryPayload::ModelChange {
                provider,
                model_id,
                alias,
            } => Self::Model {
                provider,
                id: model_id,
                alias,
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
    #[serde(borrow)]
    asked: Option<&'a RawValue>,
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
                asked: each_asked(&field(message.asked).unwrap_or_default()),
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
