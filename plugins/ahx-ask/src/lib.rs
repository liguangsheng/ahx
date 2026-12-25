//! `ask_user_question` 工具：把拿不准的地方列成选项让用户决定，行为照 Pi 的扩展
//! @juicesharp/rpiv-ask-user-question 2.16.0。对话框由界面负责，经 [`Questions`] 与这里相连；
//! 这里只管参数和给模型的措辞。

mod parse;
mod record;
mod report;

pub use record::record;

use ahx_core::{
    Plugin, PluginManifest, Tool, ToolContext, ToolDefinition, ToolError, ToolOutput, ToolPrompt,
    async_trait,
};
use ahx_view::question::Questions;
use serde_json::{Value, json};

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

pub const TOOL_NAME: &str = "ask_user_question";

pub struct AskPlugin {
    questions: Questions,
}

impl AskPlugin {
    /// `questions` 的另一头要有人回答，否则工具会一直等下去。
    pub fn new(questions: Questions) -> Self {
        Self { questions }
    }
}

impl Plugin for AskPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "ask".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Structured questions for the user".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(AskTool(self.questions.clone()))]
    }
}

struct AskTool(Questions);

#[async_trait]
impl Tool for AskTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: parameters(),
        }
    }

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt {
            snippet: Some("Ask the user up to 4 structured questions (2-4 options each) when requirements are ambiguous".into()),
            guidelines: GUIDELINES.map(String::from).to_vec(),
        }
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolOutput, ToolError> {
        let questions = parse::questions(&input)?;
        if let Some(problem) = parse::problem(&questions) {
            return Ok(report::rejected(&problem));
        }
        // 本轮中断时马上结束，不等 Agent 留给工具收尾的时间用完。
        tokio::select! {
            biased;
            () = context.cancellation_token().cancelled() => {
                Err(ToolError::Direct("cancelled".into()))
            }
            reply = self.0.ask(questions.clone()) => Ok(report::answered(&questions, &reply)),
        }
    }
}

const DESCRIPTION: &str = r#"Ask the user one or more structured questions during execution. Use when you need to:
1. Gather user preferences or requirements
2. Clarify ambiguous instructions
3. Get decisions on implementation choices as you work
4. Offer choices to the user about what direction to take

Usage notes:
- Users can type a custom answer via the automatically appended "Type something." row on every question or press Esc to abandon the questionnaire. Do NOT author "Other" or "Type something." labels yourself — reserved labels are rejected at runtime.
- Use multiSelect: true when multiple answers are valid. The "Type something." row is available on every question, including when options carry a `preview`; in preview mode it expands to the full pane width while typing so the custom answer is not cramped into the narrow options column.
- If you recommend a specific option, make that the first option in the list and add "(Recommended)" at the end of the label.

Preview feature:
Use the optional `preview` field on options when presenting concrete artifacts that users need to visually compare:
- ASCII mockups of UI layouts or components
- Code snippets showing different implementations
- Diagram variations
- Configuration examples

Preview content is rendered as markdown in a monospace box. Multi-line text with newlines is supported. When any option has a preview, the UI switches to a side-by-side layout with a vertical option list on the left and preview on the right. Do not use previews for simple preference questions where labels and descriptions suffice. Note: previews are only supported for single-select questions (not multiSelect)."#;

const GUIDELINES: [&str; 4] = [
    "Use ask_user_question whenever the user's request is underspecified and you cannot proceed without concrete decisions — you can ask up to 4 questions per invocation.",
    r#"Each question MUST have 2-4 options. Every option requires a concise label (1-5 words) and a description explaining what the choice means or its trade-offs. The user can additionally type a custom answer via the automatically appended "Type something." row on every question, or press Esc to abandon the questionnaire. Do NOT author "Other" or "Type something." labels yourself — reserved labels are rejected at runtime."#,
    r#"Set multiSelect: true when multiple answers are valid. Provide an options[].preview markdown string when an option benefits from richer side-by-side context (mockups, code snippets, diagrams, configs) — single-select only. The "Type something." row is appended to every question; in preview mode it expands to the full pane width while typing so the custom answer is not cramped into the narrow options column. If you recommend a specific option, make that the first option and append "(Recommended)" to its label."#,
    "Do not stack multiple ask_user_question calls back-to-back — group all clarifying questions into one invocation.",
];

fn parameters() -> Value {
    let option = json!({
        "type": "object",
        "required": ["label", "description"],
        "properties": {
            "label": {
                "type": "string",
                "maxLength": 60,
                "description": "MAX 60 CHARACTERS — hard limit, requests over the limit are rejected. The display text for this option that the user will see and select. Should be concise (1-5 words) and clearly describe the choice."
            },
            "description": {
                "type": "string",
                "description": "Explanation of what this option means or what will happen if chosen. Useful for providing context about trade-offs or implications."
            },
            "preview": {
                "type": "string",
                "description": "Optional preview content rendered when this option is focused. Use for mockups, code snippets, or visual comparisons that help users compare options. See the tool description for the expected content format."
            }
        }
    });
    let question = json!({
        "type": "object",
        "required": ["question", "header", "options"],
        "properties": {
            "question": {
                "type": "string",
                "description": "The complete question to ask the user. Should be clear, specific, and end with a question mark. Example: \"Which library should we use for date formatting?\" If multiSelect is true, phrase it accordingly, e.g. \"Which features do you want to enable?\""
            },
            "header": {
                "type": "string",
                "maxLength": 16,
                "description": "MAX 16 CHARACTERS — hard limit, requests over the limit are rejected. Very short chip/tag shown next to the question. Examples: \"Auth method\", \"Library\", \"Approach\"."
            },
            "options": {
                "type": "array",
                "minItems": 2,
                "maxItems": 4,
                "items": option,
                "description": "The available choices for this question. Must have 2-4 options. Each option should be a distinct, mutually exclusive choice (unless multiSelect is enabled). The 'Type something.' row is appended automatically — do NOT author it."
            },
            "multiSelect": {
                "type": "boolean",
                "default": false,
                "description": "Set to true to allow the user to select multiple options instead of just one. Use when choices are not mutually exclusive."
            }
        }
    });
    json!({
        "type": "object",
        "required": ["questions"],
        "properties": {
            "questions": {
                "type": "array",
                "minItems": 1,
                "maxItems": 4,
                "items": question,
                "description": "Questions to ask the user (1-4 questions)"
            }
        }
    })
}
