//! 工具选择，规则同 Pi 1.9.0 的 `--tools`、`--exclude-tools`、`--no-tools` 与 `defaultTools`。
//! 纯函数：输入已注册的工具名和各处配置，输出选中的名字；执行交给 `ToolRegistry::retain`。

use std::fmt;

/// 内置默认，同 Pi 的 DEFAULT_TOOL_NAMES。
pub(crate) const DEFAULT_TOOLS: [&str; 4] = ["read", "bash", "edit", "write"];

/// Pi 注册工具的顺序，决定模式条目展开后的顺序。
const CANONICAL_ORDER: [&str; 7] = ["read", "bash", "edit", "write", "grep", "find", "ls"];

/// 各处给出的选择；列表条目已按逗号拆开、去掉空白。
#[derive(Default)]
pub(crate) struct Choice<'a> {
    /// settings.json 的 `defaultTools`；None 表示没配。
    pub(crate) default_tools: Option<&'a [String]>,
    /// `-t` / `--tools`。
    pub(crate) tools: Option<&'a [String]>,
    /// `--exclude-tools`。
    pub(crate) exclude: &'a [String],
    /// `--no-tools`：默认选择变为空集。
    pub(crate) no_tools: bool,
}

impl Choice<'_> {
    /// 明确说了不要 `name`：剔除了它，或者写了 `-名字`。
    pub(crate) fn excludes(&self, name: &str) -> bool {
        let mut listed = self.default_tools.into_iter().chain(self.tools).flatten();
        listed.any(|entry| entry.strip_prefix('-') == Some(name))
            || self.exclude.iter().any(|pattern| matches(pattern, name))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SelectError {
    /// `--tools` 把名字和 `+名字` / `-名字` 混在一起。
    Mixed,
    /// `+名字` / `-名字` 里出现了模式。
    Pattern { source: &'static str, entry: String },
    /// `--exclude-tools` 的条目带了 `+` / `-`：剔除没有增删语义，忽略它会让人以为已经排除。
    Prefixed(String),
    /// 确切名字不是已注册的工具。模式不匹配任何工具不算错。
    Unknown {
        source: &'static str,
        name: String,
        registered: Vec<String>,
    },
}

impl fmt::Display for SelectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mixed => write!(f, "--tools：工具名不能和 +名字 / -名字 混用"),
            Self::Pattern { source, entry } => {
                write!(
                    f,
                    "{source}：+名字 / -名字 只接受确切的工具名，不接受模式：{entry}"
                )
            }
            Self::Prefixed(entry) => write!(
                f,
                "--exclude-tools：只接受工具名或模式，不能带 + / - 前缀：{entry}"
            ),
            Self::Unknown {
                source,
                name,
                registered,
            } => write!(
                f,
                "{source}：未知工具 '{name}'；可用：{}",
                registered.join("、")
            ),
        }
    }
}

impl std::error::Error for SelectError {}

/// `--tools a, b,,c` → ["a", "b", "c"]：同 Pi，去掉空白和空条目。
pub(crate) fn split(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 求值顺序同 Pi 的 sdk.js：默认选择 → `--tools` → `--exclude-tools`。
pub(crate) fn select(
    registered: &[String],
    defaults: &[&str],
    choice: &Choice,
) -> Result<Vec<String>, SelectError> {
    if let Some(entries) = choice.tools {
        let modifiers = entries.iter().filter(|entry| is_modifier(entry)).count();
        if modifiers > 0 && modifiers < entries.len() {
            return Err(SelectError::Mixed);
        }
        check(registered, "--tools", entries)?;
    }
    if let Some(entry) = choice.exclude.iter().find(|entry| is_modifier(entry)) {
        return Err(SelectError::Prefixed(entry.clone()));
    }
    check(registered, "--exclude-tools", choice.exclude)?;
    if let Some(entries) = choice.default_tools {
        check(registered, "defaultTools", entries)?;
    }

    let base = if choice.no_tools {
        Vec::new()
    } else if let Some(entries) = choice.default_tools {
        // 普通名字取代内置默认，再按顺序增删；只有增删条目时改内置默认。空列表就是空集。
        let plain: Vec<&String> = entries.iter().filter(|entry| !is_modifier(entry)).collect();
        let base = if plain.is_empty() && !entries.is_empty() {
            defaults.iter().map(|name| (*name).to_owned()).collect()
        } else {
            expand(registered, plain)
        };
        apply(base, entries)
    } else {
        defaults.iter().map(|name| (*name).to_owned()).collect()
    };

    // 全是增删条目时改默认选择，否则是白名单，取代它。
    let mut selected = match choice.tools {
        Some(entries) if entries.iter().any(|entry| is_modifier(entry)) => apply(base, entries),
        Some(entries) => expand(registered, entries),
        None => base,
    };

    // 剔除最后执行。
    selected.retain(|name| !choice.exclude.iter().any(|entry| matches(entry, name)));
    Ok(selected)
}

fn is_modifier(entry: &str) -> bool {
    entry.starts_with('+') || entry.starts_with('-')
}

fn add(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|known| known == name) {
        names.push(name.to_owned());
    }
}

/// 增删条目只接受确切名字；确切名字必须已注册，模式不检查是否命中。
fn check(
    registered: &[String],
    source: &'static str,
    entries: &[String],
) -> Result<(), SelectError> {
    for entry in entries {
        let name = if is_modifier(entry) {
            if entry.contains('*') {
                return Err(SelectError::Pattern {
                    source,
                    entry: entry.clone(),
                });
            }
            &entry[1..]
        } else if entry.contains('*') {
            continue;
        } else {
            entry.as_str()
        };
        if !registered.iter().any(|known| known == name) {
            return Err(SelectError::Unknown {
                source,
                name: name.to_owned(),
                registered: registered.to_vec(),
            });
        }
    }
    Ok(())
}

/// 白名单展开，顺序同 Pi：先按给出的顺序放确切名字，再按注册顺序放模式命中的工具。
/// 例如 `--tools 'gr*,read'` 得到 read、grep。重复的只留一个。
fn expand<'a>(registered: &[String], entries: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let entries: Vec<&String> = entries.into_iter().collect();
    let mut names = Vec::new();
    for entry in &entries {
        if !entry.contains('*') && registered.iter().any(|name| name == *entry) {
            add(&mut names, entry);
        }
    }
    for entry in &entries {
        if !entry.contains('*') {
            continue;
        }
        for name in canonical(registered) {
            if matches(entry, name) {
                add(&mut names, name);
            }
        }
    }
    names
}

/// 已注册工具按 Pi 的注册顺序排列；不在表里的排在后面，保持注册先后。
fn canonical(registered: &[String]) -> Vec<&String> {
    let mut ordered: Vec<&String> = CANONICAL_ORDER
        .iter()
        .filter_map(|name| registered.iter().find(|known| known == name))
        .collect();
    ordered.extend(
        registered
            .iter()
            .filter(|name| !CANONICAL_ORDER.contains(&name.as_str())),
    );
    ordered
}

/// `+名字` 没有时追加，`-名字` 有时移除，按条目顺序；其余条目忽略。同 Pi 的 applyToolModifiers。
fn apply(mut names: Vec<String>, entries: &[String]) -> Vec<String> {
    for entry in entries {
        if let Some(name) = entry.strip_prefix('+') {
            add(&mut names, name);
        } else if let Some(name) = entry.strip_prefix('-') {
            names.retain(|known| known != name);
        }
    }
    names
}

/// `*` 匹配任意字符（含空串），其余字符原样比较，整串匹配、区分大小写，同 Pi。
/// 例如 "re*" 匹配 "read"，"*e*" 匹配 read、grep、write。Pi 不支持 `?` 和 `[...]`，所以不用通用 glob 库。
pub(crate) fn matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(mut rest) = parts.next().and_then(|head| name.strip_prefix(head)) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(tail) = parts.pop() else {
        // 没有 `*`：必须完全相同。
        return rest.is_empty();
    };
    for part in parts {
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.len() >= tail.len() && rest.ends_with(tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    fn registered() -> Vec<String> {
        list(&["ls", "read", "grep", "write", "edit", "find", "bash"])
    }

    /// 选中哪些、按什么顺序，都照原样返回。
    fn run(choice: Choice) -> Result<Vec<String>, SelectError> {
        select(&registered(), &DEFAULT_TOOLS, &choice)
    }

    fn pick(entries: &[&str]) -> Result<Vec<String>, SelectError> {
        let entries = list(entries);
        run(Choice {
            tools: Some(&entries),
            ..Choice::default()
        })
    }

    fn setting(entries: &[&str]) -> Result<Vec<String>, SelectError> {
        let entries = list(entries);
        run(Choice {
            default_tools: Some(&entries),
            ..Choice::default()
        })
    }

    #[test]
    fn defaults_match_pi_tool_names() {
        assert_eq!(
            run(Choice::default()).unwrap(),
            ["read", "bash", "edit", "write"]
        );
    }

    #[test]
    fn allowlist_keeps_pi_order() {
        // 确切名字按给出顺序。
        assert_eq!(pick(&["write", "read"]).unwrap(), ["write", "read"]);
        // 模式命中的工具按 Pi 的注册顺序排在确切名字之后。
        assert_eq!(pick(&["gr*", "read"]).unwrap(), ["read", "grep"]);
        assert_eq!(pick(&["re*"]).unwrap(), ["read"]);
        assert_eq!(
            pick(&["*"]).unwrap(),
            ["read", "bash", "edit", "write", "grep", "find", "ls"]
        );
        // 模式不命中不算错；空白名单就是不声明工具。
        assert_eq!(pick(&["zz*"]).unwrap(), Vec::<String>::new());
        assert_eq!(pick(&[]).unwrap(), Vec::<String>::new());

        // 白名单取代默认选择，不管它来自哪里。
        let (tools, defaults) = (list(&["ls"]), list(&["-ls"]));
        assert_eq!(
            run(Choice {
                tools: Some(&tools),
                default_tools: Some(&defaults),
                no_tools: true,
                ..Choice::default()
            })
            .unwrap(),
            ["ls"]
        );
    }

    #[test]
    fn plus_and_minus_edit_the_defaults_in_order() {
        assert_eq!(
            pick(&["+find", "-bash"]).unwrap(),
            ["read", "edit", "write", "find"]
        );
        assert_eq!(pick(&["-bash"]).unwrap(), ["read", "edit", "write"]);
        // 已有的名字不重复、也不改位置。
        assert_eq!(pick(&["+bash"]).unwrap(), ["read", "bash", "edit", "write"]);
        assert_eq!(
            pick(&["+write", "-write"]).unwrap(),
            ["read", "bash", "edit"]
        );
    }

    #[test]
    fn mixed_lists_and_patterns_in_edits_are_rejected() {
        let tools = list(&["read", "+write"]);
        assert_eq!(
            run(Choice {
                tools: Some(&tools),
                ..Choice::default()
            }),
            Err(SelectError::Mixed)
        );

        let tools = list(&["+wr*"]);
        assert!(matches!(
            run(Choice {
                tools: Some(&tools),
                ..Choice::default()
            }),
            Err(SelectError::Pattern { source: "--tools", entry }) if entry == "+wr*"
        ));

        let defaults = list(&["-gr*"]);
        assert!(matches!(
            run(Choice {
                default_tools: Some(&defaults),
                ..Choice::default()
            }),
            Err(SelectError::Pattern {
                source: "defaultTools",
                ..
            })
        ));
    }

    #[test]
    fn unknown_exact_names_fail_in_every_source() {
        let nope = list(&["nope"]);
        let plus = list(&["+nope"]);
        let cases = [
            (
                "--tools",
                Choice {
                    tools: Some(&nope),
                    ..Choice::default()
                },
            ),
            (
                "--tools",
                Choice {
                    tools: Some(&plus),
                    ..Choice::default()
                },
            ),
            (
                "--exclude-tools",
                Choice {
                    exclude: &nope,
                    ..Choice::default()
                },
            ),
            (
                "defaultTools",
                Choice {
                    default_tools: Some(&nope),
                    ..Choice::default()
                },
            ),
        ];
        for (expected, choice) in cases {
            let error = run(choice).unwrap_err();
            assert!(
                matches!(&error, SelectError::Unknown { source, name, .. } if *source == expected && name == "nope"),
                "{error:?}"
            );
            let message = error.to_string();
            assert!(
                message.contains("'nope'") && message.contains("bash") && message.contains("find"),
                "{message}"
            );
        }
        // 模式即使不命中也不报错。
        let unmatched = list(&["zz*"]);
        assert_eq!(
            run(Choice {
                exclude: &unmatched,
                ..Choice::default()
            })
            .unwrap(),
            ["read", "bash", "edit", "write"]
        );
    }

    #[test]
    fn no_tools_empties_only_the_defaults() {
        assert_eq!(
            run(Choice {
                no_tools: true,
                ..Choice::default()
            })
            .unwrap(),
            Vec::<String>::new()
        );

        let (tools, defaults) = (list(&["+read"]), list(&["ls", "grep"]));
        assert_eq!(
            run(Choice {
                no_tools: true,
                tools: Some(&tools),
                default_tools: Some(&defaults),
                ..Choice::default()
            })
            .unwrap(),
            ["read"]
        );
    }

    #[test]
    fn exclusion_runs_after_tool_selection() {
        let exclude = |entries: &[&str]| {
            let entries = list(entries);
            run(Choice {
                exclude: &entries,
                ..Choice::default()
            })
        };
        assert_eq!(exclude(&["write"]).unwrap(), ["read", "bash", "edit"]);
        assert_eq!(exclude(&["re*"]).unwrap(), ["bash", "edit", "write"]);
        assert_eq!(exclude(&["*"]).unwrap(), Vec::<String>::new());

        let (tools, excluded) = (list(&["+find"]), list(&["find"]));
        assert_eq!(
            run(Choice {
                tools: Some(&tools),
                exclude: &excluded,
                ..Choice::default()
            })
            .unwrap(),
            ["read", "bash", "edit", "write"]
        );
    }

    #[test]
    fn exclude_entries_cannot_carry_prefixes() {
        for entry in ["-write", "+write", "-wr*"] {
            let entries = list(&[entry]);
            let error = run(Choice {
                exclude: &entries,
                ..Choice::default()
            })
            .unwrap_err();
            assert_eq!(error, SelectError::Prefixed(entry.into()));
            assert!(error.to_string().contains(entry), "{error}");
        }
    }

    #[test]
    fn default_tools_setting_follows_pi() {
        // 只有增删：在内置默认上改。
        assert_eq!(
            setting(&["-bash", "+find"]).unwrap(),
            ["read", "edit", "write", "find"]
        );
        // 空列表：全部禁用。
        assert_eq!(setting(&[]).unwrap(), Vec::<String>::new());
        // 普通名字取代内置默认，再按顺序增删；设置里允许混用。
        assert_eq!(setting(&["ls", "+find", "-ls"]).unwrap(), ["find"]);
        assert_eq!(setting(&["re*"]).unwrap(), ["read"]);
        assert_eq!(setting(&["zz*"]).unwrap(), Vec::<String>::new());

        // 设置之后的 --tools 增删改的是设置的结果。
        let (defaults, tools) = (list(&["ls"]), list(&["+read"]));
        assert_eq!(
            run(Choice {
                default_tools: Some(&defaults),
                tools: Some(&tools),
                ..Choice::default()
            })
            .unwrap(),
            ["ls", "read"]
        );
    }

    #[test]
    fn lists_are_split_like_pi() {
        assert_eq!(split(" read , ,ls,"), ["read", "ls"]);
        assert!(split("").is_empty());
    }

    #[test]
    fn star_is_the_only_wildcard() {
        assert!(matches("re*", "read"));
        assert!(matches("*e*", "grep"));
        assert!(matches("*", ""));
        assert!(matches("read", "read"));
        assert!(!matches("read", "reads"));
        assert!(!matches("a*a", "a"));
        // `?` 与 `[...]` 按字面比较。
        assert!(!matches("r?ad", "read"));
        assert!(matches("r?a*", "r?ad"));
    }
}
