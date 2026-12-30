//! Delay between attempts to restore a lost directory watch.
use std::time::Duration;

#[cfg(not(test))]
pub(crate) const FIRST: Duration = Duration::from_secs(30);
#[cfg(not(test))]
const LONGEST: Duration = Duration::from_secs(600);
#[cfg(test)]
pub(crate) const FIRST: Duration = Duration::from_millis(600);
#[cfg(test)]
const LONGEST: Duration = Duration::from_millis(1200);

/// Doubles after every failed attempt, so a directory that stays unavailable
/// does not keep NAS disks awake.
pub(crate) struct WatchBackoff {
    delay: Duration,
    longest: Duration,
}

impl Default for WatchBackoff {
    fn default() -> Self {
        Self {
            delay: FIRST,
            longest: LONGEST,
        }
    }
}

impl WatchBackoff {
    /// The wait before the next attempt.
    pub(crate) fn delay(&self) -> Duration {
        self.delay
    }

    /// Call when that wait has elapsed.
    pub(crate) fn lengthen(&mut self) {
        self.delay = self.delay.saturating_mul(2).min(self.longest);
    }

    /// Call after a recovery or an explicit user request.
    pub(crate) fn reset(&mut self) {
        self.delay = FIRST;
    }
}

#[cfg(test)]
mod tests {
    use super::{FIRST, WatchBackoff};

    #[test]
    fn delay_doubles_up_to_the_limit_and_resets() {
        let mut backoff = WatchBackoff {
            longest: FIRST * 5,
            ..Default::default()
        };
        let mut delays = Vec::new();
        for _ in 0..5 {
            delays.push(backoff.delay());
            backoff.lengthen();
        }
        assert_eq!(delays, [FIRST, FIRST * 2, FIRST * 4, FIRST * 5, FIRST * 5]);
        backoff.reset();
        assert_eq!(backoff.delay(), FIRST);
    }
}
