//! 进入主界面之前的提问。需要问的时候才进入全屏。

use crate::{
    terminal::{self, Session},
    theme::Theme,
    ui::trust::{self, Question},
};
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
    fn enter(&mut self) -> Result<(&mut Session, &mut EventStream)> {
        if self.session.is_none() {
            self.session = Some(Session::enter()?);
        }
        let session = self.session.as_mut().expect("just entered");
        Ok((session, self.input.get_or_insert_with(EventStream::new)))
    }

    pub(crate) fn into_session(mut self) -> Result<(Session, EventStream)> {
        self.enter()?;
        let session = self.session.take().expect("just entered");
        let input = self.input.take().expect("just entered");
        Ok((session, input))
    }
}

#[async_trait]
impl TrustDecider for TrustDialog {
    async fn choose_session(
        &mut self,
        prompt: SessionStartupPrompt,
    ) -> Result<SessionStartupChoice> {
        let (question, choices) = session_question(&prompt);
        let (session, input) = self.enter()?;
        let answer = ask(session, input, &question).await?;
        Ok(match answer {
            Answer::Choice(index) => choices[index],
            Answer::Escape | Answer::Quit => SessionStartupChoice::Cancel,
        })
    }

    async fn decide(&mut self, prompt: TrustPrompt) -> Result<TrustDecision> {
        let question = trust_question(&prompt);
        let (session, input) = self.enter()?;
        let choice = match ask(session, input, &question).await? {
            Answer::Choice(index) => prompt.choices[index],
            // Esc 等于这次先不信任。
            Answer::Escape if prompt.choices.contains(&TrustChoice::RejectOnce) => {
                TrustChoice::RejectOnce
            }
            Answer::Escape | Answer::Quit => return Ok(TrustDecision::Cancel),
        };
        Ok(TrustDecision::Choice(choice))
    }
}

fn trust_question(prompt: &TrustPrompt) -> Question {
    let files = prompt.files.iter().map(|file| {
        let file = file.strip_prefix(&prompt.workspace).unwrap_or(file);
        format!("  {}", file.display())
    });
    Question {
        title: "Project trust".into(),
        details: std::iter::once(prompt.workspace.display().to_string())
            .chain(files)
            .collect(),
        choices: prompt
            .choices
            .iter()
            .map(|choice| trust_label(*choice, &prompt.workspace))
            .collect(),
    }
}

fn trust_label(choice: TrustChoice, workspace: &Path) -> String {
    match choice {
        TrustChoice::TrustWorkspace => "Trust".into(),
        TrustChoice::TrustParent => format!(
            "Trust parent folder ({})",
            workspace.parent().unwrap_or(workspace).display()
        ),
        TrustChoice::TrustOnce => "Trust (this session only)".into(),
        TrustChoice::RejectWorkspace => "Do not trust".into(),
        TrustChoice::RejectOnce => "Do not trust (this session only)".into(),
    }
}

fn session_question(prompt: &SessionStartupPrompt) -> (Question, Vec<SessionStartupChoice>) {
    use SessionStartupChoice::{Cancel, Continue, Fork};
    let (title, choices) = if prompt.missing_cwd {
        (
            "会话的工作目录已不存在",
            vec![
                (Continue, "在当前目录继续"),
                (Fork, "分叉到当前目录"),
                (Cancel, "取消"),
            ],
        )
    } else {
        (
            "会话属于另一个目录",
            vec![(Fork, "分叉到当前目录"), (Cancel, "取消")],
        )
    };
    let (choices, labels) = choices
        .into_iter()
        .map(|(choice, label)| (choice, label.to_owned()))
        .unzip();
    let question = Question {
        title: title.into(),
        details: vec![
            format!("会话 {}", prompt.session_path.display()),
            format!("会话目录 {}", prompt.session_cwd.display()),
            format!("当前目录 {}", prompt.current_cwd.display()),
        ],
        choices: labels,
    };
    (question, choices)
}

enum Answer {
    Choice(usize),
    Escape,
    /// Ctrl-C，或者终端关闭了。
    Quit,
}

async fn ask(
    session: &mut Session,
    input: &mut EventStream,
    question: &Question,
) -> Result<Answer> {
    let theme = Theme::system(&session.display);
    let last = question.choices.len() - 1;
    let mut selected = 0;
    loop {
        session
            .terminal
            .draw(|frame| trust::draw(frame, question, selected, &theme))?;
        let event = tokio::select! {
            event = input.next() => event,
            () = terminal::lost() => None,
        };
        let Some(event) = event else {
            return Ok(Answer::Quit);
        };
        let Event::Key(key) = event? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(Answer::Quit);
            }
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                selected = selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => {
                selected = (selected + 1).min(last)
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let index = digit as usize - '1' as usize;
                if index <= last {
                    return Ok(Answer::Choice(index));
                }
            }
            KeyCode::Enter => return Ok(Answer::Choice(selected)),
            KeyCode::Esc => return Ok(Answer::Escape),
            _ => {}
        }
    }
}
