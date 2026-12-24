//! 网页里的代码块。为了高亮和行号，各网站的写法很不一样：一行一个 `<div>`，行号单独一栏，
//! 或者夹在每一行前面。这里照浏览器显示的样子取出代码，行号和按钮不要。

use super::SKIPPED;
use htmd::{
    element_handler::{Element, HandlerResult, Handlers},
    node::Node,
};

/// 自己占几行的标签，前后各换一次行。
const BLOCKS: [&str; 10] = [
    "div", "p", "pre", "li", "ol", "ul", "tr", "table", "figure", "section",
];

pub(super) fn block(_: &dyn Handlers, element: &Element) -> Option<HandlerResult> {
    let mut code = String::new();
    read(element.node, &mut code);
    if is_numbers(element.node, &code) {
        return None;
    }
    // 不换行的空格抄到代码里会出错。
    let code = code.replace('\u{a0}', " ");
    let code = code.trim_end().trim_start_matches('\n');
    if code.is_empty() {
        return None;
    }

    let runs = code.split(|letter| letter != '`').map(str::len);
    let fence = "`".repeat(runs.max().unwrap_or(0).max(2) + 1);
    let language = language(element.node).unwrap_or_default();
    Some(format!("\n\n{fence}{language}\n{code}\n{fence}\n\n").into())
}

fn read(node: &Node<'_>, code: &mut String) {
    for child in node.children().iter() {
        if let Some(text) = child.text() {
            code.push_str(&text);
            continue;
        }
        let tag = child.tag_name().unwrap_or_default();
        // rustdoc 用 `data-nosnippet` 标出每行前面的行号。
        if tag == "button" || SKIPPED.contains(&tag) || child.attr("data-nosnippet").is_some() {
            continue;
        }
        if tag == "br" {
            code.push('\n');
        } else if BLOCKS.contains(&tag) {
            end_line(code);
            let start = code.len();
            read(&child, code);
            if is_numbers(&child, &code[start..]) {
                code.truncate(start);
            }
            end_line(code);
        } else {
            read(&child, code);
        }
    }
}

fn end_line(code: &mut String) {
    if !code.is_empty() && !code.ends_with('\n') {
        code.push('\n');
    }
}

/// 单独一栏的行号，例如 `<td class="gutter"><pre>1<br>2</pre></td>`。只看数字的话，会把 `seq 3`
/// 的输出也当成行号；只看名字的话，Prism 把 `line-numbers` 写在代码自己身上。
fn is_numbers(node: &Node<'_>, code: &str) -> bool {
    let mut lines = code.split_whitespace();
    if !lines.all(|line| line.parse::<u32>().is_ok()) {
        return false;
    }
    let named = |node: &Node<'_>| {
        ["class", "id"].iter().any(|key| {
            let name = node.attr(key);
            let name = name.as_deref().unwrap_or_default();
            let marks = ["gutter", "lineno", "line-number"];
            marks.iter().any(|mark| name.contains(mark))
        })
    };
    let parent = node.parent();
    let above = parent.as_ref().and_then(Node::parent);
    [Some(node), parent.as_ref(), above.as_ref()]
        .into_iter()
        .flatten()
        .any(named)
}

/// `<pre>` 或者里面的 `<code>` 写着的 `language-rust`。
fn language(pre: &Node<'_>) -> Option<String> {
    let named = |node: &Node<'_>| {
        let class = node.attr("class")?;
        let mut names = class.split_ascii_whitespace();
        let language = names.find_map(|name| name.strip_prefix("language-"))?;
        Some(language.to_owned())
    };
    let code = pre.find(|node| node.tag_name() == Some("code"));
    code.as_ref().and_then(named).or_else(|| named(pre))
}
