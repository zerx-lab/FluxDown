//! Recording lifecycle and generation ownership, independent of storage and transport.
//! The manager owns one control per worker generation; the DB owns the claim registry.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::error::DownloadError;

pub(crate) mod receipt;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Running,
    Save,
    Preserve,
    Delete,
    Sealing,
}

enum Stop {
    Save,
    Preserve,
    Delete,
}

// A stop may only strengthen an earlier request. Sealing already owns the outcome.
fn after_stop(phase: Phase, request: Stop) -> Phase {
    match (phase, request) {
        (Phase::Sealing, _) => Phase::Sealing,
        (Phase::Delete, _) | (_, Stop::Delete) => Phase::Delete,
        (Phase::Preserve, _) | (_, Stop::Preserve) => Phase::Preserve,
        (_, Stop::Save) => Phase::Save,
    }
}

fn admits_write(phase: Phase) -> bool {
    matches!(phase, Phase::Running)
}

fn can_share_tracks(same_run: bool, held: u8, requested: u8) -> bool {
    same_run && held & requested == 0
}

enum Decision {
    Publish,
    Cancel,
    Busy,
    Empty,
}

fn decide_seal(phase: Phase, writing: bool, media: bool) -> Decision {
    match phase {
        Phase::Preserve | Phase::Delete | Phase::Sealing => Decision::Cancel,
        Phase::Running | Phase::Save if writing => Decision::Busy,
        Phase::Running | Phase::Save if media => Decision::Publish,
        Phase::Running => Decision::Empty,
        Phase::Save => Decision::Cancel,
    }
}

#[derive(Default)]
struct State {
    phase: Phase,
    writers: usize,
}

struct Run {
    task_id: String,
    state: Mutex<State>,
}

#[derive(Clone)]
pub(crate) struct Control(Arc<Run>);

// No Clone: the journal consumes this once. Holding the generation also keeps
// a late stop from being mistaken for a stop of a subsequent worker.
pub(crate) struct Seal {
    generation: Control,
}

impl Seal {
    pub(crate) fn authorize(self, claims: &Claims, task_id: &str) -> Result<Claim, DownloadError> {
        self.generation.check_task(task_id)?;
        claims.acquire(&self.generation, BOTH)
    }
}

const PRIMARY: u8 = 1;
const AUDIO: u8 = 2;
const BOTH: u8 = PRIMARY | AUDIO;

// The DB instance scopes claims to one data directory. Never hold the lock
// over filesystem or database I/O. A claim owns its slots until drop.
#[derive(Clone, Default)]
pub(crate) struct Claims(Arc<Mutex<Slots>>);

type Slots = HashMap<String, (Control, u8)>;

pub(crate) struct Claim {
    claims: Claims,
    run: Control,
    slots: u8,
}

impl Claims {
    fn acquire(&self, run: &Control, slots: u8) -> Result<Claim, DownloadError> {
        let mut claims = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((owner, held)) = claims.get_mut(run.id()) {
            if !can_share_tracks(Arc::ptr_eq(&owner.0, &run.0), *held, slots) {
                return Err(DownloadError::Other(
                    "recording track already in use".into(),
                ));
            }
            *held |= slots;
        } else {
            claims.insert(run.id().to_owned(), (run.clone(), slots));
        }
        Ok(Claim {
            claims: self.clone(),
            run: run.clone(),
            slots,
        })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut claims = self.claims.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, held)) = claims.get_mut(self.run.id()) {
            *held &= !self.slots;
            if *held == 0 {
                claims.remove(self.run.id());
            }
        }
    }
}

pub(crate) struct WritePermit(Control);

impl Drop for WritePermit {
    fn drop(&mut self) {
        self.0.state().writers -= 1;
    }
}

impl Control {
    pub(crate) fn new(task_id: &str) -> Self {
        Self(Arc::new(Run {
            task_id: task_id.to_owned(),
            state: Mutex::default(),
        }))
    }

    pub(crate) fn id(&self) -> &str {
        &self.0.task_id
    }

    pub(crate) fn claim(&self, claims: &Claims, audio: bool) -> Result<Claim, DownloadError> {
        let state = self.state();
        if !admits_write(state.phase) {
            return Err(DownloadError::Cancelled);
        }
        claims.acquire(self, if audio { AUDIO } else { PRIMARY })
    }

    fn check_task(&self, task_id: &str) -> Result<(), DownloadError> {
        if task_id != self.0.task_id {
            return Err(DownloadError::Other("recording task changed".into()));
        }
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn is_saving(&self) -> bool {
        self.state().phase == Phase::Save
    }

    fn stop(&self, request: Stop) {
        let mut state = self.state();
        state.phase = after_stop(state.phase, request);
    }

    pub(crate) fn save(&self) {
        self.stop(Stop::Save);
    }

    pub(crate) fn preserve(&self) {
        self.stop(Stop::Preserve);
    }

    #[cfg(test)]
    pub(crate) fn is_deleted(&self) -> bool {
        self.state().phase == Phase::Delete
    }

    pub(crate) fn delete(&self) {
        self.stop(Stop::Delete);
    }

    pub(crate) fn writer(&self) -> Result<WritePermit, DownloadError> {
        let mut state = self.state();
        if !admits_write(state.phase) {
            return Err(DownloadError::Cancelled);
        }
        state.writers += 1;
        Ok(WritePermit(self.clone()))
    }

    // Called after all track workers have joined, on natural end or a user save.
    // A successful transition orders publication before a concurrent deletion.
    pub(crate) fn seal(&self, has_media: bool) -> Result<Seal, DownloadError> {
        let mut state = self.state();
        match decide_seal(state.phase, state.writers != 0, has_media) {
            Decision::Publish => {}
            Decision::Cancel => return Err(DownloadError::Cancelled),
            Decision::Busy => {
                return Err(DownloadError::Other("recording writer still active".into()));
            }
            Decision::Empty => {
                return Err(DownloadError::Other("recording ended without media".into()));
            }
        }
        state.phase = Phase::Sealing;
        Ok(Seal {
            generation: self.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Claims, Control};
    use crate::error::DownloadError;

    #[test]
    fn stop_during_append_drains_only_the_admitted_unit() -> Result<(), DownloadError> {
        let run = Control::new("stream");
        let track = run.clone();
        let unit = track.writer()?;
        run.save();
        assert!(track.writer().is_err());
        assert!(run.seal(true).is_err());
        drop(unit);
        let _ticket = run.seal(true)?;
        run.delete();
        assert!(track.seal(true).is_err());
        assert!(track.writer().is_err());
        Ok(())
    }

    #[test]
    fn preserve_or_delete_wins_before_seal_and_is_generation_local() {
        for interrupt in [Control::preserve, Control::delete] {
            let old = Control::new("stream");
            old.save();
            interrupt(&old);
            old.save();
            let new = Control::new("stream");
            assert!(matches!(old.seal(true), Err(DownloadError::Cancelled)));
            assert!(old.writer().is_err());
            assert!(new.seal(true).is_ok());
        }
    }

    #[test]
    fn tickets_cannot_be_used_for_a_different_task() -> Result<(), DownloadError> {
        let claims = Claims::default();
        let run = Control::new("stream");
        assert!(run.seal(true)?.authorize(&claims, "other").is_err());
        let run = Control::new("stream");
        let audio = run.claim(&claims, true)?;
        let video = run.claim(&claims, false)?;
        drop(video);
        assert!(Control::new("stream").claim(&claims, false).is_err());
        assert!(run.seal(true)?.authorize(&claims, "stream").is_err());
        drop(audio);
        Ok(())
    }

    #[test]
    fn seal_excludes_both_tracks_until_the_publisher_releases_them() -> Result<(), DownloadError> {
        let claims = Claims::default();
        let run = Control::new("stream");
        let seal = run.seal(true)?;
        run.delete();
        assert!(!run.is_deleted());
        let publishing = seal.authorize(&claims, "stream")?;
        let next = Control::new("stream");
        for audio in [false, true] {
            assert!(next.claim(&claims, audio).is_err());
            assert!(run.claim(&claims, audio).is_err());
        }
        drop(publishing);
        let primary = next.claim(&claims, false)?;
        let audio = next.claim(&claims, true)?;
        assert!(next.claim(&claims, false).is_err());
        drop((primary, audio));
        Ok(())
    }

    #[test]
    fn claims_are_shared_only_by_clones_of_the_same_registry() -> Result<(), DownloadError> {
        let first = Claims::default();
        let same = first.clone();
        let isolated = Claims::default();
        let _claim = Control::new("stream").claim(&first, false)?;
        assert!(Control::new("stream").claim(&same, false).is_err());
        assert!(Control::new("stream").claim(&isolated, false).is_ok());
        Ok(())
    }

    #[test]
    fn empty_end_is_not_an_artifact() {
        let run = Control::new("stream");
        assert!(matches!(run.seal(false), Err(DownloadError::Other(_))));
        run.save();
        assert!(matches!(run.seal(false), Err(DownloadError::Cancelled)));
    }
}
