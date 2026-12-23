//! Bounded, per-active-task evidence. Never interpolate missing samples or use the UI's EMA.

use std::time::{Duration, Instant, SystemTime};

const WINDOW: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
struct Sample {
    at: Instant,
    received: Option<i64>,
    written: i64,
}

impl Sample {
    fn counter(self) -> i64 {
        self.received.unwrap_or(self.written)
    }
}

#[derive(Debug, Default)]
pub(crate) struct DiagnosticWindows {
    // Four contiguous endpoints, newest first. All belong to the same source and generation.
    endpoints: [Option<Sample>; 4],
    latest: Option<(Sample, SystemTime)>,
    generation: u64,
    awaiting_first_growth: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WindowEvidence {
    pub received: bool,
    /// Oldest to newest, rounded down for display only.
    pub rates_bps: [u64; 3],
    pub no_progress: bool,
    pub written_stalled: bool,
    /// Largest positive exclusive network limit reached at 90% in every window.
    /// Zero means no such limit, including for write-only measurements.
    pub max_near_limit_bps: u64,
}

impl DiagnosticWindows {
    /// Call on pause, exit from downloading, or a known gap in progress events.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn observe_progress(
        &mut self,
        now: Instant,
        runtime: &crate::transfer_activity::TaskRuntime,
        received: Option<i64>,
        progress: i64,
        generation: u64,
        rebase: bool,
    ) {
        if runtime.display_only_progress {
            self.reset();
        } else {
            self.observe(now, received, progress, generation, rebase);
        }
    }

    /// `generation` changes with run, route, policy or counter epoch. `rebase` marks a
    /// checkpoint/reuse jump: magnitude alone cannot distinguish it from a fast transfer.
    pub fn observe(
        &mut self,
        now: Instant,
        received: Option<i64>,
        written: i64,
        generation: u64,
        rebase: bool,
    ) {
        self.observe_at(
            (now, SystemTime::now()),
            received,
            written,
            generation,
            rebase,
        );
    }

    fn observe_at(
        &mut self,
        (now, wall): (Instant, SystemTime),
        received: Option<i64>,
        written: i64,
        generation: u64,
        rebase: bool,
    ) {
        if written < 0 || received.is_some_and(|bytes| bytes < 0) {
            self.reset();
            return;
        }
        let sample = Sample {
            at: now,
            received,
            written,
        };
        let previous = self.latest.replace((sample, wall));
        let continuous = previous.is_some_and(|(last, previous_wall)| {
            received.is_some() == last.received.is_some()
                && written >= last.written
                && sample.counter() >= last.counter()
                && continuous_gap((now, wall), (last.at, previous_wall))
        });
        let Some(start) =
            self.endpoints[0].filter(|_| continuous && !rebase && generation == self.generation)
        else {
            self.endpoints = [Some(sample), None, None, None];
            self.generation = generation;
            self.awaiting_first_growth = !rebase;
            return;
        };
        // A resumed task may report zero repeatedly before publishing its existing bytes.
        if self.awaiting_first_growth && sample.counter() > start.counter() {
            self.endpoints = [Some(sample), None, None, None];
            self.awaiting_first_growth = false;
        } else if now.duration_since(start.at) >= WINDOW {
            self.endpoints.rotate_right(1);
            self.endpoints[0] = Some(sample);
        }
    }

    pub fn snapshot(&self, now: Instant) -> Option<WindowEvidence> {
        self.snapshot_at((now, SystemTime::now()))
    }

    fn snapshot_at(&self, now: (Instant, SystemTime)) -> Option<WindowEvidence> {
        let (latest, wall) = self.latest?;
        if !continuous_gap(now, (latest.at, wall)) {
            return None;
        }
        let [Some(d), Some(c), Some(b), Some(a)] = self.endpoints else {
            return None;
        };
        let mut max_near_limit_bps = if d.received.is_some() { u64::MAX } else { 0 };
        let rates_bps = [(a, b), (b, c), (c, d)].map(|(start, end)| {
            // Close only on real samples; use actual elapsed time including scheduling jitter.
            // Nonnegative i64 deltas scaled by 10^10 fit in u128; each span is >= 10 s.
            let scaled = (end.counter() - start.counter()) as u128 * 1_000_000_000;
            let nanos = end.at.duration_since(start.at).as_nanos();
            // floor(rate / 0.9) keeps the threshold exact even for sub-byte/s fractions.
            if max_near_limit_bps != 0 {
                max_near_limit_bps = max_near_limit_bps.min((scaled * 10 / (nanos * 9)) as u64);
            }
            (scaled / nanos) as u64
        });
        // New activity in the open window immediately invalidates a stall observation.
        let no_writes = latest.written == a.written;
        Some(WindowEvidence {
            received: d.received.is_some(),
            rates_bps,
            no_progress: no_writes && latest.counter() == a.counter(),
            written_stalled: no_writes && d.counter() > a.counter(),
            max_near_limit_bps,
        })
    }
}

// Linux Instant can stop during suspend. Wall time vetoes gaps and rollback,
// but never contributes to the elapsed time used to calculate rates.
fn continuous_gap(
    (now, wall): (Instant, SystemTime),
    (last, prior): (Instant, SystemTime),
) -> bool {
    now.checked_duration_since(last)
        .is_some_and(|d| d <= WINDOW)
        && wall.duration_since(prior).is_ok_and(|d| d <= WINDOW)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn suspend_and_wall_rollback_require_three_fresh_windows() {
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        for resumed in [wall + Duration::from_secs(3600), wall] {
            let mut windows = DiagnosticWindows::default();
            for secs in [0, 10, 20, 30] {
                let now = (at(start, secs), wall + Duration::from_secs(secs));
                windows.observe_at(now, Some(10), 10, 1, false);
                assert_eq!(windows.snapshot_at(now).is_some(), secs == 30);
            }
            assert!(windows.snapshot_at((at(start, 31), resumed)).is_none());
            for secs in [0, 10, 20, 30] {
                let now = (at(start, 31 + secs), resumed + Duration::from_secs(secs));
                windows.observe_at(now, Some(10), 10, 1, false);
                assert_eq!(windows.snapshot_at(now).is_some(), secs == 30);
            }
        }
    }

    #[test]
    fn only_three_complete_windows_and_each_must_meet_the_limit() {
        let start = Instant::now();
        let mut windows = DiagnosticWindows::default();
        for (secs, bytes) in [(0, 0), (1, 5_000), (11, 5_089), (21, 5_180), (30, 5_270)] {
            let now = at(start, secs);
            windows.observe(now, Some(bytes), 0, 0, false);
            assert_eq!(windows.snapshot(now), None);
        }
        windows.observe(at(start, 31), Some(5_270), 0, 0, false);
        let first = windows.snapshot(at(start, 31)).unwrap();
        assert_eq!(first.rates_bps, [8, 9, 9]);
        assert_eq!(first.max_near_limit_bps, 9);
        assert!(first.written_stalled);
        assert!(!first.no_progress);
        windows.observe(at(start, 41), Some(5_369), 1, 0, false);
        let next = windows.snapshot(at(start, 41)).unwrap();
        assert_eq!(next.rates_bps, [9, 9, 9]);
        assert_eq!(next.max_near_limit_bps, 10);
        assert!(!next.written_stalled);
    }

    #[test]
    fn exact_fractional_threshold_is_not_a_zero_byte_stall() {
        let start = Instant::now();
        let mut windows = DiagnosticWindows::default();
        for i in 0..=3 {
            windows.observe(at(start, i * 10), Some(i as i64 * 9), 0, 1, i == 0);
        }
        let evidence = windows.snapshot(at(start, 30)).unwrap();
        assert_eq!(evidence.rates_bps, [0; 3]);
        assert_eq!(evidence.max_near_limit_bps, 1);
        assert!(!evidence.no_progress);
    }

    #[test]
    fn uses_actual_elapsed_time_and_does_not_overflow_large_counters() {
        let start = Instant::now();
        let mut windows = DiagnosticWindows::default();
        let delta = i64::MAX / 3;
        for step in 0..3 {
            let secs = step * 11;
            let bytes = step as i64 * delta;
            windows.observe(at(start, secs), Some(bytes), 0, 0, step == 0);
            windows.observe(at(start, secs + 9), Some(bytes), 0, 0, false);
        }
        windows.observe(at(start, 33), Some(delta * 3), 0, 0, false);
        let evidence = windows.snapshot(at(start, 33)).unwrap();
        assert_eq!(evidence.rates_bps, [delta as u64 / 11; 3]);
        assert_eq!(
            evidence.max_near_limit_bps,
            (delta as u128 * 10 / 99) as u64
        );
        windows.observe(at(start, 34), Some(delta * 3), 1, 0, false);
        assert!(!windows.snapshot(at(start, 34)).unwrap().written_stalled);
    }

    #[test]
    fn switching_in_either_direction_cannot_join_unrelated_counters() {
        let start = Instant::now();
        let mut windows = DiagnosticWindows::default();
        for (offset, received) in [(0, None), (31, Some(500_000)), (62, None)] {
            for step in [0, 10, 20, 30] {
                let now = at(start, offset + step);
                windows.observe(now, received, 100, 1, false);
                if step < 30 {
                    assert_eq!(windows.snapshot(now), None);
                } else {
                    let evidence = windows.snapshot(now).unwrap();
                    assert_eq!(evidence.received, received.is_some());
                    assert!(evidence.no_progress);
                    assert_eq!(evidence.max_near_limit_bps, 0);
                    assert!(!evidence.written_stalled);
                }
            }
        }
    }

    #[test]
    fn missing_sample_pause_epoch_rollback_and_known_jump_invalidate_history() {
        let start = Instant::now();
        for (secs, bytes, epoch, rebase) in [
            (41, 100, 1, false),
            (31, 100, 2, false),
            (31, 99, 1, false),
            (31, -1, 1, false),
            (31, i64::MAX, 1, true),
            (29, 100, 1, false),
        ] {
            let mut windows = DiagnosticWindows::default();
            for step in [0, 10, 20, 30] {
                windows.observe(at(start, step), None, 100, 1, step == 0);
            }
            assert!(windows.snapshot(at(start, 30)).unwrap().no_progress);
            assert_eq!(windows.snapshot(at(start, 61)), None);
            let now = at(start, secs);
            windows.observe(now, None, bytes, epoch, rebase);
            assert_eq!(windows.snapshot(now), None);
            for step in [10, 20, 30, 40] {
                windows.observe(at(now, step), None, bytes.max(0), epoch, false);
            }
            assert!(windows.snapshot(at(now, 40)).unwrap().no_progress);
            windows.reset();
            assert_eq!(windows.snapshot(at(now, 40)), None);
        }
    }

    #[test]
    fn delayed_resume_jump_restarts_the_whole_observation_period() {
        let start = Instant::now();
        let mut windows = DiagnosticWindows::default();
        for step in [0, 10, 20, 30] {
            windows.observe(at(start, step), None, 0, 0, false);
        }
        assert!(windows.snapshot(at(start, 30)).unwrap().no_progress);
        for step in [0, 10, 20, 30] {
            let now = at(start, 31 + step);
            windows.observe(now, None, 1_000_000 + step as i64 * 500, 0, false);
            if step < 30 {
                assert_eq!(windows.snapshot(now), None);
            } else {
                let evidence = windows.snapshot(now).unwrap();
                assert_eq!(evidence.rates_bps, [500; 3]);
                assert_eq!(evidence.max_near_limit_bps, 0);
            }
        }
    }
}
