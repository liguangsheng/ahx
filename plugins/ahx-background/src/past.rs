//! 会话里记着的命令。ahx 重新打开之后，登记处不认识以前跑过的，只能照这些记录来。

use ahx_tools::jobs::{Ending, Job, Report, Stopper};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

/// `details.state`：界面据此决定怎么写，续接时据此知道哪些还没有结果。
pub(crate) mod state {
    /// 已经启动，结果以后作为通知送达。
    pub(crate) const BACKGROUND: &str = "background";
    pub(crate) const EXITED: &str = "exited";
    pub(crate) const TIMED_OUT: &str = "timed_out";
    pub(crate) const STOPPED: &str = "stopped";
    pub(crate) const FAILED: &str = "failed";
    /// 不知道怎么结束的。
    pub(crate) const LOST: &str = "lost";
}

/// 启动或者结束时记下的一条命令。早先的版本记得少，没有记的为 None。
#[derive(Clone, Debug, PartialEq)]
pub struct Past {
    pub id: String,
    /// 三五个词的名字，给用户看。
    pub label: String,
    pub command: Option<String>,
    /// 几点启动、几点结束的，1970 年以来的毫秒数。
    pub started_ms: Option<u64>,
    pub ended_ms: Option<u64>,
    /// 跑这么多秒还没结束就停下。
    pub timeout: Option<f64>,
    /// 输出写在哪个文件；没能写时是原因。
    pub file: Result<PathBuf, String>,
    /// 一共输出了多少字节。
    pub size: Option<usize>,
    pub took: Option<Duration>,
    /// 怎么结束的；启动时记下的还不知道。跟着 ahx 停下、没有等到结果的，是 [`Stopper::Leaving`]，
    /// 也没有用时。
    pub ending: Option<Ending>,
}

impl Past {
    /// `details` 里写的是哪条命令；写的是别的东西时返回 None。
    pub fn read(details: &Value) -> Option<Self> {
        let text = |key: &str| details[key].as_str().map(str::to_owned);
        let number = |key: &str| details[key].as_u64();
        let id = text("job")?;
        let took = number("tookMs").map(Duration::from_millis);
        let timeout = details["timeout"].as_f64();
        let code = || details["code"].as_i64()?.try_into().ok();
        let ending = match details["state"].as_str().unwrap_or_default() {
            state::EXITED => Some(Ending::Exited(code()?)),
            state::TIMED_OUT => {
                let limit = timeout.or(took.map(|took| took.as_secs_f64()));
                Some(Ending::TimedOut(limit.unwrap_or_default()))
            }
            state::STOPPED | state::LOST => Some(Ending::Stopped(Stopper::Leaving)),
            state::FAILED => Some(text("error").map_or(Ending::Flooded, Ending::Failed)),
            _ => None,
        };
        let unsaved = || text("fileError").unwrap_or_else(|| "it was not saved".into());
        Some(Self {
            id,
            label: text("label").unwrap_or_default(),
            command: text("command"),
            started_ms: number("startedMs"),
            ended_ms: number("endedMs"),
            timeout,
            file: text("file").map(PathBuf::from).ok_or_else(unsaved),
            size: number("size").and_then(|size| size.try_into().ok()),
            took,
            ending,
        })
    }

    /// 写成 `details`。没有的几样不写。
    pub(crate) fn details(&self) -> Value {
        let (state, code, error) = match &self.ending {
            None => (state::BACKGROUND, None, None),
            Some(Ending::Exited(code)) => (state::EXITED, Some(code), None),
            Some(Ending::TimedOut(_)) => (state::TIMED_OUT, None, None),
            Some(Ending::Stopped(_)) if self.took.is_none() => (state::LOST, None, None),
            Some(Ending::Stopped(_)) => (state::STOPPED, None, None),
            Some(Ending::Flooded) => (state::FAILED, None, None),
            Some(Ending::Failed(why)) => (state::FAILED, None, Some(why)),
        };
        let mut details = json!({
            "job": self.id,
            "label": self.label,
            "state": state,
            "code": code,
            "error": error,
            "command": self.command,
            "startedMs": self.started_ms,
            "timeout": self.timeout,
            "tookMs": self.took.map(|took| took.as_millis() as u64),
            "endedMs": self.ended_ms,
            "file": self.file.as_ref().ok().map(|file| file.display().to_string()),
            "fileError": self.file.as_ref().err(),
            "size": self.size,
        });
        if let Some(fields) = details.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
        }
        details
    }
}

impl From<&Job> for Past {
    fn from(job: &Job) -> Self {
        Self {
            id: job.id.clone(),
            label: job.label.clone(),
            command: Some(job.launch.command.clone()),
            started_ms: Some(job.launch.at_ms),
            ended_ms: None,
            timeout: job.launch.timeout,
            file: job.file.clone(),
            size: None,
            took: None,
            ending: None,
        }
    }
}

impl From<&Report> for Past {
    fn from(report: &Report) -> Self {
        Self {
            id: report.id.clone(),
            label: report.label.clone(),
            command: Some(report.launch.command.clone()),
            started_ms: Some(report.launch.at_ms),
            ended_ms: Some(report.ended_ms),
            timeout: report.launch.timeout,
            file: report.file.clone(),
            size: Some(report.size),
            took: Some(report.took),
            ending: Some(report.ending.clone()),
        }
    }
}
