//! 输入框上方的名单：在后台跑的每个一行，写用了多少、正在做什么。
//!
//! ```text
//! explore  Map the entry point · 1m 20s · 12 tools · 45k tokens · Read src/main.rs
//! general  Fix the flaky retry · waiting for a slot
//! explore  Review the diff · finished · 8 tools · 31k tokens      ← 报告还没送到
//! ```

use crate::{
    TOOL_NAME,
    record::{ended, spent},
    report::{brief, clock},
};
use ahx_crew::{Crew, Progress};
use ahx_view::{Part, PluginView, Role};
use serde_json::Value;

pub(crate) fn panel(crew: &Crew) -> PluginView {
    let mut crew_now = crew.list();
    crew_now.retain(|member| member.background);
    let mut panel: Vec<Part> = crew_now.iter().map(running).collect();
    crew.undelivered(|notice| {
        if notice.custom_type == TOOL_NAME {
            panel.extend(notice.details.as_ref().map(reported));
        }
    });
    PluginView {
        status: None,
        panel,
    }
}

/// 正在做什么放在最后，窗口窄时先截掉它。
fn running(member: &Progress) -> Part {
    let state = match member.started {
        Some(started) => clock(started.elapsed()),
        None => "waiting for a slot".into(),
    };
    let doing = member.doing.as_deref().map(brief);
    let spent = spent(member.tools, member.tokens);
    line(
        &member.role,
        &member.label,
        member.model.as_deref(),
        state,
        spent.into_iter().chain(doing),
    )
}

fn reported(details: &Value) -> Part {
    let text = |key: &str| details[key].as_str().unwrap_or_default();
    let (state, spent) = ended(details);
    let model = details["model"].as_str();
    line(text("role"), text("label"), model, state.into(), spent)
}

/// `model` 只在另外指定过时写。
fn line(
    role: &str,
    label: &str,
    model: Option<&str>,
    state: String,
    notes: impl IntoIterator<Item = String>,
) -> Part {
    let mut parts = vec![format!("{role}  {label}")];
    parts.extend(model.map(str::to_owned));
    parts.push(state);
    parts.extend(notes);
    Part::new(Role::Muted, parts.join(" · "))
}
