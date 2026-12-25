//! 在后台跑的命令：启动、接手 `bash` 正等着的、看进度、停下、送结果。
//!
//! 宿主建一个 [`Jobs`]，一份交给 `bash`，一份交给启动后台命令的插件，一份交给界面。
//! 怎么对模型说由插件决定，见 [`Wording`]。

mod follow;

pub use follow::Follow;

use super::{Run, Shell, accumulator::OutputAccumulator, driver::ExecError};
use ahx_core::{
    AgentQueue, CancellationToken, CustomMessage, Receipt, ToolOutput, new_entry_id, now_unix_ms,
};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    future::pending,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};
use tokio::{sync::watch, time::sleep};

/// 输出超过这么多就停下，免得失控的命令写满磁盘。
pub const MAX_OUTPUT: usize = if cfg!(test) { 1 << 20 } else { 1 << 30 };

/// 要停下时先请它自己收尾，最多等这么久。
const PATIENCE: Duration = Duration::from_secs(3);

/// 退出时等它们收尾的时间。
const FAREWELL: Duration = Duration::from_secs(5);

/// 用户插话之后，`bash` 等着的命令再跑这么久还没结束，就转到后台。
const LINGER: Duration = Duration::from_secs(5);

/// 从文件里读回以前的输出时，最多读末尾这么多。
const TAIL: u64 = 50 * 1024;

/// 用命令当名字时最多取这么多个字。
const LABEL_CHARS: usize = 60;

/// 启动时就定下的。
#[derive(Clone, Debug, PartialEq)]
pub struct Launch {
    pub command: String,
    /// 几点启动的，1970 年以来的毫秒数。
    pub at_ms: u64,
    /// 跑这么多秒还没结束就停下。
    pub timeout: Option<f64>,
}

/// 在后台跑的一条命令现在怎么样。
#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    /// 三五个词的名字，给用户看。
    pub label: String,
    pub launch: Arc<Launch>,
    pub started: Instant,
    /// 输出写在哪个文件；没能写时是原因。
    pub file: Result<PathBuf, String>,
    /// 输出的最后一行，太长的只有末尾。
    pub last_line: String,
    /// 已经让它停了，正在收尾。
    pub stopping: bool,
}

/// 一条命令结束时的情况。
#[derive(Clone, Debug)]
pub struct Report {
    pub id: String,
    pub label: String,
    pub launch: Arc<Launch>,
    pub ending: Ending,
    /// 输出的末尾。
    pub output: String,
    /// 一共输出了多少字节。
    pub size: usize,
    pub file: Result<PathBuf, String>,
    pub took: Duration,
    /// 几点结束的，1970 年以来的毫秒数。
    pub ended_ms: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ending {
    /// 自己退出了，里面是退出码。
    Exited(i32),
    /// 到了时限，单位是秒。
    TimedOut(f64),
    /// 输出超过了 [`MAX_OUTPUT`]。
    Flooded,
    Stopped(Stopper),
    Failed(String),
}

/// 谁让它停的。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopper {
    Model,
    User,
    /// 要退出，或者换到了别的会话。
    Leaving,
}

/// 给模型的措辞。
#[derive(Clone, Copy)]
pub struct Wording {
    /// `bash` 等着的命令转到了后台，那次调用返回什么。
    pub moved: fn(&Job) -> ToolOutput,
    /// 结束时的通知。
    pub notice: fn(&Report) -> CustomMessage,
}

/// 在后台跑的命令。克隆出来的几份是同一批。
#[derive(Clone, Default)]
pub struct Jobs(Arc<Shared>);

#[derive(Default)]
struct Shared {
    line: OnceLock<Line>,
    members: Mutex<Vec<Member>>,
    /// 送出去的结果，模型读到之前留着。
    reported: Mutex<Vec<Unread>>,
    /// 已经结束的。只记怎么结束的，输出在文件里：几天的会话有几千条。
    ended: Mutex<HashMap<String, Report>>,
}

/// 结果送给谁，怎么说。
struct Line {
    parent: AgentQueue,
    wording: Wording,
}

/// 结束时先记下结果，再从名单里去掉。
struct Member {
    job: Job,
    cancel: CancellationToken,
    stopped_by: Option<Stopper>,
    /// 结束时要送通知；有人在等结果，或者没有人要了时不送。
    wanted: bool,
    done: watch::Sender<Option<Arc<Report>>>,
}

struct Unread {
    report: Arc<Report>,
    receipt: Receipt,
}

// 宿主接线
impl Jobs {
    /// 结果送给 `parent`。没接上时，`bash` 不会把命令交过来。只在启动时接一次。
    pub fn report_to(&self, parent: AgentQueue, wording: Wording) {
        let _ = self.0.line.set(Line { parent, wording });
    }
}

impl Jobs {
    /// 启动一条，马上返回。
    pub fn start(
        &self,
        shell: &Shell,
        cwd: &Path,
        command: &str,
        label: String,
        timeout: Option<f64>,
    ) -> Result<Job, String> {
        Ok(self.adopt(shell.launch(cwd, command, timeout)?, label))
    }

    /// 接手一条已经在跑的。
    pub(super) fn adopt(&self, mut run: Run, label: String) -> Job {
        run.process.patience = PATIENCE;
        let mut members = self.members();
        let ended = self.ended();
        let id = new_entry_id(|id| {
            let running = members.iter().any(|member| member.job.id == id);
            running || ended.contains_key(id)
        });
        drop(ended);
        let started = run.process.started();
        // 从 `bash` 接过来的早就启动了。
        let waited = started.elapsed().as_millis() as u64;
        let launch = Launch {
            command: std::mem::take(&mut run.command),
            at_ms: now_unix_ms().saturating_sub(waited),
            timeout: run.process.timeout(),
        };
        let job = Job {
            id: id.clone(),
            label,
            launch: Arc::new(launch),
            started,
            file: run.output.save(),
            last_line: run.output.last_line().to_owned(),
            stopping: false,
        };
        let cancel = CancellationToken::new();
        members.push(Member {
            job: job.clone(),
            cancel: cancel.clone(),
            stopped_by: None,
            wanted: true,
            done: watch::Sender::new(None),
        });
        tokio::spawn(self.clone().look_after(id, run, cancel));
        job
    }

    /// 正在跑的，按启动的先后。
    pub fn list(&self) -> Vec<Job> {
        let members = self.members();
        members.iter().map(|member| member.job.clone()).collect()
    }

    /// 已经送出、模型还没读到的结果。
    pub fn reported(&self) -> Vec<Arc<Report>> {
        let unread = self.unread();
        unread.iter().map(|unread| unread.report.clone()).collect()
    }

    /// 已经结束的一条是怎么结束的，输出从文件里读回来。不是这次启动 ahx 之后跑的，不知道。
    pub fn past(&self, id: &str) -> Option<Report> {
        let mut report = self.ended().get(id)?.clone();
        if let Ok(file) = &report.file {
            report.output = tail_of(file).unwrap_or_default();
        }
        Some(report)
    }

    /// 从头跟着它的输出往下读，在跑的和已经结束的都行。输出没有存下来，或者文件已经不在了，
    /// 返回原因。
    pub fn follow(&self, id: &str) -> Result<Follow, String> {
        let running = {
            let members = self.members();
            let member = members.iter().find(|member| member.job.id == id);
            member.map(|member| member.job.file.clone())
        };
        let file = running.or_else(|| Some(self.ended().get(id)?.file.clone()));
        let file = file.unwrap_or_else(|| Err(format!("no command {id}")))?;
        Follow::open(&file).map_err(|error| error.to_string())
    }

    /// 让它停下；已经结束时返回 false。它收尾之后照样送通知。
    pub fn stop(&self, id: &str, by: Stopper) -> bool {
        let mut members = self.members();
        let member = members.iter_mut().find(|member| member.job.id == id);
        member.map(|member| member.stop(by)).is_some()
    }

    /// 让它停下，等它收尾后取回结果，不再另送通知；它不在跑时返回 None。
    pub async fn take(&self, id: &str, by: Stopper) -> Option<Arc<Report>> {
        let mut done = {
            let mut members = self.members();
            let member = members.iter_mut().find(|member| member.job.id == id)?;
            member.wanted = false;
            member.stop(by);
            member.done.subscribe()
        };
        let report = done.wait_for(Option::is_some).await.ok()?;
        report.clone()
    }

    /// 换了分支或会话：不在 `ids` 里的都停下，结果也不要了；还没读到的通知收回。
    /// 返回还在跑的，它们的结果以后会送来；别的该不该补，由插件看历史决定。
    pub fn keep(&self, ids: &HashSet<String>) -> HashSet<String> {
        // 送通知时也要拿这把锁：每一条要么在这里收回，要么以后才送来。
        let mut members = self.members();
        if let Some(line) = self.0.line.get() {
            self.unread()
                .retain(|unread| !line.parent.retract(&unread.receipt));
        }
        members
            .iter_mut()
            .filter(|member| !ids.contains(&member.job.id))
            .for_each(Member::dismiss);
        let running = members.iter().filter(|member| member.wanted);
        running.map(|member| member.job.id.clone()).collect()
    }

    /// 要退出了：全部停下，并等它们收尾。
    pub async fn shutdown(&self) {
        let leaving: Vec<_> = {
            let mut members = self.members();
            members.iter_mut().for_each(Member::dismiss);
            members.iter().map(|m| m.done.subscribe()).collect()
        };
        let all_gone = async {
            for mut done in leaving {
                let _ = done.wait_for(Option::is_some).await;
            }
        };
        let _ = tokio::time::timeout(FAREWELL, all_gone).await;
    }

    /// 等到用户插了话，又过了 [`LINGER`]。没接上时一直等下去。
    pub(super) async fn called_away(&self) -> Wording {
        let Some(line) = self.0.line.get() else {
            return pending().await;
        };
        loop {
            line.parent.steered().await;
            sleep(LINGER).await;
            // 这几秒里他可能又把话收回了。
            if !line.parent.snapshot().steering.is_empty() {
                return line.wording;
            }
        }
    }

    async fn look_after(self, id: String, mut run: Run, cancel: CancellationToken) {
        let mut on_output = |output: &mut OutputAccumulator, _: &[u8]| {
            if output.size() > MAX_OUTPUT {
                cancel.cancel();
            }
            let mut members = self.members();
            if let Some(member) = members.iter_mut().find(|member| member.job.id == id) {
                output.last_line().clone_into(&mut member.job.last_line);
            }
        };
        let result = run.wait(Some(&cancel), &mut on_output).await;
        self.finish(&id, result, run.output);
    }

    /// 记下结果，送出通知，并从名单里去掉。
    fn finish(&self, id: &str, result: Result<i32, ExecError>, mut output: OutputAccumulator) {
        output.finish();
        output.close_temp_file();
        let text = output.snapshot(false).content;

        let mut members = self.members();
        let Some(at) = members.iter().position(|member| member.job.id == id) else {
            return;
        };
        let member = members.remove(at);
        let ending = match result {
            Ok(code) => Ending::Exited(code),
            Err(ExecError::TimedOut { seconds, .. }) => Ending::TimedOut(seconds),
            Err(ExecError::Aborted) => match member.stopped_by {
                Some(by) => Ending::Stopped(by),
                None => Ending::Flooded,
            },
            Err(error) => Ending::Failed(error.to_string()),
        };
        let ended = Report {
            id: id.to_owned(),
            label: member.job.label,
            launch: member.job.launch,
            ending,
            output: String::new(),
            size: output.size(),
            file: output.save(),
            took: member.job.started.elapsed(),
            ended_ms: now_unix_ms(),
        };
        self.ended().insert(id.to_owned(), ended.clone());
        let report = Arc::new(Report {
            output: text,
            ..ended
        });
        if member.wanted {
            self.deliver(&report);
        }
        member.done.send_replace(Some(report));
    }

    /// 写成通知送出去。用户自己停掉的，不必马上为它起一轮。
    fn deliver(&self, report: &Arc<Report>) {
        let Some(Line { parent, wording }) = self.0.line.get() else {
            return;
        };
        let notice = (wording.notice)(report);
        let receipt = match report.ending {
            Ending::Stopped(Stopper::User) => parent.leave(notice),
            _ => parent.post(notice),
        };
        self.unread().push(Unread {
            report: report.clone(),
            receipt,
        });
    }

    fn members(&self) -> MutexGuard<'_, Vec<Member>> {
        self.0.members.lock().expect("jobs poisoned")
    }

    fn ended(&self) -> MutexGuard<'_, HashMap<String, Report>> {
        self.0.ended.lock().expect("jobs poisoned")
    }

    /// 读到了的顺手去掉。
    fn unread(&self) -> MutexGuard<'_, Vec<Unread>> {
        let mut reported = self.0.reported.lock().expect("jobs poisoned");
        reported.retain(|unread| unread.receipt.waiting());
        reported
    }
}

impl Member {
    fn stop(&mut self, by: Stopper) {
        self.stopped_by.get_or_insert(by);
        self.job.stopping = true;
        self.cancel.cancel();
    }

    fn dismiss(&mut self) {
        self.wanted = false;
        self.stop(Stopper::Leaving);
    }
}

/// 没有名字的命令，用它的第一行当名字。
pub fn label_of(command: &str) -> String {
    let mut lines = command
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next().unwrap_or_default();
    let mut label: String = first.chars().take(LABEL_CHARS).collect();
    if label.len() < first.len() || lines.next().is_some() {
        label.push_str(" …");
    }
    label
}

fn tail_of(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let skipped = file.metadata()?.len().saturating_sub(TAIL);
    file.seek(SeekFrom::Start(skipped))?;
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_named_by_its_first_line() {
        assert_eq!(label_of("cargo test"), "cargo test");
        assert_eq!(label_of("\n  set -eu\nmake\n"), "set -eu …");
        assert_eq!(label_of(&"长".repeat(61)), format!("{} …", "长".repeat(60)));
        assert_eq!(label_of(" \n"), "");
    }

    #[tokio::test]
    async fn too_much_output_stops_it() {
        let jobs = Jobs::default();
        let (shell, root) = (Shell::default(), std::env::temp_dir());
        let job = jobs
            .start(&shell, &root, "yes", "flood".into(), None)
            .unwrap();
        let waiting = async {
            loop {
                if let Some(report) = jobs.past(&job.id) {
                    break report;
                }
                sleep(Duration::from_millis(1)).await;
            }
        };
        let report = tokio::time::timeout(Duration::from_secs(20), waiting).await;
        let report = report.expect("一直没有停");
        assert_eq!(report.ending, Ending::Flooded);
        assert!(report.size > MAX_OUTPUT && report.size < 2 * MAX_OUTPUT);
        std::fs::remove_file(report.file.unwrap()).unwrap();
    }
}
