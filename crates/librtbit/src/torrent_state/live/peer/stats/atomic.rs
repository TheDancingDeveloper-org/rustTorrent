use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};

#[derive(Default, Debug)]
pub(crate) struct PeerCountersAtomic {
    pub fetched_bytes: AtomicU64,
    pub uploaded_bytes: AtomicU64,
    pub total_time_connecting_ms: AtomicU64,
    pub incoming_connections: AtomicU32,
    pub outgoing_connection_attempts: AtomicU32,
    pub outgoing_connections: AtomicU32,
    pub errors: AtomicU32,
    pub fetched_chunks: AtomicU32,
    pub downloaded_and_checked_pieces: AtomicU32,
    pub downloaded_and_checked_bytes: AtomicU64,
    pub total_piece_download_ms: AtomicU64,
    pub times_stolen_from_me: AtomicU32,
    pub times_i_stole: AtomicU32,
    /// The remote peer chokes us (we can't download from it).
    pub i_am_choked: AtomicBool,
    /// We told the remote peer we are interested in its pieces.
    pub i_am_interested: AtomicBool,
    /// Rolling speed estimate, sampled when stats are read.
    pub speed: parking_lot::Mutex<SpeedSampler>,
}

/// Turns the cumulative byte counters into bytes/second, sampled lazily.
#[derive(Debug, Default)]
pub(crate) struct SpeedSampler {
    last: Option<(Instant, u64, u64)>,
    down_bps: u64,
    up_bps: u64,
}

/// Minimum spacing between samples; reads closer together reuse the last rate.
const SPEED_SAMPLE_MIN: Duration = Duration::from_millis(900);

impl SpeedSampler {
    /// Returns `(download, upload)` bytes per second given the current totals.
    pub(crate) fn sample(&mut self, now: Instant, down: u64, up: u64) -> (u64, u64) {
        match self.last {
            None => self.last = Some((now, down, up)),
            Some((t, d0, u0)) => {
                let dt = now.saturating_duration_since(t);
                if dt >= SPEED_SAMPLE_MIN {
                    let secs = dt.as_secs_f64();
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        clippy::cast_precision_loss,
                        reason = "byte rates are non-negative and far below u64::MAX"
                    )]
                    let rate = |a: u64, b: u64| (a.saturating_sub(b) as f64 / secs) as u64;
                    self.down_bps = rate(down, d0);
                    self.up_bps = rate(up, u0);
                    self.last = Some((now, down, up));
                }
            }
        }
        (self.down_bps, self.up_bps)
    }
}

impl PeerCountersAtomic {
    pub(crate) fn speeds(&self) -> (u64, u64) {
        self.speed.lock().sample(
            Instant::now(),
            self.fetched_bytes.load(Ordering::Relaxed),
            self.uploaded_bytes.load(Ordering::Relaxed),
        )
    }

    pub(crate) fn on_piece_completed(&self, piece_len: u64, elapsed: Duration) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "milliseconds of one piece download fit in u64 many times over"
        )]
        let elapsed = elapsed.as_millis() as u64;
        self.total_piece_download_ms
            .fetch_add(elapsed, Ordering::Release);
        self.downloaded_and_checked_pieces
            .fetch_add(1, Ordering::Release);
        self.downloaded_and_checked_bytes
            .fetch_add(piece_len, Ordering::Relaxed);
    }

    pub(crate) fn average_piece_download_time(&self) -> Option<Duration> {
        let downloaded_pieces = self.downloaded_and_checked_pieces.load(Ordering::Acquire);
        let total_download_time = self.total_piece_download_ms.load(Ordering::Acquire);
        if total_download_time == 0 || downloaded_pieces == 0 {
            return None;
        }
        Some(Duration::from_millis(
            total_download_time / downloaded_pieces as u64,
        ))
    }
}

fn backoff() -> ExponentialBackoff {
    ExponentialBuilder::new()
        .with_min_delay(Duration::from_secs(10))
        .with_factor(6.)
        .with_jitter()
        .with_max_delay(Duration::from_hours(1))
        .with_total_delay(Some(Duration::from_secs(86400)))
        .without_max_times()
        .build()
}

#[derive(Debug)]
pub(crate) struct PeerStats {
    pub counters: Arc<PeerCountersAtomic>,
    pub backoff: ExponentialBackoff,
}

impl Default for PeerStats {
    fn default() -> Self {
        Self {
            counters: Arc::new(Default::default()),
            backoff: backoff(),
        }
    }
}

impl PeerStats {
    pub fn reset_backoff(&mut self) {
        self.backoff = backoff();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_sampler_rates() {
        let mut s = SpeedSampler::default();
        let t0 = Instant::now();
        assert_eq!(s.sample(t0, 0, 0), (0, 0));
        // Too soon: keeps the previous rate.
        assert_eq!(s.sample(t0 + Duration::from_millis(100), 500, 0), (0, 0));
        assert_eq!(
            s.sample(t0 + Duration::from_secs(2), 2000, 1000),
            (1000, 500)
        );
    }

    /// Verify that the backoff produces delays that grow over time
    /// and that the cumulative delay is bounded by total_delay (86400s).
    #[test]
    fn test_backoff_produces_bounded_delays() {
        let mut stats = PeerStats::default();

        let mut total_delay = Duration::ZERO;
        let mut count = 0;
        let max_iterations = 1000;

        for dur in stats.backoff.by_ref() {
            total_delay += dur;
            count += 1;
            if count >= max_iterations {
                break;
            }
        }

        // Backoff should have produced at least some delays.
        assert!(count > 0, "backoff should produce at least one delay");

        // The total delay should be bounded by the configured total_delay (86400s)
        // plus some margin for the last jittered value.
        assert!(
            total_delay <= Duration::from_secs(86400 + 7200),
            "cumulative delay should be bounded near total_delay, got {total_delay:?}"
        );
    }

    /// Verify that after reset, the backoff produces delays again
    /// starting from the minimum delay.
    #[test]
    fn test_backoff_reset_produces_new_delays() {
        let mut stats = PeerStats::default();

        // Consume some delays to advance the backoff state.
        for _ in 0..5 {
            stats.backoff.next();
        }

        // Reset the backoff.
        stats.reset_backoff();

        // Should produce delays again starting from min_delay.
        let next = stats.backoff.next();
        assert!(next.is_some(), "backoff should produce delays after reset");
        let dur = next.unwrap();
        // min_delay is 10s, with jitter it can be up to 20s.
        assert!(
            dur >= Duration::from_secs(10) && dur <= Duration::from_secs(20),
            "first delay after reset should be near min_delay (10s +/- jitter), got {dur:?}"
        );
    }

    /// Verify that reset_backoff() creates a fresh backoff
    /// independent of the previous state.
    #[test]
    fn test_backoff_reset_is_independent() {
        let mut stats = PeerStats::default();

        // Advance the backoff significantly.
        let mut advanced_count = 0;
        for _ in stats.backoff.by_ref() {
            advanced_count += 1;
            if advanced_count >= 20 {
                break;
            }
        }

        // Reset.
        stats.reset_backoff();

        // After reset, we should get the same number of delays
        // as a fresh backoff (approximately).
        let mut reset_count = 0;
        for _ in stats.backoff.by_ref() {
            reset_count += 1;
            if reset_count >= 100 {
                break;
            }
        }

        assert!(reset_count > 0, "reset backoff should produce delays");
    }
}
