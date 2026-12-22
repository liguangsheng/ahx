//! 代码高亮。语法用 bat 维护的 Sublime 语法集，着色尽量贴近 Pi（highlight.js）：
//! 只给定义处的名字上色，内建类型和函数一个颜色，属性整段变暗。

mod rules;

use crate::theme::{Theme, Token};
use ratatui::text::{Line, Span};
use rules::Fragment;
use std::{ops::Range, path::Path, sync::OnceLock};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

/// 更长的行多半是压缩过的数据，正则匹配很慢，不解析。
const MAX_LINE: usize = 2_000;

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(two_face::syntax::extra_newlines)
}

/// 预先载入语法集和着色规则，免得第一段代码出现时卡一下。
pub(crate) fn warm_up() {
    syntaxes();
    rules::warm_up();
}

fn find(language: &str) -> Option<&'static SyntaxReference> {
    // 例如 "rust,no_run" 或 "ts title=x"，只看第一个词。
    let name = language
        .split([',', ' ', '{'])
        .next()
        .filter(|name| !name.is_empty())?;
    // 语法集按扩展名和语言名查找，补上几个常见的别名。
    let name = match name.to_ascii_lowercase().as_str() {
        "csharp" => "cs",
        "jsonc" | "json5" | "jsonl" => "json",
        "powershell" | "pwsh" => "ps1",
        "shell" | "console" | "shellsession" | "zsh" => "sh",
        "golang" => "go",
        "text" | "plaintext" | "plain" | "txt" => return None,
        _ => name,
    };
    syntaxes().find_syntax_by_token(name)
}

/// 按文件名推断语言，结果可交给 [`Highlighter`]；认不出时返回 None。
pub(crate) fn language_of(path: &str) -> Option<String> {
    let name = Path::new(path).file_name()?.to_str()?;
    let extension = name
        .rsplit_once('.')
        .map_or(name, |(_, extension)| extension);
    [extension, name]
        .into_iter()
        .find(|candidate| find(candidate).is_some())
        .map(str::to_owned)
}

/// 给一段代码上色。同一段代码在流式追加时，已经处理过的行直接复用。
#[derive(Default)]
pub(crate) struct Highlighter {
    language: String,
    lines: Vec<Parsed>,
}

struct Parsed {
    source: String,
    /// 处理完这一行之后的状态，下一行从这里接着走。
    after: Option<(ParseState, ScopeStack)>,
    output: Line<'static>,
}

impl Highlighter {
    pub(crate) fn highlight(
        &mut self,
        code: &str,
        language: &str,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        let syntax = find(language);
        if self.language != language {
            self.language = language.to_owned();
            self.lines.clear();
        }
        let sources: Vec<&str> = code.split('\n').collect();
        let same = self
            .lines
            .iter()
            .zip(&sources)
            .take_while(|(parsed, source)| parsed.source == **source)
            .count();
        self.lines.truncate(same);
        for source in &sources[same..] {
            let state = match self.lines.last() {
                Some(previous) => previous.after.clone(),
                None => syntax.map(|syntax| (ParseState::new(syntax), ScopeStack::new())),
            };
            let first = self.lines.is_empty();
            self.lines.push(parse(source, state, first, theme));
        }
        self.lines
            .iter()
            .map(|parsed| parsed.output.clone())
            .collect()
    }
}

fn parse(
    source: &str,
    state: Option<(ParseState, ScopeStack)>,
    first: bool,
    theme: &Theme,
) -> Parsed {
    let plain = |after| Parsed {
        source: source.to_owned(),
        after,
        output: Line::from(Span::styled(
            source.to_owned(),
            theme.fg(Token::MdCodeBlock),
        )),
    };
    let Some((mut parser, mut stack)) = state else {
        return plain(None);
    };
    if source.len() > MAX_LINE {
        return plain(Some((parser, stack)));
    }
    // 脚本开头的 `#!/bin/sh` 对各种语言都一样。
    if first && source.starts_with("#!") {
        let mut parsed = plain(Some((parser, stack)));
        parsed.output.spans[0].style = theme.fg(Token::Muted);
        return parsed;
    }
    let line = format!("{source}\n");
    let Ok(operations) = parser.parse_line(&line, syntaxes()) else {
        return plain(Some((parser, stack)));
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut push = |range: Range<usize>, stack: &ScopeStack| {
        let fragment = Fragment {
            stack: stack.as_slice(),
            before: &line[..range.start],
            text: line[range.clone()].trim_end_matches('\n'),
            after: &line[range.end..],
        };
        if fragment.text.is_empty() {
            return;
        }
        fragment.paint(|text, token| {
            let style = theme.fg(token);
            match spans.last_mut() {
                Some(last) if last.style == style => last.content.to_mut().push_str(text),
                _ => spans.push(Span::styled(text.to_owned(), style)),
            }
        });
    };
    let mut from = 0;
    for (at, operation) in &operations {
        push(from..*at, &stack);
        from = *at;
        if stack.apply(operation).is_err() {
            break;
        }
    }
    push(from..line.len(), &stack);
    Parsed {
        source: source.to_owned(),
        after: Some((parser, stack)),
        output: Line::from(spans),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Display;
    use ratatui::style::Style;
    use serde_json::Value;

    fn theme() -> Theme {
        let display = Display {
            true_color: true,
            ..Display::default()
        };
        Theme::load(Some("dark"), &display, Path::new("")).0
    }

    fn colored(line: &Line<'_>) -> Vec<(char, Style)> {
        line.spans
            .iter()
            .flat_map(|span| span.content.chars().map(|c| (c, span.style)))
            .collect()
    }

    /// 与 Pi 的高亮逐字比较。两边语法不同，无法完全一致，只要求绝大多数字符同色。
    #[test]
    fn colors_mostly_match_pi() {
        let theme = theme();
        let samples: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/pi_highlight.json")).unwrap();
        for (language, sample) in samples.as_object().unwrap() {
            let code = sample["code"].as_str().unwrap();
            let ours = Highlighter::default().highlight(code, language, &theme);
            let mut total = 0;
            let mut same = 0;
            for (line, runs) in ours.iter().zip(sample["lines"].as_array().unwrap()) {
                let theirs = runs.as_array().unwrap().iter().flat_map(|run| {
                    let name = run[1].as_str().unwrap();
                    let token = Token::ALL.iter().find(|token| token.name() == name);
                    let style = theme.fg(token.copied().unwrap_or(Token::Text));
                    run[0].as_str().unwrap().chars().map(move |c| (c, style))
                });
                for (mine, pi) in colored(line).into_iter().zip(theirs) {
                    assert_eq!(mine.0, pi.0, "{language}");
                    if !mine.0.is_whitespace() {
                        total += 1;
                        same += usize::from(mine.1 == pi.1);
                    }
                }
            }
            assert!(same * 100 >= total * 88, "{language}: {same}/{total}");
        }
    }

    #[test]
    fn appended_code_matches_highlighting_it_all_at_once() {
        let theme = theme();
        let code = "/* open\nstill a comment */\nlet x = \"a\";\nlet y = 1;";
        let mut streaming = Highlighter::default();
        for (end, _) in code.char_indices() {
            streaming.highlight(&code[..end], "rust", &theme);
        }
        let whole = Highlighter::default().highlight(code, "rust", &theme);
        assert_eq!(streaming.highlight(code, "rust", &theme), whole);
        assert_eq!(whole[1].spans[0].style, theme.fg(Token::SyntaxComment));
    }

    #[test]
    fn finds_languages_by_name_and_path() {
        for (path, known) in [
            ("src/main.rs", true),
            ("a/Makefile", true),
            ("package.json", true),
            ("x.tsx", true),
            ("notes.txt", false),
            ("LICENSE", false),
        ] {
            assert_eq!(language_of(path).is_some(), known, "{path}");
        }
        for name in ["ts", "rust,no_run", "shell", "jsonc", "golang", "C++"] {
            assert!(find(name).is_some(), "{name}");
        }
        assert!(find("nosuch").is_none());
        assert!(find("").is_none());
    }
}
