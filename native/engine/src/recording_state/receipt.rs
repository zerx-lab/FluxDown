//! Persisted publication receipt schema and pure path rebasing. Storage can
//! migrate a receipt within its transaction without depending on recording I/O.
use std::path::PathBuf;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::DownloadError;
use crate::file_hash::PersistentFileVersion;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileProof {
    pub(crate) path: PathBuf,
    pub(crate) version: PersistentFileVersion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) created: Option<SystemTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) digest: Option<[u8; 32]>,
}

impl FileProof {
    pub(crate) fn verifies(&self, actual: &Self) -> bool {
        self.path == actual.path
            && ((self.version == actual.version
                && self.created.is_none_or(|time| actual.created == Some(time))
                && self.digest.is_none_or(|hash| actual.digest == Some(hash)))
                || (self.version.remount_candidate(&actual.version)
                    && self.created.is_some()
                    && self.created == actual.created
                    && self.digest.is_some()
                    && self.digest == actual.digest))
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub(crate) primary: FileProof,
    pub(crate) artifacts: Vec<FileProof>,
}

impl Receipt {
    pub(crate) fn verifies(&self, actual: &Self) -> bool {
        self.primary.verifies(&actual.primary)
            && self.artifacts.len() == actual.artifacts.len()
            && self
                .artifacts
                .iter()
                .zip(&actual.artifacts)
                .all(|(expected, observed)| expected.verifies(observed))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Phase {
    Intent,
    Landed(Receipt),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Journal {
    pub(crate) version: u8,
    pub(crate) task: String,
    pub(crate) operation: String,
    pub(crate) video: FileProof,
    pub(crate) audio: Option<FileProof>,
    pub(crate) target: PathBuf,
    pub(crate) phase: Phase,
}

pub(crate) fn isolated(reason: &str) -> DownloadError {
    DownloadError::Other(format!("recording delivery isolated: {reason}"))
}

impl Journal {
    pub(crate) fn decode(id: &str, raw: &str) -> Result<Self, DownloadError> {
        let record: Self =
            serde_json::from_str(raw).map_err(|_| isolated("unreadable delivery record"))?;
        if record.version != 1
            || record.task != id
            || uuid::Uuid::parse_str(&record.operation).is_err()
            || !record.target.is_absolute()
            || !record.video.path.is_absolute()
            || record.video.version.len() == 0
            || record
                .audio
                .as_ref()
                .is_some_and(|file| !file.path.is_absolute() || file.version.len() == 0)
        {
            return Err(isolated("unknown or inconsistent delivery record"));
        }
        Ok(record)
    }

    pub(crate) fn encode(&self) -> Result<String, DownloadError> {
        serde_json::to_string(self).map_err(|_| isolated("cannot encode delivery record"))
    }
}

/// An iOS container move changes names, not ownership. Leave the original
/// versions intact for `reconcile` to verify against the relocated files.
#[cfg(any(target_os = "ios", all(test, unix)))]
pub(crate) fn rebase_paths(
    id: &str,
    raw: &str,
    rebase: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, DownloadError> {
    let mut record = match Journal::decode(id, raw) {
        Ok(record) => record,
        Err(error) => {
            tracing::warn!(%error, "preserving isolated delivery record during iOS migration");
            return Ok(None);
        }
    };
    let mut changed = false;
    let mut relocate = |path: &mut PathBuf| {
        if let Some(new) = path.to_str().and_then(&rebase) {
            *path = new.into();
            changed = true;
        }
    };
    relocate(&mut record.target);
    relocate(&mut record.video.path);
    if let Some(audio) = &mut record.audio {
        relocate(&mut audio.path);
    }
    if let Phase::Landed(receipt) = &mut record.phase {
        relocate(&mut receipt.primary.path);
        for artifact in &mut receipt.artifacts {
            relocate(&mut artifact.path);
        }
    }
    changed.then(|| record.encode()).transpose()
}
