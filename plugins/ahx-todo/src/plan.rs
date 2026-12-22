//! 计划的数据和状态变化规则，照 @pi9/todo 的 `state.ts`。不涉及参数解析、文本和界面。

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl Status {
    pub(crate) const ALL: [Self; 4] = [
        Self::Pending,
        Self::InProgress,
        Self::Completed,
        Self::Cancelled,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }

    pub(crate) fn is_open(self) -> bool {
        matches!(self, Self::Pending | Self::InProgress)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Task {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) status: Status,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Phase {
    pub(crate) name: String,
    pub(crate) tasks: Vec<Task>,
}

impl Phase {
    fn has(&self, status: Status) -> bool {
        self.tasks.iter().any(|task| task.status == status)
    }
}

/// 用阶段名和任务名指定一个任务的新状态。
pub(crate) struct Change {
    pub(crate) phase: String,
    pub(crate) task: String,
    pub(crate) status: Status,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Plan {
    pub(crate) phases: Vec<Phase>,
    /// 当前在做什么；有进行中的任务时才有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) working_on: Option<String>,
}

impl Plan {
    pub(crate) fn new(phases: Vec<Phase>) -> Self {
        Self {
            phases,
            working_on: None,
        }
    }

    pub(crate) fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.phases.iter().flat_map(|phase| &phase.tasks)
    }

    pub(crate) fn count(&self, status: Status) -> usize {
        self.tasks().filter(|task| task.status == status).count()
    }

    pub(crate) fn has_open_tasks(&self) -> bool {
        self.tasks().any(|task| task.status.is_open())
    }

    /// 当前阶段：有进行中任务的，否则第一个还有待办的。
    pub(crate) fn current_phase(&self) -> Option<usize> {
        [Status::InProgress, Status::Pending]
            .into_iter()
            .find_map(|status| self.phases.iter().position(|phase| phase.has(status)))
    }

    /// 追加任务：同名阶段接在后面，其余作为新阶段；已有任务不变。
    pub(crate) fn add(&self, additions: Vec<Phase>) -> Result<Self, String> {
        let mut next = self.clone();
        for addition in additions {
            let Some(phase) = next
                .phases
                .iter_mut()
                .find(|phase| phase.name == addition.name)
            else {
                next.phases.push(addition);
                continue;
            };
            for task in addition.tasks {
                if phase.tasks.iter().any(|known| known.name == task.name) {
                    return Err(format!(
                        "Duplicate task name in phase {}: {}.",
                        phase.name, task.name
                    ));
                }
                phase.tasks.push(task);
            }
        }
        Ok(next)
    }

    pub(crate) fn transition(
        &self,
        changes: Vec<Change>,
        working_on: Option<String>,
    ) -> Result<Self, String> {
        if changes.is_empty() {
            return Err("transition requires at least one status change.".into());
        }
        let mut next = self.clone();
        let mut changed = HashSet::new();
        for change in &changes {
            if !changed.insert((&change.phase, &change.task)) {
                return Err(format!(
                    "Task may only be transitioned once per call: {} / {}.",
                    change.phase, change.task
                ));
            }
            next.task_mut(change)?.status = change.status;
        }

        next.working_on = None;
        if next.tasks().any(|task| task.status == Status::InProgress) {
            next.working_on = Some(
                working_on.ok_or("transition requires workingOn when tasks remain in_progress.")?,
            );
        }
        if let Some((first, second)) = next.conflicting_phases() {
            return Err(format!(
                "Invalid todo state: in_progress tasks span conflicting phases: {first} and {second}."
            ));
        }
        Ok(next)
    }

    /// 状态与上一版不同的任务，新增的也算；依次为阶段名和任务名。
    pub(crate) fn changes_since<'a>(&'a self, previous: &Self) -> Vec<(&'a str, &'a str)> {
        let before: HashMap<_, _> = previous
            .addresses()
            .map(|(phase, task)| ((phase, task.name.as_str()), task.status))
            .collect();
        self.addresses()
            .filter(|(phase, task)| before.get(&(*phase, task.name.as_str())) != Some(&task.status))
            .map(|(phase, task)| (phase, task.name.as_str()))
            .collect()
    }

    /// 从会话文件恢复时的检查：文件可能被改过，或来自不兼容的版本。
    pub(crate) fn is_valid(&self) -> bool {
        let named = |name: &str| !name.is_empty() && trim(name) == name;
        let mut phases = HashSet::new();
        let valid_phases = self.phases.iter().all(|phase| {
            let mut tasks = HashSet::new();
            named(&phase.name)
                && phases.insert(&phase.name)
                && !phase.tasks.is_empty()
                && phase.tasks.iter().all(|task| {
                    named(&task.name) && named(&task.description) && tasks.insert(&task.name)
                })
        });
        valid_phases
            && self.conflicting_phases().is_none()
            && self.working_on.as_deref().is_none_or(named)
            && self.working_on.is_some()
                == self.tasks().any(|task| task.status == Status::InProgress)
    }

    fn addresses(&self) -> impl Iterator<Item = (&str, &Task)> {
        self.phases
            .iter()
            .flat_map(|phase| phase.tasks.iter().map(|task| (phase.name.as_str(), task)))
    }

    fn task_mut(&mut self, change: &Change) -> Result<&mut Task, String> {
        let list = |names: Vec<&str>| names.join("\n- ");
        let Some(index) = self
            .phases
            .iter()
            .position(|phase| phase.name == change.phase)
        else {
            if self.phases.is_empty() {
                return Err(format!(
                    "Phase not found: {}. The todo plan is empty.",
                    change.phase
                ));
            }
            let names = self
                .phases
                .iter()
                .map(|phase| phase.name.as_str())
                .collect();
            return Err(format!(
                "Phase not found: {}.\n\nCurrent phases:\n- {}",
                change.phase,
                list(names)
            ));
        };
        let phase = &mut self.phases[index];
        let Some(index) = phase.tasks.iter().position(|task| task.name == change.task) else {
            let names = phase.tasks.iter().map(|task| task.name.as_str()).collect();
            return Err(format!(
                "Task not found: {} / {}.\n\nCurrent tasks in {}:\n- {}",
                phase.name,
                change.task,
                phase.name,
                list(names)
            ));
        };
        Ok(&mut phase.tasks[index])
    }

    /// 进行中的任务只能在同一个阶段；有冲突时返回前两个阶段名。
    fn conflicting_phases(&self) -> Option<(&str, &str)> {
        let mut active = self
            .phases
            .iter()
            .filter(|phase| phase.has(Status::InProgress))
            .map(|phase| phase.name.as_str());
        Some((active.next()?, active.next()?))
    }
}

/// 同 JavaScript 的 `trim`：比 Rust 多去掉 U+FEFF，少去掉 U+0085。
pub(crate) fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}
