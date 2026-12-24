//! 一条记忆开头两行 `---` 之间的说明：读出来，和写的时候补上来历。

use ahx_core::SessionId;

/// 一条记忆的内容；没有写的为空。
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Note {
    pub(crate) kind: String,
    pub(crate) description: String,
    pub(crate) body: String,
}

pub(crate) fn parse(text: &str) -> Note {
    let text = text.replace("\r\n", "\n");
    let Some((head, body)) = split(&text) else {
        return Note {
            body: text.trim().to_owned(),
            ..Note::default()
        };
    };
    let nested = head.lines().skip_while(|line| !line.starts_with(METADATA));
    let nested = nested.skip(1).take_while(|line| is_nested(line));
    let kind = value(nested.map(str::trim_start), "type");
    Note {
        // 早先的写在最外层。
        kind: match kind.as_str() {
            "" => value(head.lines(), "type"),
            _ => kind,
        },
        description: value(head.lines(), "description"),
        body: body.trim().to_owned(),
    }
}

const METADATA: &str = "metadata:";

/// 开头的说明，和之后的正文。
fn split(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix("---\n")?.split_once("\n---\n")
}

fn is_nested(line: &str) -> bool {
    line.starts_with([' ', '\t'])
}

/// `键: 值` 里的值，去掉两头的引号；没有这一行时为空。
fn value<'a>(mut lines: impl Iterator<Item = &'a str>, key: &str) -> String {
    let found = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix(':'));
    let found = found.unwrap_or_default().trim();
    serde_json::from_str(found).unwrap_or_else(|_| {
        let found = found.strip_prefix(['"', '\'']).unwrap_or(found);
        found.strip_suffix(['"', '\'']).unwrap_or(found).to_owned()
    })
}

/// 在 `metadata` 里补上 `node_type`、哪个会话写的，和修改时间，字段同 Claude Code；
/// 来历已经有时不动。没有说明的不动，返回 None。
pub(crate) fn stamp(text: &str, session: SessionId, now: &str) -> Option<String> {
    let (head, body) = split(text)?;
    let mut lines: Vec<String> = head.lines().map(str::to_owned).collect();
    let start = match lines.iter().position(|line| line.starts_with(METADATA)) {
        Some(at) if lines[at].trim_end() == METADATA => at + 1,
        // 写成一行的，例如 `metadata: {type: user}`，不去拆它。
        Some(_) => return None,
        None => {
            lines.push(METADATA.into());
            lines.len()
        }
    };
    let end = lines[start..].iter().take_while(|line| is_nested(line));
    let end = start + end.count();
    let rest = lines.split_off(end);
    let mut fields = lines.split_off(start);

    let indent = fields.first().map_or("  ".to_owned(), |line| {
        let text = line.trim_start().len();
        line[..line.len() - text].to_owned()
    });
    let find = |fields: &[String], key: &str| {
        let named = |line: &String| line.trim_start().starts_with(&format!("{key}:"));
        fields.iter().position(named)
    };
    if find(&fields, "node_type").is_none() {
        fields.insert(0, format!("{indent}node_type: memory"));
    }
    if find(&fields, "originSessionId").is_none() {
        fields.push(format!("{indent}originSessionId: {session}"));
    }
    let modified = format!("{indent}modified: {now}");
    match find(&fields, "modified") {
        Some(at) => fields[at] = modified,
        None => fields.push(modified),
    }

    let head = [lines, fields, rest].concat().join("\n");
    Some(format!("---\n{head}\n---\n{body}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-24T05:28:56.761Z";

    fn stamped(text: &str) -> Option<String> {
        stamp(text, SessionId::nil(), NOW)
    }

    #[test]
    fn a_new_note_gets_its_origin() {
        let text = "---\nname: db\ndescription: 连真库\nmetadata:\n  type: feedback\n---\n\n正文\n---\n尾\n";
        let expected = format!(
            "---\nname: db\ndescription: 连真库\nmetadata:\n  node_type: memory\n  type: feedback\n  originSessionId: {}\n  modified: {NOW}\n---\n\n正文\n---\n尾\n",
            SessionId::nil()
        );
        assert_eq!(stamped(text).unwrap(), expected);
        // 再写一次还是这样。
        assert_eq!(stamped(&expected).unwrap(), expected);
    }

    /// 来历留着，时间换成现在的；别的字段和顺序都不动。
    #[test]
    fn an_old_note_keeps_its_origin() {
        let text = "---\nmetadata:\n    modified: 2026-01-01T00:00:00.000Z\n    originSessionId: first\n    type: user\nname: me\n---\n正文";
        let expected = format!(
            "---\nmetadata:\n    node_type: memory\n    modified: {NOW}\n    originSessionId: first\n    type: user\nname: me\n---\n正文"
        );
        assert_eq!(stamped(text).unwrap(), expected);
    }

    #[test]
    fn odd_notes_are_left_alone_or_completed() {
        assert_eq!(stamped("没有说明"), None);
        assert_eq!(stamped("---\nname: x\n没有结尾"), None);
        assert_eq!(stamped("---\nmetadata: {type: user}\n---\n正文"), None);
        let nil = SessionId::nil();
        let expected = format!(
            "---\nname: x\nmetadata:\n  node_type: memory\n  originSessionId: {nil}\n  modified: {NOW}\n---\n正文"
        );
        assert_eq!(stamped("---\nname: x\n---\n正文").unwrap(), expected);
    }

    #[test]
    fn notes_are_read_leniently() {
        let note = |kind: &str, description: &str, body: &str| Note {
            kind: kind.into(),
            description: description.into(),
            body: body.into(),
        };
        let nested =
            "---\r\ndescription: \"有: 冒号\"\r\nmetadata:\r\n  type: user\r\n---\r\n\r\n正文\r\n";
        assert_eq!(parse(nested), note("user", "有: 冒号", "正文"));
        let flat = "---\ntype: project\ndescription: '单引号'\n---\n正文";
        assert_eq!(parse(flat), note("project", "单引号", "正文"));
        // 别处缩进的 `type` 不算。
        let elsewhere = "---\nother:\n  type: x\nmetadata:\n  a: b\nlast:\n  type: y\n---\n";
        assert_eq!(parse(elsewhere), note("", "", ""));
        assert_eq!(parse("随手写的\n"), note("", "", "随手写的"));
    }
}
