//! 进到一条后台命令里：看它的命令、实时的输出和怎么结束的，再回到主会话。
//!
//! 只换掉对话区，输入框和状态栏还是主会话的：在这里打的字是说给主会话的，回车就回去看它怎么答。

use super::*;
use crate::transcript::{Command, Exit};
use ahx_host::jobs::{Follow, Report, Stopper};
use std::io;

/// 列着的输出到了两倍这么多字节，就只留末尾这么多；完整的在文件里。
const KEPT: usize = 1 << 20;

/// 正在看的命令。
pub(crate) struct JobView {
    pub(crate) id: String,
    /// 对话区里画的。
    pub(crate) page: Transcript,
    /// 结束了，怎么结束的。
    pub(super) report: Option<Report>,
    /// 接着读它的输出；都读完了，或者读不了时为 None。
    follow: Option<Follow>,
    concluded: bool,
}

impl JobView {
    /// 在跑的和已经结束的都能看；不认识这个编号时返回 None。
    fn open(jobs: &Jobs, id: &str) -> Option<Self> {
        let running = jobs.list().into_iter().find(|job| job.id == id);
        let (launch, file) = match running {
            Some(job) => (job.launch, job.file),
            None => jobs.past(id).map(|report| (report.launch, report.file))?,
        };
        let page = Transcript::of_command(Command {
            text: launch.command.clone(),
            started: conversation::clock_time(launch.at_ms),
            limit: launch.timeout.map(time_limit),
            file: file.ok().map(|path| path.display().to_string()),
        });
        let mut view = Self::of(id, page);
        match jobs.follow(id) {
            Ok(follow) => view.follow = Some(follow),
            Err(error) => view.give_up(&error),
        }
        Some(view)
    }

    pub(crate) fn of(id: &str, page: Transcript) -> Self {
        Self {
            id: id.to_owned(),
            page,
            report: None,
            follow: None,
            concluded: false,
        }
    }

    fn give_up(&mut self, error: &dyn std::fmt::Display) {
        let item = Item::error(format!("无法读取输出：{error}"));
        self.page.push(item);
        self.follow = None;
    }

    /// 它还在跑，输出随时会来。
    fn running(&self) -> bool {
        self.report.is_none()
    }

    /// 接上新的输出，全部读完之后写怎么结束的。返回是否需要重画。
    fn poll(&mut self, jobs: &Jobs, movable: bool) -> bool {
        if self.concluded {
            return false;
        }
        // 先看它在不在跑，再读：不在了的话，输出都已经写完了。
        if self.running() && !jobs.list().iter().any(|job| job.id == self.id) {
            self.report = jobs.past(&self.id);
        }
        let changed = self.read(movable).unwrap_or_else(|error| {
            self.give_up(&error);
            true
        });
        let read_all = |follow: &Follow| follow.unread().is_ok_and(|unread| unread == 0);
        if let Some(report) = &self.report
            && self.follow.as_ref().is_none_or(read_all)
        {
            // 写到一半写不下去了，例如磁盘满了；一开始就没有文件的，打开时说过了。
            if let (Some(_), Err(error)) = (self.follow.take(), &report.file) {
                let item = Item::error(format!("后面的输出没有存下来：{error}"));
                self.page.push(item);
            }
            let at = conversation::clock_time(report.ended_ms);
            self.page.conclude(Exit::new(report, at));
            self.concluded = true;
            return true;
        }
        changed
    }

    /// `movable` 是能不能去掉前面的：往上翻着看，或者选着字时不能，攒够了就先不读，回到末尾再说。
    fn read(&mut self, movable: bool) -> io::Result<bool> {
        let Some(follow) = &mut self.follow else {
            return Ok(false);
        };
        let most = 2 * KEPT;
        if movable {
            let missed = follow.skip(KEPT as u64)?;
            if missed > 0 {
                self.page.skip_output(missed);
            } else if self.page.output_size() as u64 + follow.unread()? > most as u64 {
                self.page.trim_output(KEPT);
            }
        }
        let room = most.saturating_sub(self.page.output_size());
        let text = follow.read(room as u64)?;
        self.page.print(&text);
        Ok(!text.is_empty())
    }
}

impl App {
    /// 对话区里画的：正在看的命令，或者正在看的那一段对话。
    pub(crate) fn page(&self) -> &Transcript {
        match &self.viewed {
            Some(view) => &view.page,
            None => &self.here().transcript,
        }
    }

    pub(crate) fn page_mut(&mut self) -> &mut Transcript {
        match (&mut self.viewed, &mut self.visit) {
            (Some(view), _) => &mut view.page,
            (None, Some(visit)) => &mut visit.conversation.transcript,
            (None, None) => &mut self.main.transcript,
        }
    }

    /// 对话区里的步骤是不是全部展开着；看命令时没有步骤，这个开关不管它。
    pub(crate) fn expanded(&self) -> bool {
        self.expand_tools && self.viewed.is_none()
    }

    /// 正在看的是哪个子代理或者命令；在主会话时为 None。
    pub(crate) fn inside(&self) -> Option<&str> {
        let subagent = self.visit.as_ref().map(|visit| visit.id.as_str());
        subagent.or_else(|| self.viewed.as_ref().map(|view| view.id.as_str()))
    }

    /// 正看着的命令还在跑，要勤一些去读它的输出。
    pub(crate) fn watching_output(&self) -> bool {
        self.viewed.as_ref().is_some_and(JobView::running)
    }

    pub(super) fn enter_command(&mut self, id: &str) {
        if let Some(view) = JobView::open(&self.jobs, id) {
            self.open_view(view);
        }
    }

    pub(crate) fn open_view(&mut self, view: JobView) {
        self.close_visit();
        self.viewed = Some(view);
        self.poll_view();
        self.poll_roster();
    }

    /// 接上正在看的命令后来的输出。返回是否需要重画。
    pub(crate) fn poll_view(&mut self) -> bool {
        let still = self.selection.is_none();
        let Some(view) = &mut self.viewed else {
            return false;
        };
        let movable = still && view.page.following();
        view.poll(&self.jobs, movable)
    }

    /// 在看命令时回到主会话。
    pub(super) fn back_to_main(&mut self) {
        if self.viewed.is_some() {
            self.close_visit();
        }
    }

    /// 看着命令时说了 `text`：只有 `/stop` 说的是这条命令，别的都是给主会话的，回去看它怎么答。
    pub(super) fn back_unless_stop(&mut self, text: &str) {
        if text.split(char::is_whitespace).next() != Some("/stop") {
            self.back_to_main();
        }
    }

    /// 停下正在看的命令；没在看命令时返回 false。
    pub(super) fn stop_viewed(&mut self) -> bool {
        let Some(view) = &self.viewed else {
            return false;
        };
        if !self.jobs.stop(&view.id, Stopper::User) {
            self.show_flash("Not running");
        }
        true
    }
}

/// `15m`、`1h 30m`、`2.5s`，为零的单位不写。
fn time_limit(seconds: f64) -> String {
    if seconds < 60.0 {
        return format!("{seconds}s");
    }
    let seconds = seconds as u64;
    let parts = [
        (seconds / 3600, "h"),
        (seconds / 60 % 60, "m"),
        (seconds % 60, "s"),
    ];
    let parts = parts.iter().filter(|(count, _)| *count > 0);
    let parts: Vec<String> = parts
        .map(|(count, unit)| format!("{count}{unit}"))
        .collect();
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 输出写到一半写不下去了：看得到的照样列着，说明后面的没有存下来。
    #[tokio::test]
    async fn output_that_could_not_be_saved_is_admitted() {
        let (jobs, shell) = (Jobs::default(), Shell::default());
        let root = std::env::temp_dir();
        let job = jobs.start(&shell, &root, "echo half", "x".into(), None);
        let id = job.unwrap().id;
        let past = loop {
            match jobs.past(&id) {
                Some(past) => break past,
                None => tokio::time::sleep(Duration::from_millis(1)).await,
            }
        };
        let mut view = JobView::open(&jobs, &id).unwrap();
        std::fs::remove_file(past.file.as_ref().unwrap()).unwrap();
        view.report = Some(Report {
            file: Err("disk full".into()),
            ..past
        });
        assert!(view.poll(&jobs, true) && !view.poll(&jobs, true));
        let kinds = view.page.items().map(|item| match item {
            Item::Notice { text, .. } => text.as_str(),
            Item::Output(_) => "output",
            Item::Exit(_) => "exit",
            _ => "",
        });
        let expected = ["", "output", "后面的输出没有存下来：disk full", "exit"];
        assert_eq!(kinds.collect::<Vec<_>>(), expected);
        assert_eq!(view.page.output_size(), "half\n".len());
    }

    #[test]
    fn time_limits_leave_out_empty_units() {
        for (seconds, expected) in [
            (0.2, "0.2s"),
            (45.0, "45s"),
            (60.0, "1m"),
            (90.5, "1m 30s"),
            (900.0, "15m"),
            (5400.0, "1h 30m"),
            (7205.0, "2h 5s"),
        ] {
            assert_eq!(time_limit(seconds), expected);
        }
    }
}
