//! Restart policy after the daemon exits unexpectedly.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::bridge::backoff_delay;

/// Crashes within [`CRASH_WINDOW`] after which the supervisor gives up.
pub const MAX_CRASHES: usize = 5;
/// The window [`MAX_CRASHES`] is counted over.
pub const CRASH_WINDOW: Duration = Duration::from_mins(2);

/// What to do after a crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartDecision {
    /// Restart after this delay. `crashes` is the count inside the window.
    Retry { crashes: usize, delay: Duration },
    /// Too many crashes in the window: stop and show the error.
    GiveUp,
}

/// Counts crashes in a sliding window and turns them into a backoff.
#[derive(Debug, Default)]
pub struct CrashTracker {
    crashes: VecDeque<Instant>,
}

impl CrashTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a crash at `now` and decide. The delay is [`backoff_delay`] of the crash count:
    /// 1 s, 2 s, 4 s, 8 s.
    pub fn record(&mut self, now: Instant) -> RestartDecision {
        while self
            .crashes
            .front()
            .is_some_and(|&at| now.saturating_duration_since(at) >= CRASH_WINDOW)
        {
            self.crashes.pop_front();
        }
        self.crashes.push_back(now);
        let crashes = self.crashes.len();
        if crashes >= MAX_CRASHES {
            return RestartDecision::GiveUp;
        }
        let failures = u32::try_from(crashes).unwrap_or(u32::MAX);
        RestartDecision::Retry {
            crashes,
            delay: backoff_delay(failures),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CRASH_WINDOW, CrashTracker, RestartDecision};
    use std::time::{Duration, Instant};

    #[test]
    fn backs_off_then_gives_up_on_the_fifth_crash_in_two_minutes() {
        let start = Instant::now();
        let mut tracker = CrashTracker::new();
        let delays: Vec<_> = (0..4)
            .map(|n| match tracker.record(start + Duration::from_secs(n)) {
                RestartDecision::Retry { delay, .. } => delay.as_secs(),
                RestartDecision::GiveUp => panic!("gave up early"),
            })
            .collect();
        assert_eq!(delays, [1, 2, 4, 8]);
        assert_eq!(
            tracker.record(start + Duration::from_secs(60)),
            RestartDecision::GiveUp
        );
    }

    #[test]
    fn old_crashes_leave_the_window() {
        let start = Instant::now();
        let mut tracker = CrashTracker::new();
        for n in 0..4 {
            tracker.record(start + Duration::from_secs(n));
        }
        // Two minutes after the first crash, the first one no longer counts.
        let later = start + CRASH_WINDOW;
        assert_eq!(
            tracker.record(later),
            RestartDecision::Retry {
                crashes: 4,
                delay: Duration::from_secs(8)
            }
        );
        // Long after everything, the count starts over.
        assert_eq!(
            tracker.record(later + CRASH_WINDOW * 2),
            RestartDecision::Retry {
                crashes: 1,
                delay: Duration::from_secs(1)
            }
        );
    }
}
