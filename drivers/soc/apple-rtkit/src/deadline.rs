//! Keep one deadline across a whole multi-message protocol phase.
pub(super) struct Deadline {
    start: u64,
    timeout: u64,
}
impl Deadline {
    pub(super) const fn new(start: u64, timeout: u64) -> Self {
        Self { start, timeout }
    }
    pub(super) fn remaining(&self, now: u64) -> Option<u64> {
        let elapsed = now.wrapping_sub(self.start);
        (elapsed < self.timeout).then(|| self.timeout - elapsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_messages_cannot_restart_the_phase_timeout() {
        let phase = Deadline::new(100, 1000);
        for (now, remaining) in [(100, 1000), (200, 900), (1000, 100), (1099, 1)] {
            assert_eq!(phase.remaining(now), Some(remaining));
        }
        assert_eq!(phase.remaining(1100), None);
        assert_eq!(phase.remaining(1200), None);
    }
    #[test]
    fn deadline_handles_monotonic_counter_wrap_and_zero_duration() {
        let phase = Deadline::new(u64::MAX - 4, 10);
        assert_eq!(phase.remaining(0), Some(5));
        assert_eq!(phase.remaining(5), None);
        assert_eq!(Deadline::new(1, 0).remaining(1), None);
    }
}
