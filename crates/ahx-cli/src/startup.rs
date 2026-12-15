//! 启动阶段：项目信任决策与系统提示词装配，规则同 Pi。

use crate::{
    prompt::{Prompt, Sources},
    terminal::Session,
    trust::{self, Choice, Decision, DefaultTrust, TrustStore},
    ui,
};
use anyhow::Result;
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use std::path::{Path, PathBuf};

pub(crate) struct Trust<'a> {
    /// --approve / --no-approve；优先于已保存的决定。
    pub(crate) flag: Option<bool>,
    pub(crate) default: DefaultTrust,
    pub(crate) store: &'a TrustStore,
    /// 规范化后的工作区根目录，也是 trust.json 的键。
    pub(crate) workspace: &'a Path,
}

/// 返回 None 表示用户在信任对话框里退出。
pub(crate) async fn prepare(
    session: &mut Session,
    input: &mut EventStream,
    sources: &Sources<'_>,
    trust: &Trust<'_>,
) -> Result<Option<Prompt>> {
    // 没有会用到的项目文件就不必决策，也不弹框。
    let files = sources.project_files();
    let trusted = if files.is_empty() {
        false
    } else {
        let saved = trust.store.nearest(trust.workspace)?;
        match trust::decide(trust.flag, saved, trust.default) {
            Decision::Trusted => true,
            Decision::Untrusted => false,
            Decision::Ask => {
                let choices = trust::choices(trust.workspace);
                let Some(index) = ask(session, input, trust.workspace, &files, &choices).await?
                else {
                    return Ok(None);
                };
                let choice = &choices[index];
                trust.store.save(&choice.updates)?;
                choice.trusted
            }
        }
    };
    sources.assemble(trusted).map(Some)
}

async fn ask(
    session: &mut Session,
    input: &mut EventStream,
    dir: &Path,
    files: &[PathBuf],
    choices: &[Choice],
) -> Result<Option<usize>> {
    let files: Vec<String> = files
        .iter()
        .map(|file| file.strip_prefix(dir).unwrap_or(file).display().to_string())
        .collect();
    let labels: Vec<&str> = choices.iter().map(|choice| choice.label.as_str()).collect();
    // Esc 等同「仅本次不信任」：不加载，也不留下决定。
    let decline = choices
        .iter()
        .rposition(|choice| !choice.trusted && choice.updates.is_empty())
        .unwrap_or(choices.len() - 1);
    let mut selected = 0;
    loop {
        session
            .terminal
            .draw(|frame| ui::trust::draw(frame, dir, &files, &labels, selected))?;
        let Some(event) = input.next().await else {
            return Ok(None);
        };
        let Event::Key(key) = event? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(None),
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                selected = selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                selected = (selected + 1).min(choices.len() - 1);
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let index = digit as usize - '1' as usize;
                if index < choices.len() {
                    return Ok(Some(index));
                }
            }
            KeyCode::Enter => return Ok(Some(selected)),
            KeyCode::Esc => return Ok(Some(decline)),
            _ => {}
        }
    }
}
