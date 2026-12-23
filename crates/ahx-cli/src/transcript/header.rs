//! 启动头：版本、载入了哪些内容和常用键。

use super::{
    Env,
    block::{Block, Gutter},
};
use crate::{
    text::{plain, width, wrap},
    theme::Token,
};
use ratatui::text::{Line, Span};

/// 标签和内容之间空几列。
const LABEL_GAP: usize = 3;

#[derive(Clone, Debug, Default)]
pub(crate) struct Header {
    pub(crate) context: Vec<String>,
    pub(crate) skills: Vec<String>,
    /// 从角色文件载入的子代理角色。
    pub(crate) roles: Vec<String>,
    /// 模型能用的工具，和启用的插件，例如 "todo v0.1.0"。
    pub(crate) tools: Vec<String>,
    pub(crate) plugins: Vec<String>,
}

/// 折叠时显示在一行里的键，和展开后逐行列出的键。
const KEYS: [(&str, &str); 5] = [
    ("escape", "interrupt"),
    ("ctrl+c/ctrl+d", "clear/exit"),
    ("/", "commands"),
    ("!", "bash"),
    ("ctrl+o", "more"),
];
const ALL_KEYS: [(&str, &str); 18] = [
    ("escape", "to interrupt"),
    ("escape twice", "to open session tree"),
    ("ctrl+c", "to clear"),
    ("ctrl+c twice", "to exit"),
    ("ctrl+z", "to suspend"),
    ("shift+tab", "to cycle thinking level"),
    ("ctrl+p/shift+ctrl+p", "to cycle models"),
    ("ctrl+l", "to select model"),
    ("ctrl+o", "to expand steps"),
    ("ctrl+t", "to toggle thinking"),
    ("ctrl+g", "for external editor"),
    ("ctrl+x", "to copy last reply"),
    ("ctrl+v", "to paste image or text"),
    ("/", "for commands"),
    ("!", "to run bash"),
    ("!!", "to run bash (no context)"),
    ("alt+enter", "to queue follow-up"),
    ("alt+up", "to edit all queued messages"),
];

impl Header {
    pub(super) fn render(&self, env: &Env<'_>) -> Vec<Line<'static>> {
        let theme = env.theme;
        let mut block = Block::new(theme, env.width);
        block.line(vec![
            Span::styled("ahx", theme.bold(Token::Accent)),
            Span::styled(
                format!(" v{}", env!("CARGO_PKG_VERSION")),
                theme.fg(Token::Dim),
            ),
        ]);
        self.sections(env, &mut block);
        block.gap();

        let hint = |(key, action): (&str, &str)| {
            [
                Span::styled(key.to_owned(), theme.fg(Token::Dim)),
                Span::styled(format!(" {action}"), theme.fg(Token::Muted)),
            ]
        };
        if env.open() {
            for key in ALL_KEYS {
                block.line(hint(key).to_vec());
            }
        } else {
            let mut line = Vec::new();
            for key in KEYS {
                if !line.is_empty() {
                    line.push(Span::styled(" · ", theme.fg(Token::Dim)));
                }
                line.extend(hint(key));
            }
            block.line(line);
        }
        block.finish(&Gutter::blank())
    }

    /// 标签一列、内容一列；展开时每项一行。
    fn sections(&self, env: &Env<'_>, block: &mut Block<'_>) {
        let sections = [
            ("Context", &self.context),
            ("Skills", &self.skills),
            ("Agents", &self.roles),
            ("Tools", &self.tools),
            ("Plugins", &self.plugins),
        ];
        let sections = sections.into_iter().filter(|(_, items)| !items.is_empty());
        let column = sections.clone().map(|(name, _)| width(name)).max();
        let Some(column) = column.map(|widest| widest + LABEL_GAP) else {
            return;
        };
        let theme = env.theme;
        block.gap();
        for (name, items) in sections {
            let lines = if env.open() {
                items.clone()
            } else {
                vec![items.join(" · ")]
            };
            let room = block.width().saturating_sub(column).max(1);
            let rows = lines.iter().flat_map(|line| {
                let line = Span::styled(plain(line), theme.fg(Token::Muted));
                wrap(&line.into(), room)
            });
            let mut label = Some(format!("{name:<column$}"));
            let rows: Vec<_> = rows
                .map(|mut row| {
                    let label = label.take().unwrap_or_else(|| " ".repeat(column));
                    row.spans
                        .insert(0, Span::styled(label, theme.fg(Token::Dim)));
                    row
                })
                .collect();
            block.rows(rows);
        }
    }
}
