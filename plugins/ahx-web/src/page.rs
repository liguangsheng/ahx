//! 把取回来的东西变成能读的文字。

mod code;

use crate::driver::Fetched;
use encoding_rs::{Encoding, UTF_8};
use htmd::{
    HtmlToMarkdown,
    element_handler::{Element, HandlerResult, Handlers},
    options::{NestingDepthLimit, Options},
};

/// 再深的不要。转换是递归的，几千层就会把栈用完，整个程序就没了。
const MAX_DEPTH: usize = 400;

/// 没收尾的标签攒到这么多，后面的就不读了。解析器每遇到一个标签都要从里往外找一遍，一万层要半秒，
/// 五万层要二十秒；有的网站专门用这种网页对付抓取的程序。
const MAX_OPEN: usize = 5_000;

/// 不用收尾，或者经常不写收尾的标签。
const LOOSE: [&str; 33] = [
    "area", "base", "body", "br", "col", "colgroup", "dd", "dt", "embed", "head", "hr", "html",
    "img", "input", "li", "link", "meta", "optgroup", "option", "p", "param", "rp", "rt", "source",
    "tbody", "td", "tfoot", "th", "thead", "title", "tr", "track", "wbr",
];

/// 不是给人读的。
const SKIPPED: [&str; 6] = ["script", "style", "template", "svg", "iframe", "canvas"];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Content {
    Text {
        text: String,
        /// 从网页转来的，不是本来就是文字。
        converted: bool,
    },
    /// 图片、PDF 之类；写成文件时用这个扩展名。
    Binary { extension: String },
}

pub(crate) fn read(fetched: &Fetched) -> Content {
    let mut parts = fetched.content_type.split(';').map(str::trim);
    let kind = parts.next().unwrap_or_default().to_ascii_lowercase();
    let charset = parts.find_map(|part| charset(part.as_bytes()));
    let body = &fetched.body;
    if is_binary(&kind, body) {
        let extension = extension(&kind, fetched.url.path());
        return Content::Binary { extension };
    }

    let html = is_html(&kind, body);
    // 网页可以把编码写在开头的 `<meta>` 里。
    let declared = || charset_in(&body[..body.len().min(1024)]).filter(|_| html);
    let encoding = charset.or_else(declared).unwrap_or(UTF_8);
    let (text, ..) = encoding.decode(body);
    let text = match html {
        true => markdown(&text),
        false => text.into_owned(),
    };
    Content::Text {
        text: text.trim().to_owned(),
        converted: html,
    }
}

/// 写明了是文字的照文字读；没有写明的，不是 UTF-8 就不是文字。
fn is_binary(kind: &str, body: &[u8]) -> bool {
    let textual = kind.starts_with("text/")
        || ["json", "xml", "javascript", "yaml"]
            .iter()
            .any(|format| kind.ends_with(format));
    // PDF 里全是 ASCII 的也有。
    let pdf = body.starts_with(b"%PDF-");
    pdf || !textual && (body.contains(&0) || std::str::from_utf8(body).is_err())
}

fn is_html(kind: &str, body: &[u8]) -> bool {
    let start = body.trim_ascii_start();
    let start = start[..start.len().min(14)].to_ascii_lowercase();
    let looks = start.starts_with(b"<!doctype html") || start.starts_with(b"<html");
    matches!(kind, "text/html" | "application/xhtml+xml") || kind.is_empty() && looks
}

/// `charset=gbk` 或 `charset="gbk"` 里的编码。
fn charset(text: &[u8]) -> Option<&'static Encoding> {
    let name = text
        .get(..8)
        .filter(|key| key.eq_ignore_ascii_case(b"charset="));
    let name = name.and_then(|_| text.get(8..))?;
    let name = name
        .strip_prefix(b"\"")
        .or(name.strip_prefix(b"'"))
        .unwrap_or(name);
    let end = name.iter().position(|byte| b"\"' ;/>".contains(byte));
    Encoding::for_label(&name[..end.unwrap_or(name.len())])
}

fn charset_in(head: &[u8]) -> Option<&'static Encoding> {
    (0..head.len()).find_map(|at| charset(&head[at..]))
}

/// 例如 `pdf`、`png`；类型看不出来时用网址里的，都没有时是 `bin`。
fn extension(kind: &str, path: &str) -> String {
    let named = path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'));
    let named = named.map(|(_, extension)| extension.to_ascii_lowercase());
    let plain = |name: &String| (1..=5).contains(&name.len()) && is_plain(name);
    let listed = match kind {
        "image/jpeg" => Some("jpg"),
        "image/png" | "image/gif" | "image/webp" | "application/pdf" | "application/zip" => {
            kind.split_once('/').map(|(_, name)| name)
        }
        _ => None,
    };
    let listed = listed.map(str::to_owned);
    listed.or(named.filter(plain)).unwrap_or("bin".into())
}

fn is_plain(name: &str) -> bool {
    name.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// 嵌套还正常的部分，多半就是全部。
fn sane(html: &str) -> &str {
    let mut open: usize = 0;
    let mut at = 0;
    while let Some(tag) = html[at..].find('<').map(|found| at + found) {
        at = tag + 1;
        let rest = &html[at..];
        if rest.starts_with("!--") {
            at += rest.find("-->").unwrap_or(rest.len());
            continue;
        }
        let closes = rest.starts_with('/');
        let name = &rest[usize::from(closes)..];
        let end = name.find(|letter: char| !letter.is_ascii_alphanumeric());
        let name = name[..end.unwrap_or(name.len())].to_ascii_lowercase();
        if !name.starts_with(|first: char| first.is_ascii_alphabetic()) || LOOSE.contains(&&*name) {
            continue;
        }
        if closes {
            open = open.saturating_sub(1);
        } else if matches!(&*name, "script" | "style") {
            // 里面的小于号不是标签。
            at += closing(rest, &name);
        } else if !rest.split('>').next().is_some_and(|tag| tag.ends_with('/')) {
            open += 1;
            if open > MAX_OPEN {
                return &html[..tag];
            }
        }
    }
    html
}

/// `name` 的收尾标签在哪里，没有时是末尾。
fn closing(html: &str, name: &str) -> usize {
    let mut at = 0;
    while let Some(found) = html[at..].find("</") {
        at += found + 2;
        let found = html.as_bytes().get(at..at + name.len());
        if found.is_some_and(|found| found.eq_ignore_ascii_case(name.as_bytes())) {
            return at + name.len();
        }
    }
    html.len()
}

fn markdown(html: &str) -> String {
    let options = Options {
        // 补空格只为了好看，一个很宽的格子会让每一行都多出上万个。
        pad_table_cells: false,
        ul_bullet_spacing: 1,
        ol_number_spacing: 1,
        nesting_depth_limit: NestingDepthLimit::Omit(MAX_DEPTH),
        ..Options::default()
    };
    let converter = HtmlToMarkdown::builder()
        .options(options)
        .skip_tags(SKIPPED.to_vec())
        .add_handler(vec!["img"], image)
        .add_handler(vec!["pre"], code::block)
        // 这里不跑 JavaScript，`<noscript>` 里的才是给我们看的。
        .scripting_enabled(false)
        .build();
    converter.convert(sane(html)).unwrap_or_default()
}

/// 图片的内容直接写在网址里时，只留说明：一张就有几十万字。
fn image(handlers: &dyn Handlers, element: &Element) -> Option<HandlerResult> {
    let source = element.node.attr("src");
    if source.is_some_and(|source| source.starts_with("data:")) {
        return element.node.attr("alt").map(|text| (&*text).into());
    }
    handlers.fallback(element)
}

#[cfg(test)]
mod tests;
