//! `/strict` 放进对话的约定，写在配置目录的 `AGENTS.strict.md` 里。

use ahx_core::CustomMessage;
use ahx_view::{Call, Lead, Part, Record, Role, Row, Stage};
use serde_json::json;
use std::{fs, io, path::Path};

pub(crate) const FILE: &str = "AGENTS.strict.md";

/// 这条消息的来源标识。
pub(crate) const KIND: &str = "strict";

/// 把 `path` 里的约定写成放进对话的消息。每次都重新读，改完再输入一次 `/strict` 就行。
pub fn strict_message(path: &Path) -> io::Result<CustomMessage> {
    let rules = fs::read_to_string(path)?;
    let path = path.display().to_string();
    Ok(CustomMessage {
        custom_type: KIND.into(),
        content: format!(
            "[strict]\n用户输入了 /strict：从现在起也要遵守下面的约定，和其他约定不一致时以它为准。不用专门回复这条消息。\n\n<project_instructions path=\"{path}\">\n{rules}\n</project_instructions>"
        ),
        display: true,
        details: Some(json!({ "path": path })),
    })
}

/// 在对话流里占一行，展开后是放进去的原文。
pub(crate) fn record(call: &Call<'_>) -> Option<Record> {
    let output = call.output.as_ref()?;
    let path = output.details["path"].as_str()?;
    let mut rows = vec![Row::clipped(Lead::None, [Part::new(Role::Title, "Strict")])];
    if call.expanded {
        let lines = output.text.lines().skip(1);
        rows.extend(lines.map(|line| Row::wrapped(Lead::None, [Part::new(Role::Dim, line)])));
    }
    let stage = Stage::Remark {
        mark: "●",
        role: Role::Muted,
    };
    Some(Record {
        result: Some(Part::new(Role::Muted, path)),
        ..Record::new(stage, rows)
    })
}
