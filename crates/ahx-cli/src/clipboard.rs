//! 系统剪贴板，用桌面自带的命令行工具读写；没有桌面时交给终端写（OSC 52）。

use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    env,
    io::{self, Write},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

const TIMEOUT: Duration = Duration::from_secs(5);
/// 终端会丢掉更长的序列。
const MAX_ENCODED: usize = 100_000;

pub(crate) async fn copy(text: &str) -> Result<(), String> {
    // 测试不碰真正的剪贴板，只记下内容。
    #[cfg(test)]
    COPIED.set(text.to_owned());
    if cfg!(test) {
        return Ok(());
    }

    let mut copied = false;
    for command in commands(cfg!(target_os = "macos"), |name| {
        env::var_os(name).is_some()
    }) {
        if run(command, text).await {
            copied = true;
            break;
        }
    }
    // 远程会话还要送到本机终端的剪贴板。
    let remote = ["SSH_CONNECTION", "SSH_CLIENT", "MOSH_CONNECTION"]
        .iter()
        .any(|name| env::var_os(name).is_some());
    let desktop = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| env::var_os(name).is_some());
    if remote || (!copied && !desktop) {
        let encoded = STANDARD.encode(text);
        if encoded.len() <= MAX_ENCODED {
            let mut stdout = io::stdout();
            copied |= write!(stdout, "\x1b]52;c;{encoded}\x07")
                .and_then(|()| stdout.flush())
                .is_ok();
        }
    }
    if copied {
        Ok(())
    } else {
        Err("Copy failed".into())
    }
}

/// 粘贴用得上的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Content {
    /// 图片和它的扩展名。
    Image(Vec<u8>, &'static str),
    Text(String),
}

/// 模型看得懂的图片格式，靠前的优先。
const IMAGES: [(&str, &str); 4] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

/// 读剪贴板：有图片时取图片，否则取文字。
pub(crate) async fn paste() -> Option<Content> {
    #[cfg(test)]
    return CONTENT.take();
    #[cfg(not(test))]
    read(|name| env::var_os(name).is_some()).await
}

#[cfg_attr(test, allow(dead_code))]
async fn read(has: impl Fn(&str) -> bool) -> Option<Content> {
    let (kinds, get): (&[&str], &[&str]) = if cfg!(target_os = "macos") {
        let text = output(&["pbpaste"]).await?;
        return Some(Content::Text(String::from_utf8(text).ok()?));
    } else if has("WAYLAND_DISPLAY") {
        (
            &["wl-paste", "--list-types"],
            &["wl-paste", "--no-newline", "--type"],
        )
    } else {
        (
            &["xclip", "-selection", "clipboard", "-o", "-t", "TARGETS"],
            &["xclip", "-selection", "clipboard", "-o", "-t"],
        )
    };
    let kinds = String::from_utf8(output(kinds).await?).ok()?;
    let image = IMAGES
        .iter()
        .find(|(kind, _)| kinds.lines().any(|line| line == *kind));
    if let Some((kind, extension)) = image {
        let bytes = output(&[get, &[*kind]].concat()).await?;
        return Some(Content::Image(bytes, extension));
    }
    let kind = ["UTF8_STRING", "text/plain;charset=utf-8", "text/plain"]
        .into_iter()
        .find(|kind| kinds.lines().any(|line| line == *kind))?;
    let text = output(&[get, &[kind]].concat()).await?;
    Some(Content::Text(String::from_utf8(text).ok()?))
}

#[cfg_attr(test, allow(dead_code))]
async fn output(command: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new(command[0])
        .args(&command[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(TIMEOUT, output).await.ok()?.ok()?;
    (output.status.success() && !output.stdout.is_empty()).then_some(output.stdout)
}

/// 按顺序尝试的命令。
fn commands(mac: bool, has: impl Fn(&str) -> bool) -> Vec<&'static [&'static str]> {
    let mut commands: Vec<&[&str]> = Vec::new();
    if mac {
        commands.push(&["pbcopy"]);
    }
    if has("WAYLAND_DISPLAY") {
        commands.push(&["wl-copy", "-t", "text/plain"]);
    }
    if has("DISPLAY") {
        commands.push(&["xclip", "-selection", "clipboard"]);
        commands.push(&["xsel", "--clipboard", "--input"]);
    }
    commands
}

async fn run(command: &[&str], text: &str) -> bool {
    // 这些工具会留一个后台进程保管内容，不能等它的输出关闭。
    let child = Command::new(command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    let work = async {
        let mut stdin = child.stdin.take()?;
        stdin.write_all(text.as_bytes()).await.ok()?;
        drop(stdin);
        child.wait().await.ok()
    };
    matches!(timeout(TIMEOUT, work).await, Ok(Some(status)) if status.success())
}

#[cfg(test)]
thread_local! {
    static COPIED: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static CONTENT: std::cell::RefCell<Option<Content>> = const { std::cell::RefCell::new(None) };
}

/// 最近复制的内容。
#[cfg(test)]
pub(crate) fn copied() -> String {
    COPIED.with_borrow(String::clone)
}

/// 下一次 [`paste`] 得到的内容。
#[cfg(test)]
pub(crate) fn hold(content: Content) {
    CONTENT.set(Some(content));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_tools_of_the_current_desktop() {
        let names = |present: &[&str]| -> Vec<&str> {
            commands(false, |name| present.contains(&name))
                .iter()
                .map(|command| command[0])
                .collect()
        };
        assert_eq!(names(&["DISPLAY"]), ["xclip", "xsel"]);
        assert_eq!(
            names(&["DISPLAY", "WAYLAND_DISPLAY"]),
            ["wl-copy", "xclip", "xsel"]
        );
        assert!(names(&[]).is_empty());
    }

    #[tokio::test]
    async fn reports_missing_and_failing_tools() {
        assert!(run(&["cat"], "text").await);
        assert!(!run(&["false"], "text").await);
        assert!(!run(&["ahx-no-such-tool"], "text").await);
    }
}
