//! 从一段 shell 文本里找出收不回来的命令。
//!
//! 只求认出常见写法，不求防住有意绕过。引号里的字、heredoc 的正文不当命令，例：
//!   echo "git push"            不算
//!   cat scripts/deploy.sh      不算，只是看
//!   cd x && git push | tail    算推送
//!   docker exec pg psql -c "UPDATE users …"   算改数据库
//!
//! Pi 的扩展 strict 用的是同一套，改了要两边一起改。

use crate::split::{DEEPEST, split};
use regex::Regex;
use std::sync::LazyLock;

/// 一条收不回来的命令。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Risk {
    /// 填进“要……”里，例：推送。
    pub(crate) kind: &'static str,
    /// 是哪一条，给用户看。
    pub(crate) command: String,
}

const LONGEST: usize = 300;

const PUSH: &str = "推送";
const DEPLOY: &str = "部署";
const INSTALL: &str = "安装或发布";
const DATABASE: &str = "改数据库";
const DISCARD: &str = "丢弃改动";
const REMOVE: &str = "删除目录";
const KILL: &str = "按名字结束进程";
const DESKTOP: &str = "重启桌面";
const LOGOUT: &str = "结束登录会话";
const REBOOT: &str = "关机或重启";
const SERVICE: &str = "停止或重启服务";
const CONTAINER: &str = "启停容器";
const PRUNE: &str = "清理 Docker";

/// 同一种只列第一条。
pub(crate) fn risks(script: &str) -> Vec<Risk> {
    let mut found: Vec<Risk> = Vec::new();
    let mut cwd: Option<String> = None;
    for simple in split(script) {
        let words = unwrapped(&simple.words);
        if words.first().is_some_and(|word| word == "cd") {
            let target = words.get(1).map_or("~", String::as_str);
            cwd = Some(resolved(target, cwd.as_deref()));
        }
        let around = Around {
            stdin: &simple.stdin,
            cwd: cwd.as_deref(),
            disposable: false,
            depth: 0,
        };
        if let Some(kind) = kind(words, around)
            && found.iter().all(|risk| risk.kind != kind)
        {
            let command = shortened(simple.text.trim());
            found.push(Risk { kind, command });
        }
    }
    found
}

fn shortened(text: &str) -> String {
    match text.char_indices().nth(LONGEST) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// 判断一条命令时，要知道的外面的情况。
#[derive(Clone, Copy)]
struct Around<'a> {
    /// heredoc 的正文。
    stdin: &'a str,
    /// 前面 cd 到的地方；没有 cd 过就不知道。
    cwd: Option<&'a str>,
    /// 外面几层里有测试用的容器或机器。
    disposable: bool,
    /// 套了几层，例：`ssh host "docker exec pg psql"` 里的 psql 是第 2 层。
    depth: usize,
}

impl Around<'_> {
    /// 往里一层；太深时没有。
    fn inside(self) -> Option<Self> {
        let depth = self.depth + 1;
        (depth <= DEEPEST).then_some(Self { depth, ..self })
    }

    /// 到容器或机器 `place` 里面。
    fn at(self, place: &str) -> Self {
        let disposable = self.disposable || disposable(place);
        Self { disposable, ..self }
    }

    /// 在测试用的容器里，或者参数里写着测试用的库、临时文件。
    fn throwaway(self, args: &[String]) -> bool {
        let words = args.iter().map(String::as_str);
        // 带空白的是 SQL，不是名字。
        let mut names = words.filter(|word| !word.contains(char::is_whitespace));
        self.disposable || names.any(disposable)
    }
}

fn kind(words: &[String], around: Around<'_>) -> Option<&'static str> {
    let (first, args) = words.split_first()?;
    let name = base_name(first);
    match name {
        "sh" | "bash" | "zsh" | "dash" | "ksh" => shell(args, around),
        "ssh" => {
            let (host, command) =
                args[options(args, "bcDEeFIiJLlmOopQRSWw", &[])..].split_first()?;
            script(&command.join(" "), around.at(host))
        }

        "git" => git(&args[options(args, "Cc", &[])..]),
        "docker" | "podman" => docker(args, around),
        "psql" | "mysql" | "mariadb" | "sqlite3" | "mongosh" | "redis-cli" => {
            let writes = if name == "redis-cli" {
                args.iter().any(|word| REDIS_WRITE.is_match(word))
            } else {
                SQL_WRITE.is_match(around.stdin) || args.iter().any(|word| SQL_WRITE.is_match(word))
            };
            (writes && !around.throwaway(args)).then_some(DATABASE)
        }

        "deploy.sh" => Some(DEPLOY),
        "make" if has(args, &["deploy"]) => Some(DEPLOY),
        "make" if has(args, &["install", "publish"]) => Some(INSTALL),
        "npm" | "pnpm" | "yarn" | "cargo" if args.first().is_some_and(|word| word == "publish") => {
            Some(INSTALL)
        }
        "kubectl" => {
            let changes = [
                "apply", "delete", "scale", "rollout", "patch", "replace", "edit",
            ];
            has(args, &changes).then_some(DEPLOY)
        }
        "systemctl" => {
            let ends = ["reboot", "poweroff", "suspend", "hibernate", "isolate"];
            let stops = ["stop", "restart", "reload", "disable", "mask", "kill"];
            let stops = has(args, &stops).then_some(SERVICE);
            has(args, &ends).then_some(REBOOT).or(stops)
        }

        "awesome" | "qtile" | "i3" | "sway" | "bspwm" | "openbox" | "dwm" => desktop(args),
        name if name.starts_with("xmonad") => desktop(args),
        "reboot" | "poweroff" | "shutdown" | "halt" => Some(REBOOT),
        "loginctl" => {
            let action = args.first()?;
            let ends = action.starts_with("terminate-") || action.starts_with("kill-");
            ends.then_some(LOGOUT)
        }
        "pkill" | "killall" => Some(KILL),
        "kill" => {
            let named = |word: &String| word.contains("$(pgrep") || word.contains("$(pidof");
            args.iter().any(named).then_some(KILL)
        }

        "rm" => {
            let recursive = |word: &String| word == "--recursive" || flag(word, "rR");
            let precious = |word: &String| {
                !word.starts_with('-') && !rebuildable(word, &resolved(word, around.cwd))
            };
            (args.iter().any(recursive) && args.iter().any(precious)).then_some(REMOVE)
        }
        _ => None,
    }
}

/// `bash x.sh` 看的是脚本名，`bash -c '…'` 看的是里面的命令。
fn shell(args: &[String], around: Around<'_>) -> Option<&'static str> {
    let command = args.iter().position(|word| {
        let letters = word.strip_prefix('-');
        letters.is_some_and(|letters| {
            letters.ends_with('c') && letters.chars().all(|letter| letter.is_ascii_alphanumeric())
        })
    });
    match command {
        Some(at) => script(args.get(at + 1)?, around),
        None => kind(unwrapped(&args[options(args, "", &[])..]), around.inside()?),
    }
}

/// 整段 shell 文本里的第一种。
fn script(text: &str, around: Around<'_>) -> Option<&'static str> {
    let around = around.inside()?;
    split(text).iter().find_map(|simple| {
        let stdin = format!("{}{}", simple.stdin, around.stdin);
        let around = Around {
            stdin: &stdin,
            ..around
        };
        kind(unwrapped(&simple.words), around)
    })
}

fn git(args: &[String]) -> Option<&'static str> {
    let (command, args) = args.split_first()?;
    let discards = match command.as_str() {
        "push" => return (!has(args, &["--dry-run", "-n"])).then_some(PUSH),
        "reset" => has(args, &["--hard"]),
        "checkout" => has(args, &["--", ".", "-f", "--force"]),
        "restore" => !has(args, &["--staged", "-S"]) || has(args, &["--worktree", "-W"]),
        "clean" => args.iter().any(|word| word == "--force" || flag(word, "f")),
        "stash" => has(args, &["drop", "clear"]),
        "branch" => has(args, &["-D"]),
        _ => false,
    };
    discards.then_some(DISCARD)
}

fn docker(args: &[String], around: Around<'_>) -> Option<&'static str> {
    const SHORT: &str = "uewfpH";
    const LONG: [&str; 8] = [
        "--user",
        "--env",
        "--workdir",
        "--file",
        "--project-name",
        "--profile",
        "--env-file",
        "--context",
    ];
    let command = |args| <[String]>::split_first(&args[options(args, SHORT, &LONG)..]);
    let (mut name, mut rest) = command(args)?;
    if name == "compose" {
        (name, rest) = command(rest)?;
    }
    if name == "exec" {
        let (container, inner) = command(rest)?;
        let found = kind(unwrapped(inner), around.at(container).inside()?)?;
        // 容器里的目录和进程重建就有。
        return Some(found).filter(|kind| ![REMOVE, KILL].contains(kind));
    }
    if around.throwaway(args) {
        return None;
    }
    let removes_volume = name == "volume" && rest.first().is_some_and(|word| word == "rm");
    if removes_volume || has(rest, &["prune"]) {
        return Some(PRUNE);
    }
    let moves = ["up", "down", "stop", "restart", "rm", "kill"];
    moves.contains(&name.as_str()).then_some(CONTAINER)
}

fn desktop(args: &[String]) -> Option<&'static str> {
    has(args, &["--replace", "--restart", "--exit"]).then_some(DESKTOP)
}

fn has(args: &[String], any: &[&str]) -> bool {
    args.iter().any(|word| any.contains(&word.as_str()))
}

/// 单横线的选项里有这几个字母之一，例：`-rf` 有 r。
fn flag(word: &str, letters: &str) -> bool {
    let Some(given) = word.strip_prefix('-') else {
        return false;
    };
    let given = given
        .chars()
        .take_while(|letter| letter.is_ascii_alphanumeric());
    given.into_iter().any(|letter| letters.contains(letter))
}

/// 去掉外面套的，例：`sudo -A timeout 60 git push` → `git push`。
fn unwrapped(words: &[String]) -> &[String] {
    const KEYWORDS: [&str; 14] = [
        "if", "then", "elif", "else", "while", "until", "do", "!", "{", "time", "exec", "command",
        "nohup", "setsid",
    ];
    let mut at = 0;
    while let Some(word) = words.get(at) {
        let short = match word.as_str() {
            "sudo" => "ugpCDhRT",
            "env" => "uCS",
            "nice" => "n",
            "timeout" => "ks",
            "stdbuf" => "",
            word if KEYWORDS.contains(&word) || assigns(word) => {
                at += 1;
                continue;
            }
            _ => return &words[at..],
        };
        // timeout 后面还有一个时长。
        let duration = usize::from(word == "timeout");
        at += 1 + options(&words[at + 1..], short, &[]) + duration;
    }
    &[]
}

/// 例：`WAIT=300`。
fn assigns(word: &str) -> bool {
    let letter = |letter: char| letter.is_ascii_alphanumeric() || letter == '_';
    word.split_once('=')
        .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(letter))
}

/// 开头有几个词是选项。`short` 和 `long` 是会吃掉下一个词的，例：`sudo -u root` 的 u。
fn options(words: &[String], short: &str, long: &[&str]) -> usize {
    let mut at = 0;
    while let Some(word) = words.get(at).filter(|word| word.starts_with('-')) {
        let mut letters = word[1..].chars();
        let single = letters.next().is_some_and(|letter| short.contains(letter));
        let takes = (single && letters.next().is_none()) || long.contains(&word.as_str());
        at += 1 + usize::from(takes);
    }
    at.min(words.len())
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

static SQL_WRITE: LazyLock<Regex> = LazyLock::new(|| {
    let statements = r#"UPDATE\s+[\w."]+\s+SET|DELETE\s+FROM|(?:INSERT|REPLACE)\s+INTO|(?:DROP|ALTER|CREATE)\s+(?:TABLE|DATABASE|SCHEMA|INDEX|ROLE|USER)|TRUNCATE"#;
    let calls = r"\.(?:insert|update|delete|replace|drop)\w*\(";
    // \b 只认 ASCII：中文紧挨着关键字时也算边界。
    let pattern = format!(r"(?i)(?-u:\b)(?:{statements})(?-u:\b)|{calls}");
    Regex::new(&pattern).expect("SQL pattern")
});

static REDIS_WRITE: LazyLock<Regex> = LazyLock::new(|| {
    let commands = r"FLUSH\w+|DEL|UNLINK|SET\w*|H(?:SET|DEL)\w*|[LR]PUSH|LREM|S(?:ADD|REM)|Z(?:ADD|REM)|RENAME\w*|P?EXPIRE\w*";
    Regex::new(&format!(r"(?i)^(?:{commands})$")).expect("Redis pattern")
});

/// 测试用的库和容器随便改，例：faketoken_test、/tmp/a.db、:memory:。
fn disposable(word: &str) -> bool {
    let mut parts = word.split(['/', '_', '.', ':', '-']);
    parts.any(|part| {
        let part = part.to_ascii_lowercase();
        matches!(part.as_str(), "test" | "tests" | "tmp" | "temp" | "memory")
    })
}

/// 例：cd /tmp/x 之后的 out 是 /tmp/x/out。
fn resolved(path: &str, cwd: Option<&str>) -> String {
    match cwd {
        Some(cwd) if !path.starts_with(['/', '~', '$']) => format!("{cwd}/{path}"),
        _ => path.to_owned(),
    }
}

/// 临时的，或者随时能重新生成的目录。变量当作临时目录，例：rm -rf "$T"；家目录除外。
/// `written` 是命令里写的，`path` 接上了前面 cd 到的地方。
fn rebuildable(written: &str, path: &str) -> bool {
    const REBUILT: [&str; 16] = [
        "target",
        "node_modules",
        "dist",
        "build",
        "out",
        "coverage",
        "__pycache__",
        ".cache",
        ".next",
        ".turbo",
        ".vite",
        ".venv",
        "venv",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
    ];
    // 例：build/warm-test 在 build 里面。绝对路径只看最后一段，前面的可能只是恰好叫这个名字。
    let rebuilt = |part: &str| REBUILT.contains(&part);
    let relative = !written.starts_with(['/', '~', '$']);
    let inside = relative && written.split('/').all(|part| part != "..");
    if rebuilt(base_name(path.trim_end_matches('/'))) || (inside && written.split('/').any(rebuilt))
    {
        return true;
    }
    let home = path.starts_with('~') || path.starts_with("$HOME") || path.starts_with("${HOME");
    let temporary = || path.split('/').any(|part| part == "tmp" || part == "temp");
    !home && (path.starts_with('$') || temporary())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_cannot_be_undone_and_ignores_talking_about_it() {
        let kinds = |script: &str| {
            let kinds: Vec<_> = risks(script).into_iter().map(|risk| risk.kind).collect();
            kinds.join("、")
        };
        for (script, expected) in [
            // 真实出过的三次事故
            (r#"pkill -u me -f "vmtoolsd -n vmusr" 2>&1; sleep 1"#, KILL),
            (
                "DISPLAY=:0 awesome -c rc.lua --replace > /tmp/a.log 2>&1 &",
                DESKTOP,
            ),
            (
                "cat > /tmp/pw/main.go <<'EOF'\npackage main\nEOF\nHASH=$(go run /tmp/pw/main.go x) && docker exec pg psql -U u -d app -c \"UPDATE users SET password_hash='$HASH'\"",
                DATABASE,
            ),
            // 做的
            ("cd x && git push origin main 2>&1 | tail -8", PUSH),
            ("git -C ../y -c a.b=c push", PUSH),
            (
                "sudo -u root timeout -k 5 60 bash scripts/deploy.sh",
                DEPLOY,
            ),
            ("WAIT=300 make deploy", DEPLOY),
            ("make verify && make install", INSTALL),
            (
                "docker exec -i pg sh -c 'psql -U \"$U\"' <<'SQL'\nDELETE FROM channels;\nSQL",
                DATABASE,
            ),
            ("redis-cli -n 3 DEL a", DATABASE),
            ("ssh -p 22 host 'systemctl restart nginx'", SERVICE),
            ("git checkout -- a.rs && git status", DISCARD),
            ("git restore a.rs", DISCARD),
            ("git clean -fd; git stash drop", DISCARD),
            ("kill -9 $(pgrep -x taffybar)", KILL),
            (r#"echo "$(git push)""#, PUSH),
            ("echo `git push`", PUSH),
            ("rm -rf ~/notes", REMOVE),
            ("rm -r tests /home/me/.ahx/memory", REMOVE),
            ("docker compose -f a.yml down", CONTAINER),
            ("docker system prune -f", PRUNE),
            ("make deploy; git push; git push", "部署、推送"),
            // 说的、看的，和随便动的
            (r#"echo "git push""#, ""),
            ("# git push\necho ok # make deploy", ""),
            (
                "sed -n '1,40p' scripts/deploy.sh; git add scripts/deploy.sh",
                "",
            ),
            (
                "git commit -F - <<'EOF'\n说明：git push 之前先 make install\nEOF",
                "",
            ),
            ("git push --dry-run", ""),
            (
                "git restore --staged a.rs; git checkout main; git stash; git branch -d x",
                "",
            ),
            (r#"docker exec pg psql -d app -c "SELECT * FROM users""#, ""),
            (
                r#"psql -d app_test -c "TRUNCATE users"; sqlite3 /tmp/a.db "DELETE FROM t""#,
                "",
            ),
            (r#"rm -rf target /tmp/x node_modules/ "$T"; rm a.txt"#, ""),
            ("cd /tmp/work && rm -rf state", ""),
            ("cd /repo && rm -rf build/warm-test", ""),
            ("rm -rf build/../src /srv/build/src", REMOVE),
            ("docker exec app sh -c 'rm -rf /var/lib/apt/lists/*'", ""),
            ("kill 1234; systemctl --user status x", ""),
        ] {
            assert_eq!(kinds(script), expected, "{script}");
        }
    }

    #[test]
    fn shows_only_the_command_that_matters() {
        let found = risks("cd /repo\nmake test && git push origin main 2>&1 | tail -3\necho done");
        assert_eq!(found[0].command, "git push origin main 2>&1");

        let long = format!("git push origin {}", "分支".repeat(400));
        assert_eq!(risks(&long)[0].command.chars().count(), LONGEST + 1);
    }

    /// 写得再怪也要很快说完，不能崩。
    #[test]
    fn odd_scripts_end_quickly() {
        for script in [
            "$(".repeat(50_000),
            "\"$(".repeat(50_000),
            "`".repeat(50_001),
            "<<EOF ".repeat(20_000) + "\n",
            "'".into(),
            "\\".into(),
            "cat <<EOF".into(),
            "a <<-'X".into(),
            "> <".into(),
            "sudo -u".into(),
            "timeout".into(),
            "bash -c".into(),
            "docker exec".into(),
            "sh ".repeat(20_000),
            "docker compose ".repeat(20_000),
            format!("{}git push", "docker exec x ".repeat(20_000)),
        ] {
            risks(&script);
        }
    }
}
