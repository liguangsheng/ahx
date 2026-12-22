use std::time::{Duration, Instant};

const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const FRAME: Duration = Duration::from_millis(80);

/// 界面时钟和转圈动画。
pub(crate) struct Motion {
    origin: Instant,
    pub(crate) now: Duration,
    /// 关闭动画，转圈换成一个静止的点。
    pub(crate) reduced: bool,
}

impl Motion {
    pub(crate) fn new(reduced: bool) -> Self {
        Self {
            origin: Instant::now(),
            now: Duration::ZERO,
            reduced,
        }
    }

    pub(crate) fn tick(&mut self) {
        self.now = self.origin.elapsed();
    }

    /// 转到第几帧；不变就不必重画。
    pub(crate) fn frame(&self) -> u64 {
        if self.reduced {
            0
        } else {
            (self.now.as_millis() / FRAME.as_millis()) as u64
        }
    }

    pub(crate) fn spinner(&self) -> &'static str {
        if self.reduced {
            "●"
        } else {
            FRAMES[self.frame() as usize % FRAMES.len()]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_depends_on_time_not_render_count() {
        let mut motion = Motion::new(false);
        let first = motion.spinner();
        assert_eq!(motion.spinner(), first);
        motion.now = Duration::from_millis(160);
        assert_ne!(motion.spinner(), first);
    }

    #[test]
    fn reduced_motion_is_static() {
        let mut motion = Motion::new(true);
        motion.now = Duration::from_millis(160);
        assert_eq!((motion.spinner(), motion.frame()), ("●", 0));
    }
}
