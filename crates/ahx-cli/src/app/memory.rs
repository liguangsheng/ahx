//! `/memory`：看这个项目记着什么。子命令同 Pi 的扩展。

use super::*;
use crate::transcript::Fact;
use ahx_host::memories::{Entry, Memory};
use std::io;

impl App {
    pub(super) fn memory_command(&mut self, argument: &str) {
        let shown = match &self.memory {
            None => Item::warning(
                "没有打开持久记忆；在 settings.json 里写 \"memory\": \"~/.agents/memory\"",
            ),
            Some(memory) => match show(memory, argument) {
                Ok(Some(facts)) => Item::Facts(facts),
                Ok(None) => Item::warning("用法：/memory [list|search <词>|read]"),
                Err(error) => Item::error(format!("读不了记忆目录：{error}")),
            },
        };
        self.main.transcript.push(shown);
    }
}

/// 不认识的子命令返回 None。
fn show(memory: &Memory, argument: &str) -> io::Result<Option<Vec<Fact>>> {
    let split = argument.split_once(char::is_whitespace);
    let (action, words) = split.unwrap_or((argument, ""));
    let mut facts = vec![Fact::Heading("Memory".into())];
    match (action, words.trim()) {
        ("" | "list", "") => {
            let directory = memory.directory().display().to_string();
            facts.push(Fact::Pair("目录：".into(), directory, String::new()));
            facts.push(Fact::Gap);
            facts.extend(listed(memory.list("")?, "还没有记过"));
        }
        ("search", words) if !words.is_empty() => {
            facts.extend(listed(memory.list(words)?, "没有匹配的记忆"));
        }
        ("read", "") => {
            let index = memory.index()?;
            facts.push(Fact::Text(index.unwrap_or("还没有 MEMORY.md".into())));
        }
        _ => return Ok(None),
    }
    Ok(Some(facts))
}

fn listed(entries: Vec<Entry>, none: &str) -> Vec<Fact> {
    if entries.is_empty() {
        return vec![Fact::Text(none.into())];
    }
    let pair = |entry: Entry| {
        let mut note = format!(" · {}", entry.kind);
        if !entry.indexed {
            note.push_str(" · 没有登记在 MEMORY.md");
        }
        Fact::Pair(entry.slug, entry.description, note)
    };
    entries.into_iter().map(pair).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Screen, app, last_notice};
    use std::fs;

    async fn shown(app: &mut App, command: &str) -> String {
        app.main.transcript.clear();
        assert!(app.run_command(command).await);
        Screen::of(app, 100, 16).text()
    }

    #[tokio::test]
    async fn the_command_lists_searches_and_reads() {
        let mut app = app();
        shown(&mut app, "/memory").await;
        assert!(last_notice(&app).starts_with("没有打开持久记忆"));

        let root = tempfile::tempdir().unwrap();
        let memory = Memory::new(&root.path().join("notes"), root.path());
        let directory = memory.directory().to_owned();
        app.memory = Some(memory);
        let screen = shown(&mut app, "/memory").await;
        assert!(screen.contains("还没有记过"), "{screen}");
        assert!(
            shown(&mut app, "/memory read")
                .await
                .contains("还没有 MEMORY.md")
        );

        fs::create_dir_all(&directory).unwrap();
        let note = |about: &str| {
            format!("---\nname: x\ndescription: {about}\nmetadata:\n  type: project\n---\n正文\n")
        };
        fs::write(directory.join("deploy.md"), note("部署到 cbt1")).unwrap();
        fs::write(directory.join("lint.md"), note("检查")).unwrap();
        fs::write(directory.join("MEMORY.md"), "- [部署](deploy.md)\n").unwrap();
        for command in ["/memory", "/memory list"] {
            let screen = shown(&mut app, command).await;
            assert!(screen.contains("目录： "), "{screen}");
            assert!(
                screen.contains("   deploy 部署到 cbt1 · project\n"),
                "{screen}"
            );
            let forgotten = "lint 检查 · project · 没有登记在 MEMORY.md";
            assert!(screen.contains(forgotten), "{screen}");
        }
        let screen = shown(&mut app, "/memory search CBT1").await;
        assert!(
            screen.contains("deploy") && !screen.contains("lint"),
            "{screen}"
        );
        let screen = shown(&mut app, "/memory search nothing").await;
        assert!(screen.contains("没有匹配的记忆"), "{screen}");
        let screen = shown(&mut app, "/memory read").await;
        assert!(screen.contains("- [部署]("), "{screen}");

        for command in ["/memory search", "/memory deploy", "/memory list all"] {
            shown(&mut app, command).await;
            assert!(last_notice(&app).starts_with("用法："), "{command}");
        }
    }
}
