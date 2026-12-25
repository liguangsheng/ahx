//! `todo` 工具：分阶段的任务计划，行为照 Pi 的扩展 @pi9/todo 0.4.0。
//!
//! 计划随每次成功的工具结果存进 `details`，因此会跟着会话分支切换和恢复。

mod action;
mod cadence;
mod plan;
mod record;
mod text;
mod view;

pub use record::record;

use action::Action;
use ahx_core::{
    Boundary, CustomMessage, Entry, EntryPayload, History, Message, Plugin, PluginManifest, Tool,
    ToolContext, ToolDefinition, ToolError, ToolOutput, ToolPrompt, async_trait,
};
use ahx_view::PluginView;
use cadence::Cadence;
use plan::{Plan, Status};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub const TOOL_NAME: &str = "todo";

/// 全部任务结束后，面板再保留一会儿，让人看到最终结果。
const FINISHED_PANEL: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub struct TodoPlugin {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    plan: Plan,
    cadence: Cadence,
    /// 最后一个未完成任务结束的时刻；从会话恢复的旧计划没有这个时刻，不再显示。
    finished_at: Option<Instant>,
}

impl State {
    fn apply(&mut self, action: Action) -> Result<ToolOutput, String> {
        let (name, viewing) = (action.name(), matches!(action, Action::View));
        let next = match action {
            Action::Set(phases) => Plan::new(phases),
            Action::Add(phases) => self.plan.add(phases)?,
            Action::Transition {
                changes,
                working_on,
            } => self.plan.transition(changes, working_on)?,
            Action::View => self.plan.clone(),
        };
        // set 换掉整份计划，其中的任务都算变化，即使和旧计划同名。
        let previous = if name == "set" {
            &Plan::default()
        } else {
            &self.plan
        };
        let changed: Vec<_> = next
            .changes_since(previous)
            .into_iter()
            .map(|(phase, task)| json!({ "phase": phase, "task": task }))
            .collect();

        if next.has_open_tasks() {
            self.finished_at = None;
        } else if self.plan.has_open_tasks() {
            self.finished_at = Some(Instant::now());
        }
        self.cadence.touch();
        let output = ToolOutput {
            content: text::summary(&next, viewing),
            images: Vec::new(),
            details: Some(json!({ "action": name, "state": next, "changedTasks": changed })),
        };
        self.plan = next;
        Ok(output)
    }

    fn message_before_request(
        &mut self,
        round: usize,
        output_tokens: u64,
        compacted: bool,
    ) -> Option<String> {
        self.cadence.begin_request(round, output_tokens);
        if compacted && let Some(plan) = text::after_compaction(&self.plan) {
            self.cadence.restart();
            return Some(plan);
        }
        let reminder = text::reminder(&self.plan)?;
        self.cadence.take_due().then_some(reminder)
    }

    fn view(&self, now: Instant) -> PluginView {
        let recently_finished = self
            .finished_at
            .is_some_and(|at| now.saturating_duration_since(at) < FINISHED_PANEL);
        let panel = if self.plan.has_open_tasks() || recently_finished {
            view::panel(&self.plan)
        } else {
            Vec::new()
        };
        PluginView {
            status: None,
            panel,
        }
    }
}

impl TodoPlugin {
    /// 输入框上方的计划面板。
    pub fn view(&self) -> PluginView {
        self.state().view(Instant::now())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("todo state poisoned")
    }
}

impl Plugin for TodoPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: TOOL_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Phased task plan".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(TodoTool(self.clone()))]
    }

    fn load_branch(&self, history: History<'_>) {
        *self.state() = State {
            plan: history
                .iter()
                .rev()
                .find_map(saved_plan)
                .unwrap_or_default(),
            ..State::default()
        };
    }

    fn on_boundary(&self, boundary: &Boundary) -> Vec<CustomMessage> {
        let Boundary::Request {
            round,
            output_tokens,
            compacted,
        } = *boundary;
        self.state()
            .message_before_request(round, output_tokens, compacted)
            .map(|content| CustomMessage {
                custom_type: TOOL_NAME.into(),
                content,
                display: false,
                details: None,
            })
            .into_iter()
            .collect()
    }
}

/// 一次成功的 todo 调用留下的计划；失败的调用和看不懂的内容都跳过。
fn saved_plan(entry: &Entry) -> Option<Plan> {
    let EntryPayload::Message(Message::ToolResult(result)) = &entry.payload else {
        return None;
    };
    if result.tool_name != TOOL_NAME || result.is_error {
        return None;
    }
    let details = result.details.as_ref()?;
    if !action::NAMES.contains(&details["action"].as_str()?) {
        return None;
    }
    Plan::deserialize(&details["state"])
        .ok()
        .filter(Plan::is_valid)
}

struct TodoTool(TodoPlugin);

#[async_trait]
impl Tool for TodoTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: TOOL_NAME.into(),
            description: [
                "Maintain a phased task plan for complex work with 3+ distinct steps.",
                "Actions:",
                "  set(phases): Replace the entire plan; all tasks start `pending`.",
                "  add(phases): Add described tasks; preserve existing tasks and statuses.",
                "  transition(transitions, workingOn?): Set statuses and current work by exact phase and task names.",
                "  view(): Return the full plan with task descriptions.",
            ]
            .join("\n"),
            parameters: parameters(),
        }
    }

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt {
            snippet: Some("Track multi-step work in a phased task plan".into()),
            guidelines: [
                "When creating a todo plan, prefer a few broad phases with many concrete tasks; use smaller phases only for meaningful execution boundaries.",
                "Transition the todo plan immediately as work starts, finishes and is verified, or is abandoned; never defer status transitions to the end.",
                "Confine `in_progress` todo tasks to a single phase, and include an accurate `workingOn` summary in every transition that leaves any task `in_progress`.",
                "As work evolves, mark stale todo tasks `cancelled` and use todo `add` for newly discovered tasks instead of expanding the scope of existing tasks",
            ]
            .map(String::from)
            .to_vec(),
        }
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolOutput, ToolError> {
        let action = Action::parse(&input).map_err(ToolError::Direct)?;
        self.0.state().apply(action).map_err(ToolError::Direct)
    }
}

fn parameters() -> Value {
    let task = json!({
        "type":"object", "additionalProperties":false, "required":["name", "description"],
        "properties":{
            "name":{"type":"string", "description":"Unique task name; ~5–10 words describing what, not how."},
            "description":{
                "type":"string",
                "description":"1–3 sentences expanding on the name with relevant context, constraints, or expected outcome."
            }
        }
    });
    let phase = json!({
        "type":"object", "additionalProperties":false, "required":["name", "tasks"],
        "properties":{
            "name":{"type":"string", "description":"Unique phase name; 1–2 words."},
            "tasks":{"type":"array", "minItems":1, "items":task}
        }
    });
    let transition = json!({
        "type":"object", "additionalProperties":false, "required":["phase", "task", "status"],
        "properties":{
            "phase":{"type":"string"},
            "task":{"type":"string"},
            "status":{
                "type":"string", "enum":Status::ALL.map(Status::as_str),
                "description":"Status to assign to the task."
            }
        }
    });
    json!({
        "type":"object", "additionalProperties":false, "required":["action"],
        "properties":{
            "action":{"type":"string", "enum":action::NAMES},
            "phases":{"type":"array", "minItems":1, "items":phase},
            "transitions":{"type":"array", "minItems":1, "items":transition},
            "workingOn":{"type":"string", "description":"Concise summary of the current work."}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(state: &mut State, input: Value) {
        state.apply(Action::parse(&input).unwrap()).unwrap();
    }

    #[test]
    fn finished_plan_stays_visible_for_a_moment() {
        let mut state = State::default();
        apply(
            &mut state,
            json!({"action":"set", "phases":[
                {"name":"A", "tasks":[{"name":"one", "description":"detail"}]}
            ]}),
        );
        let now = Instant::now();
        assert_eq!(state.view(now + FINISHED_PANEL * 2).panel.len(), 2);

        apply(
            &mut state,
            json!({"action":"transition", "transitions":[
                {"phase":"A", "task":"one", "status":"completed"}
            ]}),
        );
        let finished = state.finished_at.unwrap();
        assert_eq!(state.view(finished).panel.len(), 2);
        assert!(state.view(finished + FINISHED_PANEL).panel.is_empty());

        // 之后只是查看，不会让面板重新出现。
        apply(&mut state, json!({"action":"view"}));
        assert_eq!(state.finished_at, Some(finished));
    }
}
