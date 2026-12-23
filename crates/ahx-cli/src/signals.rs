//! 要求退出的信号。收到后走正常退出路径，正在执行的命令随之结束，不留下子进程。

pub(crate) use imp::ExitSignals;

/// 终端关掉时的退出码，同收到 SIGHUP。
pub(crate) const HANGUP: u8 = 129;

#[cfg(unix)]
mod imp {
    use std::{future::pending, io, mem::MaybeUninit};
    use tokio::signal::unix::{Signal, SignalKind, signal};

    /// 启动时创建一次并一直持有：信号在两次等待之间到达也不会丢。
    pub(crate) struct ExitSignals {
        interrupt: Signal,
        terminate: Signal,
        /// 用 nohup 启动时为 None：终端关闭后继续运行。
        hangup: Option<Signal>,
    }

    impl ExitSignals {
        pub(crate) fn listen() -> io::Result<Self> {
            let hangup = if hangup_ignored() {
                None
            } else {
                Some(signal(SignalKind::hangup())?)
            };
            Ok(Self {
                interrupt: signal(SignalKind::interrupt())?,
                terminate: signal(SignalKind::terminate())?,
                hangup,
            })
        }

        /// 等到下一个信号，返回惯例的退出码 128 + 信号编号，例如 SIGTERM 是 143。
        pub(crate) async fn recv(&mut self) -> u8 {
            let hangup = async {
                match &mut self.hangup {
                    Some(hangup) => hangup.recv().await,
                    None => pending().await,
                }
            };
            tokio::select! {
                _ = self.interrupt.recv() => 130,
                _ = self.terminate.recv() => 143,
                _ = hangup => super::HANGUP,
            }
        }

        /// 终端借给别的程序期间，Ctrl-C 是按给它的，随之而来的中断信号丢掉。
        pub(crate) async fn lend<T>(&mut self, work: impl Future<Output = T>) -> T {
            tokio::pin!(work);
            loop {
                tokio::select! {
                    biased;
                    _ = self.interrupt.recv() => {}
                    result = &mut work => return result,
                }
            }
        }
    }

    /// 注册处理函数会推翻 nohup 设下的“忽略 SIGHUP”，所以先看继承来的设置。
    fn hangup_ignored() -> bool {
        let mut current = MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: 第二个参数为空指针时，sigaction 只把当前设置写进 current；返回 0 表示已写入。
        unsafe {
            libc::sigaction(libc::SIGHUP, std::ptr::null(), current.as_mut_ptr()) == 0
                && current.assume_init().sa_sigaction == libc::SIG_IGN
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use std::{future::pending, io};

    pub(crate) struct ExitSignals;

    impl ExitSignals {
        pub(crate) fn listen() -> io::Result<Self> {
            Ok(Self)
        }

        pub(crate) async fn recv(&mut self) -> u8 {
            match tokio::signal::ctrl_c().await {
                Ok(()) => 130,
                Err(_) => pending().await,
            }
        }

        pub(crate) async fn lend<T>(&mut self, work: impl Future<Output = T>) -> T {
            work.await
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::ExitSignals;
    use rustix::process::{Signal, getpid, kill_process};
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    #[tokio::test]
    async fn interrupts_meant_for_another_program_are_dropped() {
        let mut signals = ExitSignals::listen().unwrap();
        let interrupt = || kill_process(getpid(), Signal::INT).unwrap();
        let work = async {
            interrupt();
            sleep(Duration::from_millis(30)).await;
        };
        signals.lend(work).await;
        let next = timeout(Duration::from_millis(30), signals.recv()).await;
        assert!(next.is_err());

        interrupt();
        let next = timeout(Duration::from_secs(5), signals.recv()).await;
        assert_eq!(next, Ok(130));
    }
}
