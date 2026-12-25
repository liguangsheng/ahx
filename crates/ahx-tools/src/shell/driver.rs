//! shell 选择与进程执行，照 Pi 1.9.0 的 `dist/utils/shell.js` 与 `dist/core/tools/bash.js`。
//! 每个命令一个新进程组，超时和取消都结束整个组。

use std::{
    env, fmt,
    future::pending,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
    sync::mpsc,
    task::JoinHandle,
    time::{Instant, sleep, sleep_until},
};
use tokio_util::sync::CancellationToken;

/// 等待继承管道的后代静下来，同 Pi 的 EXIT_STDIO_GRACE_MS。
const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);
/// 请一组进程自己收尾之后，隔这么久看一次它们走了没有。
const GROUP_CHECK: Duration = Duration::from_millis(20);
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

/// 同 Pi 的文本。
impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WorkingDirectory(cwd) => write!(
                f,
                "Working directory does not exist: {}\nCannot execute bash commands.",
                cwd.display()
            ),
            Self::InvalidTimeout(message) => f.write_str(message),
            Self::Io(error) => error.fmt(f),
            Self::Aborted => f.write_str("Command aborted"),
            Self::TimedOut { .. } => f.write_str("Command timed out"),
        }
    }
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

/// 跑着的一条命令，自己一个进程组。
///
/// [`wait`](Self::wait) 等到一半可以放下，换个地方接着等；还没结束就丢掉时，整个组一起结束。
pub(crate) struct Process {
    child: Child,
    pid: Option<u32>,
    chunks: mpsc::Receiver<Vec<u8>>,
    readers: Vec<JoinHandle<()>>,
    /// 还会有输出来。
    open: bool,
    started: Instant,
    timeout: Option<f64>,
    /// 要它停下时，先请它自己收尾，最多等这么久；为零时直接强制结束。
    pub(crate) patience: Duration,

    /// shell 退出了；它启动的后代可能还在写输出。
    exited: Option<ShellExit>,
    /// shell 退出之后，到这时还没有新的输出就不再等。
    quiet_at: Option<Instant>,
    /// 已经请它收尾了，到这时还没走就强制结束。
    kill_at: Option<Instant>,
    aborted: bool,
    /// 到了时限；里面是在那之前 shell 自己怎么退出的。
    timed_out: Option<Option<ShellExit>>,
}

impl Process {
    pub(crate) fn spawn(
        shell: &ShellConfig,
        command: &str,
        cwd: &Path,
        timeout: Option<f64>,
    ) -> Result<Self, ExecError> {
        let timeout = validate_timeout(timeout)?;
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

        let (sender, chunks) = mpsc::channel::<Vec<u8>>(64);
        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(tokio::spawn(read_stream(stdout, sender.clone())));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(tokio::spawn(read_stream(stderr, sender)));
        }
        Ok(Self {
            pid: child.id(),
            child,
            chunks,
            open: !readers.is_empty(),
            readers,
            started: Instant::now(),
            timeout,
            patience: Duration::ZERO,
            exited: None,
            quiet_at: None,
            kill_at: None,
            aborted: false,
            timed_out: None,
        })
    }

    pub(crate) fn started(&self) -> std::time::Instant {
        self.started.into_std()
    }

    /// 时限，单位是秒。
    pub(crate) fn timeout(&self) -> Option<f64> {
        self.timeout
    }

    /// 等到结束，返回退出码；`on_data` 按到达顺序收到 stdout/stderr 的原始字节。
    pub(crate) async fn wait(
        &mut self,
        cancel: Option<&CancellationToken>,
        on_data: &mut (dyn FnMut(&[u8]) + Send),
    ) -> Result<i32, ExecError> {
        let exit = loop {
            // 请它们收尾之后，shell 自己可能先走，它启动的还在。
            if self.kill_at.is_some() && self.exited.is_some() && !group_alive(self.pid) {
                self.gone();
            }
            // 正在请它收尾时，输出静下来不等于都走了。
            let quiet_at = self.quiet_at.filter(|_| self.kill_at.is_none());
            if let Some(exit) = &self.exited
                && !self.open
                && self.kill_at.is_none()
            {
                break exit.clone();
            }
            let limit = self.timeout.filter(|_| self.timed_out.is_none());
            let deadline = limit.map(|seconds| self.started + Duration::from_secs_f64(seconds));
            tokio::select! {
                biased;
                () = cancelled(cancel), if !self.aborted => {
                    self.aborted = true;
                    self.end();
                }
                () = until(deadline) => {
                    self.timed_out = Some(self.exited.clone());
                    self.end();
                }
                () = until(self.kill_at) => {
                    kill_process_group(self.pid);
                    self.gone();
                }
                chunk = self.chunks.recv(), if self.open => match chunk {
                    Some(data) => {
                        on_data(&data);
                        // 让它停下之后还一直在写的，只会是脱离了这一组的进程，不等它。
                        let stopped = self.aborted || self.timed_out.is_some();
                        if self.exited.is_some() && !stopped {
                            self.quiet_at = Some(Instant::now() + EXIT_STDIO_GRACE);
                        }
                    }
                    None => self.open = false,
                },
                status = self.child.wait(), if self.exited.is_none() => {
                    self.exited = Some(ShellExit {
                        exit_code: exit_code_of(status.map_err(ExecError::Io)?),
                        after_seconds: self.started.elapsed().as_secs_f64(),
                    });
                    self.quiet_at = Some(Instant::now() + EXIT_STDIO_GRACE);
                }
                () = until(quiet_at) => {
                    if let Some(exit) = &self.exited {
                        break exit.clone();
                    }
                }
                () = sleep(GROUP_CHECK), if self.kill_at.is_some() && self.exited.is_some() => {}
            }
        };
        self.readers.iter().for_each(JoinHandle::abort);

        if self.aborted || cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(ExecError::Aborted);
        }
        if let Some(shell_exit) = self.timed_out.take() {
            return Err(ExecError::TimedOut {
                seconds: self.timeout.unwrap_or_default(),
                shell_exit,
            });
        }
        Ok(exit.exit_code)
    }

    /// 要整个组停下。
    fn end(&mut self) {
        if self.patience.is_zero() {
            kill_process_group(self.pid);
        } else if self.kill_at.is_none() {
            ask_group_to_leave(self.pid);
            self.kill_at = Some(Instant::now() + self.patience);
        }
    }

    /// 要停下的都走了，或者已经强制结束。
    fn gone(&mut self) {
        self.kill_at = None;
        if self.exited.is_some() {
            self.quiet_at = Some(Instant::now() + EXIT_STDIO_GRACE);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // shell 退出之后组号可能已经给了别人；正在请它们收尾时还没有，刚看过。
        if self.exited.is_none() || self.kill_at.is_some() {
            kill_process_group(self.pid);
        }
    }
}

async fn cancelled(cancel: Option<&CancellationToken>) {
    match cancel {
        Some(token) => token.cancelled().await,
        None => pending().await,
    }
}

async fn until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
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

/// 请整个进程组自己收尾，例如 `docker run` 会先停掉容器。
#[cfg(unix)]
fn ask_group_to_leave(pid: Option<u32>) {
    use rustix::process::{Pid, Signal, kill_process_group as kill_group};
    if let Some(pid) = pid.and_then(|pid| Pid::from_raw(pid as i32)) {
        let _ = kill_group(pid, Signal::TERM);
    }
}

#[cfg(not(unix))]
fn ask_group_to_leave(_: Option<u32>) {}

/// 组里还有进程。
#[cfg(unix)]
fn group_alive(pid: Option<u32>) -> bool {
    use rustix::{
        io::Errno,
        process::{Pid, test_kill_process_group},
    };
    pid.and_then(|pid| Pid::from_raw(pid as i32))
        .is_some_and(|pid| test_kill_process_group(pid) != Err(Errno::SRCH))
}

#[cfg(not(unix))]
fn group_alive(_: Option<u32>) -> bool {
    false
}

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

    fn spawn(command: &str) -> Process {
        let shell = resolve_shell(None).unwrap();
        Process::spawn(&shell, command, Path::new("/"), None).unwrap()
    }

    /// 读到 `text` 为止，然后放下不等了。
    async fn read_until(process: &mut Process, text: &str) -> String {
        let (sender, mut seen) = tokio::sync::watch::channel(String::new());
        let mut on_data = |chunk: &[u8]| {
            sender.send_modify(|seen| seen.push_str(&String::from_utf8_lossy(chunk)));
        };
        tokio::select! {
            ended = process.wait(None, &mut on_data) => panic!("已经结束：{ended:?}"),
            _ = seen.wait_for(|seen| seen.contains(text)) => {}
        }
        seen.borrow().clone()
    }

    #[tokio::test]
    async fn waiting_can_be_picked_up_again() {
        let mut process = spawn("echo one; read -t 0.2 < <(sleep 9); echo two; exit 3");
        assert_eq!(read_until(&mut process, "one").await, "one\n");
        let mut rest = Vec::new();
        let ended = process
            .wait(None, &mut |chunk| rest.extend_from_slice(chunk))
            .await;
        assert_eq!((ended.unwrap(), rest.as_slice()), (3, b"two\n".as_slice()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_it_ends_the_whole_group() {
        let mut process = spawn("sleep 60 & echo ready; wait");
        read_until(&mut process, "ready").await;
        let pid = process.pid;
        assert!(group_alive(pid));
        drop(process);
        gone(pid).await;
    }

    async fn gone(pid: Option<u32>) {
        let waiting = async {
            while group_alive(pid) {
                sleep(Duration::from_millis(1)).await;
            }
        };
        let waited = tokio::time::timeout(Duration::from_secs(10), waiting);
        waited.await.expect("进程组还在");
    }

    /// 肯收尾的等它做完；不肯走的，哪怕 shell 自己已经退出，到时候也强制结束。
    #[cfg(unix)]
    #[tokio::test]
    async fn asked_to_stop_it_may_clean_up_but_not_stay() {
        let willing =
            "trap 'sleep 0.3; echo cleaned; exit' TERM; echo ready; while :; do sleep 0.01; done";
        let stubborn = "(trap '' TERM; echo ready; sleep 60) & wait";
        for (command, patience) in [
            (willing, Duration::from_secs(30)),
            (stubborn, Duration::from_millis(200)),
        ] {
            let mut process = spawn(command);
            process.patience = patience;
            read_until(&mut process, "ready").await;
            let (pid, cancel) = (process.pid, CancellationToken::new());
            cancel.cancel();
            let mut rest = Vec::new();
            let asked = Instant::now();
            let ended = process
                .wait(Some(&cancel), &mut |chunk| rest.extend_from_slice(chunk))
                .await;
            assert!(matches!(ended, Err(ExecError::Aborted)));
            // 肯走的做完收尾，走了就不再等；不肯走的等满时限。
            let cleaned = String::from_utf8_lossy(&rest).ends_with("cleaned\n");
            assert_eq!(cleaned, command == willing);
            assert_eq!(asked.elapsed() < patience, command == willing);
            gone(pid).await;
        }
    }

    /// 有进程脱离了这一组，又一直往管道里写，也停得下来。
    #[cfg(unix)]
    #[tokio::test]
    async fn a_process_that_left_the_group_does_not_hold_it_up() {
        for patience in [Duration::ZERO, Duration::from_secs(60)] {
            let mut process = spawn("setsid seq 1000000000 & wait");
            process.patience = patience;
            read_until(&mut process, "\n").await;
            let cancel = CancellationToken::new();
            cancel.cancel();
            let mut ignore = |_: &[u8]| {};
            let waiting = process.wait(Some(&cancel), &mut ignore);
            let ended = tokio::time::timeout(Duration::from_secs(5), waiting).await;
            assert!(matches!(ended, Ok(Err(ExecError::Aborted))));
        }
    }
}
