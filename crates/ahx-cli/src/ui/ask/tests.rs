//! 样本由 `scripts/pi_ask_fixtures.mjs` 驱动参考扩展生成。

use super::*;
use crate::{
    app::{App, Dialog},
    test_support::{app_and_questions, chord, describe, fixture_lines, press, type_text},
};
use ahx_core::{QuestionOption, Reply, SessionId, ToolContext};
use crossterm::event::{KeyCode, KeyModifiers};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../tests/fixtures/pi_ask.json")).unwrap()
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn questions(value: &Value) -> Vec<Question> {
    let items = |value: &Value| value.as_array().unwrap().clone();
    items(value)
        .iter()
        .map(|question| Question {
            header: string(&question["header"]),
            text: string(&question["text"]),
            options: items(&question["options"])
                .iter()
                .map(|option| QuestionOption {
                    label: string(&option["label"]),
                    description: string(&option["description"]),
                    preview: option["preview"].as_str().map(str::to_owned),
                })
                .collect(),
            multiple: question["multiple"] == true,
        })
        .collect()
}

fn reply(value: &Value) -> Reply {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let answers = value["answers"].as_array().unwrap().iter();
    Reply {
        answers: answers
            .map(|answer| {
                let chosen = answer["chosen"].as_array()?.iter();
                Some(Answer {
                    chosen: chosen.map(|n| n.as_u64().unwrap() as usize).collect(),
                    text: text(&answer["text"]),
                    note: text(&answer["note"]),
                })
            })
            .collect(),
        note: text(&value["note"]),
        cancelled: value["cancelled"] == true,
    }
}

/// `'文字` 逐字输入，其余是键名。
async fn play(app: &mut App, keys: &Value) {
    for key in keys.as_array().unwrap() {
        let key = key.as_str().unwrap();
        let code = match key {
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "enter" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            "backtab" => KeyCode::BackTab,
            "esc" => KeyCode::Esc,
            "space" => KeyCode::Char(' '),
            "backspace" => KeyCode::Backspace,
            "newline" => {
                chord(app, KeyModifiers::SHIFT, KeyCode::Enter).await;
                continue;
            }
            "clear" => {
                chord(app, KeyModifiers::CONTROL, KeyCode::Char('u')).await;
                continue;
            }
            "collapse" => {
                chord(app, KeyModifiers::CONTROL, KeyCode::Char(']')).await;
                continue;
            }
            _ => {
                type_text(app, key.strip_prefix('\'').unwrap_or(key)).await;
                continue;
            }
        };
        press(app, code).await;
    }
}

fn screen(app: &mut App, width: u16, rows: u16) -> Vec<Line<'static>> {
    let Some(Dialog::Ask(ask)) = &mut app.dialog else {
        panic!("对话框已经关了");
    };
    panel(ask, &Theme::markers(), Rect::new(0, 0, width, rows), rows).lines
}

#[tokio::test]
async fn dialog_matches_the_extension() {
    let fixture = fixture();
    let mut different = Vec::new();
    for scene in fixture["scenes"].as_array().unwrap() {
        let name = scene["name"].as_str().unwrap();
        let size = |key: &str| scene[key].as_u64().unwrap() as u16;
        let (mut app, channel) = app_and_questions();
        let context = ToolContext::new(SessionId::nil(), "/".into()).with_questions(channel);
        let asked = questions(&scene["questions"]);
        let answer = tokio::spawn(async move { context.ask(asked).await });
        tokio::task::yield_now().await;
        assert!(app.poll_questions(), "{name}");

        for (index, step) in scene["steps"].as_array().unwrap().iter().enumerate() {
            play(&mut app, &step["keys"]).await;
            let ours: Vec<_> = screen(&mut app, size("width"), size("rows"))
                .iter()
                .map(describe)
                .collect();
            let theirs = fixture_lines(&step["lines"]);
            if ours.len() != theirs.len() {
                different.push(format!(
                    "{name} {index}: {} 行，应为 {}",
                    ours.len(),
                    theirs.len()
                ));
            }
            for row in 0..ours.len().max(theirs.len()) {
                if ours.get(row) != theirs.get(row) {
                    different.push(format!(
                        "{name} {index} {} 第 {row} 行\n  应为 {:?}\n  实为 {:?}",
                        step["keys"],
                        theirs.get(row),
                        ours.get(row)
                    ));
                }
            }
        }
        play(&mut app, &scene["last"]).await;
        assert!(app.dialog.is_none(), "{name}");
        assert_eq!(
            answer.await.unwrap().unwrap(),
            reply(&scene["reply"]),
            "{name}"
        );
    }
    assert!(different.is_empty(), "{}", different.join("\n"));
}
