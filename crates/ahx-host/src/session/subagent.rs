//! 子代理的会话记录，放在主会话文件旁边的目录里，格式与普通会话相同。
//!
//! 例如 `2026-…_01a2.jsonl` 派出的写在 `2026-…_01a2.agents/3fa9c1d2.jsonl`。

use super::{
    CANCELLED, DONE, LoadedSession, ROUND_LIMIT, ReplyUsage, STOPPED, SessionLog, TRUNCATED,
    directory::Directory, log::Lines, read_header,
};
use ahx_agent::said_by_user;
use ahx_core::{Entry, EntryPayload, Message};
use ahx_crew::{Ending, Spoken, Stopper};
use anyhow::Context;
use serde_json::Value;
use std::{
    fs::{self, File},
    io::BufReader,
    path::{Path, PathBuf},
    time::Duration,
};

/// 目录名的后缀，列会话时跳过这样的目录。
const SUFFIX: &str = "agents";

/// 从分叉出来的会话往回找时最多找几层。
const MAX_ANCESTORS: usize = 16;

pub(crate) fn is_directory(path: &Path) -> bool {
    path.extension().is_some_and(|suffix| suffix == SUFFIX)
}

fn directory(session: &Path) -> PathBuf {
    session.with_extension(SUFFIX)
}

fn file(session: &Path, id: &str) -> PathBuf {
    directory(session).join(format!("{id}.jsonl"))
}

/// 从记录里看出来的一个子代理最后一次跑得怎么样。
pub(crate) struct Past {
    pub(crate) header: Value,
    /// 结束时记下的结局；没来得及记就是中途断了。
    outcome: Option<String>,
    /// 出错的原因。
    error: Option<String>,
    spoken: Spoken,
    pub(crate) tools: usize,
    pub(crate) tokens: u64,
    pub(crate) took: Duration,
    /// 用户直接对它说过的话。
    pub(crate) told: Vec<String>,
}

impl SessionLog {
    /// 给这个会话派出的子代理开一份新记录。会话本身不写文件时，它也只在内存里。
    pub(crate) fn subagent(&self, id: &str, header: &Value) -> Self {
        Self::new(self.path().map(|session| file(session, id)), header)
    }

    /// 以前派出的一个的记录在哪个文件。从别的会话分叉出来的，它可能还在原来那个会话旁边。
    pub(crate) fn find_subagent(&self, id: &str) -> Option<PathBuf> {
        // 编号是模型写的，不能让它拼出别的路径，例如 `../别的会话`。
        if !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let mut session = self.path()?.to_path_buf();
        for _ in 0..MAX_ANCESTORS {
            let found = file(&session, id);
            if found.is_file() {
                return Some(found);
            }
            let mut lines = Lines::new(BufReader::new(File::open(&session).ok()?));
            let header = read_header(&mut lines).ok()?;
            session = header["parentSession"].as_str()?.into();
        }
        None
    }

    /// 派出的子代理各条回复的用量。读不了的跳过。
    pub(super) fn subagent_replies(&self) -> Vec<ReplyUsage> {
        let files = self
            .path()
            .and_then(|path| fs::read_dir(directory(path)).ok());
        let files = files.into_iter().flatten().flatten();
        let logs = files.filter_map(|file| Self::open(&file.path(), true).ok());
        let directories = logs.filter_map(|log| Directory::read(&log).ok());
        directories
            .flat_map(|directory| directory.replies().cloned().collect::<Vec<_>>())
            .collect()
    }

    /// 只读打开一个子代理的记录。
    pub(crate) fn read_subagent(file: &Path) -> Option<Self> {
        Self::open(file, true).ok()
    }

    /// 打开以前派出的一个，接着往下写。它的记录还在原来的会话旁边时，先抄一份到这个会话旁边：
    /// 原来的会话也可能接着用它，写到一起就乱了。
    pub(crate) fn resume_subagent(&self, id: &str, found: &Path) -> anyhow::Result<LoadedSession> {
        let session = self.path().context("The session is not saved")?;
        let own = file(session, id);
        if found != own {
            let directory = directory(session);
            fs::create_dir_all(&directory)?;
            let copy = tempfile::NamedTempFile::new_in(&directory)?;
            fs::copy(found, copy.path())?;
            copy.persist(&own)?;
        }
        LoadedSession::read(Self::open(&own, false)?)
    }

    /// 这份记录是子代理的：它最后怎么样了。
    pub(crate) fn past(&self) -> anyhow::Result<Past> {
        let mut past = Past {
            header: Directory::read(self)?.header,
            outcome: None,
            error: None,
            spoken: Spoken::default(),
            tools: 0,
            tokens: 0,
            took: Duration::ZERO,
            told: Vec::new(),
        };
        self.each(|entry| past.add(entry))?;
        Ok(past)
    }
}

impl Past {
    /// 又有人对它说话：上一次已经结束的，从头算起。
    fn resume(&mut self) {
        if self.outcome.take().is_some() {
            self.spoken = Spoken::default();
            self.tools = 0;
            self.told.clear();
        }
    }

    /// 写进报告的话。
    pub(crate) fn text(&self) -> String {
        self.spoken.text(self.ending() == Ending::Completed)
    }

    pub(crate) fn ending(&self) -> Ending {
        match self.outcome.as_deref() {
            Some(DONE) => Ending::Completed,
            Some(TRUNCATED) => Ending::Truncated,
            Some(ROUND_LIMIT) => Ending::RoundLimit,
            Some(STOPPED) => Ending::Stopped(Stopper::User),
            Some(CANCELLED) | None => Ending::Stopped(Stopper::Leaving),
            Some(_) => Ending::Failed(self.error.clone().unwrap_or_default()),
        }
    }

    fn add(&mut self, entry: Entry) {
        match entry.payload {
            EntryPayload::Message(Message::User(_) | Message::UserWithImages { .. }) => {
                self.resume();
            }
            EntryPayload::Message(Message::Custom(message)) => {
                if let Some(text) = said_by_user(&message) {
                    self.resume();
                    self.told.push(text.to_owned());
                }
            }
            EntryPayload::Message(Message::Assistant(reply)) => {
                self.tools += reply.tool_calls().count();
                self.tokens = self.tokens.max(reply.usage.total_tokens);
                self.spoken.add(&reply);
                self.error = reply.error_message;
            }
            EntryPayload::TurnStatus {
                outcome,
                duration_ms,
                ..
            } => {
                self.outcome = Some(outcome);
                self.took = Duration::from_millis(duration_ms);
            }
            _ => {}
        }
    }
}
