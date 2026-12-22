//! 要求退出的信号。收到后走正常退出路径，正在执行的命令随之结束，不留下子进程。

pub(crate) use imp::ExitSignals;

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
                _ = hangup => 129,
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
    }
}
