use std::time::{Duration, Instant};

pub(crate) struct Motion {
    origin: Instant,
    pub(crate) now: Duration,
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

    pub(crate) fn spinner(&self) -> &'static str {
        if self.reduced {
            return "●";
        }
        const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        FRAMES[(self.now.as_millis() / 80 % FRAMES.len() as u128) as usize]
    }

    pub(crate) fn pulse(&self, phase: f32) -> f32 {
        if self.reduced {
            return 1.0;
        }
        (self.now.as_secs_f32().mul_add(3.0, phase).sin() + 1.0) * 0.5
    }

    pub(crate) fn reveal(&self, since: Duration, seconds: f32) -> f32 {
        if self.reduced {
            return 1.0;
        }
        let t = (self.now.saturating_sub(since).as_secs_f32() / seconds).clamp(0.0, 1.0);
        1.0 - (1.0 - t).powi(3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_depends_on_time_not_render_count() {
        let mut motion = Motion::new(false);
        assert_eq!(motion.reveal(Duration::ZERO, 0.5), 0.0);
        let first = motion.spinner();
        motion.now = Duration::from_millis(160);
        assert_ne!(motion.spinner(), first);
        assert!((0.0..=1.0).contains(&motion.pulse(0.0)));
        motion.now = Duration::from_secs(2);
        assert_eq!(motion.reveal(Duration::ZERO, 0.5), 1.0);
    }

    #[test]
    fn reduced_motion_is_static_and_fully_visible() {
        let motion = Motion::new(true);
        assert_eq!(motion.spinner(), "●");
        assert_eq!(motion.reveal(Duration::ZERO, 0.5), 1.0);
        assert_eq!(motion.pulse(1.0), 1.0);
    }
}
