//! Markdown 排版。段落、列表、表格和引用的版式同 Pi 的 `Markdown` 组件；
//! 代码块的围栏、标题的 `###` 这些记号默认不显示，要和 Pi 一样原样保留时用 [`Format::LITERAL`]。

mod autolink;
mod table;

use super::{Highlighter, width as width_of, wrap};
use crate::theme::{Theme, Token};
use comrak::{
    Arena, Options,
    nodes::{AstNode, ListType, NodeList, NodeValue, Sourcepos},
    parse_document,
};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

/// 分隔线再宽也只画这么长。
const MAX_RULE: usize = 80;

/// 一段 Markdown 的写法和正文样式。
#[derive(Clone, Copy, Default)]
pub(crate) struct Format {
    pub(crate) text: Style,
    /// 保留列表符号和反斜杠的原样，用于用户自己写的内容：`3) a` 不改成 `3. a`，`\*` 不去掉反斜杠。
    pub(crate) verbatim: bool,
    /// 保留代码围栏、`###` 和 `-`。不保留时代码块铺底色，这些行的底色写在行的样式里，由外面铺满。
    pub(crate) marks: bool,
}

impl Format {
    /// 用户自己写的内容。
    pub(crate) const LITERAL: Self = Self {
        text: Style::new(),
        verbatim: true,
        marks: true,
    };
    /// 和 Pi 一样保留记号。
    pub(crate) const MARKED: Self = Self {
        text: Style::new(),
        verbatim: false,
        marks: true,
    };
}

/// 排版一段 Markdown。流式追加时复用同一个值，已经上过色的代码行不再重算。
#[derive(Default)]
pub(crate) struct Markdown {
    code: Vec<Highlighter>,
}

impl Markdown {
    pub(crate) fn render(
        &mut self,
        text: &str,
        width: usize,
        format: Format,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        if text.trim().is_empty() {
            return Vec::new();
        }
        let source = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\t', "   ");
        let mut options = Options::default();
        options.extension.strikethrough = true;
        options.extension.table = true;
        options.extension.tasklist = true;
        options.extension.cjk_friendly_emphasis = true;
        options.render.escaped_char_spans = true;
        options.parse.escaped_char_spans = true;

        let arena = Arena::new();
        let root = parse_document(&arena, &source, &options);
        let mut layout = Layout {
            lines: source.split('\n').collect(),
            format,
            theme,
            code: &mut self.code,
            used: 0,
            containers: Vec::new(),
        };
        let rows = layout.blocks(root, width, format.text, true);
        let used = layout.used;
        self.code.truncate(used);
        rows.iter().flat_map(|row| wrap(row, width)).collect()
    }
}

/// 外层容器在每行开头占掉的部分，取段落原有缩进时要先去掉。
#[derive(Clone, Copy)]
enum Container {
    Quote,
    /// 列表项：符号所在的行，以及正文相对容器左边的列数。
    Item {
        line: usize,
        offset: usize,
    },
}

struct Layout<'a> {
    lines: Vec<&'a str>,
    format: Format,
    theme: &'a Theme,
    code: &'a mut Vec<Highlighter>,
    /// 已经用掉几个高亮器；第几个代码块就用第几个。
    used: usize,
    containers: Vec<Container>,
}

/// 块后面跟着什么，决定要不要补一空行。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// 没有后续，或者处在列表项里：不补。
    Nothing,
    /// 原文已经空行。
    Blank,
    List,
    Block,
}

impl<'a> Layout<'a> {
    /// 排出一个容器里的所有块。`spaced` 为假时（列表项里）只保留原文的空行，不另外补。
    fn blocks<'n>(
        &mut self,
        parent: &'n AstNode<'n>,
        width: usize,
        style: Style,
        spaced: bool,
    ) -> Vec<Line<'static>> {
        let children: Vec<_> = parent
            .children()
            .filter(|child| !self.hidden(child))
            .collect();
        let mut rows = Vec::new();
        for (index, node) in children.iter().enumerate() {
            let next = match children.get(index + 1) {
                None => Next::Nothing,
                Some(next) if self.blank_before(next) => Next::Blank,
                Some(_) if !spaced => Next::Nothing,
                Some(next) if matches!(next.data.borrow().value, NodeValue::List(_)) => Next::List,
                Some(_) => Next::Block,
            };
            rows.extend(self.block(node, width, style));
            let add = match next {
                Next::Nothing => false,
                Next::Blank => true,
                Next::List => !matches!(
                    node.data.borrow().value,
                    NodeValue::Paragraph | NodeValue::List(_) | NodeValue::HtmlBlock(_)
                ),
                Next::Block => !matches!(
                    node.data.borrow().value,
                    NodeValue::List(_) | NodeValue::HtmlBlock(_)
                ),
            };
            if add {
                rows.push(Line::default());
            }
        }
        rows
    }

    /// 只有注释的 HTML 块不显示，也不占空行。
    fn hidden<'n>(&self, node: &'n AstNode<'n>) -> bool {
        match &node.data.borrow().value {
            NodeValue::HtmlBlock(html) => without_comments(&html.literal).trim().is_empty(),
            _ => false,
        }
    }

    /// 这个块和前一个块之间原文是否有空行。引用里的空行写作 `>`。
    fn blank_before<'n>(&self, node: &'n AstNode<'n>) -> bool {
        let start = node.data.borrow().sourcepos.start.line;
        start >= 2
            && self
                .lines
                .get(start - 2)
                .is_some_and(|line| line.chars().all(|c| c.is_whitespace() || c == '>'))
    }

    fn block<'n>(
        &mut self,
        node: &'n AstNode<'n>,
        width: usize,
        style: Style,
    ) -> Vec<Line<'static>> {
        match &node.data.borrow().value {
            NodeValue::Paragraph => {
                let mut rows = self.inline(node, style);
                let start = node.data.borrow().sourcepos.start.line;
                if let Some(first) = rows.first_mut() {
                    self.indent(first, start, style);
                }
                rows
            }
            NodeValue::Heading(heading) => {
                let mut style = self.theme.bold(Token::MdHeading);
                if heading.level == 1 {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                let mut rows = self.inline(node, style);
                if heading.level >= 3
                    && self.format.marks
                    && let Some(first) = rows.first_mut()
                {
                    let prefix = format!("{} ", "#".repeat(heading.level.into()));
                    first.spans.insert(0, Span::styled(prefix, style));
                }
                rows
            }
            NodeValue::CodeBlock(code) => {
                let mut literal = code.literal.strip_suffix('\n').unwrap_or(&code.literal);
                // 流式输出时结尾围栏可能只到一半，不当作代码显示，免得写完时代码块变短。
                if code.fenced
                    && !code.closed
                    && let (body, last) = literal.rsplit_once('\n').unwrap_or(("", literal))
                    && !last.is_empty()
                    && last.len() < code.fence_length
                    && last.bytes().all(|byte| byte == code.fence_char)
                {
                    literal = body;
                }
                self.code_block(literal, &code.info)
            }
            NodeValue::List(list) => self.list(node, list, width, style, 0),
            NodeValue::BlockQuote => self.quote(node, width, style),
            NodeValue::Table(_) => self.table(node, width, style),
            NodeValue::ThematicBreak => vec![Line::from(Span::styled(
                "─".repeat(width.min(MAX_RULE)),
                self.theme.fg(Token::MdHr),
            ))],
            NodeValue::HtmlBlock(html) => without_comments(&html.literal)
                .trim()
                .split('\n')
                .map(|line| Line::from(Span::styled(line.to_owned(), style)))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn code_block(&mut self, code: &str, info: &str) -> Vec<Line<'static>> {
        let border = self.theme.fg(Token::MdCodeBlockBorder);
        if self.used == self.code.len() {
            self.code.push(Highlighter::default());
        }
        let highlighted = self.code[self.used].highlight(code, info, self.theme);
        self.used += 1;
        if !self.format.marks {
            let label = Line::styled(info.to_owned(), self.theme.fg(Token::Dim));
            let label = (!info.trim().is_empty()).then_some(label);
            let band = self.theme.bg(Token::ToolPendingBg);
            let rows = label.into_iter().chain(highlighted);
            return rows.map(|row| row.patch_style(band)).collect();
        }

        let mut rows = vec![Line::from(Span::styled(format!("```{info}"), border))];
        rows.extend(highlighted.into_iter().map(|mut line| {
            line.spans.insert(0, Span::raw("  "));
            line
        }));
        rows.push(Line::from(Span::styled("```", border)));
        rows
    }

    fn quote<'n>(
        &mut self,
        node: &'n AstNode<'n>,
        width: usize,
        style: Style,
    ) -> Vec<Line<'static>> {
        self.containers.push(Container::Quote);
        // 放不下边线和至少一列文字时不画边线，否则层层嵌套会越折越长。
        let rows = if width < 3 {
            self.blocks(node, width, style, true)
        } else {
            let quote = self.theme.fg(Token::MdQuote).add_modifier(Modifier::ITALIC);
            let mut inner = self.blocks(node, width - 2, Style::default(), true);
            while inner.last().is_some_and(|line| line.spans.is_empty()) {
                inner.pop();
            }
            inner
                .iter()
                .flat_map(|row| wrap(row, width - 2))
                .map(|mut row| {
                    for span in &mut row.spans {
                        span.style = quote.patch(span.style);
                    }
                    let border = Span::styled("│ ", self.theme.fg(Token::MdQuoteBorder));
                    row.spans.insert(0, border);
                    row
                })
                .collect()
        };
        self.containers.pop();
        rows
    }
}

/// 列表项的内容缩进和符号。
struct Marker {
    text: String,
    offset: usize,
}

impl<'a> Layout<'a> {
    fn list<'n>(
        &mut self,
        node: &'n AstNode<'n>,
        list: &NodeList,
        width: usize,
        style: Style,
        depth: usize,
    ) -> Vec<Line<'static>> {
        let indent = "    ".repeat(depth);
        let count = node.children().count();
        let mut rows = Vec::new();
        for (index, item) in node.children().enumerate() {
            let line = item.data.borrow().sourcepos.start.line;
            let marker = self.marker(line);
            let mut bullet = match list.list_type {
                _ if self.format.verbatim => format!("{} ", marker.text),
                ListType::Ordered => format!("{}. ", list.start + index),
                ListType::Bullet if self.format.marks => "- ".to_owned(),
                ListType::Bullet => "• ".to_owned(),
            };
            if let NodeValue::TaskItem(task) = &item.data.borrow().value {
                bullet.push_str(if task.symbol.is_some() {
                    "[x] "
                } else {
                    "[ ] "
                });
            }
            let hanging = Span::raw(format!("{indent}{}", " ".repeat(width_of(&bullet))));
            let first = [
                Span::raw(indent.clone()),
                Span::styled(bullet, self.theme.fg(Token::MdListBullet)),
            ];
            let room = width.saturating_sub(hanging.content.len()).max(1);

            self.containers.push(Container::Item {
                line,
                offset: marker.offset,
            });
            let before = rows.len();
            for (position, child) in item.children().enumerate() {
                if position > 0 && self.blank_before(child) {
                    rows.push(Line::default());
                }
                if let NodeValue::List(nested) = &child.data.borrow().value {
                    rows.extend(self.list(child, nested, width, style, depth + 1));
                    continue;
                }
                for row in self.block(child, room, style) {
                    for mut row in wrap(&row, room) {
                        if rows.len() == before {
                            row.spans.splice(0..0, first.clone());
                        } else {
                            row.spans.insert(0, hanging.clone());
                        }
                        rows.push(row);
                    }
                }
            }
            if rows.len() == before {
                rows.push(Line::from(first.to_vec()));
            }
            self.containers.pop();

            if !list.tight && index + 1 < count {
                rows.push(Line::default());
            }
        }
        rows
    }

    /// 从原文取列表符号，例如 `  3) text` 得到 `3)` 和偏移 5。
    fn marker(&self, line: usize) -> Marker {
        let rest = self.inside(line);
        let text = rest.trim_start();
        let marker = text.split(' ').next().unwrap_or_default();
        let content = text[marker.len()..].trim_start();
        let gap = text.len() - marker.len() - content.len();
        // 符号后超过 4 个空格的是缩进代码块，正文从第一个空格之后算起。
        let gap = if content.is_empty() || gap > 4 {
            1
        } else {
            gap
        };
        Marker {
            text: marker.to_owned(),
            offset: rest.len() - text.len() + marker.len() + gap,
        }
    }

    /// 去掉外层引用和列表缩进之后的一行原文。
    fn inside(&self, line: usize) -> &'a str {
        let mut rest = self.lines.get(line - 1).copied().unwrap_or_default();
        for container in &self.containers {
            rest = match *container {
                Container::Quote => match rest.trim_start().strip_prefix('>') {
                    Some(quoted) => quoted.strip_prefix(' ').unwrap_or(quoted),
                    None => rest,
                },
                Container::Item { line: own, offset } if own == line => {
                    rest.get(offset..).unwrap_or_default()
                }
                Container::Item { offset, .. } => {
                    let spaces = rest.len() - rest.trim_start_matches(' ').len();
                    &rest[spaces.min(offset)..]
                }
            };
        }
        rest
    }

    /// 解析时行首空格会丢掉，这里补回来，粘贴的代码和目录树才不会散。
    fn indent(&self, row: &mut Line<'static>, line: usize, style: Style) {
        let rest = self.inside(line);
        let spaces = rest.len() - rest.trim_start_matches(' ').len();
        if spaces > 0 {
            row.spans.insert(0, Span::styled(" ".repeat(spaces), style));
        }
    }
}

/// 行内文字的样式。
#[derive(Clone, Copy)]
struct Look {
    /// 所在块的样式，例如标题的颜色和粗体；行内代码和链接地址不受它影响。
    base: Style,
    /// 外层的粗体、斜体、删除线。
    marks: Modifier,
    in_link: bool,
}

impl Look {
    fn text(self) -> Style {
        self.base.add_modifier(self.marks)
    }

    fn colored(self, color: Style) -> Style {
        color.add_modifier(self.marks)
    }

    fn marked(self, modifier: Modifier) -> Self {
        Self {
            marks: self.marks | modifier,
            ..self
        }
    }
}

// 行内文字
impl Layout<'_> {
    /// 排出一段行内文字，软换行和硬换行都另起一行。
    fn inline<'n>(&self, node: &'n AstNode<'n>, base: Style) -> Vec<Line<'static>> {
        let look = Look {
            base,
            marks: Modifier::empty(),
            in_link: false,
        };
        let mut rows = vec![Line::default()];
        self.spans(node, look, &mut rows);
        rows
    }

    fn spans<'n>(&self, node: &'n AstNode<'n>, look: Look, rows: &mut Vec<Line<'static>>) {
        // 相邻的文字攒在一起再找裸链接，解析器可能在 `_` 等符号处把网址切开。
        let mut text = String::new();
        let mut after_comment = false;
        for child in node.children() {
            let data = child.data.borrow();
            match &data.value {
                NodeValue::Text(literal) => {
                    let literal = self.written(literal, data.sourcepos);
                    text.push_str(if after_comment {
                        literal.trim_start_matches(' ')
                    } else {
                        literal
                    });
                    after_comment = false;
                    continue;
                }
                NodeValue::Escaped => {
                    if self.format.verbatim {
                        text.push('\\');
                    }
                    text.push_str(&plain_text(child));
                    continue;
                }
                NodeValue::HtmlInline(html) if html.starts_with("<!--") => {
                    // `a <!-- 注释 --> b` 去掉注释后只留一个空格。
                    after_comment = text.is_empty() || text.ends_with(' ');
                    continue;
                }
                NodeValue::HtmlInline(html) => {
                    text.push_str(html);
                    continue;
                }
                _ => {}
            }
            self.flush(&mut text, look, rows);

            match &data.value {
                NodeValue::SoftBreak | NodeValue::LineBreak => {
                    let mut row = Line::default();
                    self.indent(&mut row, data.sourcepos.start.line + 1, look.text());
                    rows.push(row);
                }
                NodeValue::Code(code) => {
                    let style = look.colored(self.theme.fg(Token::MdCode));
                    push(rows, Span::styled(code.literal.clone(), style));
                }
                NodeValue::Emph => self.spans(child, look.marked(Modifier::ITALIC), rows),
                NodeValue::Strong => self.spans(child, look.marked(Modifier::BOLD), rows),
                NodeValue::Strikethrough if self.is_double_tilde(data.sourcepos) => {
                    self.spans(child, look.marked(Modifier::CROSSED_OUT), rows);
                }
                NodeValue::Strikethrough => {
                    push(rows, Span::styled("~", look.text()));
                    self.spans(child, look, rows);
                    push(rows, Span::styled("~", look.text()));
                }
                NodeValue::Link(link) => self.link(child, &link.url, look, rows),
                NodeValue::Image(_) => push(rows, Span::styled(plain_text(child), look.text())),
                _ => self.spans(child, look, rows),
            }
        }
        self.flush(&mut text, look, rows);
    }

    /// 解析器把 `~a~` 也当作删除线，这里只认 `~~a~~`。
    fn is_double_tilde(&self, position: Sourcepos) -> bool {
        self.lines
            .get(position.start.line - 1)
            .and_then(|line| line.get(position.start.column - 1..))
            .is_some_and(|rest| rest.starts_with("~~"))
    }

    fn flush(&self, text: &mut String, look: Look, rows: &mut Vec<Line<'static>>) {
        for (index, line) in std::mem::take(text).split('\n').enumerate() {
            if index > 0 {
                rows.push(Line::default());
            }
            if look.in_link {
                push(rows, Span::styled(line.to_owned(), look.text()));
                continue;
            }
            for piece in autolink::split(line) {
                let text = piece.text.to_owned();
                let Some(url) = piece.url else {
                    push(rows, Span::styled(text, look.text()));
                    continue;
                };
                push(rows, Span::styled(text, self.inside_link(look).text()));
                self.target(piece.text, &url, look, rows);
            }
        }
    }

    fn link<'n>(
        &self,
        node: &'n AstNode<'n>,
        url: &str,
        look: Look,
        rows: &mut Vec<Line<'static>>,
    ) {
        // 相对路径等打不开的链接不画成链接的样子。
        let opens = ["http:", "https:", "mailto:", "file:"]
            .iter()
            .any(|scheme| {
                url.get(..scheme.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(scheme))
            });
        let inner = if opens {
            self.inside_link(look)
        } else {
            Look {
                in_link: true,
                ..look
            }
        };
        self.spans(node, inner, rows);
        self.target(&plain_text(node), url, look, rows);
    }

    /// 正文有自己的颜色时（标题、用户消息）链接沿用它，只加下划线。
    fn inside_link(&self, look: Look) -> Look {
        Look {
            base: self.theme.fg(Token::MdLink).patch(look.base),
            marks: look.marks | Modifier::UNDERLINED,
            in_link: true,
        }
    }

    /// 文字里看不出地址时，在后面用括号写上。
    fn target(&self, text: &str, url: &str, look: Look, rows: &mut [Line<'static>]) {
        if text != url && url.strip_prefix("mailto:") != Some(text) {
            let style = look.colored(self.theme.fg(Token::MdLinkUrl));
            push(rows, Span::styled(format!(" ({url})"), style));
        }
    }

    /// 解析器会把 `&lt;` 换成 `<`，有这种写法时按原文显示。
    fn written<'t>(&'t self, literal: &'t str, position: Sourcepos) -> &'t str {
        let source = (position.start.line == position.end.line)
            .then(|| self.lines.get(position.start.line - 1))
            .flatten()
            .and_then(|line| line.get(position.start.column - 1..position.end.column));
        match source {
            Some(source)
                if source != literal
                    && let Some(first) = source.find('&')
                    && let Some(last) = source.rfind(';')
                    && literal.starts_with(&source[..first])
                    && literal.ends_with(&source[last + 1..]) =>
            {
                source
            }
            _ => literal,
        }
    }
}

fn push(rows: &mut [Line<'static>], span: Span<'static>) {
    if let Some(row) = rows.last_mut()
        && !span.content.is_empty()
    {
        row.spans.push(span);
    }
}

fn plain_text<'n>(node: &'n AstNode<'n>) -> String {
    node.descendants()
        .filter_map(|node| match &node.data.borrow().value {
            NodeValue::Text(text) => Some(text.to_string()),
            NodeValue::Code(code) => Some(code.literal.clone()),
            NodeValue::SoftBreak | NodeValue::LineBreak => Some(" ".to_owned()),
            _ => None,
        })
        .collect()
}

/// 去掉 HTML 注释；没写完的注释一直到结尾都算，流式输出时不会闪现。
fn without_comments(html: &str) -> String {
    let mut output = String::new();
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        output.push_str(&rest[..start]);
        rest = match rest[start..].find("-->") {
            Some(end) => &rest[start + end + 3..],
            None => "",
        };
    }
    output + rest
}
