//! 给模型看的文本：工具结果、提醒、压缩后补发的计划。逐字照 @pi9/todo。

use crate::plan::{Plan, Status, Task};

/// 工具结果；`descriptions` 为真时带上任务说明，用于 view。
pub(crate) fn summary(plan: &Plan, descriptions: bool) -> String {
    if plan.phases.is_empty() {
        return "No todo tasks.".into();
    }
    let counts = [
        (Status::InProgress, "active"),
        (Status::Pending, "pending"),
        (Status::Completed, "completed"),
        (Status::Cancelled, "cancelled"),
    ]
    .into_iter()
    .map(|(status, label)| (plan.count(status), label))
    .filter(|(count, _)| *count > 0)
    .map(|(count, label)| format!("{count} {label}"))
    .collect::<Vec<_>>()
    .join(" · ");

    let mut lines = vec![format!("Todo: {counts}")];
    if let Some(work) = &plan.working_on {
        lines.push(format!("Working on: {work}"));
    }
    for phase in &plan.phases {
        lines.push(format!("{}:", phase.name));
        lines.extend(phase.tasks.iter().map(|task| {
            let line = format!("  {} {}", marker(task.status), task.name);
            if descriptions {
                format!("{line} — {}", task.description)
            } else {
                line
            }
        }));
    }
    lines.join("\n")
}

/// 计划还没做完、又有一段时间没更新时的提醒；没有未完成的任务时为 None。
pub(crate) fn reminder(plan: &Plan) -> Option<String> {
    let phase = &plan.phases[plan.current_phase()?];
    let mut lines = vec![
        "<system-reminder>".to_owned(),
        format!("Active phase: {}", phase.name),
    ];
    lines.extend(current_work(plan));
    lines.push("Open tasks in this phase:".into());
    lines.extend(
        phase
            .tasks
            .iter()
            .filter(|task| task.status.is_open())
            .map(|task| format!("- {}", with_status(task))),
    );
    let counts = [
        Status::InProgress,
        Status::Pending,
        Status::Completed,
        Status::Cancelled,
    ]
    .map(|status| format!("{} {}", plan.count(status), status.as_str()))
    .join(", ");
    lines.push(format!("Counts: {counts}."));
    lines.push("Review and update the todo if task status has changed.".into());
    lines.push("Do not mention this reminder to the user.".into());
    lines.push("</system-reminder>".into());
    Some(lines.join("\n"))
}

/// 压缩后补发的完整计划；没有计划时为 None。
pub(crate) fn after_compaction(plan: &Plan) -> Option<String> {
    if plan.phases.is_empty() {
        return None;
    }
    let mut lines = vec![
        "<system-reminder source=\"todo-post-compaction\">".to_owned(),
        "Todo plan after compaction:".into(),
    ];
    lines.extend(current_work(plan));
    for phase in &plan.phases {
        lines.push(format!("{}:", phase.name));
        lines.extend(
            phase
                .tasks
                .iter()
                .map(|task| format!("  {}", with_status(task))),
        );
    }
    lines.push("Continue using this plan and keep task statuses current.".into());
    lines.push("Do not mention this reminder to the user.".into());
    lines.push("</system-reminder>".into());
    Some(lines.join("\n"))
}

fn current_work(plan: &Plan) -> Option<String> {
    plan.working_on
        .as_ref()
        .map(|work| format!("Current work: {work}"))
}

fn with_status(task: &Task) -> String {
    format!(
        "[{}] {}: {}",
        task.status.as_str(),
        task.name,
        task.description
    )
}

fn marker(status: Status) -> &'static str {
    match status {
        Status::Pending | Status::InProgress => "○",
        Status::Completed => "✓",
        Status::Cancelled => "×",
    }
}
