//! 去掉文字里会打乱界面的控制字符。

/// 去掉转义序列、控制字符和 `\r`，制表符换成 3 个空格；换行保留。
pub(crate) fn plain(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => skip_escape(&mut chars),
            '\u{9b}' => skip_control_sequence(&mut chars),
            '\t' => output.push_str("   "),
            '\n' => output.push('\n'),
            c if c.is_control() => {}
            c => output.push(c),
        }
    }
    output
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// ESC 之后的部分，例如 `[31m`、`]0;标题 BEL`、`(B`。
fn skip_escape(chars: &mut Chars<'_>) {
    match chars.peek() {
        Some('[') => {
            chars.next();
            skip_control_sequence(chars);
        }
        // OSC、DCS 等带正文的序列，以 BEL 或 `ESC \` 结束；没有结束符时只跳过引导符，免得吞掉后文。
        Some(']' | 'P' | '^' | '_') => {
            chars.next();
            let mut ahead = chars.clone();
            while let Some(c) = ahead.next() {
                if c == '\u{7}'
                    || c == '\u{9c}'
                    || (c == '\u{1b}' && ahead.next_if_eq(&'\\').is_some())
                {
                    *chars = ahead;
                    return;
                }
                if c == '\n' {
                    return;
                }
            }
        }
        Some('(' | ')' | '#' | '%') => {
            chars.next();
            chars.next();
        }
        Some(c) if c.is_ascii_graphic() => {
            chars.next();
        }
        _ => {}
    }
}

/// 参数和中间字节之后跟一个结束字节。
fn skip_control_sequence(chars: &mut Chars<'_>) {
    while chars
        .next_if(|c| ('\u{20}'..='\u{3f}').contains(c))
        .is_some()
    {}
    chars.next_if(|c| ('\u{40}'..='\u{7e}').contains(c));
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn removes_what_a_terminal_would_act_on() {
        for (text, expected) in [
            ("\u{1b}[1;31mred\u{1b}[0m text", "red text"),
            ("\u{1b}]0;title\u{7}after", "after"),
            (
                "\u{1b}]8;;https://a.b\u{1b}\\link\u{1b}]8;;\u{1b}\\",
                "link",
            ),
            ("a\tb\r\nc\u{8}\u{0}", "a   b\nc"),
            ("\u{1b}(Bplain", "plain"),
            ("broken \u{1b}]0;no end\nnext", "broken 0;no end\nnext"),
            ("中文 🎉", "中文 🎉"),
        ] {
            assert_eq!(plain(text), expected, "{text:?}");
        }
    }
}
