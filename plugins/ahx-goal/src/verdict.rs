//! 从评估的回答里读出结论。

use crate::{
    note::Event,
    wording::{MAX_REASON, cut},
};
use serde_json::{Deserializer, Value};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Verdict {
    pub(crate) event: Event,
    pub(crate) reason: String,
}

/// 回答里没有要求的那个 JSON 时返回 None。有的模型会在前后加几句话，或者包进代码块。
pub(crate) fn read(answer: &str) -> Option<Verdict> {
    let starts = answer.match_indices('{').map(|(at, _)| at);
    let mut objects = starts.filter_map(|at| {
        let mut values = Deserializer::from_str(&answer[at..]).into_iter::<Value>();
        values.next()?.ok()
    });
    let object = objects.find(|value| value["ok"].is_boolean())?;

    let says = |key: &str| object[key] == true;
    let event = match says("ok") {
        true if says("unfinished") => Event::Limit,
        true => Event::Met,
        false if says("impossible") => Event::Impossible,
        // 用户让它先停下，或者缺只有用户给得了的东西。
        false if says("held") => Event::Paused,
        false if says("waiting") => Event::Waiting,
        false => Event::NotYet,
    };
    let reason = object["reason"].as_str().unwrap_or_default().trim();
    let reason = match reason {
        "" => unmet(&object),
        reason => reason.to_owned(),
    };
    Some(Verdict {
        event,
        reason: cut(&reason, MAX_REASON),
    })
}

/// 没写理由时，列出它认为没做到的几部分。
fn unmet(object: &Value) -> String {
    let parts = object["parts"].as_array().into_iter().flatten();
    let unmet = parts.filter(|part| part["met"] == false);
    let named: Vec<&str> = unmet.filter_map(|part| part["part"].as_str()).collect();
    match named.as_slice() {
        [] => "no reason given".into(),
        named => named.join("; "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(answer: &str) -> Option<Event> {
        read(answer).map(|verdict| verdict.event)
    }

    #[test]
    fn each_combination_of_fields_is_one_verdict() {
        for (fields, expected) in [
            (r#""ok": true"#, Event::Met),
            (r#""ok": true, "unfinished": true"#, Event::Limit),
            (r#""ok": false"#, Event::NotYet),
            (r#""ok": false, "impossible": true"#, Event::Impossible),
            (r#""ok": false, "waiting": true"#, Event::Waiting),
            (r#""ok": false, "held": true"#, Event::Paused),
            // 用户让停下的，后台有没有东西在跑都一样。
            (
                r#""ok": false, "waiting": true, "held": true"#,
                Event::Paused,
            ),
            // 有的模型每个字段都写上。
            (
                r#""ok": false, "waiting": false, "impossible": false, "unfinished": false"#,
                Event::NotYet,
            ),
            // 只在达成时才有意义的字段，没达成时不算数；反过来也一样。
            (r#""ok": false, "unfinished": true"#, Event::NotYet),
            (r#""ok": true, "impossible": true"#, Event::Met),
        ] {
            let answer = format!(r#"{{"parts": [], {fields}, "reason": "why"}}"#);
            let verdict = read(&answer).unwrap();
            assert_eq!((verdict.event, verdict.reason.as_str()), (expected, "why"));
        }
    }

    #[test]
    fn words_around_the_answer_do_not_matter() {
        let object =
            r#"{"parts": [{"part": "tests", "met": false}], "ok": false, "reason": "a {brace}"}"#;
        assert_eq!(read(object).unwrap().reason, "a {brace}");
        for answer in [
            format!("```json\n{object}\n```"),
            format!("Here is the verdict for {{condition}}:\n{object}\nThat is all {{}}."),
        ] {
            assert_eq!(event(&answer), Some(Event::NotYet), "{answer}");
        }
        for answer in [
            "",
            "Not yet.",
            r#"{"reason": "why"}"#,
            r#"{"ok": "no"}"#,
            "{",
        ] {
            assert_eq!(event(answer), None, "{answer}");
        }
    }

    #[test]
    fn a_missing_reason_names_the_unmet_parts() {
        let parts = r#"[{"part": "tests pass", "met": true}, {"part": "committed", "met": false}]"#;
        let answer = format!(r#"{{"parts": {parts}, "ok": false}}"#);
        assert_eq!(read(&answer).unwrap().reason, "committed");
        assert_eq!(read(r#"{"ok": false}"#).unwrap().reason, "no reason given");
    }

    #[test]
    fn a_very_long_reason_is_cut_between_characters() {
        let answer = format!(r#"{{"ok": false, "reason": "x{}"}}"#, "差".repeat(4_000));
        let reason = read(&answer).unwrap().reason;
        assert!(reason.len() <= MAX_REASON + " …".len());
        assert!(reason.ends_with("差 …"));
    }
}
