//! One exclusive task writer owns publication. Neither a pathname nor a completed
//! row proves delivery: only a matching receipt can retire an intent.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::db::{Db, RecordingChange};
use crate::error::DownloadError;
use crate::file_hash::PersistentFileVersion;
pub(super) use crate::recording_state::receipt::isolated;
use crate::recording_state::receipt::{FileProof, Journal, Phase, Receipt};

#[cfg(all(test, unix))]
mod tests;

async fn sync_record_dirs(record: &Journal) -> Result<(), DownloadError> {
    let mut dirs = BTreeSet::new();
    let mut add = |path: &Path| -> Result<(), DownloadError> {
        let parent = path
            .parent()
            .ok_or_else(|| isolated("invalid delivery path"))?;
        dirs.insert(parent.to_owned());
        Ok(())
    };
    add(&record.video.path)?;
    if let Some(audio) = &record.audio {
        add(&audio.path)?;
    }
    add(&record.target)?;
    if let Phase::Landed(receipt) = &record.phase {
        add(&receipt.primary.path)?;
        for artifact in &receipt.artifacts {
            add(&artifact.path)?;
        }
    }
    sync_dirs(dirs).await
}

pub(crate) async fn sync_parents(path: &Path) -> Result<(), DownloadError> {
    let mut dir = std::path::absolute(path)?;
    if !dir.pop() {
        return Err(isolated("missing parent directory"));
    }
    sync_dirs(BTreeSet::from([dir])).await
}

// Existing ancestor entries are not changed by creating or renaming a file.
// In particular, do not open unreadable ancestors or volume roots on Unix.
async fn sync_dirs(dirs: BTreeSet<PathBuf>) -> Result<(), DownloadError> {
    tokio::task::spawn_blocking(move || {
        for dir in dirs {
            crate::bt_durability::sync_dir(&dir)?;
        }
        std::io::Result::Ok(())
    })
    .await
    .map_err(|error| DownloadError::Other(format!("recording directory sync: {error}")))??;
    Ok(())
}

/// Each newly created directory changes exactly one parent entry. Sync those
/// entries as they are created; leave already-existing ancestors untouched.
pub(crate) async fn ensure_parent(path: &Path) -> Result<(), DownloadError> {
    let mut parent = std::path::absolute(path)?;
    if !parent.pop() {
        return Err(isolated("missing parent directory"));
    }
    let mut missing = Vec::new();
    let mut current = parent.as_path();
    loop {
        match tokio::fs::metadata(current).await {
            Ok(meta) if meta.is_dir() => break,
            Ok(_) => return Err(isolated("recording parent is not a directory")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(current.to_owned());
                current = current.parent().ok_or_else(|| isolated("missing volume"))?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    for dir in missing.into_iter().rev() {
        match tokio::fs::create_dir(&dir).await {
            Ok(()) => sync_parents(&dir).await?,
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && tokio::fs::metadata(&dir).await?.is_dir() =>
            {
                sync_parents(&dir).await?
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
async fn synced_file(path: &Path) -> Result<FileProof, DownloadError> {
    inspect_file(path, true).await
}

// Capture and flush the exact identity; a full read is reserved for a remount
// verification, or explicit test fixtures.
async fn inspect_file(path: &Path, hash_content: bool) -> Result<FileProof, DownloadError> {
    let path = std::path::absolute(path)?;
    for _ in 0..crate::file_hash::MAX_REREADS {
        if let Some(proof) = inspect_once(&path, hash_content).await? {
            return Ok(proof);
        }
    }
    inspect_once(&path, hash_content)
        .await?
        .ok_or_else(|| isolated("media attributes keep changing"))
}

// `None`: only attributes changed while inspecting, so the caller reads again.
async fn inspect_once(path: &Path, hash_content: bool) -> Result<Option<FileProof>, DownloadError> {
    let version = PersistentFileVersion::capture(path)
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
    let unchanged = |expected: &PersistentFileVersion, current: &PersistentFileVersion| {
        if expected == current {
            Ok(true)
        } else if expected.same_media(current) {
            Ok(false)
        } else {
            Err(isolated("media changed during sync"))
        }
    };
    let opened_path = path.to_owned();
    let expected = version.clone();
    let inspected = tokio::task::spawn_blocking(move || {
        use sha2::{Digest as _, Sha256};
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(cfg!(windows))
            .open(opened_path)?;
        if !unchanged(&expected, &PersistentFileVersion::of(&file)?)? {
            return Ok(None);
        }
        crate::output::flush_all_blocking(&file)?;
        let created = crate::file_hash::birthtime(&file)?;
        // Windows receipts keep the exact identity without a full read of
        // potentially very large media files.
        let digest = if hash_content && matches!(expected, PersistentFileVersion::Unix { .. }) {
            let mut hash = Sha256::new();
            if std::io::copy(&mut file, &mut hash)? != expected.len() {
                return Err(isolated("media changed during sync"));
            }
            Some(hash.finalize().into())
        } else {
            None
        };
        if !unchanged(&expected, &PersistentFileVersion::of(&file)?)? {
            return Ok(None);
        }
        Ok::<_, DownloadError>(Some((created, digest)))
    })
    .await
    .map_err(std::io::Error::other)??;
    let Some((created, digest)) = inspected else {
        return Ok(None);
    };
    let current = PersistentFileVersion::capture(path)
        .await?
        .ok_or_else(|| isolated("media changed during sync"))?;
    if !unchanged(&version, &current)? {
        return Ok(None);
    }
    Ok(Some(FileProof {
        path: path.to_owned(),
        version,
        created,
        digest,
    }))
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
    let mut proof = inspect_file(path, false).await?;
    // Source verification checks the durable watermark (and rehashes only
    // when the same object drifted). Hashing the source a second time here adds
    // no evidence. Carry its committed prefix digest into a rename receipt.
    let digest = super::store::committed_digest(id, key, &raw);
    let refresh = super::store::verify_source(id, key, raw, &proof.path, &proof.version).await?;
    if let Some(refresh) = &refresh {
        // Retirement matches the intent against the refreshed watermark.
        proof.version = refresh.version().clone();
    }
    if matches!(proof.version, PersistentFileVersion::Unix { .. }) {
        proof.digest = digest;
    }
    Ok((proof, refresh))
}

async fn receipt_paths(db: &Db, id: &str, path: &Path) -> Result<Vec<PathBuf>, DownloadError> {
    let primary = std::path::absolute(path)?;
    let mut names = db.load_task_artifacts(id).await?;
    names.sort_unstable();
    let mut paths = vec![primary.clone()];
    for name in names {
        if !crate::intercept::patch::valid_file_name(&name)
            || Path::new(&name).file_name() != Some(name.as_ref())
        {
            return Err(isolated("invalid artifact name"));
        }
        let artifact = primary.with_file_name(name);
        if artifact != primary {
            paths.push(artifact);
        }
    }
    Ok(paths)
}

async fn landed_proof(path: &Path, record: &Journal) -> Result<FileProof, DownloadError> {
    let mut output = inspect_file(path, false).await?;
    // A rename of a committed track preserves its inode, length, mtime and
    // birthtime (when reported). Reuse the writer's durable incremental digest.
    // A remux or copy is a new object; publish its exact identity immediately
    // rather than risk losing the receipt during a lengthy shutdown read.
    // Such outputs without a content digest cannot be adopted after a remount.
    if let Some(input) = std::iter::once(&record.video)
        .chain(record.audio.iter())
        .find(|input| {
            output.created == input.created && input.version.same_after_rename(&output.version)
        })
    {
        output.digest = input.digest;
    }
    Ok(output)
}

async fn receipt(
    db: &Db,
    id: &str,
    path: &Path,
    record: &Journal,
) -> Result<Receipt, DownloadError> {
    let mut paths = receipt_paths(db, id, path).await?.into_iter();
    let primary = landed_proof(
        &paths.next().ok_or_else(|| isolated("missing output"))?,
        record,
    )
    .await?;
    let mut artifacts = Vec::new();
    for path in paths {
        artifacts.push(landed_proof(&path, record).await?);
    }
    Ok(Receipt { primary, artifacts })
}

async fn verify_receipt(
    db: &Db,
    id: &str,
    path: &Path,
    expected: &Receipt,
) -> Result<bool, DownloadError> {
    let paths = receipt_paths(db, id, path).await?;
    if paths.len() != 1 + expected.artifacts.len() {
        return Ok(false);
    }
    for (path, prior) in paths
        .iter()
        .zip(std::iter::once(&expected.primary).chain(&expected.artifacts))
    {
        if path != &prior.path {
            return Ok(false);
        }
        let actual = inspect_file(path, false).await?;
        if prior.version == actual.version
            && prior
                .created
                .is_none_or(|created| actual.created == Some(created))
        {
            continue;
        }
        // Only an attribute change or a remount of the same object may be
        // confirmed by content; another object never is, even if bytes match.
        // A new device number also needs a birthtime to tell the two apart.
        // Volumes that renumber files leave nothing but the content to compare.
        let touched = prior.version.same_media(&actual.version);
        let identified = prior.created == actual.created
            && (touched
                || (prior.created.is_some() && prior.version.remount_candidate(&actual.version)));
        let volatile = !identified
            && matches!(actual.version, PersistentFileVersion::Unix { .. })
            && prior.version.len() == actual.version.len()
            && crate::file_hash::volatile_path_ids(path).await?;
        if !(identified || volatile) || (prior.digest.is_none() && !(identified && touched)) {
            return Ok(false);
        }
        // Outputs created by a muxer have no digest to compare with.
        if prior.digest.is_some() && !prior.verifies(&inspect_file(path, true).await?, volatile) {
            return Ok(false);
        }
    }
    Ok(true)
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
            && PersistentFileVersion::capture(path)
                .await?
                .is_some_and(|current| expected.same_media(&current))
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
    let _claim = seal.authorize(&db.recording_claims, id)?;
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
            if !PersistentFileVersion::capture(&input.path)
                .await?
                .is_some_and(|current| input.version.same_media(&current))
            {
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
    sync_record_dirs(&record).await?;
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
    let landed = receipt(db, id, path, &record).await?;
    record.phase = Phase::Landed(landed);
    sync_record_dirs(&record).await?;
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
    if path != expected.primary.path || !verify_receipt(db, id, &path, expected).await? {
        return Err(isolated("completed output does not match receipt"));
    }
    sync_record_dirs(&record).await?;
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
                .is_some_and(|name| name.ends_with(crate::path_guard::TEMP_EXT))
            || !PersistentFileVersion::capture(&input.path)
                .await?
                .is_some_and(|current| input.version.same_media(&current))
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
