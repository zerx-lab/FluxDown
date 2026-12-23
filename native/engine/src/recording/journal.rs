//! One exclusive task writer owns publication. Neither a pathname nor a completed
//! row proves delivery: only a matching receipt can retire an intent.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::{Db, RecordingChange};
use crate::downloader::DownloadError;
use crate::file_hash::PersistentFileVersion;

#[cfg(all(test, unix))]
mod tests;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct FileProof {
    path: PathBuf,
    version: PersistentFileVersion,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    primary: FileProof,
    artifacts: Vec<FileProof>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Phase {
    Intent,
    Landed(Receipt),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u8,
    task: String,
    operation: String,
    video: FileProof,
    audio: Option<FileProof>,
    target: PathBuf,
    phase: Phase,
}

pub(super) fn isolated(reason: &str) -> DownloadError {
    DownloadError::Other(format!("recording delivery isolated: {reason}"))
}

impl Journal {
    fn decode(id: &str, raw: &str) -> Result<Self, DownloadError> {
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

    fn encode(&self) -> Result<String, DownloadError> {
        serde_json::to_string(self).map_err(|_| isolated("cannot encode delivery record"))
    }

    async fn sync_dirs(&self) -> Result<(), DownloadError> {
        let mut dirs = BTreeSet::new();
        let mut add = |path: &Path| -> Result<(), DownloadError> {
            let parent = path
                .parent()
                .ok_or_else(|| isolated("invalid delivery path"))?;
            dirs.insert(parent.to_owned());
            Ok(())
        };
        add(&self.video.path)?;
        if let Some(audio) = &self.audio {
            add(&audio.path)?;
        }
        add(&self.target)?;
        if let Phase::Landed(receipt) = &self.phase {
            add(&receipt.primary.path)?;
            for artifact in &receipt.artifacts {
                add(&artifact.path)?;
            }
        }
        sync_dirs(dirs).await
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

pub(crate) async fn sync_parents(path: &Path) -> Result<(), DownloadError> {
    let mut dir = std::path::absolute(path)?;
    if !dir.pop() {
        return Err(isolated("missing parent directory"));
    }
    sync_dirs(BTreeSet::from([dir])).await
}

// Android provisions the volume and package roots. The app can create entries
// inside them, but cannot open their parents under scoped storage.
#[cfg(any(target_os = "android", all(test, unix)))]
fn android_storage_root(dir: &Path) -> bool {
    let Some(parent) = dir.parent() else {
        return false;
    };
    if parent == Path::new("/data/data")
        || matches!(parent.parent(), Some(p) if p == Path::new("/data/user") || p == Path::new("/data/user_de"))
    {
        return true;
    }
    let volume = |p: &Path| {
        matches!(p.parent(), Some(base) if base == Path::new("/storage/emulated")
            || (base == Path::new("/storage") && p != Path::new("/storage/emulated")))
    };
    volume(dir)
        || (parent.ends_with("Android/data") && parent.ancestors().nth(2).is_some_and(volume))
}

async fn sync_dirs(dirs: BTreeSet<PathBuf>) -> Result<(), DownloadError> {
    tokio::task::spawn_blocking(move || {
        // A new nested directory needs its own entry synced in the next
        // directory up. Deduplicate shared ancestors and sync children first.
        let mut ancestors = BTreeSet::new();
        for dir in dirs {
            let resolved = dir.canonicalize()?;
            for parent in resolved.ancestors() {
                if !ancestors.insert(parent.to_owned()) {
                    break;
                }
                #[cfg(target_os = "android")]
                if android_storage_root(parent) {
                    break;
                }
            }
        }
        for dir in ancestors.into_iter().rev() {
            crate::bt_durability::sync_dir(&dir)?;
        }
        std::io::Result::Ok(())
    })
    .await
    .map_err(|error| DownloadError::Other(format!("recording directory sync: {error}")))??;
    Ok(())
}

async fn synced_file(path: &Path) -> Result<FileProof, DownloadError> {
    let path = std::path::absolute(path)?;
    let version = PersistentFileVersion::capture(&path)
        .await?
        .filter(|version| {
            version.len() > 0
                && match version {
                    PersistentFileVersion::Unix { inode, .. } => *inode != 0,
                    PersistentFileVersion::Windows { identity, .. } => {
                        identity.1 != 0 || identity.2 != 0
                    }
                }
        })
        .ok_or_else(|| isolated("missing, empty or non-regular media file"))?;
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(&path)
        .await?;
    file.sync_all().await?;
    if PersistentFileVersion::capture(&path).await?.as_ref() != Some(&version) {
        return Err(isolated("media changed during sync"));
    }
    Ok(FileProof { path, version })
}

async fn source(
    db: &Db,
    id: &str,
    path: &Path,
    key: &str,
) -> Result<(FileProof, Option<super::store::Refresh>), DownloadError> {
    let raw = db
        .get_config(key)
        .await?
        .ok_or_else(|| isolated("missing or invalid track checkpoint"))?;
    let proof = synced_file(path).await?;
    let refresh = super::store::verify_source(id, key, raw, &proof.path, &proof.version).await?;
    Ok((proof, refresh))
}

async fn receipt(db: &Db, id: &str, path: &Path) -> Result<Receipt, DownloadError> {
    let primary = synced_file(path).await?;
    let mut names = db.load_task_artifacts(id).await?;
    names.sort_unstable();
    let mut artifacts = Vec::with_capacity(names.len());
    for name in names {
        if !crate::intercept::patch::valid_file_name(&name)
            || Path::new(&name).file_name() != Some(name.as_ref())
        {
            return Err(isolated("invalid artifact name"));
        }
        let artifact = primary.path.with_file_name(name);
        if artifact != primary.path {
            artifacts.push(synced_file(&artifact).await?);
        }
    }
    Ok(Receipt { primary, artifacts })
}

async fn commit(db: &Db, id: &str, change: RecordingChange<'_>) -> Result<(), DownloadError> {
    if !db.commit_recording_change(id, change).await? {
        return Err(isolated("task or pending delivery changed"));
    }
    Ok(())
}

/// Only the publisher that created an intent may submit its receipt.
#[derive(Debug)]
pub(crate) struct Delivery {
    task: String,
    operation: String,
    empty_audio: Option<Box<PersistentFileVersion>>,
}

impl Delivery {
    /// A video-only publication releases the audio reservation, but may
    /// unlink only the empty file committed by this recording.
    pub(crate) async fn remove_empty_audio(
        &self,
        db: &Db,
        path: &Path,
    ) -> Result<(), DownloadError> {
        if let Some(expected) = self.empty_audio.as_deref()
            && PersistentFileVersion::capture(path).await?.as_ref() == Some(expected)
        {
            return crate::output::remove_muxed_audio(db, &self.task, path, true).await;
        }
        db.record_audio_partial(&self.task, "").await?;
        Ok(())
    }
}

/// After draining all writers, before the first remux, rename or publication.
pub(crate) async fn begin(
    db: &Db,
    id: &str,
    seal: super::Seal,
    video: &Path,
    audio: Option<&Path>,
    target: &Path,
) -> Result<Delivery, DownloadError> {
    let _claim = seal.authorize(db, id)?;
    let (video, video_refresh) = source(db, id, video, &format!("hls_resume_{id}")).await?;
    let audio_key = format!("hls_audio_resume_{id}");
    let (audio, audio_refresh, empty_audio) = match audio {
        Some(path) => {
            let (proof, refresh) = source(db, id, path, &audio_key).await?;
            (Some(proof), refresh, None)
        }
        None => {
            let empty = match db.get_config(&audio_key).await? {
                Some(raw) => {
                    let version = super::store::committed_version(id, &audio_key, &raw)
                        .filter(|version| version.len() == 0)
                        .ok_or_else(|| {
                            isolated("cannot omit a committed or unverified audio track")
                        })?;
                    Some(Box::new(version))
                }
                None => None,
            };
            (None, None, empty)
        }
    };
    if video_refresh.is_some() || audio_refresh.is_some() {
        // Hashing either track can take time. Recheck both names, not just
        // the locked descriptors, before claiming the sources.
        for input in std::iter::once(&video).chain(audio.iter()) {
            if PersistentFileVersion::capture(&input.path).await?.as_ref() != Some(&input.version) {
                return Err(isolated("track changed during verification"));
            }
        }
    }
    let record = Journal {
        version: 1,
        task: id.to_owned(),
        operation: uuid::Uuid::new_v4().to_string(),
        video,
        audio,
        target: std::path::absolute(target)?,
        phase: Phase::Intent,
    };
    commit(
        db,
        id,
        RecordingChange::Begin {
            next: &record.encode()?,
            video: video_refresh.as_ref().map(super::store::Refresh::values),
            audio: audio_refresh.as_ref().map(super::store::Refresh::values),
        },
    )
    .await?;
    // Even an unsupported namespace barrier leaves a durable quarantine.
    record.sync_dirs().await?;
    Ok(Delivery {
        task: record.task,
        operation: record.operation,
        empty_audio,
    })
}

/// Call once after final processing and artifact registration, before status 3.
pub(crate) async fn landed(
    db: &Db,
    id: &str,
    delivery: Delivery,
    path: &Path,
) -> Result<(), DownloadError> {
    if delivery.task != id {
        return Err(isolated("delivery belongs to another task"));
    }
    let previous = db
        .recording_journal(id)
        .await?
        .ok_or_else(|| isolated("missing intent"))?;
    let mut record = Journal::decode(id, &previous)?;
    if record.operation != delivery.operation {
        return Err(isolated("delivery intent superseded"));
    }
    if !matches!(record.phase, Phase::Intent) {
        return Err(isolated("delivery already recorded"));
    }
    record.phase = Phase::Landed(receipt(db, id, path).await?);
    record.sync_dirs().await?;
    commit(
        db,
        id,
        RecordingChange::Landed {
            previous: &previous,
            next: &record.encode()?,
        },
    )
    .await
}

// During final routing the source tracks still belong to the journal. They
// are not sidecars and will be retired at their original absolute paths.
pub(crate) async fn owns_audio_input(
    db: &Db,
    id: &str,
    path: &Path,
) -> Result<bool, DownloadError> {
    let Some(raw) = db.recording_journal(id).await? else {
        return Ok(false);
    };
    let record = Journal::decode(id, &raw)?;
    let path = std::path::absolute(path)?;
    Ok(matches!(record.phase, Phase::Intent) && record.audio.is_some_and(|a| a.path == path))
}

/// This never publishes, starts a transfer, marks a task complete or emits events.
pub(crate) async fn reconcile(db: &Db, id: &str) -> Result<(), DownloadError> {
    let Some(previous) = db.recording_journal(id).await? else {
        return Ok(());
    };
    let record = Journal::decode(id, &previous)?;
    let Phase::Landed(expected) = &record.phase else {
        return Err(isolated("publication outcome unknown"));
    };
    let (dir, name) = db
        .completed_recording_location(id)
        .await?
        .ok_or_else(|| isolated("completion not confirmed"))?;
    let path = std::path::absolute(Path::new(&dir).join(&name))?;
    if path != expected.primary.path || &receipt(db, id, &path).await? != expected {
        return Err(isolated("completed output does not match receipt"));
    }
    record.sync_dirs().await?;
    // A muxer can leave both inputs in place. After a crash the same name
    // may belong to another task; never unlink by journal path alone.
    for (input, prefix) in std::iter::once((&record.video, "hls_resume_")).chain(
        record
            .audio
            .as_ref()
            .map(|audio| (audio, "hls_audio_resume_")),
    ) {
        if input.version == expected.primary.version
            || expected
                .artifacts
                .iter()
                .any(|file| file.version == input.version)
            || !input
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.ends_with(crate::downloader::TEMP_EXT))
            || PersistentFileVersion::capture(&input.path).await?.as_ref() != Some(&input.version)
        {
            continue;
        }
        let key = format!("{prefix}{id}");
        if db
            .get_config(&key)
            .await?
            .as_deref()
            .and_then(|raw| super::store::committed_version(id, &key, raw))
            .as_ref()
            != Some(&input.version)
        {
            return Err(isolated("cannot confirm source ownership"));
        }
        tokio::fs::remove_file(&input.path).await?;
        sync_parents(&input.path).await?;
    }
    commit(
        db,
        id,
        RecordingChange::Retire {
            previous: &previous,
            dir: &dir,
            name: &name,
        },
    )
    .await
}
