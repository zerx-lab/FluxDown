//! An exclusive writer publishes only complete, synced units. A checkpoint binds
//! the task and track to both a file object and the contents of its exact prefix.
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::fs::File;
use tokio::io::AsyncWriteExt as _;

use super::journal;
use crate::db::Db;
use crate::error::DownloadError;
use crate::file_hash::PersistentFileVersion as Version;
use crate::path_guard::TEMP_EXT;
use crate::recording_state::{Claim, Control, WritePermit};
use crate::temp_file_guard::TempFileGuard;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::insert_test_task;
#[cfg(all(test, unix))]
pub(crate) use tests::{renumbered, without_birthtime};

fn conflict() -> DownloadError {
    DownloadError::Other("录制轨道与断点不一致，已保留临时文件".into())
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Position {
    units: u64,
    bytes: i64,
    // Zero is reserved for the initial empty checkpoint, before any advance.
    next: u64,
}

impl Position {
    fn parse(raw: &str) -> Option<(Self, Option<&str>)> {
        let mut parts = raw.splitn(4, ':');
        let units = parts.next()?.parse().ok()?;
        let bytes: i64 = parts.next()?.parse().ok()?;
        let next = parts.next()?.parse().ok()?;
        if units > u64::try_from(bytes).ok()? || (units == 0) != (bytes == 0) || units > next {
            return None;
        }
        Some((Self { units, bytes, next }, parts.next()))
    }
}

// None skips a gap; Some counts one admitted batch, not individual media tags.
// This only computes the candidate: commit publishes it after durable storage.
fn advance(
    pos: Position,
    pending: bool,
    next: u64,
    append: Option<(usize, usize)>,
) -> Option<Position> {
    if pending || next <= pos.next {
        return None;
    }
    let Some((init, media)) = append else {
        return Some(Position { next, ..pos });
    };
    let added = init.checked_add(media)?;
    if media == 0 || added > i64::MAX as usize || pos.units == u64::MAX {
        return None;
    }
    let added = added as i64;
    if pos.bytes > i64::MAX - added {
        return None;
    }
    Some(Position {
        units: pos.units + 1,
        bytes: pos.bytes + added,
        next,
    })
}

/// What a checkpoint says about the file holding its committed bytes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Proof {
    version: Version,
    created: Option<SystemTime>,
    prefix: [u8; 32],
    binding: [u8; 32],
}

fn binding(task: &str, key: &str, identity: &str, pos: Position) -> [u8; 32] {
    let mut hash = Sha256::new();
    for field in [task, key, identity] {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    hash.update(pos.units.to_le_bytes());
    hash.update(pos.bytes.to_le_bytes());
    hash.update(pos.next.to_le_bytes());
    hash.finalize().into()
}

fn parse(raw: &str) -> Option<(Position, Proof, &str)> {
    let (pos, tag) = Position::parse(raw)?;
    let (encoded, identity) = tag?.strip_prefix("live1|")?.split_once('|')?;
    let proof: Proof = serde_json::from_str(encoded).ok()?;
    (proof.version.len() == pos.bytes as u64 && !identity.is_empty())
        .then_some((pos, proof, identity))
}

pub(crate) fn identity(checkpoint: &str) -> Option<&str> {
    parse(checkpoint).map(|(_, _, identity)| identity)
}

fn committed<'a>(task: &str, key: &str, raw: &'a str) -> Option<(Position, Proof, &'a str)> {
    let (pos, proof, identity) = parse(raw)?;
    (proof.binding == binding(task, key, identity, pos)).then_some((pos, proof, identity))
}

// The checkpoint already contains the incremental digest of the exact committed
// prefix. Callers must first verify the source identity against this checkpoint.
pub(super) fn committed_digest(task: &str, key: &str, raw: &str) -> Option<[u8; 32]> {
    committed(task, key, raw).map(|(_, proof, _)| proof.prefix)
}

pub(crate) fn committed_version(task: &str, key: &str, raw: &str) -> Option<Version> {
    committed(task, key, raw).map(|(_, proof, _)| proof.version)
}

pub(crate) fn committed_proof(task: &str, key: &str, raw: &str) -> Option<Proof> {
    committed(task, key, raw).map(|(_, proof, _)| proof)
}

impl Proof {
    /// Whether deleting the task may also remove the file at `path`.
    ///
    /// Where a remount can change the numbers, reads the committed bytes until
    /// `read_until` and applies the rules of resuming. Without a deadline nothing
    /// is read, and such a file is kept.
    ///
    /// # Errors
    /// The file may still be this recording, but its content did not confirm it
    /// in time.
    pub(crate) async fn allows_removal(
        &self,
        path: &Path,
        read_until: Option<Instant>,
    ) -> Result<bool, DownloadError> {
        let Some(current) = Version::capture(path).await? else {
            return Ok(false);
        };
        if self.version.same_media(&current) {
            return Ok(true);
        }
        let Some(read_until) = read_until else {
            tracing::warn!(path = %path.display(), "kept a recording file that changed identity");
            return Ok(false);
        };
        if !matches!(current, Version::Unix { .. })
            || !(self.version.remount_candidate(&current)
                || crate::file_hash::volatile_path_ids(path).await?)
        {
            return Ok(false);
        }
        let proof = self.clone();
        let owned_path = path.to_owned();
        let read = tokio::task::spawn_blocking(move || {
            let bytes = proof.version.len();
            open_prefix(
                &owned_path,
                Some(current),
                Some(&proof),
                bytes,
                Some(read_until),
            )
            .map(drop)
        })
        .await
        .map_err(io::Error::other)?;
        match read {
            Ok(()) => Ok(true),
            Err(DownloadError::Io(error)) if error.kind() != io::ErrorKind::TimedOut => {
                Err(error.into())
            }
            Err(_) => Err(DownloadError::RecordingUnconfirmed(path.to_owned())),
        }
    }
}

/// Fails with `TimedOut` once the deadline has passed.
struct ReadUntil<R> {
    inner: R,
    deadline: Option<Instant>,
}

impl<R: io::Read> io::Read for ReadUntil<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.inner.read(buffer)
    }
}

fn encode(pos: Position, proof: &Proof, identity: &str) -> Result<String, DownloadError> {
    let encoded = serde_json::to_string(proof).map_err(io::Error::other)?;
    Ok(format!(
        "{}:{}:{}:live1|{encoded}|{identity}",
        pos.units, pos.bytes, pos.next
    ))
}

// Keep the verified file locked until the intent and both watermarks commit.
pub(super) struct Refresh {
    _file: std::fs::File,
    version: Version,
    previous: String,
    next: String,
}

impl Refresh {
    pub(super) fn values(&self) -> (&str, &str) {
        (&self.previous, &self.next)
    }

    /// The version now stored in the refreshed watermark.
    pub(super) fn version(&self) -> &Version {
        &self.version
    }
}

pub(super) async fn verify_source(
    task: &str,
    key: &str,
    raw: String,
    path: &Path,
    current: &Version,
) -> Result<Option<Refresh>, DownloadError> {
    let (pos, mut proof, identity) = committed(task, key, &raw)
        .ok_or_else(|| journal::isolated("missing or invalid track checkpoint"))?;
    if pos.bytes == 0 {
        return Err(journal::isolated("empty track checkpoint"));
    }
    if &proof.version == current {
        return Ok(None);
    }
    // Unix metadata changes can advance ctime after the writer closes. Unlike
    // resume, sealing may neither adopt nor truncate an uncommitted tail. Only
    // a new device number needs a birthtime: old kernels do not report one.
    // Where neither number is stable, only the committed bytes identify it.
    let identified = proof.version.same_media(current)
        || (proof.created.is_some() && proof.version.remount_candidate(current));
    if !matches!(current, Version::Unix { .. })
        || !(identified
            || (proof.version.len() == current.len()
                && crate::file_hash::volatile_path_ids(path).await?))
    {
        return Err(journal::isolated("track differs from committed watermark"));
    }
    let path = path.to_owned();
    let initial = current.clone();
    let (file, proof) = tokio::task::spawn_blocking(move || {
        let (file, created, version, _) =
            open_prefix(&path, Some(initial), Some(&proof), pos.bytes as u64, None)?;
        proof.version = version;
        proof.created = created;
        Ok::<_, DownloadError>((file, proof))
    })
    .await
    .map_err(io::Error::other)??;
    let next = encode(pos, &proof, identity)?;
    Ok(Some(Refresh {
        _file: file,
        version: proof.version,
        previous: raw,
        next,
    }))
}

fn same_object(a: &Version, b: &Version) -> bool {
    match (a, b) {
        (
            Version::Unix { device, inode, .. },
            Version::Unix {
                device: other_device,
                inode: other_inode,
                ..
            },
        ) => *inode != 0 && (device, inode) == (other_device, other_inode),
        (
            Version::Windows { identity, .. },
            Version::Windows {
                identity: other, ..
            },
        ) => (identity.1 != 0 || identity.2 != 0) && identity == other,
        _ => false,
    }
}

// The HLS adapter resolves legacy live vs VOD and rendition semantics. Never
// let a malformed or versioned tag through that unversioned migration path.
fn legacy_position(raw: &str, expected: (u64, i64, u64)) -> Option<Position> {
    let (pos, tag) = Position::parse(raw)?;
    if (pos.units, pos.bytes, pos.next) != expected {
        return None;
    }
    if let Some(tag) = tag
        .map(|tag| tag.strip_prefix("live1|").unwrap_or(tag))
        .filter(|tag| !tag.is_empty())
    {
        let mut fields = tag.splitn(3, '|');
        fields.next()?.parse::<u64>().ok()?;
        let resolution = fields.next()?;
        if resolution != "-" {
            let (width, height) = resolution.split_once('x')?;
            width.parse::<u64>().ok()?;
            height.parse::<u64>().ok()?;
        }
        fields.next()?;
    }
    Some(pos)
}

enum Mode {
    Open { resume: bool },
    Legacy((u64, i64, u64)),
}

pub(crate) struct Track {
    db: Db,
    control: Control,
    key: String,
    identity: String,
    path: PathBuf,
    file: File,
    _lease: TempFileGuard,
    _claim: Claim,
    created: Option<SystemTime>,
    version: Version,
    hash: Sha256,
    pos: Position,
    // Includes dropped futures and ambiguous DB commits. Only reopening can
    // determine which prefix is durable after an interrupted operation.
    pending: bool,
    #[cfg(test)]
    interrupt: Option<tests::Cut>,
}

pub(crate) struct Batch<'a> {
    track: &'a mut Track,
    _permit: WritePermit,
}

impl Batch<'_> {
    pub(crate) async fn append(
        self,
        next: u64,
        init: &[u8],
        media: &[u8],
    ) -> Result<(), DownloadError> {
        self.track.append_admitted(next, init, media).await
    }
}

impl Track {
    pub(crate) async fn open(
        db: &Db,
        control: &Control,
        path: &Path,
        key: &str,
        resume: bool,
        identity: &str,
    ) -> Result<Self, DownloadError> {
        Self::load(db, control, path, key, identity, Mode::Open { resume }).await
    }

    pub(crate) async fn adopt_legacy(
        db: &Db,
        control: &Control,
        path: &Path,
        key: &str,
        identity: &str,
        position: (u64, i64, u64),
    ) -> Result<Self, DownloadError> {
        Self::load(db, control, path, key, identity, Mode::Legacy(position)).await
    }

    async fn load(
        db: &Db,
        control: &Control,
        path: &Path,
        key: &str,
        identity: &str,
        mode: Mode,
    ) -> Result<Self, DownloadError> {
        let task_id = control.id();
        let audio = key.strip_prefix("hls_audio_resume_") == Some(task_id);
        if !audio && key.strip_prefix("hls_resume_") != Some(task_id) {
            return Err(conflict());
        }
        let claim = control.claim(&db.recording_claims, audio)?;
        if db.recording_journal(task_id).await?.is_some() {
            return Err(conflict());
        }
        let name = crate::path_guard::file_name(path)?;
        let base = name.strip_suffix(TEMP_EXT).ok_or_else(conflict)?;
        if identity.is_empty() || base.is_empty() {
            return Err(conflict());
        }
        let task = db.load_cleanup_task(task_id).await?.ok_or_else(conflict)?;
        if task.status == 3
            || Path::new(&task.save_dir).join(name) != path
            || audio != (task.audio_partial_name == name)
        {
            return Err(conflict());
        }
        let registered = audio || task.http_partial_name == name;
        if !audio && !task.http_partial_name.is_empty() && !registered {
            return Err(conflict());
        }
        journal::ensure_parent(path).await?;
        let lease = TempFileGuard::acquire(path, task_id).await?;
        let raw = db.get_config(key).await?;
        let (pos, proof) = match (mode, raw.as_deref()) {
            (Mode::Open { .. }, None) => {
                if !audio && registered {
                    return Err(conflict());
                }
                (Position::default(), None)
            }
            (Mode::Open { resume: true }, Some(raw)) if registered => {
                let (pos, proof, tag) = parse(raw).ok_or_else(conflict)?;
                if tag != identity || proof.binding != binding(task_id, key, tag, pos) {
                    return Err(conflict());
                }
                (pos, Some(proof))
            }
            (Mode::Legacy(expected), Some(raw)) => {
                if !task.has_checkpoint || (!registered && base != task.file_name) {
                    return Err(conflict());
                }
                (legacy_position(raw, expected).ok_or_else(conflict)?, None)
            }
            _ => return Err(conflict()),
        };
        let fresh = raw.is_none();
        let initial = if fresh {
            None
        } else {
            Some(Version::capture(path).await?.ok_or_else(conflict)?)
        };
        let owned_path = path.to_owned();
        let (file, created, version, hash) = tokio::task::spawn_blocking(move || {
            open_prefix(&owned_path, initial, proof.as_ref(), pos.bytes as u64, None)
        })
        .await
        .map_err(io::Error::other)??;
        let mut track = Self {
            db: db.clone(),
            control: control.clone(),
            key: key.into(),
            identity: identity.into(),
            path: path.to_owned(),
            file: File::from_std(file),
            _lease: lease,
            _claim: claim,
            created,
            version,
            hash,
            pos,
            pending: false,
            #[cfg(test)]
            interrupt: None,
        };
        if fresh {
            if let Err(error) = track.initialize(name, audio).await {
                if let Err(cleanup) = track.remove_unclaimed(name, audio).await {
                    crate::logger::report_warning(
                        "recording",
                        "remove unclaimed partial",
                        &cleanup,
                    );
                }
                return Err(error);
            }
            return Ok(track);
        }
        if !registered {
            db.record_http_partial(task_id, name).await?;
        }
        if track.version.len() > pos.bytes as u64 {
            track.check_file().await?;
            track.file.set_len(pos.bytes as u64).await?;
        }
        crate::output::flush_data(&track.file).await?;
        track.commit(pos).await?;
        Ok(track)
    }

    async fn initialize(&self, name: &str, audio: bool) -> Result<(), DownloadError> {
        crate::output::flush_data(&self.file).await?;
        journal::sync_parents(&self.path).await?;
        let (_, raw) = self.watermark(self.pos).await?;
        if !self
            .db
            .initialize_recording_track(self.control.id(), name, audio, &self.key, &raw)
            .await?
        {
            return Err(conflict());
        }
        Ok(())
    }

    // A lost commit acknowledgement is not proof of rollback. Keep the lease
    // and the original handle until we know this exact empty file is unclaimed.
    async fn remove_unclaimed(self, name: &str, audio: bool) -> Result<(), DownloadError> {
        if self.version.len() == 0
            && self
                .db
                .recording_track_unclaimed(self.control.id(), name, audio, &self.key)
                .await?
            && Version::capture(&self.path)
                .await?
                .is_some_and(|current| self.version.same_media(&current))
            && let Err(error) = tokio::fs::remove_file(&self.path).await
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        Ok(())
    }

    pub(crate) fn bytes(&self) -> i64 {
        self.pos.bytes
    }

    pub(crate) fn next(&self) -> Option<u64> {
        (self.pos.next != 0).then_some(self.pos.next)
    }

    pub(crate) fn units(&self) -> u64 {
        self.pos.units
    }

    /// Stage the timeline identity for the next watermark. A failed or
    /// cancelled append cannot publish it separately from the cursor.
    pub(crate) fn set_next_identity(&mut self, identity: String) -> Result<(), DownloadError> {
        if self.pending || identity.is_empty() {
            return Err(conflict());
        }
        self.identity = identity;
        Ok(())
    }

    // This writer holds the file open and locked, so an attribute-only change
    // (iOS document ids, NAS indexers) leaves the committed prefix intact.
    async fn check_file(&mut self) -> Result<(), DownloadError> {
        self.version = Version::capture(&self.path)
            .await?
            .filter(|current| self.version.same_media(current))
            .ok_or_else(conflict)?;
        Ok(())
    }

    async fn watermark(&self, pos: Position) -> Result<(Version, String), DownloadError> {
        // Ask the open handle: on FAT and exFAT the first write gives an empty
        // file a new inode, so the number read before the write is stale.
        let held = self.file.try_clone().await?.into_std().await;
        let held = tokio::task::spawn_blocking(move || Version::of(&held))
            .await
            .map_err(io::Error::other)??;
        let version = Version::capture(&self.path).await?.ok_or_else(conflict)?;
        if !same_object(&version, &held)
            || version.len() != pos.bytes as u64
            || (version.len() == self.version.len() && !self.version.same_media(&version))
        {
            return Err(conflict());
        }
        let proof = Proof {
            version,
            created: self.created,
            prefix: self.hash.clone().finalize().into(),
            binding: binding(self.control.id(), &self.key, &self.identity, pos),
        };
        let raw = encode(pos, &proof, &self.identity)?;
        Ok((proof.version, raw))
    }

    async fn commit(&mut self, pos: Position) -> Result<(), DownloadError> {
        let (version, raw) = self.watermark(pos).await?;
        self.db.set_config_durable(&self.key, &raw).await?;
        #[cfg(test)]
        self.interrupt_at(tests::Cut::Committed)?;
        self.version = version;
        self.pos = pos;
        self.pending = false;
        Ok(())
    }

    pub(crate) async fn append(
        &mut self,
        next: u64,
        init: &[u8],
        media: &[u8],
    ) -> Result<(), DownloadError> {
        self.batch()?.append(next, init, media).await
    }

    pub(crate) fn batch(&mut self) -> Result<Batch<'_>, DownloadError> {
        Ok(Batch {
            _permit: self.control.writer()?,
            track: self,
        })
    }

    async fn append_admitted(
        &mut self,
        next: u64,
        init: &[u8],
        media: &[u8],
    ) -> Result<(), DownloadError> {
        let pos = advance(
            self.pos,
            self.pending,
            next,
            Some((init.len(), media.len())),
        )
        .ok_or_else(conflict)?;
        self.check_file().await?;
        self.pending = true;
        #[cfg(test)]
        self.interrupt_at(tests::Cut::Admitted)?;
        self.file.write_all(init).await?;
        #[cfg(test)]
        self.interrupt_at(tests::Cut::Init)?;
        self.file.write_all(media).await?;
        #[cfg(test)]
        self.interrupt_at(tests::Cut::Media)?;
        self.file.flush().await?;
        #[cfg(test)]
        self.interrupt_at(tests::Cut::Flushed)?;
        crate::output::flush_data(&self.file).await?;
        #[cfg(test)]
        self.interrupt_at(tests::Cut::Synced)?;
        self.hash.update(init);
        self.hash.update(media);
        self.commit(pos).await
    }

    pub(crate) async fn skip(&mut self, next: u64) -> Result<(), DownloadError> {
        let _permit = self.control.writer()?;
        let pos = advance(self.pos, self.pending, next, None).ok_or_else(conflict)?;
        self.pending = true;
        self.commit(pos).await
    }
}

// Hash once on reopen; subsequent commits extend the in-memory digest. Device
// and inode alone cannot distinguish a modified prefix from a torn append.
fn open_prefix(
    path: &Path,
    initial: Option<Version>,
    proof: Option<&Proof>,
    bytes: u64,
    deadline: Option<Instant>,
) -> Result<(std::fs::File, Option<SystemTime>, Version, Sha256), DownloadError> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(initial.is_none())
        .open(path)?;
    crate::remux_scratch::lock_if_supported(&file)?;
    let metadata = file.metadata()?;
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&metadata) != 1 {
        return Err(conflict());
    }
    let created = crate::file_hash::birthtime(&file)?;
    let version = Version::of(&file)?;
    if !metadata.is_file()
        || initial.is_some_and(|expected| !expected.same_media(&version))
        || version.len() < bytes
    {
        return Err(conflict());
    }
    match proof {
        Some(saved)
            if created != saved.created
                || !(same_object(&saved.version, &version)
                    || (created.is_some() && saved.version.remount_candidate(&version))) =>
        {
            // Without stable numbers the digest below decides. It says nothing
            // about a non-empty file when no byte was ever committed.
            if (bytes == 0 && version.len() > 0) || !crate::file_hash::volatile_file_ids(&file)? {
                return Err(conflict());
            }
        }
        Some(_) if bytes == 0 && version.len() > 0 && created.is_none() => return Err(conflict()),
        None if version.len() != bytes => return Err(conflict()),
        _ => {}
    }
    let mut hash = Sha256::new();
    let mut prefix = ReadUntil {
        inner: (&mut file).take(bytes),
        deadline,
    };
    if io::copy(&mut prefix, &mut hash)? != bytes
        || proof.is_some_and(|saved| saved.prefix != <[u8; 32]>::from(hash.clone().finalize()))
    {
        return Err(conflict());
    }
    // Hashing a long recording leaves plenty of time for an indexer to touch it.
    let current = Version::of(&file)?;
    if !version.same_media(&current) {
        return Err(conflict());
    }
    Ok((file, created, current, hash))
}
