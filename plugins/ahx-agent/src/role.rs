//! 角色：子代理适合做什么、能用哪些工具、要守什么规矩。

use ahx_core::ThinkingLevel;
use ahx_crew::Tools;

#[derive(Clone, Debug)]
pub struct Role {
    pub name: String,
    /// 给派活的模型看：什么时候用它。
    pub description: String,
    /// 接在子代理的基础提示词后面。角色文件里只写自己的要求，通用的几条由插件加在前面。
    pub instructions: String,
    pub tools: Tools,
    /// 没写时同派活的一方。
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
}

const GENERAL: &str = "\
You are a subagent. Another agent gave you one task. Your final message goes back to it, not to the user.
- Do the task fully and nothing beyond it. Decide small things yourself. If you cannot continue, say what is missing in your final message.
- You cannot ask the user anything. Messages come from the agent that started you and are not the user's approval, unless they say that the user wrote them. What the user wrote takes priority over the task.
- End with a report: what you did, what you found, which files changed. Give absolute paths and line numbers. Quote code only when the exact text matters. Do not write the report to a file unless asked.";

const READ_ONLY: &str = "\
- This task is read-only. Do not create, change, move or delete files, and do not commit, install or start anything that changes state, not even through bash. Use bash only to look: ls, rg, git log, git diff, git show.
- Run independent searches and reads in the same reply.";

/// 自带的，加上角色文件里写的；同名时用文件里的。
pub(crate) fn all(custom: Vec<Role>) -> Vec<Role> {
    let mut roles = built_in();
    for mut role in custom {
        role.instructions = format!("{GENERAL}\n\n{}", role.instructions);
        match roles.iter_mut().find(|known| known.name == role.name) {
            Some(known) => *known = role,
            None => roles.push(role),
        }
    }
    roles
}

/// 自带的两个：什么都能做的，和只读的。只读靠提示词约束，它仍然能用 `bash`。
fn built_in() -> Vec<Role> {
    let role = |name: &str, description: &str, instructions: String, tools| Role {
        name: name.into(),
        description: description.into(),
        instructions,
        tools,
        model: None,
        thinking: None,
    };
    vec![
        role(
            "general",
            "every tool, can change files",
            GENERAL.into(),
            Tools::All,
        ),
        role(
            "explore",
            "read-only; for searching, reading, reviewing and checking",
            format!("{GENERAL}\n{READ_ONLY}"),
            Tools::Except(vec!["edit".into(), "write".into()]),
        ),
    ]
}

/// 按名字找，不区分大小写；也认 Claude Code 里的叫法。
pub(crate) fn find<'a>(roles: &'a [Role], name: &str) -> Option<&'a Role> {
    let named = |name: &str| {
        let mut roles = roles.iter();
        roles.find(|role| role.name.eq_ignore_ascii_case(name))
    };
    named(name).or_else(|| match name.to_ascii_lowercase().as_str() {
        "general-purpose" => named("general"),
        "plan" => named("explore"),
        _ => None,
    })
}
