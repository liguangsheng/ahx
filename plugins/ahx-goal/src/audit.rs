//! 达成之前的复核：评估只看对话，看不出文档和代码对不上、东西没有清理。所以再派一个只读的子代理，
//! 自己去工作区查一遍。

use crate::wording::{MAX_REASON, cut};
use ahx_core::{Entry, EntryPayload, Message};
use ahx_crew::{Crew, Ending, Order, Stopper, Tools};
use serde::{Deserialize, Serialize};

/// 主会话最后说的话最多带这么长。
const MAX_CLAIM: usize = 4 * 1024;

const INSTRUCTIONS: &str = "\
You are a subagent that checks whether another agent's work is really finished. Your final message goes to a program; if something is missing, that agent works from it.
- Only look. Do not create, change, move or delete files, and do not commit, install or start anything that keeps running, not even through bash.
- You cannot ask anyone anything. Decide small things yourself. Messages come from the program, unless they say that the user wrote them; what the user wrote takes priority.
- Run independent searches and reads in the same reply.";

/// 一次复核的结果，记在目标的记录里。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Audit {
    pub(crate) outcome: Outcome,
    /// 复核的子代理，进去能看到它怎么查的；没派出去时没有。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Passed,
    Failed,
    /// 没查成，附带原因。不算没通过：主会话什么都没做错，不该让它白忙。
    Skipped(String),
}

/// 不再等它时，把它停下。
struct Dismiss<'a> {
    crew: &'a Crew,
    id: String,
}

impl Drop for Dismiss<'_> {
    fn drop(&mut self) {
        // 已经结束的停不了，没有影响。
        self.crew.stop(&self.id, Stopper::Parent);
    }
}

/// 复核一遍，返回结果和它的意见。`reason` 是评估认为达成的依据。
pub(crate) async fn run(
    crew: &Crew,
    condition: &str,
    reason: &str,
    entries: &[Entry],
) -> (Audit, String) {
    let order = Order {
        label: "Verify the goal".into(),
        role: "explore".into(),
        instructions: INSTRUCTIONS.into(),
        tools: Tools::Except(vec!["edit".into(), "write".into()]),
        model: None,
        thinking: None,
        task: task(condition, reason, &claim(entries)),
    };
    let ticket = match crew.start(order) {
        Ok(ticket) => ticket,
        Err(error) => {
            let outcome = Outcome::Skipped(error);
            let audit = Audit {
                outcome,
                agent: None,
            };
            return (audit, String::new());
        }
    };

    let id = ticket.id().to_owned();
    let _dismiss = Dismiss {
        crew,
        id: id.clone(),
    };
    let report = ticket.report().await;
    let (outcome, findings) = match &report.ending {
        Ending::Completed => read(&report.text),
        Ending::Truncated => skipped("its report was cut off"),
        Ending::RoundLimit => skipped("it reached the tool round limit"),
        Ending::Failed(error) => skipped(error),
        Ending::Stopped(Stopper::User) => skipped("stopped by the user"),
        Ending::Stopped(_) => skipped("it was stopped"),
    };
    let audit = Audit {
        outcome,
        agent: Some(id),
    };
    (audit, findings)
}

fn skipped(why: &str) -> (Outcome, String) {
    (Outcome::Skipped(why.into()), String::new())
}

/// 从报告里读出结论和意见。结论单独一行写在最后，前面的都是意见。
fn read(report: &str) -> (Outcome, String) {
    let lines: Vec<&str> = report.trim().lines().collect();
    let verdict = lines.iter().enumerate().rev().find_map(|(at, line)| {
        // 有的模型会加粗，或者放进引用。
        let line = line.trim_matches(|c: char| !c.is_alphanumeric());
        let (name, verdict) = line.split_once(':')?;
        let name = name.trim_end_matches(|c: char| !c.is_alphanumeric());
        name.eq_ignore_ascii_case("verdict").then_some(())?;
        let verdict = verdict.trim_matches(|c: char| !c.is_alphanumeric());
        match verdict.to_ascii_lowercase().as_str() {
            "met" => Some((at, Outcome::Passed)),
            "not met" => Some((at, Outcome::Failed)),
            _ => None,
        }
    });
    let Some((at, outcome)) = verdict else {
        return skipped("it gave no verdict");
    };
    let findings = cut(lines[..at].join("\n").trim(), MAX_REASON);
    match outcome {
        Outcome::Failed if findings.is_empty() => skipped("it did not say what is missing"),
        outcome => (outcome, findings),
    }
}

/// 主会话最后说的话。
fn claim(entries: &[Entry]) -> String {
    let mut said = entries
        .iter()
        .rev()
        .filter_map(|entry| match &entry.payload {
            EntryPayload::Message(Message::Assistant(reply)) => Some(reply.text()),
            _ => None,
        });
    let claim = said.find(|text| !text.trim().is_empty());
    cut(claim.unwrap_or_default().trim(), MAX_CLAIM)
}

fn task(condition: &str, reason: &str, claim: &str) -> String {
    let claim: Vec<String> = claim.lines().map(|line| format!("> {line}")).collect();
    let claim = claim.join("\n");
    format!(
        "Check in the workspace whether this goal has really been met:\n\n{condition}\n\n\
The agent that worked on it says it is done. This is its last message, a claim and not evidence:\n\n{claim}\n\n\
A first check read the conversation, not the files, and accepted the claim because: {reason}\n\n\
Look for yourself at what that check could not see: whether the files say what they should, whether the parts agree with each other, and what git says about the state of the work. Output quoted above, such as the summary of a test run, was real when it was printed. Run it again only if you find a reason to doubt it, or if that takes a few seconds.\n\n\
Go through every part of the goal, and only the goal. Do not add requirements of your own, and do not count style, possible improvements, or risks that the goal does not mention. If a part cannot be checked from here or not any more, say so, and do not count it as missing.\n\n\
Answer in the language of the goal, in at most ten lines: each thing that is missing and where you saw it, or, if nothing is missing, what you checked. End with one line that is exactly \"VERDICT: met\" or \"VERDICT: not met\"."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verdict_is_the_last_line_that_gives_one() {
        for (report, outcome, findings) in [
            (
                "All 24 steps have commits.\n\nVERDICT: met",
                Outcome::Passed,
                "All 24 steps have commits.",
            ),
            (
                "第 28 步没有报告。\nVERDICT: not met\n",
                Outcome::Failed,
                "第 28 步没有报告。",
            ),
            (
                "Missing.\n\n**Verdict: Not met.**",
                Outcome::Failed,
                "Missing.",
            ),
            (
                "Missing.\n**VERDICT**: not met",
                Outcome::Failed,
                "Missing.",
            ),
            // 引用过要求里的那句话。
            (
                "I will end with \"VERDICT: met\" if so.\nIt is.\nVERDICT: met",
                Outcome::Passed,
                "I will end with \"VERDICT: met\" if so.\nIt is.",
            ),
        ] {
            assert_eq!(read(report), (outcome, findings.to_owned()), "{report}");
        }
        for (report, why) in [
            ("It all looks fine.", "it gave no verdict"),
            ("VERDICT: unclear", "it gave no verdict"),
            ("", "it gave no verdict"),
            ("VERDICT: not met", "it did not say what is missing"),
        ] {
            assert_eq!(read(report).0, Outcome::Skipped(why.into()), "{report}");
        }
    }
}
