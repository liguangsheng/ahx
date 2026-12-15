//! 工具选择，规则同 Pi 1.9.0 的 `--tools`、`--exclude-tools`、`--no-tools` 与 `defaultTools`。
//! 纯函数：输入已注册的工具名和各处配置，输出选中的名字；执行交给 `ToolRegistry::retain`。

use std::fmt;

/// ahx 的内置默认：只读。Pi 默认是 read、bash、edit、write，这里故意不对齐，等安全模型定了再议。
pub(crate) const DEFAULT_TOOLS: [&str; 3] = ["read", "ls", "grep"];

/// 各处给出的选择；列表条目已按逗号拆开、去掉空白。
#[derive(Default)]
pub(crate) struct Choice<'a> {
    /// settings.toml 的 `default_tools`；None 表示没配。
    pub(crate) default_tools: Option<&'a [String]>,
    /// `-t` / `--tools`。
    pub(crate) tools: Option<&'a [String]>,
    /// `--exclude-tools`。
    pub(crate) exclude: &'a [String],
    /// `--no-tools`：默认选择变为空集。
    pub(crate) no_tools: bool,
    /// 设置里的 `allow_write = true` 或 `AHX_ALLOW_WRITE`：常驻配置，只把 write 加进默认选择。
    pub(crate) write_by_default: bool,
    /// 命令行上显式的 `--allow-write`：在 `--tools` 之后加上 write。
    pub(crate) allow_write: bool,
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

/// 求值顺序同 Pi 的 sdk.js，写权限按来源分层：
/// 默认选择（含常驻写权限）→ `--tools` → 命令行 `--allow-write` → `--exclude-tools`。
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
        check(registered, "default_tools", entries)?;
    }

    // 1. 默认选择：--no-tools 整个清空，包括常驻配置加上的 write。
    let base = if choice.no_tools {
        Vec::new()
    } else {
        let mut base = if let Some(entries) = choice.default_tools {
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
        // 常驻的写权限只是默认值：白名单式的 --tools 会取代它，--tools -write 能去掉它。
        if choice.write_by_default {
            add(&mut base, "write");
        }
        base
    };

    // 2. 全是增删条目时改默认选择，否则是白名单，取代它。
    let mut selected = match choice.tools {
        Some(entries) if entries.iter().any(|entry| is_modifier(entry)) => apply(base, entries),
        Some(entries) => expand(registered, entries),
        None => base,
    };

    // 3. 命令行上显式的 --allow-write 在 --tools 之后加上 write。
    if choice.allow_write {
        add(&mut selected, "write");
    }

    // 4. 剔除最后执行，对两种写权限都生效。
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

/// 白名单展开：名字原样保留，模式换成命中的已注册工具；重复的只留一个。
fn expand<'a>(registered: &[String], entries: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut names = Vec::new();
    for entry in entries {
        let hits: Vec<&String> = if entry.contains('*') {
            registered
                .iter()
                .filter(|name| matches(entry, name))
                .collect()
        } else {
            vec![entry]
        };
        for name in hits {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    names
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
fn matches(pattern: &str, name: &str) -> bool {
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

    // 按名字排序，只比较选中哪些。
    fn run(choice: Choice) -> Result<Vec<String>, SelectError> {
        let registered = list(&["ls", "read", "grep", "write"]);
        let mut names = select(&registered, &DEFAULT_TOOLS, &choice)?;
        names.sort();
        Ok(names)
    }

    fn set(names: &[&str]) -> Result<Vec<String>, SelectError> {
        let mut names = list(names);
        names.sort();
        Ok(names)
    }

    #[test]
    fn defaults_are_read_only() {
        assert_eq!(run(Choice::default()), set(&["read", "ls", "grep"]));
    }

    #[test]
    fn plain_list_replaces_the_defaults_and_accepts_patterns() {
        let only = |entries: &[&str]| {
            let entries = list(entries);
            run(Choice {
                tools: Some(&entries),
                ..Choice::default()
            })
        };
        assert_eq!(only(&["read"]), set(&["read"]));
        assert_eq!(only(&["re*"]), set(&["read"]));
        assert_eq!(only(&["*e*"]), set(&["read", "grep", "write"]));
        // 模式不命中不算错；空白名单就是不声明工具。
        assert_eq!(only(&["zz*"]), set(&[]));
        assert_eq!(only(&[]), set(&[]));

        // 白名单取代默认选择，不管它来自哪里。
        let (tools, defaults) = (list(&["ls"]), list(&["-ls"]));
        let replaced = Choice {
            tools: Some(&tools),
            default_tools: Some(&defaults),
            no_tools: true,
            ..Choice::default()
        };
        assert_eq!(run(replaced), set(&["ls"]));
    }

    #[test]
    fn plus_and_minus_edit_the_defaults_in_order() {
        let edit = |entries: &[&str]| {
            let entries = list(entries);
            run(Choice {
                tools: Some(&entries),
                ..Choice::default()
            })
        };
        let writable = run(Choice {
            allow_write: true,
            ..Choice::default()
        });
        assert_eq!(writable, set(&["read", "ls", "grep", "write"]));
        assert_eq!(edit(&["+write"]), writable);
        assert_eq!(edit(&["-grep", "+write"]), set(&["read", "ls", "write"]));
        assert_eq!(edit(&["+write", "-write"]), set(&["read", "ls", "grep"]));
    }

    #[test]
    fn mixed_lists_and_patterns_in_edits_are_rejected() {
        let tools = list(&["read", "+write"]);
        let mixed = run(Choice {
            tools: Some(&tools),
            ..Choice::default()
        });
        assert_eq!(mixed, Err(SelectError::Mixed));

        let tools = list(&["+wr*"]);
        let pattern = run(Choice {
            tools: Some(&tools),
            ..Choice::default()
        });
        assert!(
            matches!(pattern, Err(SelectError::Pattern { source: "--tools", entry }) if entry == "+wr*")
        );

        let defaults = list(&["-gr*"]);
        let setting = run(Choice {
            default_tools: Some(&defaults),
            ..Choice::default()
        });
        assert!(matches!(
            setting,
            Err(SelectError::Pattern {
                source: "default_tools",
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
                "default_tools",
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
                message.contains("'nope'") && message.contains("ls、read、grep、write"),
                "{message}"
            );
        }
        // 模式即使不命中也不报错。
        let unmatched = list(&["zz*"]);
        let excluded = run(Choice {
            exclude: &unmatched,
            ..Choice::default()
        });
        assert_eq!(excluded, set(&["read", "ls", "grep"]));
    }

    #[test]
    fn no_tools_empties_only_the_defaults() {
        let none = Choice {
            no_tools: true,
            ..Choice::default()
        };
        assert_eq!(run(none), set(&[]));

        let (tools, defaults) = (list(&["+read"]), list(&["ls", "grep"]));
        let edited = Choice {
            no_tools: true,
            tools: Some(&tools),
            default_tools: Some(&defaults),
            ..Choice::default()
        };
        assert_eq!(run(edited), set(&["read"]));
    }

    #[test]
    fn exclusion_runs_after_everything_including_allow_write() {
        let exclude = |entries: &[&str], allow_write: bool| {
            let entries = list(entries);
            run(Choice {
                exclude: &entries,
                allow_write,
                ..Choice::default()
            })
        };
        assert_eq!(exclude(&["write"], true), set(&["read", "ls", "grep"]));
        assert_eq!(exclude(&["re*"], false), set(&["ls", "grep"]));
        assert_eq!(exclude(&["*"], true), set(&[]));

        let (tools, excluded) = (list(&["+write"]), list(&["write"]));
        let added_then_removed = Choice {
            tools: Some(&tools),
            exclude: &excluded,
            ..Choice::default()
        };
        assert_eq!(run(added_then_removed), set(&["read", "ls", "grep"]));

        // 常驻写权限也一样被剔除。
        let persistent = Choice {
            exclude: &excluded,
            write_by_default: true,
            ..Choice::default()
        };
        assert_eq!(run(persistent), set(&["read", "ls", "grep"]));
    }

    #[test]
    fn exclude_entries_cannot_carry_prefixes() {
        for entry in ["-write", "+write", "-wr*"] {
            let entries = list(&[entry]);
            let error = run(Choice {
                exclude: &entries,
                allow_write: true,
                ..Choice::default()
            })
            .unwrap_err();
            assert_eq!(error, SelectError::Prefixed(entry.into()));
            assert!(error.to_string().contains(entry), "{error}");
        }
    }

    #[test]
    fn persistent_write_only_changes_the_default_selection() {
        // 设置里的 allow_write = true 与 AHX_ALLOW_WRITE 都是这一层。
        let with = |tools: Option<&[&str]>, no_tools: bool| {
            let tools = tools.map(list);
            run(Choice {
                tools: tools.as_deref(),
                no_tools,
                write_by_default: true,
                ..Choice::default()
            })
        };
        assert_eq!(with(None, false), set(&["read", "ls", "grep", "write"]));
        assert_eq!(with(Some(&["read"]), false), set(&["read"]));
        assert_eq!(with(None, true), set(&[]));
        assert_eq!(with(Some(&["-write"]), false), set(&["read", "ls", "grep"]));

        // 有 default_tools 时加在它的结果上。
        let defaults = list(&["ls"]);
        let layered = Choice {
            default_tools: Some(&defaults),
            write_by_default: true,
            ..Choice::default()
        };
        assert_eq!(run(layered), set(&["ls", "write"]));
    }

    #[test]
    fn command_line_allow_write_applies_after_tools() {
        let with = |tools: Option<&[&str]>, no_tools: bool| {
            let tools = tools.map(list);
            run(Choice {
                tools: tools.as_deref(),
                no_tools,
                allow_write: true,
                ..Choice::default()
            })
        };
        assert_eq!(with(Some(&["read"]), false), set(&["read", "write"]));
        assert_eq!(with(None, true), set(&["write"]));
        assert_eq!(
            with(Some(&["-write"]), false),
            set(&["read", "ls", "grep", "write"])
        );
    }

    #[test]
    fn default_tools_setting_follows_pi() {
        let setting = |entries: &[&str]| {
            let entries = list(entries);
            run(Choice {
                default_tools: Some(&entries),
                ..Choice::default()
            })
        };
        // 只有增删：在内置默认上改。
        assert_eq!(setting(&["-grep", "+write"]), set(&["read", "ls", "write"]));
        // 空列表：全部禁用。
        assert_eq!(setting(&[]), set(&[]));
        // 普通名字取代内置默认，再按顺序增删；设置里允许混用。
        assert_eq!(setting(&["ls", "+write", "-ls"]), set(&["write"]));
        assert_eq!(setting(&["re*"]), set(&["read"]));
        assert_eq!(setting(&["zz*"]), set(&[]));

        // 设置之后的 --tools 增删改的是设置的结果。
        let (defaults, tools) = (list(&["ls"]), list(&["+read"]));
        let layered = Choice {
            default_tools: Some(&defaults),
            tools: Some(&tools),
            ..Choice::default()
        };
        assert_eq!(run(layered), set(&["ls", "read"]));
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
