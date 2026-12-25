//! 插件和界面之间的接口，两边都不用认识对方，由宿主接上。
//!
//! 给用户看的有两种：一次工具调用在对话流里显示什么（[`ToolView`]），以及一直显示、随时会变的
//! 状态栏标签和面板（[`LiveView`]）。插件给出文字，说明每段文字的作用；折行、对齐和颜色由界面决定。
//!
//! 要问用户的见 [`question`]。

pub mod question;

use serde_json::Value;
use std::{sync::Arc, time::Duration};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// 读出插件现在要显示的内容。界面每次刷新都同步调用，只应读写内存。
pub type LiveView = Arc<dyn Fn() -> PluginView + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginView {
    /// 状态栏里的短标签，例如 "后台 2"。
    pub status: Option<String>,
    /// 输入框上方的面板，每项一行。
    pub panel: Vec<Part>,
}

/// 返回 None 时，这次调用不在对话流里显示。没有提供的工具，界面按通用写法列出名字、参数和输出。
///
/// 晚到的结果也用它画：插件写进会话的消息，来源标识和工具名相同时，当作一次没有参数、已经结束的调用。
pub type ToolView = fn(&Call<'_>) -> Option<Record>;

/// 一次调用在对话流里的记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub stage: Stage,
    /// 第一行是标题，它的第一段是名字，例如 "Ask"，其余接在名字后面；后面几行接在标题下面。
    pub rows: Vec<Row>,
    /// 做得怎么样，写在标题后面，例如 "12 tools"。标题太长时给它留出位置。
    pub result: Option<Part>,
    /// 用了多久；没有给时，界面写这次调用本身的用时。
    pub took: Option<Duration>,
}

impl Record {
    pub fn new(stage: Stage, rows: Vec<Row>) -> Self {
        Self {
            stage,
            rows,
            result: None,
            took: None,
        }
    }
}

/// 这条记录在一轮对话里算什么。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// 普通的一步，做完后和前后的步骤并成一行。
    Step,
    /// 同上，而且和 `bash` 一样算执行了一条命令，名字后面写的是哪一条。
    Command,
    /// 普通的一步，并成一行时由插件说做了什么：只有一次时是 `verb` 加标题里名字后面的字，例如
    /// `fetched docs.rs/serde`；几次时是个数加 `unit`，例如 `fetched 3 pages`。
    Named {
        verb: &'static str,
        unit: &'static str,
    },
    /// 单独的一件事，做完了也一直显示，例如派出去的子代理。
    Lasting,
    /// 停下来等用户，不算正在执行。提问和答复都一直显示。
    Waiting,
    /// 用户的答复。
    Answered,
    /// 旁人对前面这些事说的话，例如目标达成了没有。和回答一样单独成段，一直显示，左边画自己的记号；
    /// 名字和结果用插件给的颜色，不随折叠变暗。
    Remark {
        /// 占一列。
        mark: &'static str,
        role: Role,
    },
}

/// 一次工具调用，执行中或者已经结束。
#[derive(Clone, Copy, Debug)]
pub struct Call<'a> {
    /// 模型原样写的参数，形状可能不对。
    pub arguments: &'a Value,
    /// 结果，执行中时是到目前为止的输出。
    pub output: Option<Output<'a>>,
    pub failed: bool,
    /// 用户展开了详情；没展开时应当只有标题，除非内容是要一直看得到的。
    pub expanded: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Output<'a> {
    pub text: &'a str,
    pub details: &'a Value,
}

/// 一行文字，折行后可能占几行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub lead: Lead,
    pub text: Vec<Part>,
    /// 放不下时折行，否则截断。
    pub wraps: bool,
    /// 点这一行的字，进到哪里去看。
    pub inside: Option<Inside>,
}

/// 从对话流里点进去看的，里面是编号。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inside {
    /// 一个子代理，看它的过程。
    Subagent(String),
    /// 一条后台的命令，看它的全部输出。
    Command(String),
}

impl Row {
    /// 放不下时折行。
    pub fn wrapped(lead: Lead, text: impl Into<Vec<Part>>) -> Self {
        Self {
            lead,
            text: text.into(),
            wraps: true,
            inside: None,
        }
    }

    /// 只占一行，放不下时截断。
    pub fn clipped(lead: Lead, text: impl Into<Vec<Part>>) -> Self {
        Self {
            lead,
            text: text.into(),
            wraps: false,
            inside: None,
        }
    }
}

/// 正文前面的部分；折行后的各行与正文对齐。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lead {
    None,
    /// 记号，例如 "✓ "。
    Mark(Part),
    /// 标签，同一次调用里的各个标签补到一样宽。
    Label(Part),
    /// 没有自己的开头，与上一行的正文对齐。
    Under,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub role: Role,
    pub text: String,
}

impl Part {
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            text: text.into(),
        }
    }
}

/// 一段文字的作用，界面据此上色；名字同 Pi 主题里的颜色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// 正文。
    Plain,
    /// 名字。
    Title,
    Accent,
    Muted,
    /// 比 Muted 更淡。
    Dim,
    /// 工具的输出。
    Output,
    Success,
    Warning,
    Error,
}
