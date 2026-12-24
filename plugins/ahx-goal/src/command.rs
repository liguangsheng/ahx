//! `/goal` 后面写的是什么。

/// 条件最多这么多字。更长的写进文件，条件里指着它就行。
const MAX_CONDITION: usize = 8_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Show,
    Clear,
    Set(String),
}

impl Command {
    /// `argument` 是命令名后面的全部内容。
    pub fn parse(argument: &str) -> Result<Self, String> {
        let condition = argument.trim();
        match condition.to_lowercase().as_str() {
            // 后四个在别的 agent 里是命令，用惯了的人会打出来，不能因此设下一个叫 resume 的目标。
            "" | "status" | "pause" | "resume" | "edit" => return Ok(Self::Show),
            "clear" | "stop" | "off" | "reset" | "none" | "cancel" => return Ok(Self::Clear),
            _ => {}
        }
        let length = condition.chars().count();
        if length > MAX_CONDITION {
            return Err(format!(
                "The goal has {length} characters; the limit is {MAX_CONDITION}. Put the details in a file and point the goal at it."
            ));
        }
        Ok(Self::Set(condition.into()))
    }

    /// 一段输入是不是 `/goal`；不是时返回 None。
    pub fn read(input: &str) -> Option<Result<Self, String>> {
        let rest = input.trim_start().strip_prefix("/goal")?;
        let ends = rest.is_empty() || rest.starts_with(char::is_whitespace);
        ends.then(|| Self::parse(rest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_single_words_are_not_conditions() {
        for word in ["", "  ", "status", "Resume", "pause", "edit"] {
            assert_eq!(Command::parse(word), Ok(Command::Show), "{word}");
        }
        for word in ["clear", " STOP ", "off", "reset", "none", "cancel"] {
            assert_eq!(Command::parse(word), Ok(Command::Clear), "{word}");
        }
        // 只有整句就是这个词时才算。
        let condition = "clear the build warnings";
        assert_eq!(
            Command::parse(condition),
            Ok(Command::Set(condition.into()))
        );
    }

    #[test]
    fn a_condition_is_counted_in_characters() {
        let fits = "测".repeat(MAX_CONDITION);
        assert_eq!(Command::parse(&fits), Ok(Command::Set(fits.clone())));
        let error = Command::parse(&(fits + "试")).unwrap_err();
        assert!(error.contains("8001 characters"), "{error}");
    }

    #[test]
    fn other_commands_that_start_the_same_are_left_alone() {
        let set = |condition: &str| Some(Ok(Command::Set(condition.into())));
        assert_eq!(Command::read("/goal tests pass"), set("tests pass"));
        assert_eq!(
            Command::read("/goal\ntests pass\nand more"),
            set("tests pass\nand more")
        );
        assert_eq!(Command::read("/goal"), Some(Ok(Command::Show)));
        assert_eq!(Command::read("/goals tests pass"), None);
        assert_eq!(Command::read("set a /goal"), None);
    }
}
