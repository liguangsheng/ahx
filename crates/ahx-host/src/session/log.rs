//! 一个会话的全部条目：写进会话文件，要看旧内容时再读回来，不留在内存里。

use super::{
    directory::{Directory, SavedBranch, Settings},
    entry_value, parse_entry,
};
use ahx_core::{Entry, EntryLog, EntryPayload, Message};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

/// 第一行是会话的 header，之后每条一行。克隆出来的各份是同一个会话。
#[derive(Clone)]
pub struct SessionLog(Arc<Shared>);

struct Shared {
    /// 写到哪个文件；不写文件的会话没有。
    path: Option<PathBuf>,
    state: Mutex<State>,
}

pub(super) struct State {
    stage: Stage,
    /// 读和写用同一个句柄，运行时文件被删掉也不丢内容。
    file: Option<File>,
    /// 文件最后一行没写完，例如上次写到一半断电；接着写之前要先换行。
    cut_short: bool,
    /// 接在文件后面、没有写进去的行。
    rest: Vec<u8>,
    ids: HashSet<String>,
    /// 打开之后最后写入的条目。
    last: Option<String>,
}

enum Stage {
    /// 还没有对话：先攒着，不建文件。
    Waiting,
    Writing,
    /// 不写文件，或者写失败了。文件里属于这个会话的是前 `size` 字节。
    InMemory {
        size: u64,
    },
}

/// 一行在会话里的位置。文件里的在前，没写进去的接在后面。
#[derive(Clone, Copy, Debug)]
pub(super) struct Place {
    at: u64,
    len: usize,
}

impl SessionLog {
    /// 新会话。对话开始时才建 `path` 这个文件；没有 `path` 时一直只在内存里。
    pub(super) fn new(path: Option<PathBuf>, header: &Value) -> Self {
        let stage = match path {
            Some(_) => Stage::Waiting,
            None => Stage::InMemory { size: 0 },
        };
        let log = Self(Arc::new(Shared {
            path,
            state: Mutex::new(State {
                stage,
                file: None,
                cut_short: false,
                rest: Vec::new(),
                ids: HashSet::new(),
                last: None,
            }),
        }));
        log.append_line(line(header), false);
        log
    }

    /// 已有的会话文件。`read_only` 时不往里写，新条目留在内存里。
    pub(super) fn open(path: &Path, read_only: bool) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .append(!read_only)
            .open(path)?;
        let size = file.metadata()?.len();
        let mut last = *b"\n";
        if size > 0 {
            file.seek(SeekFrom::Start(size - 1))?;
            file.read_exact(&mut last)?;
        }
        Ok(Self(Arc::new(Shared {
            path: (!read_only).then(|| path.to_path_buf()),
            state: Mutex::new(State {
                stage: if read_only {
                    Stage::InMemory { size }
                } else {
                    Stage::Writing
                },
                file: Some(file),
                cut_short: last != *b"\n",
                rest: Vec::new(),
                ids: HashSet::new(),
                last: None,
            }),
        })))
    }

    /// 会话写到哪个文件。还没有对话时文件不存在。
    pub fn path(&self) -> Option<&Path> {
        self.0.path.as_deref()
    }

    /// 到 `leaf` 为止的一条分支里 Agent 要用的部分；`leaf` 为 None 是还没有内容的开头。
    /// `plugin_marks` 是插件的工具和消息的来源标识，这些条目不论多早都取出来，插件靠它们恢复状态。
    pub fn branch(
        &self,
        leaf: Option<&str>,
        plugin_marks: &[String],
    ) -> anyhow::Result<SavedBranch> {
        Directory::read(self)?.branch(leaf, plugin_marks)
    }

    /// 最后写入的条目那里用的模型和思考档位。
    pub(crate) fn settings(&self) -> anyhow::Result<Settings> {
        Directory::read(self)?.current_settings()
    }

    /// 按写入先后逐条读出，各条分支都有。读的时候不能再用这份记录。
    pub fn each(&self, mut visit: impl FnMut(Entry)) -> io::Result<()> {
        // 不认识的条目 → 它最近的已知祖先。跳过它们，但父子链不能断。
        let mut skipped: HashMap<String, Option<String>> = HashMap::new();
        let state = self.state();
        let mut lines = state.lines()?;
        while let Some((_, line)) = lines.next()? {
            let Ok(raw) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            let known_ancestor = |parent: Option<String>| {
                let id = parent.as_ref()?;
                skipped.get(id).cloned().unwrap_or(parent)
            };
            if let Some(mut entry) = parse_entry(&raw) {
                entry.parent_id = known_ancestor(entry.parent_id);
                visit(entry);
            } else if let Some(id) = raw["id"].as_str() {
                let parent = known_ancestor(raw["parentId"].as_str().map(str::to_owned));
                skipped.insert(id.to_owned(), parent);
            }
        }
        Ok(())
    }

    /// 编号是 `id` 的条目。
    pub fn entry(&self, id: &str) -> anyhow::Result<Option<Entry>> {
        Ok(Directory::read(self)?.entry(id)?)
    }

    /// 打开之后最后写入的条目的编号；还没有写过时为 None。
    pub(crate) fn last(&self) -> Option<String> {
        self.state().last.clone()
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().expect("session log poisoned")
    }

    pub(super) fn add_ids(&self, ids: impl IntoIterator<Item = String>) {
        self.state().ids.extend(ids);
    }

    /// `line` 以换行结尾。`speaks`：是用户或模型说的话，会话从这里开始写文件。
    pub(super) fn append_line(&self, line: Vec<u8>, speaks: bool) {
        let mut state = self.state();
        let result = match state.stage {
            Stage::Writing => state.write(&line),
            Stage::InMemory { .. } => {
                state.keep(&line);
                Ok(())
            }
            Stage::Waiting => {
                state.keep(&line);
                match self.path() {
                    Some(path) if speaks => state.create(path),
                    _ => Ok(()),
                }
            }
        };
        if let Err(error) = result {
            let path = self.path().unwrap_or(Path::new("")).display();
            eprintln!("Warning: 会话写入失败（{path}），后续条目不再写入：{error}");
        }
    }
}

impl EntryLog for SessionLog {
    fn append(&self, entry: &Entry) {
        let speaks = match &entry.payload {
            EntryPayload::Message(message) => match message {
                Message::User(_) | Message::UserWithImages { .. } | Message::Assistant(_) => true,
                Message::Custom(message) => crate::said_by_user(message).is_some(),
                _ => false,
            },
            _ => false,
        };
        self.state().ids.insert(entry.id.clone());
        self.append_line(line(&entry_value(entry)), speaks);
        self.state().last = Some(entry.id.clone());
    }

    fn contains(&self, id: &str) -> bool {
        self.state().ids.contains(id)
    }
}

impl State {
    /// 从头逐行读，每次只有一行在内存里。
    pub(super) fn lines(&self) -> io::Result<Lines<'_>> {
        let rest = self.rest.as_slice();
        let Some(mut file) = self.file.as_ref() else {
            return Ok(Lines::new(rest));
        };
        file.rewind()?;
        let file = BufReader::with_capacity(1 << 16, file.take(self.size()?));
        Ok(Lines::new(file.chain(rest)))
    }

    pub(super) fn read(&self, place: Place) -> io::Result<Vec<u8>> {
        let size = self.size()?;
        let mut line = vec![0; place.len];
        match self.file.as_ref() {
            Some(mut file) if place.at < size => {
                file.seek(SeekFrom::Start(place.at))?;
                file.read_exact(&mut line)?;
            }
            _ => {
                let mut rest = io::Cursor::new(&self.rest);
                rest.set_position(place.at - size);
                rest.read_exact(&mut line)?;
            }
        }
        Ok(line)
    }

    /// 文件里有多少字节属于这个会话。
    fn size(&self) -> io::Result<u64> {
        match (&self.stage, &self.file) {
            (Stage::InMemory { size }, _) => Ok(*size),
            (_, Some(file)) => Ok(file.metadata()?.len()),
            (_, None) => Ok(0),
        }
    }

    fn keep(&mut self, line: &[u8]) {
        if std::mem::take(&mut self.cut_short) {
            self.rest.push(b'\n');
        }
        self.rest.extend_from_slice(line);
    }

    fn write(&mut self, line: &[u8]) -> io::Result<()> {
        let mut file = self.file.as_ref().expect("写文件时已经打开");
        // 换行和这一行一次写完，中途断电不会让两条粘在一起。
        let result = if self.cut_short {
            file.write_all(&[b"\n", line].concat())
        } else {
            file.write_all(line)
        };
        if result.is_err() {
            let size = file.metadata().map_or(0, |metadata| metadata.len());
            self.stage = Stage::InMemory { size };
            self.cut_short = true;
            self.keep(line);
        } else {
            self.cut_short = false;
        }
        result
    }

    /// 建文件，把攒着的都写进去。
    fn create(&mut self, path: &Path) -> io::Result<()> {
        let result = (|| {
            if let Some(directory) = path.parent() {
                fs::create_dir_all(directory)?;
            }
            let mut file = OpenOptions::new()
                .read(true)
                .append(true)
                .create_new(true)
                .open(path)?;
            file.write_all(&self.rest)?;
            Ok(file)
        })();
        match result {
            Ok(file) => {
                self.file = Some(file);
                self.rest = Vec::new();
                self.stage = Stage::Writing;
                Ok(())
            }
            Err(error) => {
                self.stage = Stage::InMemory { size: 0 };
                Err(error)
            }
        }
    }
}

pub(super) struct Lines<'a> {
    reader: Box<dyn BufRead + 'a>,
    line: Vec<u8>,
    at: u64,
}

impl<'a> Lines<'a> {
    pub(super) fn new(reader: impl BufRead + 'a) -> Self {
        Self {
            reader: Box::new(reader),
            line: Vec::new(),
            at: 0,
        }
    }

    pub(super) fn next(&mut self) -> io::Result<Option<(Place, &[u8])>> {
        self.line.clear();
        let len = self.reader.read_until(b'\n', &mut self.line)?;
        let place = Place { at: self.at, len };
        self.at += len as u64;
        Ok((len > 0).then_some((place, &self.line)))
    }
}

fn line(value: &Value) -> Vec<u8> {
    let mut line = serde_json::to_vec(value).expect("JSON 值总能写出来");
    line.push(b'\n');
    line
}

#[cfg(test)]
mod tests;
