//! Device-local intake receipts: one pending aggregate and the last receipt shown in the tray.

use std::sync::{Mutex, PoisonError};

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::background_effects::{NOTIFY_DEBOUNCE, NOTIFY_MAX_WAIT};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct QuietBatch {
    accepted: usize,
    not_added: usize,
}

impl QuietBatch {
    pub(crate) fn for_notification(self, success: bool, failure: bool) -> Option<Self> {
        if self.accepted + self.not_added < 2 {
            return None;
        }
        let visible = Self {
            accepted: if success { self.accepted } else { 0 },
            not_added: if failure { self.not_added } else { 0 },
        };
        (visible.accepted != 0 || visible.not_added != 0).then_some(visible)
    }

    pub(crate) fn label(self, text: impl Fn(&str, usize) -> String) -> String {
        match (self.accepted, self.not_added) {
            (0, not_added) => text("quietBatchNotAdded", not_added),
            (accepted, 0) => text("quietBatchAdded", accepted),
            (accepted, not_added) => format!(
                "{} · {}",
                text("quietBatchAdded", accepted),
                text("quietBatchNotAdded", not_added),
            ),
        }
    }
}

struct Pending {
    batch: QuietBatch,
    first_at: Instant,
    flush_at: Instant,
}

#[derive(Default)]
struct Receipts {
    pending: Option<Pending>,
    latest: Option<QuietBatch>,
}

impl Receipts {
    fn record(&mut self, batch: QuietBatch, now: Instant) {
        if let Some(pending) = &mut self.pending {
            pending.batch.accepted += batch.accepted;
            pending.batch.not_added += batch.not_added;
            pending.flush_at = (now + NOTIFY_DEBOUNCE).min(pending.first_at + NOTIFY_MAX_WAIT);
        } else {
            self.pending = Some(Pending {
                batch,
                first_at: now,
                flush_at: now + NOTIFY_DEBOUNCE,
            });
        }
    }

    fn take_ready(&mut self, now: Instant) -> Option<QuietBatch> {
        if now < self.pending.as_ref()?.flush_at {
            return None;
        }
        let batch = self.pending.take()?.batch;
        self.latest = Some(batch);
        Some(batch)
    }
}

#[derive(Default)]
pub(crate) struct QuietBatches {
    receipts: Mutex<Receipts>,
    changed: Notify,
}

impl QuietBatches {
    pub(super) fn record(&self, requested: usize, accepted: usize) {
        if requested == 0 {
            return;
        }
        let batch = QuietBatch {
            accepted,
            not_added: requested - accepted,
        };
        self.receipts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record(batch, Instant::now());
        self.changed.notify_one();
    }

    #[cfg(feature = "desktop")]
    pub(super) fn latest(&self) -> Option<QuietBatch> {
        self.receipts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .latest
    }

    /// Cancellation safe: the pending aggregate is only consumed when returning it.
    pub(crate) async fn next(&self) -> QuietBatch {
        loop {
            let deadline = {
                let mut receipts = self.receipts.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(batch) = receipts.take_ready(Instant::now()) {
                    return batch;
                }
                receipts.pending.as_ref().map(|pending| pending.flush_at)
            };
            match deadline {
                Some(deadline) => tokio::select! {
                    () = tokio::time::sleep_until(deadline) => {},
                    () = self.changed.notified() => {},
                },
                None => self.changed.notified().await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Instant, NOTIFY_DEBOUNCE, NOTIFY_MAX_WAIT, QuietBatch, Receipts};
    use std::time::Duration;

    #[test]
    fn quiet_receipts_merge_success_and_rejection_across_consecutive_sends() {
        let mut receipts = Receipts::default();
        let start = Instant::now();
        receipts.record(
            QuietBatch {
                accepted: 1,
                not_added: 0,
            },
            start,
        );
        receipts.record(
            QuietBatch {
                accepted: 2,
                not_added: 1,
            },
            start + Duration::from_millis(100),
        );
        assert_eq!(receipts.take_ready(start + NOTIFY_DEBOUNCE), None);
        let due = start + Duration::from_millis(100) + NOTIFY_DEBOUNCE;
        let batch = receipts.take_ready(due).expect("receipt is due");
        assert_eq!(
            batch,
            QuietBatch {
                accepted: 3,
                not_added: 1,
            }
        );
        assert_eq!(receipts.latest, Some(batch));
        assert_eq!(
            receipts.take_ready(due),
            None,
            "do not resend the retained summary"
        );
        assert_eq!(
            batch.for_notification(true, false),
            Some(QuietBatch {
                accepted: 3,
                not_added: 0,
            })
        );
        assert_eq!(
            batch.for_notification(false, true),
            Some(QuietBatch {
                accepted: 0,
                not_added: 1,
            })
        );
        assert_eq!(batch.for_notification(false, false), None);
    }

    #[test]
    fn quiet_receipts_flush_under_continuous_intake_and_keep_single_in_tray_only() {
        let mut receipts = Receipts::default();
        let start = Instant::now();
        let success = QuietBatch {
            accepted: 1,
            not_added: 0,
        };
        for index in 0..5 {
            receipts.record(success, start + Duration::from_millis(600 * index));
        }
        let due = start + NOTIFY_MAX_WAIT;
        assert_eq!(
            receipts.take_ready(due),
            Some(QuietBatch {
                accepted: 5,
                not_added: 0,
            })
        );
        let rejection = QuietBatch {
            accepted: 0,
            not_added: 1,
        };
        receipts.record(rejection, due);
        let next = receipts
            .take_ready(due + NOTIFY_DEBOUNCE)
            .expect("receipt is due");
        assert_eq!(receipts.latest, Some(rejection));
        assert_eq!(next.for_notification(true, true), None);
    }
}
