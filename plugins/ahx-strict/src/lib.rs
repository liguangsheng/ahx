//! 弱一些的模型执行收不回来的命令之前，先问用户，例如推送、部署、改数据库。
//!
//! 没有工具，也不改对话；命令经 [`CommandRules`] 到这里。哪些模型受约束由宿主决定，
//! 它们还会多读到一份约定，那也由宿主接进系统提示词。

mod commands;
mod split;
#[cfg(test)]
mod tests;

use ahx_core::{Plugin, PluginManifest, SessionId, Tool, ToolContext, async_trait};
use ahx_question::{Answer, Question, QuestionOption, Questions};
use ahx_tools::CommandRules;
use commands::Risk;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// 这么久没有人应就不等了，不然用户不在时整件事会停在这里。
const PATIENCE: Duration = Duration::from_secs(60);

/// 不执行放在第一个：对话框打开时光标在它上面，误按的回车不会放行。
const OPTIONS: [&str; 3] = ["不执行", "执行这一次", "这个会话里都执行"];
const ONCE: usize = 1;
const SESSION: usize = 2;

/// 这个模型受不受约束；认不出是哪个模型时为 None。
type Binds = dyn Fn(Option<&str>) -> bool + Send + Sync;

/// 克隆出来的几份是同一个：一份登记成插件，一份交给执行命令的工具。
#[derive(Clone)]
pub struct Strict(Arc<Shared>);

struct Shared {
    binds: Arc<Binds>,
    /// 没有时不问，直接不执行：没有界面，或者是子代理。
    questions: Option<Questions>,
    /// 用户在哪个会话里放行过哪一种。
    allowed: Mutex<HashSet<(SessionId, &'static str)>>,
    /// 同时来几条时一条一条问：每条都等满时间，前一条放行了的后面就不用再问。
    turn: tokio::sync::Mutex<()>,
}

impl Strict {
    /// `questions` 的另一头要有人回答；没有时，要用户同意的一律不执行。
    pub fn new(
        binds: impl Fn(Option<&str>) -> bool + Send + Sync + 'static,
        questions: Option<Questions>,
    ) -> Self {
        Self::with(Arc::new(binds), questions)
    }

    /// 子代理用的。它问不到用户，由它把命令写进报告。
    pub fn for_subagents(&self) -> Self {
        Self::with(Arc::clone(&self.0.binds), None)
    }

    fn with(binds: Arc<Binds>, questions: Option<Questions>) -> Self {
        Self(Arc::new(Shared {
            binds,
            questions,
            allowed: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
        }))
    }

    fn allowed(&self) -> MutexGuard<'_, HashSet<(SessionId, &'static str)>> {
        self.0.allowed.lock().expect("strict poisoned")
    }

    /// 可以执行时返回用户附带的话，否则返回给模型的理由。
    async fn ask(&self, risk: &Risk, context: &ToolContext) -> Result<Option<String>, String> {
        let Some(questions) = &self.0.questions else {
            return Err(refusal(risk, "这里问不到用户"));
        };
        let _turn = self.0.turn.lock().await;
        let kept = (context.session_id, risk.kind);
        if self.allowed().contains(&kept) {
            return Ok(None);
        }

        let model = context.model.model.as_deref().unwrap_or("模型");
        let question = Question {
            text: format!("{model} 要{}\n\n{}", risk.kind, risk.command),
            options: OPTIONS.map(option).into(),
            ..Question::default()
        };
        let asked = tokio::time::timeout(PATIENCE, questions.ask(vec![question]));
        let Ok(reply) = asked.await else {
            return Err(refusal(risk, "没有人应"));
        };
        let answer = reply.answers.into_iter().next().flatten();
        let answer = answer.filter(|_| !reply.cancelled).unwrap_or_default();
        let Answer { chosen, text, note } = answer;
        let said = text.or(note).map(|said| format!("用户说：{said}"));
        match (chosen.first(), said) {
            (Some(&ONCE), said) => Ok(said),
            (Some(&SESSION), said) => {
                self.allowed().insert(kept);
                Ok(said)
            }
            (_, Some(said)) => Err(format!(
                "{}\n\n没有执行：{}要用户同意。{said}",
                risk.command, risk.kind
            )),
            (_, None) => Err(refusal(risk, "用户没有同意")),
        }
    }
}

fn option(label: &str) -> QuestionOption {
    QuestionOption {
        label: label.into(),
        ..QuestionOption::default()
    }
}

/// 理由放在最后：失败的命令在对话流里收成一行时，显示的是最后一行。
fn refusal(risk: &Risk, why: &str) -> String {
    let Risk { kind, command } = risk;
    format!(
        "{command}\n\n没有执行：{kind}要用户同意，{why}。不要换写法绕过去；先做别的，最后把命令和原因写给用户。"
    )
}

#[async_trait]
impl CommandRules for Strict {
    async fn before_run(
        &self,
        command: &str,
        context: &ToolContext,
    ) -> Result<Option<String>, String> {
        if !(self.0.binds)(context.model.model.as_deref()) {
            return Ok(None);
        }
        let mut said = Vec::new();
        for risk in commands::risks(command) {
            said.extend(self.ask(&risk, context).await?);
        }
        Ok((!said.is_empty()).then(|| said.join("；")))
    }
}

impl Plugin for Strict {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "strict".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Asks before weaker models run commands that cannot be undone".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        Vec::new()
    }
}
