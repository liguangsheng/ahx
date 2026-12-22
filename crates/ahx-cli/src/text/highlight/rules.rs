//! 语法标签到颜色的对照。
//!
//! 标签从外到内嵌套，例如属性里的字符串是 `source.rust meta.annotation.rust string.quoted.double.rust`。
//! Pi 用的 highlight.js 分得比较粗，许多地方要按词或者按位置再分一次。

use crate::theme::Token;
use Token::{
    Muted, SyntaxComment as Comment, SyntaxFunction as Function, SyntaxKeyword as Keyword,
    SyntaxNumber as Number, SyntaxOperator as Operator, SyntaxPunctuation as Punctuation,
    SyntaxString as Str, SyntaxType as Type, SyntaxVariable as Variable, Text,
};
use std::sync::OnceLock;
use syntect::parsing::Scope;

/// 词和颜色；全大写的词不分大小写，供 SQL 使用。
type Words = [(&'static [&'static str], Token)];

#[derive(Clone, Copy)]
enum Paint {
    Is(Token),
    /// 字母组成的运算符（`and`、`as`）算关键字，符号不上色。
    Word(Token, Token),
    /// 整段文字在表里的用前一种，其余用后一种。
    Either(&'static [&'static str], Token, Token),
    /// 逐词查表，查不到的用后一种。
    Table(&'static Words, Token),
    /// 路径的开头不上色，例如 `crate::a` 里的 `crate`。
    NotPath(Token),
    /// 只有行首的上色，例如 TOML 的键；写在 `{ }` 里的不上色。
    Leading(Token),
    /// 紧跟在 `)` 后面才上色，例如 `def f(x):` 的冒号。
    AfterParen(Token),
    /// 列出的词随外层，其余用这个颜色；列表为空时都随外层。
    Except(&'static [&'static str], Token),
}
use Paint::{AfterParen, Either, Except, Is, Leading, NotPath, Table, Word};

/// 出现在外层任何位置都生效，先于 `NESTED`。
const ANYWHERE: &[(&str, Token)] = &[
    ("meta.mapping.key.json", Variable),
    ("meta.return.type.ts", Function),
    ("string.regexp", Str),
    ("meta.preprocessor", Muted),
    ("meta.annotation.rust", Muted),
];

/// 从内到外逐个标签套用，每个标签取第一条匹配的，具体的排在前面。
/// 写成两个标签的，要求前一个正好是它的外层。`.ts` 的规则对 `.tsx` 同样有效。
const NESTED: &[(&str, Paint)] = &[
    ("comment.block.documentation.python", Is(Str)),
    ("comment", Is(Comment)),
    ("meta.interpolation", Is(Text)),
    ("meta.template.expression", Is(Text)),
    ("meta.diff.header", Is(Comment)),
    ("meta.diff.range", Is(Muted)),
    ("markup.inserted", Is(Token::ToolDiffAdded)),
    ("markup.deleted", Is(Token::ToolDiffRemoved)),
    ("punctuation.definition.tag", Is(Punctuation)),
    // 命令替换里的内容不算字符串，变量展开整段一个颜色。
    (
        "meta.group.expansion.command.parens punctuation.definition.variable",
        Is(Text),
    ),
    (
        "meta.group.expansion.arithmetic punctuation.definition.variable",
        Is(Text),
    ),
    (
        "meta.group.expansion.parameter.shell keyword.operator",
        Is(Variable),
    ),
    ("meta.group.expansion.parameter", Is(Variable)),
    ("meta.group.expansion", Is(Text)),
    ("punctuation.definition.variable", Is(Variable)),
    ("punctuation.separator.key-value.mapping.yaml", Is(Variable)),
    (
        "meta.function.parameters.python punctuation.section.parameters",
        Is(Function),
    ),
    (
        "punctuation.section.function.begin.python",
        AfterParen(Function),
    ),
    ("punctuation.separator.parameters.python", Is(Variable)),
    (
        "meta.function.parameters.default-value.python keyword.operator.assignment",
        Is(Variable),
    ),
    ("punctuation.section.inheritance.begin.python", Is(Type)),
    ("punctuation.section.inheritance.end.python", Is(Type)),
    ("punctuation.section.class.begin.python", Is(Type)),
    (
        "meta.parameters.ts punctuation.definition.parameters",
        Is(Function),
    ),
    (
        "meta.function.declaration.js punctuation.section.group",
        Is(Function),
    ),
    ("punctuation.separator.parameter", Is(Variable)),
    ("meta.parameters.ts", Is(Variable)),
    ("meta.mapping.key.js", Is(Variable)),
    ("meta.object-literal.key.ts punctuation.separator", Is(Text)),
    ("meta.object-literal.key.ts", Is(Variable)),
    ("entity.name.tag.toml", Leading(Variable)),
    ("entity.name.tag.yaml", Is(Variable)),
    ("entity.name.tag.css", Is(Text)),
    ("entity.name.tag.wildcard.css", Is(Text)),
    ("entity.name.tag", Is(Keyword)),
    ("entity.other.attribute-name.class.css", Is(Text)),
    ("entity.other.attribute-name.id.css", Is(Text)),
    ("entity.other.attribute-name", Is(Variable)),
    ("constant.character.entity", Is(Text)),
    ("constant.character", Is(Str)),
    (
        "constant.numeric.integer.decimal.file-descriptor.shell",
        Is(Text),
    ),
    ("constant.numeric", Is(Number)),
    ("constant.language.sql", Is(Keyword)),
    ("constant.boolean.sql", Is(Number)),
    ("constant.language", Is(Number)),
    ("constant.other.color", Is(Number)),
    ("storage.type.string", Is(Str)),
    ("string", Is(Str)),
    ("keyword.other.unit", Is(Number)),
    ("keyword.control.flow.return.shell", Is(Type)),
    ("storage.modifier.shell", Is(Type)),
    ("keyword.other.rust", NotPath(Keyword)),
    ("keyword.other.sql", Table(SQL_NAMES, Keyword)),
    ("keyword.operator.comparison.sql", Word(Keyword, Operator)),
    ("keyword.operator.type.ts", Except(&[], Text)),
    ("keyword.operator.type.annotation.ts", Except(&[], Text)),
    ("keyword.operator", Word(Keyword, Text)),
    ("keyword", Is(Keyword)),
    ("storage.modifier.lifetime", Is(Text)),
    ("storage.type.function.arrow", Is(Function)),
    (
        "storage.type.rust",
        Either(&["let", "Self", "const", "static"], Keyword, Type),
    ),
    ("storage.type.go", Is(Text)),
    ("storage.type.sql", Table(SQL_TYPES, Text)),
    ("storage.modifier.sql", Table(SQL_NAMES, Keyword)),
    ("storage", Is(Keyword)),
    (
        "support.type.rust",
        Either(&["Ok", "Err", "Some", "None"], Number, Type),
    ),
    ("support.type.builtin.go", Is(Keyword)),
    ("support.type.property-name", Is(Text)),
    ("support.type.custom-property", Is(Text)),
    ("support.type.primitive.ts", Except(&["unknown"], Type)),
    ("support.type.builtin.ts", Is(Number)),
    ("support.type.exception", Is(Text)),
    ("support.function.rust", Is(Text)),
    ("support.function.test", Either(&["test"], Type, Text)),
    ("support.function.double-brace", Is(Text)),
    ("support.function.ts", Either(SCRIPT_GLOBALS, Type, Text)),
    ("support.function.dom.ts", Is(Text)),
    ("support.function.math.ts", Is(Text)),
    ("support.function.console.ts", Is(Text)),
    ("support.function.json.ts", Is(Text)),
    ("support.function.builtin.js", Is(Text)),
    ("support.function", Is(Type)),
    ("support.macro.rust", Either(RUST_MACROS, Type, Text)),
    ("support.macro", Is(Type)),
    ("support.type", Is(Type)),
    ("support.class.js", Is(Text)),
    ("support.class", Is(Type)),
    ("support.constant.builtin.js", Is(Type)),
    ("support.constant.math.ts", Is(Type)),
    ("support.constant.json.ts", Is(Type)),
    // 有的语法把被调用的函数也标成函数名，Pi 只给定义处上色。
    ("meta.function-call entity.name.function", Is(Text)),
    ("entity.name.function.sql", Is(Text)),
    ("entity.name.function", Is(Function)),
    ("entity.name.class", Is(Function)),
    ("entity.name.struct", Is(Function)),
    ("entity.name.enum", Is(Function)),
    ("entity.name.trait", Is(Function)),
    ("entity.name.type.class", Is(Function)),
    ("entity.other.inherited-class.python", Is(Variable)),
    ("entity.other.inherited-class", Is(Function)),
    ("variable.annotation", Is(Muted)),
    ("variable.function.shell", Table(SHELL_WORDS, Text)),
    ("variable.language.blank", Is(Text)),
    ("variable.language.star", Is(Operator)),
    ("variable.language.python", Is(Text)),
    ("variable.language.rust", NotPath(Keyword)),
    ("variable.language", Is(Type)),
    ("variable.parameter.rust", Either(&["self"], Keyword, Text)),
    ("variable.parameter.option", Is(Text)),
    (
        "meta.function-call.arguments.python variable.parameter",
        Is(Text),
    ),
    ("variable.parameter", Is(Variable)),
    ("variable.other.readwrite.assignment.shell", Is(Text)),
    ("variable.other.readwrite.shell", Is(Variable)),
    ("meta.annotation", Is(Muted)),
];

/// 语法集没有标出来的词，按最外层的标签查。
const PLAIN: [(&str, &Words); 2] = [("source.rust", RUST_WORDS), ("source.sql", SQL_NAMES)];

const RUST_WORDS: &Words = &[
    (
        &[
            "String",
            "Vec",
            "Box",
            "Option",
            "Result",
            "str",
            "char",
            "bool",
            "Copy",
            "Send",
            "Sized",
            "Sync",
            "Drop",
            "Fn",
            "FnMut",
            "FnOnce",
            "ToOwned",
            "Clone",
            "Debug",
            "PartialEq",
            "PartialOrd",
            "Eq",
            "Ord",
            "AsRef",
            "AsMut",
            "Into",
            "From",
            "Default",
            "Iterator",
            "Extend",
            "IntoIterator",
            "DoubleEndedIterator",
            "ExactSizeIterator",
            "ToString",
        ],
        Type,
    ),
    (&["impl", "dyn", "const", "for", "where"], Keyword),
    (&["Ok", "Err", "Some", "None"], Number),
];

const RUST_MACROS: &[&str] = &[
    "assert!",
    "assert_eq!",
    "assert_ne!",
    "cfg!",
    "concat!",
    "debug_assert!",
    "debug_assert_eq!",
    "debug_assert_ne!",
    "env!",
    "eprintln!",
    "file!",
    "format!",
    "format_args!",
    "include_bytes!",
    "include_str!",
    "line!",
    "macro_rules!",
    "module_path!",
    "option_env!",
    "panic!",
    "print!",
    "println!",
    "select!",
    "stringify!",
    "try!",
    "unimplemented!",
    "unreachable!",
    "vec!",
    "write!",
    "writeln!",
];

const SCRIPT_GLOBALS: &[&str] = &[
    "clearInterval",
    "clearTimeout",
    "decodeURI",
    "decodeURIComponent",
    "encodeURI",
    "encodeURIComponent",
    "eval",
    "isFinite",
    "isNaN",
    "parseFloat",
    "parseInt",
    "require",
    "setInterval",
    "setTimeout",
];

const SHELL_WORDS: &Words = &[
    (&["true", "false"], Number),
    (&["test", "log", "pwd"], Type),
];

const SQL_NAMES: &Words = &[
    (&["INDEX", "KEY", "CASCADE", "RESTRICT", "IF"], Text),
    (
        &[
            "ON",
            "UNIQUE",
            "USING",
            "WHERE",
            "AND",
            "OR",
            "NOT",
            "IN",
            "AS",
            "SET",
            "VALUES",
            "PRIMARY",
            "REFERENCES",
            "CONSTRAINT",
            "CHECK",
            "TABLE",
            "EXISTS",
        ],
        Keyword,
    ),
];

const SQL_TYPES: &Words = &[(
    &[
        "BIGINT",
        "BINARY",
        "BLOB",
        "BOOLEAN",
        "CHAR",
        "CHARACTER",
        "CLOB",
        "DATE",
        "DEC",
        "DECIMAL",
        "DOUBLE",
        "FLOAT",
        "INT",
        "INTEGER",
        "INTERVAL",
        "NUMERIC",
        "PRECISION",
        "REAL",
        "ROW",
        "SMALLINT",
        "TIME",
        "TIMESTAMP",
        "VARCHAR",
        "VARYING",
    ],
    Type,
)];

struct Selector {
    outer: Option<Scope>,
    scope: Scope,
}

impl Selector {
    fn new(names: &str) -> Self {
        let scope = |name: &str| Scope::new(name).expect("scope names are valid");
        match names.split_once(' ') {
            Some((outer, inner)) => Self {
                outer: Some(scope(outer)),
                scope: scope(inner),
            },
            None => Self {
                outer: None,
                scope: scope(names),
            },
        }
    }

    /// `stack` 的最后一个是正在看的标签。
    fn matches(&self, stack: &[Scope]) -> bool {
        let Some((inner, outside)) = stack.split_last() else {
            return false;
        };
        self.scope.is_prefix_of(*inner)
            && self.outer.is_none_or(|outer| {
                outside
                    .last()
                    .is_some_and(|enclosing| outer.is_prefix_of(*enclosing))
            })
    }
}

struct Rules {
    anywhere: Vec<(Selector, Token)>,
    nested: Vec<(Selector, Paint)>,
    plain: Vec<(Selector, &'static Words)>,
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| Rules {
        anywhere: compile(ANYWHERE),
        nested: compile(NESTED),
        plain: compile(&PLAIN),
    })
}

fn compile<T: Copy>(rules: &[(&str, T)]) -> Vec<(Selector, T)> {
    let mut compiled = Vec::new();
    for (names, value) in rules {
        compiled.push((Selector::new(names), *value));
        if names.split(' ').any(|name| name.ends_with(".ts")) {
            let names = format!("{names} ").replace(".ts ", ".tsx ");
            compiled.push((Selector::new(names.trim_end()), *value));
        }
    }
    compiled
}

pub(super) fn warm_up() {
    rules();
}

/// 一行里标签相同的一段，以及它前后的文字。
pub(super) struct Fragment<'a> {
    pub(super) stack: &'a [Scope],
    pub(super) before: &'a str,
    pub(super) text: &'a str,
    pub(super) after: &'a str,
}

impl<'a> Fragment<'a> {
    /// 按颜色拆开，依次交给 `emit`。
    pub(super) fn paint(&self, mut emit: impl FnMut(&'a str, Token)) {
        let rules = rules();
        let depths = 1..=self.stack.len();
        let covered = rules.anywhere.iter().find(|(selector, _)| {
            depths
                .clone()
                .any(|end| selector.matches(&self.stack[..end]))
        });
        if let Some((_, token)) = covered {
            return emit(self.text, *token);
        }
        let text = self.text.trim();
        let paint = depths.rev().find_map(|end| {
            let stack = &self.stack[..end];
            let mut nested = rules.nested.iter();
            let (_, paint) = nested.find(|(selector, _)| selector.matches(stack))?;
            match paint {
                Except(words, _) if words.is_empty() || words.contains(&text) => None,
                paint => Some(*paint),
            }
        });
        let token = match paint {
            Some(Is(token) | Except(_, token)) => token,
            Some(Word(word, _)) if text.chars().all(char::is_alphabetic) => word,
            Some(Word(_, symbol)) => symbol,
            Some(Either(words, listed, _)) if words.contains(&text) => listed,
            Some(Either(_, _, other)) => other,
            Some(Table(table, other)) => return self.each_word(table, other, emit),
            Some(NotPath(_)) if self.after.starts_with("::") => Text,
            Some(NotPath(token)) => token,
            Some(Leading(token)) if self.before.trim().is_empty() => token,
            Some(AfterParen(token)) if self.before.ends_with(')') => token,
            Some(Leading(_) | AfterParen(_)) => Text,
            None => {
                let base = &self.stack[..self.stack.len().min(1)];
                let mut plain = rules.plain.iter();
                match plain.find(|(language, _)| language.matches(base)) {
                    Some((_, table)) => return self.each_word(table, Text, emit),
                    None => Text,
                }
            }
        };
        emit(self.text, token);
    }

    fn each_word(&self, table: &Words, other: Token, mut emit: impl FnMut(&'a str, Token)) {
        let part_of_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut rest = self.text;
        while let Some(first) = rest.chars().next() {
            let word = part_of_word(first);
            let end = rest.find(|c| part_of_word(c) != word).unwrap_or(rest.len());
            let (piece, tail) = rest.split_at(end);
            // `TIMESTAMPTZ` 会被拆成 `TIMESTAMP` 和 `TZ`，前一半不是完整的词。
            let whole = !tail.is_empty() || !self.after.starts_with(part_of_word);
            let same = |listed: &&str| {
                *listed == piece
                    || (listed.chars().all(|c| c.is_ascii_uppercase())
                        && listed.eq_ignore_ascii_case(piece))
            };
            let found = table.iter().find(|(words, _)| words.iter().any(same));
            emit(
                piece,
                found.filter(|_| whole).map_or(other, |(_, token)| *token),
            );
            rest = tail;
        }
    }
}
