//! 给 edit、write 工具返回的 diff 上色，每行形如 `-12 旧内容`、`+12 新内容`、` 13 上下文`。

use super::wrap_hanging;
use crate::theme::{Theme, Token};
use ahx_diff::diff_words;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

/// 一行里增删超过这么多个词就不标了：满行都是反色，看不出改了哪里，算起来也慢。
const MAX_MARKED_WORDS: usize = 200;

struct Row<'a> {
    sign: char,
    number: &'a str,
    content: String,
}

fn parse(line: &str) -> Option<Row<'_>> {
    let sign = line.chars().next().filter(|c| "+- ".contains(*c))?;
    let rest = &line[1..];
    let digits = rest.trim_start_matches(' ');
    let end = rest.len() - digits.len() + digits.bytes().take_while(u8::is_ascii_digit).count();
    Some(Row {
        sign,
        number: &rest[..end],
        content: rest[end..].strip_prefix(' ')?.replace('\t', "   "),
    })
}

/// 折行放进 `width` 列，折出来的行对齐到行号后面。
pub(crate) fn render(diff: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    // 增减号、行号和一个空格；行号都补成一样宽。
    let number = diff
        .split('\n')
        .find_map(parse)
        .map_or(0, |row| row.number.len());
    let lines = colored(diff, theme);
    lines
        .iter()
        .flat_map(|line| wrap_hanging(line, number + 2, width))
        .collect()
}

/// 只改了一行时，把其中改动的词反色标出。
fn colored(diff: &str, theme: &Theme) -> Vec<Line<'static>> {
    let color = |sign| {
        theme.fg(match sign {
            '-' => Token::ToolDiffRemoved,
            '+' => Token::ToolDiffAdded,
            _ => Token::ToolDiffContext,
        })
    };
    let lines: Vec<&str> = diff.split('\n').collect();
    let rows: Vec<Option<Row<'_>>> = lines.iter().map(|line| parse(line)).collect();
    let sign = |index: usize| rows.get(index).and_then(Option::as_ref).map(|row| row.sign);

    let mut output = Vec::new();
    let mut index = 0;
    while index < rows.len() {
        let Some(row) = &rows[index] else {
            output.push(Line::from(Span::styled(
                lines[index].to_owned(),
                color(' '),
            )));
            index += 1;
            continue;
        };
        let single = sign(index) == Some('-')
            && sign(index + 1) == Some('+')
            && sign(index + 2) != Some('+')
            && (index == 0 || sign(index - 1) != Some('-'));
        if single
            && let Some(added) = &rows[index + 1]
            && let Some(marked) = changed_words(row, added, color('-'), color('+'))
        {
            output.extend(marked);
            index += 2;
            continue;
        }
        let text = format!("{}{} {}", row.sign, row.number, row.content);
        output.push(Line::from(Span::styled(text, color(row.sign))));
        index += 1;
    }
    output
}

fn changed_words(
    removed: &Row<'_>,
    added: &Row<'_>,
    red: Style,
    green: Style,
) -> Option<[Line<'static>; 2]> {
    // 相同的缩进先拿掉，免得行首插入的词把它也算进改动里。
    let indent: usize = removed
        .content
        .chars()
        .zip(added.content.chars())
        .take_while(|(a, b)| a == b && a.is_whitespace())
        .map(|(a, _)| a.len_utf8())
        .sum();
    let start = |row: &Row<'_>, style| {
        let prefix = format!("{}{} {}", row.sign, row.number, &row.content[..indent]);
        vec![Span::styled(prefix, style)]
    };
    let mut before = start(removed, red);
    let mut after = start(added, green);
    let mark = |spans: &mut Vec<Span<'static>>, first: bool, value: &str, style: Style| {
        // 第一处改动开头的空白不反色。
        let blank = if first {
            value.len() - value.trim_start().len()
        } else {
            0
        };
        spans.push(Span::styled(value[..blank].to_owned(), style));
        spans.push(Span::styled(
            value[blank..].to_owned(),
            style.add_modifier(Modifier::REVERSED),
        ));
    };
    let mut first_removed = true;
    let mut first_added = true;
    let (old, new) = (&removed.content[indent..], &added.content[indent..]);
    for change in diff_words(old, new, MAX_MARKED_WORDS)? {
        if change.removed {
            mark(&mut before, first_removed, &change.value, red);
            first_removed = false;
        } else if change.added {
            mark(&mut after, first_added, &change.value, green);
            first_added = false;
        } else {
            before.push(Span::styled(change.value.clone(), red));
            after.push(Span::styled(change.value, green));
        }
    }
    Some([Line::from(before), Line::from(after)])
}
