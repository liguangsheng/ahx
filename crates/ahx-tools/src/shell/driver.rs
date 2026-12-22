//! shell 选择与进程执行，照 Pi 1.9.0 的 `dist/utils/shell.js` 与 `dist/core/tools/bash.js`。
//! 每个命令一个新进程组，超时和取消都结束整个组。

use std::{
    env,
    future::pending,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::mpsc,
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;

/// 等待继承管道的后代静下来，同 Pi 的 EXIT_STDIO_GRACE_MS。
const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);
const MAX_TIMEOUT_MS: f64 = 2_147_483_647.0;

#[derive(Debug)]
pub(crate) struct ShellConfig {
    pub(crate) shell: PathBuf,
    pub(crate) args: Vec<String>,
}

#[derive(Debug)]
pub(crate) enum ExecError {
    Aborted,
    TimedOut {
        seconds: f64,
        shell_exit: Option<ShellExit>,
    },
    WorkingDirectory(PathBuf),
    InvalidTimeout(&'static str),
    Io(io::Error),
}

#[derive(Clone, Debug)]
pub(crate) struct ShellExit {
    pub(crate) exit_code: i32,
    pub(crate) after_seconds: f64,
}

/// 解析 shell 可执行文件：自定义路径优先，其次 /bin/bash、PATH 里的 bash，最后 sh。
pub(crate) fn resolve_shell(custom: Option<&Path>) -> Result<ShellConfig, String> {
    if let Some(custom) = custom {
        let shell = expand_tilde(custom);
        if !shell.exists() {
            return Err(format!("Custom shell path not found: {}", custom.display()));
        }
        return Ok(ShellConfig {
            shell,
            args: vec!["-c".into()],
        });
    }
    if Path::new("/bin/bash").exists() {
        return Ok(ShellConfig {
            shell: PathBuf::from("/bin/bash"),
            args: vec!["-c".into()],
        });
    }
    if let Some(shell) = find_on_path("bash") {
        return Ok(ShellConfig {
            shell,
            args: vec!["-c".into()],
        });
    }
    Ok(ShellConfig {
        shell: PathBuf::from("sh"),
        args: vec!["-c".into()],
    })
}

fn find_on_path(executable: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|entry| entry.join(executable))
        .find(|candidate| candidate.is_file())
}

fn expand_tilde(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let Some(home) = dirs_home() else {
        return path.to_path_buf();
    };
    if text == "~" {
        return home;
    }
    match text.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => path.to_path_buf(),
    }
}

fn dirs_home() -> Option<PathBuf> {
    env::var_os("HOME").map(PathBuf::from)
}

pub(crate) fn validate_timeout(seconds: Option<f64>) -> Result<Option<f64>, ExecError> {
    let Some(seconds) = seconds else {
        return Ok(None);
    };
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err(ExecError::InvalidTimeout(
            "Invalid timeout: must be a finite number of seconds",
        ));
    }
    if seconds * 1000.0 > MAX_TIMEOUT_MS {
        return Err(ExecError::InvalidTimeout(
            "Invalid timeout: maximum is 2147483.647 seconds",
        ));
    }
    Ok(Some(seconds))
}

/// 执行一条命令；`on_data` 按到达顺序收到 stdout/stderr 的原始字节。
pub(crate) async fn exec(
    shell: &ShellConfig,
    command: &str,
    cwd: &Path,
    timeout: Option<f64>,
    cancel: Option<&CancellationToken>,
    on_data: &mut (dyn FnMut(&[u8]) + Send),
) -> Result<i32, ExecError> {
    let timeout = validate_timeout(timeout)?;
    let aborted = || cancel.is_some_and(CancellationToken::is_cancelled);
    if aborted() {
        return Err(ExecError::Aborted);
    }
    if !cwd.exists() {
        return Err(ExecError::WorkingDirectory(cwd.to_path_buf()));
    }

    let mut command_line = Command::new(&shell.shell);
    command_line
        .args(&shell.args)
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command_line.process_group(0);
    let mut child = command_line.spawn().map_err(ExecError::Io)?;
    let pid = child.id();

    let (sender, mut receiver) = mpsc::channel::<Vec<u8>>(64);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let readers = [
        stdout.map(|stream| tokio::spawn(read_stream(stream, sender.clone()))),
        stderr.map(|stream| tokio::spawn(read_stream(stream, sender))),
    ];
    let mut readers_active = readers.iter().flatten().count();

    let started = Instant::now();
    let mut exited = false;
    let mut timed_out = false;
    let mut cancelled = false;
    let mut exit_status = None;
    let mut shell_exit: Option<ShellExit> = None;
    let mut exited_before_deadline = None;
    let mut grace: Option<Instant> = None;
    let timeout_deadline = timeout.map(|seconds| started + Duration::from_secs_f64(seconds));
    let cancel_token = cancel.cloned();

    loop {
        if exited && readers_active == 0 {
            break;
        }
        let deadline = timeout_deadline.filter(|_| !timed_out);
        let grace_deadline = grace;
        tokio::select! {
            biased;
            _ = async {
                match &cancel_token {
                    Some(token) => token.cancelled().await,
                    None => pending::<()>().await,
                }
            }, if !cancelled => {
                cancelled = true;
                kill_process_group(pid);
            }
            _ = async {
                match deadline {
                    Some(deadline) => sleep_until(deadline).await,
                    None => pending::<()>().await,
                }
            } => {
                timed_out = true;
                exited_before_deadline = shell_exit.clone();
                kill_process_group(pid);
            }
            chunk = receiver.recv(), if readers_active > 0 => {
                match chunk {
                    Some(data) => {
                        on_data(&data);
                        if exited {
                            grace = Some(Instant::now() + EXIT_STDIO_GRACE);
                        }
                    }
                    None => readers_active = 0,
                }
            }
            status = child.wait(), if !exited => {
                exited = true;
                let status = status.map_err(ExecError::Io)?;
                let exit_code = exit_code_of(status);
                exit_status = Some(status);
                let after = started.elapsed().as_secs_f64();
                shell_exit = Some(ShellExit { exit_code, after_seconds: after });
                if readers_active > 0 {
                    grace = Some(Instant::now() + EXIT_STDIO_GRACE);
                }
            }
            _ = async {
                match grace_deadline {
                    Some(deadline) => sleep_until(deadline).await,
                    None => pending::<()>().await,
                }
            }, if grace_deadline.is_some() && readers_active > 0 => {
                break;
            }
        }
    }

    for reader in readers.into_iter().flatten() {
        reader.abort();
    }

    if cancelled || cancel_token.is_some_and(|token| token.is_cancelled()) {
        return Err(ExecError::Aborted);
    }
    let Some(status) = exit_status else {
        return Err(ExecError::Io(io::Error::other(
            "command terminated without an exit code",
        )));
    };
    let exit_code = exit_code_of(status);
    if timed_out {
        return Err(ExecError::TimedOut {
            seconds: timeout.unwrap_or_default(),
            shell_exit: exited_before_deadline,
        });
    }
    Ok(exit_code)
}

fn exit_code_of(status: std::process::ExitStatus) -> i32 {
    match status.code() {
        Some(code) => code,
        None => 128 + signal_number(status).unwrap_or(0),
    }
}

async fn read_stream(mut stream: impl tokio::io::AsyncRead + Unpin, sender: mpsc::Sender<Vec<u8>>) {
    let mut buffer = vec![0u8; 8192];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if sender.send(buffer[..read].to_vec()).await.is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(unix)]
fn signal_number(status: std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn signal_number(_: std::process::ExitStatus) -> Option<i32> {
    None
}

/// 结束整个进程组；macOS 先冻结再杀，避免组成员先醒。
#[cfg(unix)]
fn kill_process_group(pid: Option<u32>) {
    use rustix::process::{Pid, Signal, kill_process_group as kill_group};
    let Some(pid) = pid.and_then(|pid| Pid::from_raw(pid as i32)) else {
        return;
    };
    #[cfg(target_os = "macos")]
    let _ = kill_group(pid, Signal::STOP);
    let _ = kill_group(pid, Signal::KILL);
}

#[cfg(not(unix))]
fn kill_process_group(_: Option<u32>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_shell_must_exist() {
        let error = resolve_shell(Some(Path::new("/nonexistent/shell"))).unwrap_err();
        assert_eq!(error, "Custom shell path not found: /nonexistent/shell");
    }

    #[test]
    fn default_shell_is_bash_or_sh() {
        let shell = resolve_shell(None).unwrap();
        assert_eq!(shell.args, ["-c"]);
        let name = shell.shell.to_string_lossy().into_owned();
        assert!(name.ends_with("bash") || name == "sh", "{name}");
    }

    #[test]
    fn timeout_validation_matches_pi() {
        assert!(matches!(
            validate_timeout(Some(0.0)),
            Err(ExecError::InvalidTimeout(
                "Invalid timeout: must be a finite number of seconds"
            ))
        ));
        assert!(matches!(
            validate_timeout(Some(f64::NAN)),
            Err(ExecError::InvalidTimeout(_))
        ));
        assert!(matches!(
            validate_timeout(Some(2_147_484.0)),
            Err(ExecError::InvalidTimeout(
                "Invalid timeout: maximum is 2147483.647 seconds"
            ))
        ));
        assert!(validate_timeout(Some(0.2)).unwrap().is_some());
        assert!(validate_timeout(None).unwrap().is_none());
    }
}
