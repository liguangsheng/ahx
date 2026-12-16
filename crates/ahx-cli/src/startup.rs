use crate::{terminal::Session, ui};
use ahx_host::{
    SessionStartupChoice, SessionStartupPrompt, TrustChoice, TrustDecider, TrustDecision,
    TrustPrompt, async_trait,
};
use anyhow::Result;
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use std::path::Path;

#[derive(Default)]
pub(crate) struct TrustDialog {
    session: Option<Session>,
    input: Option<EventStream>,
}

impl TrustDialog {
    fn enter(&mut self) -> Result<()> {
        if self.session.is_none() {
            self.session = Some(Session::enter()?);
            self.input = Some(EventStream::new());
        }
        Ok(())
    }

    pub(crate) fn into_session(mut self) -> Result<(Session, EventStream)> {
        self.enter()?;
        Ok((self.session.take().unwrap(), self.input.take().unwrap()))
    }
}

#[async_trait]
impl TrustDecider for TrustDialog {
    async fn choose_session(
        &mut self,
        prompt: SessionStartupPrompt,
    ) -> Result<SessionStartupChoice> {
        self.enter()?;
        let (choices, labels): (Vec<_>, Vec<_>) = if prompt.missing_cwd {
            (
                vec![
                    SessionStartupChoice::Continue,
                    SessionStartupChoice::Fork,
                    SessionStartupChoice::Cancel,
                ],
                vec!["在当前目录继续", "在当前目录分叉", "取消"],
            )
        } else {
            (
                vec![SessionStartupChoice::Fork, SessionStartupChoice::Cancel],
                vec!["分叉到当前目录", "取消"],
            )
        };
        Ok(ask_session(
            self.session.as_mut().unwrap(),
            self.input.as_mut().unwrap(),
            &prompt,
            &choices,
            &labels,
        )
        .await?)
    }

    async fn decide(&mut self, prompt: TrustPrompt) -> Result<TrustDecision> {
        self.enter()?;
        let labels: Vec<String> = prompt
            .choices
            .iter()
            .map(|choice| choice_label(*choice, &prompt.workspace))
            .collect();
        let Some(index) = ask(
            self.session.as_mut().unwrap(),
            self.input.as_mut().unwrap(),
            &prompt,
            &labels,
        )
        .await?
        else {
            return Ok(TrustDecision::Cancel);
        };
        Ok(TrustDecision::Choice(prompt.choices[index]))
    }
}

fn choice_label(choice: TrustChoice, workspace: &Path) -> String {
    match choice {
        TrustChoice::TrustWorkspace => "信任此目录".into(),
        TrustChoice::TrustParent => format!(
            "信任上级目录（{}）",
            workspace.parent().unwrap_or(workspace).display()
        ),
        TrustChoice::TrustOnce => "仅本次信任".into(),
        TrustChoice::RejectWorkspace => "不信任".into(),
        TrustChoice::RejectOnce => "仅本次不信任".into(),
    }
}

async fn ask_session(
    session: &mut Session,
    input: &mut EventStream,
    prompt: &SessionStartupPrompt,
    choices: &[SessionStartupChoice],
    labels: &[&str],
) -> Result<SessionStartupChoice> {
    let mut selected = 0;
    loop {
        session
            .terminal
            .draw(|frame| ui::trust::draw_session_choice(frame, prompt, labels, selected))?;
        let Some(event) = input.next().await else {
            return Ok(SessionStartupChoice::Cancel);
        };
        let Event::Key(key) = event? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(SessionStartupChoice::Cancel);
            }
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                selected = selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                selected = (selected + 1).min(choices.len().saturating_sub(1));
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let index = digit as usize - '1' as usize;
                if let Some(choice) = choices.get(index) {
                    return Ok(*choice);
                }
            }
            KeyCode::Enter => return Ok(choices[selected]),
            KeyCode::Esc => return Ok(SessionStartupChoice::Cancel),
            _ => {}
        }
    }
}

async fn ask(
    session: &mut Session,
    input: &mut EventStream,
    prompt: &TrustPrompt,
    labels: &[String],
) -> Result<Option<usize>> {
    let files: Vec<String> = prompt
        .files
        .iter()
        .map(|file| {
            file.strip_prefix(&prompt.workspace)
                .unwrap_or(file)
                .display()
                .to_string()
        })
        .collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let decline = prompt
        .choices
        .iter()
        .position(|choice| *choice == TrustChoice::RejectOnce)
        .unwrap_or(prompt.choices.len().saturating_sub(1));
    let mut selected = 0;
    loop {
        session
            .terminal
            .draw(|frame| ui::trust::draw(frame, &prompt.workspace, &files, &labels, selected))?;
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
                selected = (selected + 1).min(prompt.choices.len() - 1);
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let index = digit as usize - '1' as usize;
                if index < prompt.choices.len() {
                    return Ok(Some(index));
                }
            }
            KeyCode::Enter => return Ok(Some(selected)),
            KeyCode::Esc => return Ok(Some(decline)),
            _ => {}
        }
    }
}
