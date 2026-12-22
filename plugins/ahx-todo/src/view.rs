//! 输入框上方的计划面板：每个阶段一行，当前阶段展开正在做的事和未完成的任务。
//!
//! ```text
//! 1. 准备 · 3/3
//! 2. 实现 · 1/8
//!    ∼ 正在写状态变化的校验
//!    ● 写状态模块
//!    ○ 写工具
//!    另有 2 项待办 · 1 项完成
//! 3. 文档 · 0/2
//! ```

use crate::plan::{Phase, Plan, Status, Task};
use ahx_core::{Tone, ViewLine};

/// 当前阶段最多列出的任务数；进行中的任务超过这个数时全部列出。
const MAX_TASKS: usize = 5;

pub(crate) fn panel(plan: &Plan) -> Vec<ViewLine> {
    // 全部完成时展开最后一个阶段。
    let current = plan.current_phase().or(plan.phases.len().checked_sub(1));
    let mut lines = Vec::new();
    for (index, phase) in plan.phases.iter().enumerate() {
        let closed = phase
            .tasks
            .iter()
            .filter(|task| !task.status.is_open())
            .count();
        let is_current = Some(index) == current;
        lines.push(line(
            format!(
                "{}. {} · {closed}/{}",
                index + 1,
                phase.name,
                phase.tasks.len()
            ),
            if is_current {
                Tone::Normal
            } else if closed == phase.tasks.len() {
                Tone::Done
            } else {
                Tone::Muted
            },
        ));
        if is_current {
            // 进行中的任务只会在当前阶段；放在任务之前，面板被截断时仍能看到。
            if let Some(work) = &plan.working_on {
                lines.push(line(format!("   ∼ {work}"), Tone::Normal));
            }
            lines.extend(tasks(phase));
        }
    }
    lines
}

fn tasks(phase: &Phase) -> Vec<ViewLine> {
    let with = |status: Status| -> Vec<&Task> {
        phase
            .tasks
            .iter()
            .filter(|task| task.status == status)
            .collect()
    };
    let (active, pending) = (with(Status::InProgress), with(Status::Pending));
    let shown_pending = pending.len().min(MAX_TASKS.saturating_sub(active.len()));

    let mut lines: Vec<_> = active
        .iter()
        .map(|task| line(format!("   ● {}", task.name), Tone::Active))
        .chain(
            pending[..shown_pending]
                .iter()
                .map(|task| line(format!("   ○ {}", task.name), Tone::Muted)),
        )
        .collect();

    let hidden = pending.len() - shown_pending;
    let rest: Vec<_> = [
        (hidden, "另有", "项待办"),
        (with(Status::Completed).len(), "", "项完成"),
        (with(Status::Cancelled).len(), "", "项取消"),
    ]
    .into_iter()
    .filter(|(count, ..)| *count > 0)
    .map(|(count, before, after)| format!("{before} {count} {after}").trim_start().to_owned())
    .collect();
    if !rest.is_empty() {
        lines.push(line(format!("   {}", rest.join(" · ")), Tone::Done));
    }
    lines
}

fn line(text: String, tone: Tone) -> ViewLine {
    ViewLine { text, tone }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phase(name: &str, tasks: &[(&str, Status)]) -> Phase {
        Phase {
            name: name.into(),
            tasks: tasks
                .iter()
                .map(|(name, status)| Task {
                    name: (*name).into(),
                    description: "detail".into(),
                    status: *status,
                })
                .collect(),
        }
    }

    fn texts(plan: &Plan) -> Vec<String> {
        panel(plan).into_iter().map(|line| line.text).collect()
    }

    #[test]
    fn current_phase_lists_active_tasks_first_and_summarizes_the_rest() {
        use Status::*;
        let plan = Plan {
            phases: vec![
                phase("准备", &[("a", Completed)]),
                phase(
                    "实现",
                    &[
                        ("b", Completed),
                        ("c", Pending),
                        ("d", InProgress),
                        ("e", Pending),
                        ("f", Pending),
                        ("g", Pending),
                        ("h", Pending),
                        ("i", Cancelled),
                    ],
                ),
                phase("文档", &[("j", Pending)]),
            ],
            working_on: Some("writing d".into()),
        };
        assert_eq!(
            texts(&plan),
            [
                "1. 准备 · 1/1",
                "2. 实现 · 2/8",
                "   ∼ writing d",
                "   ● d",
                "   ○ c",
                "   ○ e",
                "   ○ f",
                "   ○ g",
                "   另有 1 项待办 · 1 项完成 · 1 项取消",
                "3. 文档 · 0/1",
            ]
        );
        let tones: Vec<_> = panel(&plan).iter().map(|line| line.tone).take(5).collect();
        assert_eq!(
            tones,
            [
                Tone::Done,
                Tone::Normal,
                Tone::Normal,
                Tone::Active,
                Tone::Muted
            ]
        );
    }

    #[test]
    fn finished_plan_expands_the_last_phase() {
        use Status::*;
        let plan = Plan::new(vec![
            phase("A", &[("a", Completed)]),
            phase("B", &[("b", Completed), ("c", Cancelled)]),
        ]);
        assert_eq!(
            texts(&plan),
            ["1. A · 1/1", "2. B · 2/2", "   1 项完成 · 1 项取消"]
        );
    }
}
