//! 上下文刻度尺画到哪里。占用变化时滑过去，新增的一段先亮后暗。

use std::time::Duration;

/// 从原来的长度滑到新的长度要多久。
const SLIDE: Duration = Duration::from_millis(500);
/// 新增的一段亮多久。
const FRESH: Duration = Duration::from_millis(1_200);

#[derive(Default)]
pub(crate) struct Meter {
    from: f64,
    /// 占窗口的比例；还没画过时为 None。
    to: Option<f64>,
    changed: Duration,
}

impl Meter {
    /// 跟上现在的占用。`animated` 为 false，或者第一次画时，直接到位。
    pub(crate) fn follow(&mut self, share: f64, now: Duration, animated: bool) {
        if self.to == Some(share) {
            return;
        }
        let moves = animated && self.to.is_some();
        self.from = if moves { self.shown(now) } else { share };
        self.changed = now;
        self.to = Some(share);
    }

    pub(crate) fn shown(&self, now: Duration) -> f64 {
        let to = self.to.unwrap_or(self.from);
        match 1.0 - self.progress(now, SLIDE) {
            0.0 => to,
            // 先快后慢。
            left => self.from + (to - self.from) * (1.0 - left.powi(3)),
        }
    }

    /// 刚增加的一段有多亮，从 1 到 0。
    pub(crate) fn fresh(&self, now: Duration) -> f64 {
        if self.to.is_some_and(|to| to > self.from) {
            1.0 - self.progress(now, FRESH)
        } else {
            0.0
        }
    }

    /// 还在动，要继续重画。
    pub(crate) fn moving(&self, now: Duration) -> bool {
        self.to.is_some_and(|to| {
            let whole = if to > self.from { FRESH } else { SLIDE };
            to != self.from && self.progress(now, whole) < 1.0
        })
    }

    fn progress(&self, now: Duration, whole: Duration) -> f64 {
        let elapsed = now.saturating_sub(self.changed);
        (elapsed.as_secs_f64() / whole.as_secs_f64()).min(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    #[test]
    fn the_first_value_is_shown_at_once_and_later_ones_slide() {
        let mut meter = Meter::default();
        meter.follow(0.1, at(0), true);
        assert_eq!(meter.shown(at(0)), 0.1);
        assert!(!meter.moving(at(0)));

        meter.follow(0.5, at(1_000), true);
        assert_eq!(meter.shown(at(1_000)), 0.1);
        let halfway = meter.shown(at(1_250));
        assert!(halfway > 0.3 && halfway < 0.5, "先快后慢：{halfway}");
        assert_eq!(meter.shown(at(1_500)), 0.5);
        // 到位之后，新增的一段还要亮一会儿。
        assert!(meter.moving(at(1_500)) && meter.fresh(at(1_500)) > 0.5);
        assert!(!meter.moving(at(2_200)) && meter.fresh(at(2_200)) == 0.0);
    }

    #[test]
    fn a_change_on_the_way_starts_from_where_it_is() {
        let mut meter = Meter::default();
        meter.follow(0.0, at(0), true);
        meter.follow(0.8, at(0), true);
        let midway = meter.shown(at(200));
        meter.follow(0.2, at(200), true);
        assert_eq!(meter.shown(at(200)), midway);
        // 变短时不亮，例如压缩之后。
        assert_eq!(meter.fresh(at(200)), 0.0);
        assert_eq!(meter.shown(at(900)), 0.2);
    }

    #[test]
    fn without_animation_it_jumps() {
        let mut meter = Meter::default();
        meter.follow(0.1, at(0), false);
        meter.follow(0.6, at(0), false);
        assert_eq!(meter.shown(at(0)), 0.6);
        assert!(!meter.moving(at(0)));
    }
}
