//! 会话名。新会话照用户说的话自动起一个，`/rename` 照最近几轮重新起。
//!
//! 没有工具，模型不知道有名字这回事。说过什么从钩子里听；起名时另发一个很小的请求，不进对话。
//! 起好的名字经 [`AgentQueue::name`] 由 Agent 写进会话：从外面直接写文件的话，它的下一条接不上。

mod ask;
mod turns;

use ahx_core::{
    AgentQueue, CustomMessage, Entry, EntryPayload, History, Message, Model, Naming, Plugin,
    PluginManifest, SessionId, Tool,
};
use ask::Material;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::task::JoinHandle;
use turns::Turns;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// 自动起名只在前几句话里试。还看不出要做什么的，例如“继续”，等下一句。
const TRIES: usize = 3;

/// 怎么起。
#[derive(Clone, Debug)]
pub struct Rules {
    /// 新会话自动起名。
    pub auto: bool,
    /// 用什么语言起，原样写给模型看，例如 `English`、`中文`。
    pub language: String,
    /// 最多多少个字符，汉字、字母和空格都各算一个。
    pub max_length: usize,
}

/// 会话正在用的模型，照会话里的记录。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Using {
    pub provider: String,
    pub id: String,
    /// 在设置里的名字，和 ID 不同才有。
    pub alias: Option<String>,
    /// 最近一条回复走的协议；换成它之后还没有回复时没有。
    pub api: Option<String>,
}

/// 起名要用到、又不归它管的事，由宿主告诉它。
pub trait Surroundings: Send + Sync {
    /// 连上会话正在用的模型；连不上时说明原因。
    fn connect(&self, using: Option<&Using>) -> Result<Box<dyn Model>, String>;

    /// 插件消息其实是用户说的，例如用 `/goal` 设下的目标：返回原话。
    fn said_by_user<'a>(&self, message: &'a CustomMessage) -> Option<&'a str>;
}

/// 起名有了结果，界面取走后显示。
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// 新会话自动起的；没有起成时不说。
    Named(String),
    /// `/rename` 起的；没有起成时是原因。
    Renamed(Result<String, String>),
}

/// 会话名。克隆出来的几份是同一个：一份登记成插件，一份给界面。
#[derive(Clone)]
pub struct Rename(Arc<Shared>);

struct Shared {
    rules: Rules,
    around: Arc<dyn Surroundings>,
    /// 主会话的队列。
    queue: OnceLock<AgentQueue>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    session: SessionId,
    turns: Turns,
    using: Option<Using>,
    /// 是新会话，而且还没有名字。续接的不起：从半路的一句话看不出整个会话在做什么。
    open: bool,
    /// 自动起过几次。
    tries: usize,
    asking: bool,
    task: Option<JoinHandle<()>>,
    news: Option<News>,
}

// 宿主接线
impl Rename {
    pub fn new(rules: Rules, around: Arc<dyn Surroundings>) -> Self {
        Self(Arc::new(Shared {
            rules,
            around,
            queue: OnceLock::new(),
            state: Mutex::default(),
        }))
    }

    /// 主会话从哪里收名字。只在启动时接一次。
    pub fn report_to(&self, queue: AgentQueue) {
        let _ = self.0.queue.set(queue);
    }
}

// 界面上的操作
impl Rename {
    /// 照最近几轮重新起，好了从 [`news`](Self::news) 取。还没有说过话时返回 false。
    pub async fn again(&self) -> bool {
        self.leave().await;
        let mut state = self.0.state();
        if state.turns.is_empty() {
            return false;
        }
        let material = Material::Exchanges(state.turns.exchanges());
        let using = state.using.clone();
        let rename = self.clone();
        state.asking = true;
        state.task = Some(tokio::spawn(async move {
            let named = rename.ask(&material, using).await;
            rename.0.state().settle(News::Renamed(named));
        }));
        true
    }

    /// 取走最近一次的结果。这时名字可能还没有记进会话。
    pub fn news(&self) -> Option<News> {
        self.0.state().news.take()
    }

    /// 要换会话、要退出，或者用户自己起了名字：正在起的停下，花掉的交出去。
    pub async fn leave(&self) {
        let task = self.0.state().task.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        // 等它停下再清，不然刚起好的名字会算到下一个会话头上。
        let mut state = self.0.state();
        state.asking = false;
        state.news = None;
    }
}

impl Rename {
    /// 新会话的。没有起出来，而这时用户又说了话的，连同新说的再问。
    async fn name_new(self) {
        let mut heard = 0;
        loop {
            // 单独一句：锁不能留到问的时候。
            let next = self.0.state().next(&mut heard);
            let Some((said, using)) = next else { return };
            if let Ok(name) = self.ask(&Material::Said(said), using).await {
                self.0.state().settle(News::Named(name));
                return;
            }
        }
    }

    async fn ask(&self, material: &Material, using: Option<Using>) -> Result<String, String> {
        let model = self.0.around.connect(using.as_ref())?;
        let mut posted = Posted {
            queue: self.0.queue.get(),
            naming: Naming::default(),
        };
        ask::find(&*model, material, &self.0.rules, &mut posted.naming).await
    }
}

/// 问的结果，丢掉时交给 Agent：中途停下的也计费。
struct Posted<'a> {
    queue: Option<&'a AgentQueue>,
    naming: Naming,
}

impl Drop for Posted<'_> {
    fn drop(&mut self) {
        if let Some(queue) = self.queue
            && self.naming != Naming::default()
        {
            queue.name(std::mem::take(&mut self.naming));
        }
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("rename poisoned")
    }
}

impl State {
    /// 会话里的一条。返回用户是不是又说了话。
    fn note(&mut self, entry: &Entry, around: &dyn Surroundings) -> bool {
        let said = match &entry.payload {
            EntryPayload::Message(Message::User(said)) => Some(said.content.as_str()),
            EntryPayload::Message(Message::UserWithImages { content, .. }) => {
                Some(content.as_str())
            }
            EntryPayload::Message(Message::Custom(message)) => around.said_by_user(message),
            EntryPayload::Message(Message::Assistant(reply)) => {
                if let (Some(provider), Some(id)) = (&reply.provider, &reply.model) {
                    let known = self.using.take();
                    // 换了模型却没有记切换，例如续接时用 --model 指定了别的，原来的名字就不算了。
                    let same = known.filter(|using| (&using.provider, &using.id) == (provider, id));
                    self.using = Some(Using {
                        provider: provider.clone(),
                        id: id.clone(),
                        alias: same.and_then(|using| using.alias),
                        api: reply.api.clone(),
                    });
                }
                None
            }
            EntryPayload::ModelChange {
                provider,
                model_id,
                alias,
            } => {
                self.using = Some(Using {
                    provider: provider.clone(),
                    id: model_id.clone(),
                    alias: alias.clone(),
                    api: None,
                });
                None
            }
            EntryPayload::SessionInfo { name: Some(_), .. } => {
                self.open = false;
                None
            }
            _ => None,
        };
        self.turns.note(entry, said)
    }

    /// 接下来照什么起名；`heard` 是已经照着问过的几句。没有新的话，或者问够了时为 None。
    fn next(&mut self, heard: &mut usize) -> Option<(String, Option<Using>)> {
        self.asking = self.due() && self.turns.heard() > *heard;
        if !self.asking {
            return None;
        }
        self.tries += 1;
        *heard = self.turns.heard();
        Some((self.turns.said(), self.using.clone()))
    }

    fn due(&self) -> bool {
        self.open && self.tries < TRIES
    }

    fn settle(&mut self, news: News) {
        self.asking = false;
        self.open &= matches!(news, News::Renamed(Err(_)));
        self.news = Some(news);
    }
}

impl Plugin for Rename {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "rename".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Names sessions so they can be found later".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }

    /// 同一个会话里换分支不重新开始：已经有的名字还在。
    fn load_branch(&self, history: History<'_>) {
        let mut state = self.0.state();
        let moved = state.session != history.session;
        if moved {
            state.session = history.session;
            state.open = self.0.rules.auto;
            state.tries = 0;
        }
        state.turns = Turns::default();
        state.using = None;
        for entry in history.context {
            state.note(entry, &*self.0.around);
        }
        if moved {
            state.open &= state.turns.is_empty();
        }
    }

    fn on_entry(&self, entry: &Entry) {
        let mut state = self.0.state();
        let spoke = state.note(entry, &*self.0.around);
        if spoke && state.due() && !state.asking {
            state.asking = true;
            state.task = Some(tokio::spawn(self.clone().name_new()));
        }
    }
}
