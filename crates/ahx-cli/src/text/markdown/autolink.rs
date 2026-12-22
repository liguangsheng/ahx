//! 识别正文里的裸链接和邮箱。解析器自带的规则会把紧跟的中文标点算进网址，
//! 例如 `见 https://a.com，然后`，所以在这里处理。

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Piece<'a> {
    pub(super) text: &'a str,
    pub(super) url: Option<String>,
}

const SCHEMES: [&str; 4] = ["https://", "http://", "ftp://", "www."];

/// 按出现顺序切成普通文字和链接。
pub(super) fn split(text: &str) -> Vec<Piece<'_>> {
    let mut pieces = Vec::new();
    let mut plain = 0;
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let Some((start, end, url)) = web(rest)
            .map(|end| (at, at + end))
            .map(|(start, end)| (start, end, web_url(&text[start..end])))
            .or_else(|| {
                let (start, end) = email(text, plain, at)?;
                Some((start, end, format!("mailto:{}", &text[start..end])))
            })
        else {
            at += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        if plain < start {
            pieces.push(Piece {
                text: &text[plain..start],
                url: None,
            });
        }
        pieces.push(Piece {
            text: &text[start..end],
            url: Some(url),
        });
        plain = end;
        at = end;
    }
    if plain < text.len() {
        pieces.push(Piece {
            text: &text[plain..],
            url: None,
        });
    }
    pieces
}

fn web_url(text: &str) -> String {
    if starts_with(text, "www.") {
        format!("http://{text}")
    } else {
        text.to_owned()
    }
}

fn starts_with(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// `text` 以网址开头时返回它的长度。
fn web(text: &str) -> Option<usize> {
    let scheme = SCHEMES.iter().find(|scheme| starts_with(text, scheme))?;
    let host = text[scheme.len()..].chars().next()?;
    if !host.is_ascii_alphanumeric() && host != '-' {
        return None;
    }
    let end = text
        .find(|c: char| c.is_whitespace() || c == '<' || is_cjk_punctuation(c))
        .unwrap_or(text.len());
    let trimmed = without_trailing_punctuation(&text[..end]);
    (trimmed.len() > scheme.len()).then_some(trimmed.len())
}

/// 句末标点和没有配对的右括号不算网址，例如 `(见 https://a.com).`。
fn without_trailing_punctuation(mut url: &str) -> &str {
    loop {
        let last = url.chars().next_back();
        let shorter = match last {
            Some('?' | '!' | '.' | ',' | ':' | '*' | '_' | '\'' | '"' | '~') => {
                &url[..url.len() - 1]
            }
            Some(')') if url.matches(')').count() > url.matches('(').count() => {
                &url[..url.len() - 1]
            }
            // 末尾的 `&lt;` 是转义字符。
            Some(';') => match url.rfind('&') {
                Some(start)
                    if url[start + 1..url.len() - 1]
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric()) =>
                {
                    &url[..start]
                }
                _ => &url[..url.len() - 1],
            },
            _ => return url,
        };
        url = shorter;
    }
}

/// `at` 处是 `@` 时向两边找出邮箱，左边不越过 `from`。
fn email(text: &str, from: usize, at: usize) -> Option<(usize, usize)> {
    let domain = text[at..].strip_prefix('@')?;
    let local = text[from..at]
        .bytes()
        .rev()
        .take_while(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(byte))
        .count();
    let length = domain
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(byte))
        .count();
    let domain = domain[..length].trim_end_matches('.');
    let valid = local > 0
        && domain.contains('.')
        && domain.split('.').all(|label| !label.is_empty())
        && domain.ends_with(|c: char| c.is_ascii_alphanumeric());
    valid.then_some((at - local, at + 1 + domain.len()))
}

fn is_cjk_punctuation(c: char) -> bool {
    matches!(c,
        '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301f}'
        | '\u{3030}' | '\u{303d}' | '\u{30a0}' | '\u{30fb}' | '\u{fe45}' | '\u{fe46}'
        | '\u{ff61}'..='\u{ff65}'
        | '，' | '．' | '：' | '；' | '！' | '？' | '（' | '）' | '［' | '］' | '｛' | '｝'
        | '“' | '”' | '‘' | '’' | '…' | '—')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(text: &str) -> Vec<(&str, String)> {
        split(text)
            .into_iter()
            .filter_map(|piece| Some((piece.text, piece.url?)))
            .collect()
    }

    #[test]
    fn finds_bare_links() {
        for (text, expected) in [
            ("见https://a.com/x，然后", "https://a.com/x"),
            ("(see https://a.com/x).", "https://a.com/x"),
            ("https://a.com/x_(y)", "https://a.com/x_(y)"),
            ("https://a.com/?a=1&b=2&lt;", "https://a.com/?a=1&b=2"),
            ("“http://localhost:3000”", "http://localhost:3000"),
        ] {
            assert_eq!(urls(text), [(expected, expected.to_owned())], "{text}");
        }
        assert_eq!(
            urls("www.a.com 或 me@a.com."),
            [
                ("www.a.com", "http://www.a.com".to_owned()),
                ("me@a.com", "mailto:me@a.com".to_owned()),
            ]
        );
    }

    #[test]
    fn leaves_other_text_alone() {
        for text in [
            "https://",
            "http://，",
            "a @ b",
            "@user",
            "x@y",
            "协议 http: 无",
        ] {
            assert_eq!(urls(text), [], "{text}");
            let joined: String = split(text).iter().map(|piece| piece.text).collect();
            assert_eq!(joined, text);
        }
    }
}
