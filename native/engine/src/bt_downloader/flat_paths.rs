//! 扁平落盘的完成路径：发布、改名、搬移、删除与崩溃恢复。

#[cfg(windows)]
use super::RETRY_DELAY;
#[cfg(windows)]
use super::RETRY_SLEEP_BUDGET;
#[cfg(windows)]
use std::borrow::Cow;

use super::bt_stage_dir;
use super::completion::CompletionFileSpec;
use super::completion::CompletionMove;
use super::completion::CompletionMoveOutcome;
use super::completion::remove_completion_src_residue;
#[cfg(windows)]
use super::unlink_owned_output_tombstone;
use crate::bt_durability::sync_dir as sync_flat_move_dir;
use crate::db::Db;
use crate::error::DownloadError;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::naming::FLAT_STORAGE_ANCHOR;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;

#[cfg(all(test, unix))]
std::thread_local! {
    pub(super) static MODEL_FAT_DELETION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) const FLAT_PRIVATE_PUBLICATION_PREFIX: &str = ".fluxdown-bt-publish-";

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FlatFileStamp {
    pub(super) identity: (u64, u64),
    pub(super) len: u64,
    pub(super) created: Option<SystemTime>,
    pub(super) modified: Option<SystemTime>,
}

/// The UUID is registered before touching this private path. Once `ready` is
/// saved, only publication may consume it until reconciliation.
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatPrivatePublication {
    pub(super) token: [u8; 16],
    /// A staged file to restore, rather than a scratch copy to discard.
    pub(super) source: Option<String>,
    /// Original staged identity, saved before the private rename on NTFS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) staged: Option<FlatFileStamp>,
    pub(super) ready: Option<FlatFileStamp>,
    // Deletion found a live staged or scratch binding before purging it.
    // Its later absence cannot be used as evidence of publication.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) deletion_disarmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) digest: Option<String>,
    // Relocation has a separate directory proof. Older completion intents
    // without this proof must not interpret a missing name as cleanup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage: Option<FlatPublicationStorage>,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct FlatPublicationStorage {
    pub(super) save: FlatMoveDir,
    pub(super) stage: Option<FlatMoveDir>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchors: Option<FlatPublicationAnchors>,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(super) struct FlatPublicationAnchors {
    save: [u8; 16],
    stage: Option<[u8; 16]>,
}

pub(super) fn read_flat_storage_anchor(path: &Path) -> std::io::Result<Option<[u8; 16]>> {
    use std::io::Read as _;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == 16 => {}
        Ok(_) => return Err(flat_publication_waiting()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut token = [0; 16];
    std::fs::File::open(path)?.read_exact(&mut token)?;
    Ok(Some(token))
}

/// 不支持原子不覆盖改名的卷先建 0 字节占位再改名（见 [`crate::exclusive_rename`]），两步之间
/// 被强杀会留下占位。只在登记过的内容不为空时调用：删掉的空文件不含任何数据。
fn discard_empty_placeholder(path: &Path) -> std::io::Result<()> {
    #[cfg(not(windows))]
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == 0 => std::fs::remove_file(path)?,
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    #[cfg(windows)]
    let _ = path;
    Ok(())
}

/// 完成收尾的目录落盘。Windows 上非 NTFS 卷的屏障需要管理员权限：打不开时只记警告，
/// 否则普通用户的任务每次继续都失败、永远完不成。
fn sync_completion_dir(dir: &Path) -> std::io::Result<()> {
    let synced = sync_flat_move_dir(dir);
    #[cfg(windows)]
    if let Err(error) = &synced
        && crate::bt_durability::require_local_ntfs(dir).is_err()
    {
        log_warn!("[BT] cannot flush '{}': {error}", dir.display());
        return Ok(());
    }
    synced
}

pub(super) fn register_flat_storage_anchor(dir: &Path, path: &Path) -> std::io::Result<[u8; 16]> {
    use std::io::Write as _;
    if let Ok(Some(token)) = read_flat_storage_anchor(path) {
        return Ok(token);
    }
    // 首次登记排队：清掉残留占位时不能碰到另一次登记正要改名过去的占位。
    static REGISTER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _registering = REGISTER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    discard_empty_placeholder(path)?;
    if let Some(token) = read_flat_storage_anchor(path)? {
        return Ok(token);
    }
    let token = *uuid::Uuid::new_v4().as_bytes();
    let mut scratch = tempfile::NamedTempFile::new_in(dir)?;
    scratch.write_all(&token)?;
    crate::output::flush_all_blocking(scratch.as_file())?;
    let scratch = scratch.into_temp_path();
    match publish_flat_path(scratch.as_ref(), path, false) {
        Ok(()) => Ok(token),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            read_flat_storage_anchor(path)?.ok_or_else(flat_publication_waiting)
        }
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
pub(super) fn flat_deletion_rename_can_change_file_id(save_dir: &Path) -> std::io::Result<bool> {
    crate::bt_durability::rename_can_change_file_id(save_dir)
}

#[cfg(not(windows))]
pub(super) fn flat_deletion_rename_can_change_file_id(_save_dir: &Path) -> std::io::Result<bool> {
    #[cfg(all(test, unix))]
    let modeled_fat = MODEL_FAT_DELETION.get();
    #[cfg(not(all(test, unix)))]
    let modeled_fat = false;
    Ok(modeled_fat)
}

pub(super) fn remove_flat_deletion_output(
    path: &Path,
    stamp: &FlatFileStamp,
) -> std::io::Result<()> {
    if FlatFileStamp::read(path)?.is_some_and(|current| stamp.same_owner(&current)) {
        remove_flat_publication_scratch(path)?;
    }
    Ok(())
}

pub(super) fn flat_publication_waiting() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "flat publication is waiting for its original save storage",
    )
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FlatMoveDir {
    pub(super) identity: (u64, u64),
    created: Option<SystemTime>,
}

#[derive(PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FlatMoveDirs {
    pub(super) source: FlatMoveDir,
    pub(super) destination: FlatMoveDir,
}

pub(super) fn flat_path_missing(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Unlike dev/ino, these markers follow the directories across an unmount.
/// All tracked entries share these two markers until the outer move commits.
/// They are registered before creation and armed before any file can move.
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatMoveBatch {
    token: [u8; 16],
    pub(super) directories: FlatMoveDirs,
    armed: bool,
    files: HashMap<String, FlatMoveEntry>,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatMoveEntry {
    digest: String,
    at_destination: bool,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatMoveProof {
    // Old or standalone relocations own their proof. Batch relocations borrow
    // the digest and directory markers from the move-wide record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) digest: Option<String>,
    pub(super) phase: FlatMovePhase,
}

#[derive(PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(super) enum FlatMovePhase {
    Preparing,
    Armed,
    Settled { published: bool },
}

pub(super) fn flat_move_marker(dir: &Path, token: &[u8; 16], role: &str) -> PathBuf {
    dir.join(format!(
        ".fluxdown-bt-move-{}-{role}",
        uuid::Uuid::from_bytes(*token)
    ))
}

pub(super) fn flat_move_markers(from: &Path, to: &Path, token: &[u8; 16]) -> [PathBuf; 2] {
    [
        flat_move_marker(from, token, "from"),
        flat_move_marker(to, token, "to"),
    ]
}

pub(super) fn cleanup_flat_move_markers(
    from: &Path,
    to: &Path,
    token: &[u8; 16],
    directories: Option<&FlatMoveDirs>,
) -> std::io::Result<()> {
    for (dir, role, expected) in [
        (from, "from", directories.map(|dirs| &dirs.source)),
        (to, "to", directories.map(|dirs| &dirs.destination)),
    ] {
        FlatMoveDir::verify_marker_cleanup(dir, token, role, expected)?
            .clean_marker(dir, token, role)?;
    }
    Ok(())
}

pub(super) fn has_flat_move_marker(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
pub(super) fn open_empty_flat_move_marker(path: &Path) -> std::io::Result<std::fs::File> {
    let file = crate::bt_durability::open_rename_directory(path)?;
    if std::fs::read_dir(path)?.next().transpose()?.is_some() {
        return Err(std::io::ErrorKind::DirectoryNotEmpty.into());
    }
    Ok(file)
}

pub(super) fn create_flat_move_marker(dir: &Path, path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if crate::bt_durability::require_local_ntfs(dir).is_ok() {
        let pinned_path = dir.canonicalize()?;
        let _pin = crate::bt_durability::pin_stage_parent(&pinned_path)?;
        let path = pinned_path.join(path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?);
        if flat_path_missing(&path)? {
            let scratch = tempfile::tempdir_in(&pinned_path)?;
            let file = open_empty_flat_move_marker(scratch.path())?;
            return crate::bt_durability::rename_open_file(&file, &path, false);
        }
        // A Preparing journal does not prove an existing marker reached
        // stable storage. Reassert it by renaming the same open directory;
        // a crash halfway through can recreate the missing marker on retry.
        let file = open_empty_flat_move_marker(&path)?;
        let parked = path.with_extension(format!("preparing-{}", uuid::Uuid::new_v4()));
        crate::bt_durability::rename_open_file(&file, &parked, false)?;
        return crate::bt_durability::rename_open_file(&file, &path, false);
    }
    match std::fs::create_dir(path) {
        Ok(()) => {}
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists && has_flat_move_marker(path)? => {
        }
        Err(error) => return Err(error),
    }
    sync_flat_move_dir(dir)
}

pub(crate) fn flat_move_digest(path: &Path, stamp: &FlatFileStamp) -> std::io::Result<String> {
    let (digest, file) =
        crate::file_hash::hash_verified_file(path, crate::file_hash::HashAlgorithm::Sha256, || {
            false
        })
        .map_err(std::io::Error::other)?;
    if !stamp.same_file(&FlatFileStamp::from_file(file.handle())?)
        || !FlatFileStamp::read(path)?.is_some_and(|current| stamp.same_file(&current))
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(digest)
}

/// At most one flat file is in flight per storage move, including rollback.
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatRelocation {
    pub(super) name: String,
    pub(super) reverse: bool,
    pub(super) source: FlatFileStamp,
    #[serde(default)]
    pub(super) directories: Option<FlatMoveDirs>,
    #[serde(default)]
    pub(super) rename_to_private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) write_through: Option<FlatWriteThrough>,
    #[serde(alias = "copy")]
    pub(super) private: Option<FlatPrivatePublication>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) proof: Option<FlatMoveProof>,
}

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
pub(super) enum FlatWriteThrough {
    Parked,
    Copied,
}

/// 日志里的文件名是否只是保存目录下的一个文件。只查本平台的路径规则：种子原名在这里
/// 合法就会照常落盘，按 Windows 规则拒收会让中断的发布永远无法继续。
fn is_flat_name(name: &str) -> bool {
    let path = Path::new(name);
    path.file_name().is_some_and(|file| file == name)
        && crate::bt_types::torrent_relative_path_is_safe(path, cfg!(windows))
}

pub(super) fn flat_move_waiting() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "flat move is waiting for its original source and destination directories",
    )
}

pub(super) fn flat_move_unverified(name: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("could not verify the flat move file '{name}' at its source or destination"),
    )
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatStagePurge {
    pub(super) directory: FlatMoveDir,
    pub(super) same_save_volume: bool,
    #[serde(default)]
    link: bool,
    // Change the stored value on a retry even when all identities match:
    // an identical SQLite update can skip writing a WAL frame.
    #[serde(default)]
    commit_nonce: [u8; 16],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) retirement: Option<FlatStageRetirement>,
}

/// The NTFS proof binds the no-follow leaf, not a directory link's target.
/// It remains valid at either name while the write-through rename is pending.
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatStageRetirement {
    parent: FlatMoveDir,
    entry: FlatMoveDir,
    anchor: Option<FlatPublicationAnchors>,
    pub(super) settled: bool,
}

pub(super) enum FlatStageCleanup {
    Unanchored,
    Absent,
    Empty(FlatMoveDir),
    Retiring,
    Witnessed {
        purge: FlatStagePurge,
        save_directory: FlatMoveDir,
    },
}

/// At most one verified public name is being retired by explicit deletion.
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatOutputRetirement {
    name: String,
    token: [u8; 16],
    parent: FlatMoveDir,
    entry: FlatFileStamp,
    pub(super) settled: bool,
}

#[cfg(windows)]
pub(super) struct FlatOutputParent {
    path: PathBuf,
    binding: FlatMoveDir,
    _pin: std::fs::File,
}

#[cfg(windows)]
pub(super) const FLAT_OUTPUT_CLEANUP_PREFIX: &str = "bt_flat_output_cleanup_";

#[cfg(windows)]
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatOutputCleanup<'a> {
    save_dir: Cow<'a, Path>,
    pub(super) proof: FlatOutputCleanupProof,
}

#[cfg(windows)]
#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct FlatOutputCleanupProof {
    pub(super) token: [u8; 16],
    parent: FlatMoveDir,
    pub(super) entry: FlatFileStamp,
    // Force a durable write even when a replay is re-registering the same proof.
    commit_nonce: [u8; 16],
}

#[cfg(windows)]
pub(super) fn flat_output_tombstone(parent: &Path, token: [u8; 16]) -> PathBuf {
    parent.join(format!(
        ".fluxdown-bt-output-retired-{}",
        uuid::Uuid::from_bytes(token)
    ))
}

#[cfg(windows)]
pub(crate) async fn recover_flat_output_cleanups(db: &Db) {
    if let Err(error) = recover_flat_output_cleanups_with(db, |dir| {
        crate::bt_durability::WindowsVolumeBarrier::open(dir)?.sync()
    })
    .await
    {
        log_warn!("[BT] recover retired flat outputs: {error}");
    }
}

#[cfg(windows)]
pub(super) async fn recover_flat_output_cleanups_with(
    db: &Db,
    confirm_unlink: impl Fn(&Path) -> std::io::Result<()> + Send + 'static,
) -> Result<(), DownloadError> {
    let records = db
        .list_config_with_prefix(FLAT_OUTPUT_CLEANUP_PREFIX)
        .await?;
    if records.is_empty() {
        return Ok(());
    }
    let confirmed = tokio::task::spawn_blocking(move || {
        let mut groups = HashMap::<PathBuf, Vec<(String, FlatOutputCleanupProof)>>::new();
        for (key, text) in records {
            match serde_json::from_str::<FlatOutputCleanup<'_>>(&text) {
                Ok(cleanup) if cleanup.proof.key() == key => {
                    groups
                        .entry(cleanup.save_dir.into_owned())
                        .or_default()
                        .push((key, cleanup.proof));
                }
                Ok(_) => log_warn!("[BT] retired flat output receipt has a mismatched key: {key}"),
                Err(error) => log_warn!("[BT] invalid retired flat output receipt {key}: {error}"),
            }
        }
        let mut confirmed = Vec::new();
        for (dir, batch) in groups {
            let Ok(parent) = FlatOutputParent::pin(&dir) else {
                continue;
            };
            let mut absent = Vec::new();
            for (key, proof) in batch {
                if proof.parent != parent.binding {
                    continue;
                }
                let tombstone = flat_output_tombstone(&parent.path, proof.token);
                if let Err(error) = unlink_owned_output_tombstone(&tombstone, &proof.entry) {
                    log_warn!(
                        "[BT] retain retired output cleanup for {}: {error}",
                        tombstone.display()
                    );
                    continue;
                }
                if flat_path_missing(&tombstone).is_ok_and(std::convert::identity) {
                    absent.push((key, tombstone));
                }
            }
            // Ordinary NTFS accounts can reclaim the payload without a
            // volume handle. Keep their receipts until an actual namespace
            // barrier can confirm absence, including on later replay.
            if absent.is_empty()
                || confirm_unlink(&parent.path).is_err()
                || !FlatMoveDir::read(&dir).is_ok_and(|current| current == parent.binding)
            {
                continue;
            }
            for (key, tombstone) in absent {
                if flat_path_missing(&tombstone).is_ok_and(std::convert::identity) {
                    confirmed.push(key);
                }
            }
        }
        confirmed
    })
    .await
    .map_err(|error| DownloadError::Other(error.to_string()))?;
    for key in confirmed {
        db.delete_config(&key).await?;
    }
    Ok(())
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct FlatCompletionPaths {
    pub(super) info_hash: String,
    pub(super) names: HashMap<PathBuf, String>,
    // Legacy `published` was only a list of names and cannot prove ownership.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub(super) published_files: HashMap<String, FlatFileStamp>,
    // The intent identifies the file; the witness identifies the storage
    // on which either presence or absence can be trusted.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub(super) publishing: HashMap<String, FlatFileStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) direct_storage: Option<FlatPublicationStorage>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub(super) private_publications: HashMap<String, FlatPrivatePublication>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) relocation: Option<FlatRelocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) move_batch: Option<FlatMoveBatch>,
    // Written after preparing a real directory or verifying a link.
    // A receipt never authorizes another recursive purge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stage_purge: Option<FlatStagePurge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) output_retirement: Option<FlatOutputRetirement>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub(super) rejected: HashSet<String>,
}

pub(crate) enum FlatDeletionDisposition {
    KeepOutputs,
    /// Names permitted by the manager's other-task ownership and reservation checks.
    Files(HashSet<String>),
}

pub(crate) async fn recover_flat_completion(
    db: &Db,
    task_id: &str,
    save_dir: &str,
) -> Result<(), DownloadError> {
    if let Some(paths) = FlatCompletionPaths::load(db, task_id).await? {
        paths
            .recover(
                db,
                task_id,
                PathBuf::from(save_dir),
                bt_stage_dir(save_dir, task_id),
            )
            .await?;
    }
    Ok(())
}

pub(super) fn flat_path_parent(path: &Path) -> std::io::Result<&Path> {
    path.parent().ok_or(std::io::ErrorKind::InvalidInput.into())
}

#[cfg(windows)]
pub(crate) fn reassert_windows_flat_binding(
    public: &Path,
    parked: &Path,
    verify: impl FnOnce(&Path, &FlatFileStamp) -> std::io::Result<bool>,
) -> std::io::Result<Option<FlatFileStamp>> {
    reassert_windows_flat_binding_with_parked_rename(public, parked, verify, |file, dst| {
        crate::bt_durability::rename_open_file(file, dst, false).map(|()| true)
    })
}

/// `rename_parked` may decline publication by reporting `false` only if it
/// left the original binding untouched. Replay from the public name always
/// performs both renames; its second rename must not be treated as a decline.
#[cfg(windows)]
pub(super) fn reassert_windows_flat_binding_with_parked_rename(
    public: &Path,
    parked: &Path,
    verify: impl FnOnce(&Path, &FlatFileStamp) -> std::io::Result<bool>,
    rename_parked: impl FnOnce(&std::fs::File, &Path) -> std::io::Result<bool>,
) -> std::io::Result<Option<FlatFileStamp>> {
    use crate::bt_durability::{open_rename_file, rename_open_file, require_local_ntfs};

    let public_dir = flat_path_parent(public)?;
    let private_dir = flat_path_parent(parked)?;
    if require_local_ntfs(public_dir).is_err() || require_local_ntfs(private_dir).is_err() {
        return Ok(None);
    }
    let original_public = FlatMoveDir::read(public_dir)?;
    let original_private = FlatMoveDir::read(private_dir)?;
    let same_directories = || -> std::io::Result<bool> {
        Ok(FlatMoveDir::read(public_dir)? == original_public
            && FlatMoveDir::read(private_dir)? == original_private)
    };
    let original = match (flat_path_missing(public)?, flat_path_missing(parked)?) {
        (false, true) => public,
        (true, false) => parked,
        _ => return Ok(None),
    };
    let file = open_rename_file(original)?;
    let original_stamp = FlatFileStamp::from_file(&file)?;
    if !verify(original, &original_stamp)? {
        return Ok(None);
    }
    if !same_directories()? {
        return Err(flat_move_waiting());
    }
    if original == public {
        rename_open_file(&file, parked, false)?;
        if !same_directories()? {
            return Err(flat_move_waiting());
        }
        rename_open_file(&file, public, false)?;
    } else if !rename_parked(&file, public)? {
        if !same_directories()?
            || !flat_path_missing(public)?
            || !FlatFileStamp::read(parked)?
                .is_some_and(|observed| original_stamp.same_file(&observed))
        {
            return Err(flat_move_waiting());
        }
        return Ok(None);
    }
    let stamp = FlatFileStamp::from_file(&file)?;
    if !same_directories()?
        || !FlatFileStamp::read(public)?.is_some_and(|observed| stamp.same_file(&observed))
        || !flat_path_missing(parked)?
    {
        return Err(flat_move_waiting());
    }
    Ok(Some(stamp))
}

#[cfg(not(windows))]
pub(super) fn publish_flat_path(src: &Path, dst: &Path, replace: bool) -> std::io::Result<()> {
    if replace {
        return std::fs::rename(src, dst);
    }
    crate::exclusive_rename::rename_noreplace(src, dst)
}

/// Use a write-through move, preserving no-clobber and same-volume semantics.
/// Extended paths keep this usable for Windows paths longer than MAX_PATH.
#[cfg(windows)]
pub(crate) fn publish_flat_path(src: &Path, dst: &Path, replace: bool) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    fn extended_path(path: &Path) -> std::io::Result<Vec<u16>> {
        let parent = flat_path_parent(path)?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        Ok(parent
            .canonicalize()?
            .join(path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?)
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect())
    }
    let (src, dst) = (extended_path(src)?, extended_path(dst)?);
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    let mut budget = RETRY_SLEEP_BUDGET;
    loop {
        // SAFETY: both buffers are NUL-terminated and live across the call.
        if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), flags) } != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(32 | 33)) || budget == 0 {
            return Err(error);
        }
        budget -= 1;
        std::thread::sleep(RETRY_DELAY);
    }
}

pub(super) fn cleanup_private_publication(
    pending: &FlatPrivatePublication,
    save_dir: &Path,
    stage_dir: &Path,
) -> std::io::Result<()> {
    pending.verify_storage(save_dir, stage_dir)?;
    let path = pending.path(save_dir, stage_dir);
    if let Some(source) = &pending.source {
        if !is_flat_name(source) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        #[cfg(windows)]
        if pending.staged.is_some() || crate::bt_durability::require_local_ntfs(stage_dir).is_ok() {
            crate::bt_durability::require_local_ntfs(stage_dir)?;
            let restored = stage_dir.join(source);
            let stamp = pending
                .staged
                .as_ref()
                .or(pending.ready.as_ref())
                .ok_or_else(flat_publication_waiting)?;
            let verify = |path: &Path, observed: &FlatFileStamp| {
                stamp.matches_ntfs_publication(path, observed, pending.digest.as_deref())
            };
            if !flat_path_missing(&path)? {
                // A parked staged file must be ours, and restoring it must
                // never overwrite a file that appeared at the original name.
                reassert_windows_flat_binding(&restored, &path, verify)?
                    .ok_or_else(flat_publication_waiting)?;
            } else {
                let observed =
                    FlatFileStamp::read(&restored)?.ok_or_else(flat_publication_waiting)?;
                if !verify(&restored, &observed)? || !flat_path_missing(&path)? {
                    return Err(flat_publication_waiting());
                }
                // No rename is needed: either parking never ran, or a
                // write-through restore already put the file back.
            }
            return pending.verify_storage(save_dir, stage_dir);
        }
        if !flat_path_missing(&path)? {
            let restored = stage_dir.join(source);
            if flat_path_missing(&restored)? {
                publish_flat_path(&path, &restored, false)?;
                if cfg!(windows) && !flat_path_missing(&restored)? && flat_path_missing(&path)? {
                    return pending.verify_storage(save_dir, stage_dir);
                }
            }
            // A link/unlink fallback can leave both names, including on
            // replay. Never remove the private name for a different file.
            if !flat_path_missing(&path)? {
                let stamp = FlatFileStamp::read(&path)?.ok_or(std::io::ErrorKind::InvalidData)?;
                if !FlatFileStamp::read(&restored)?.is_some_and(|other| stamp.same_file(&other)) {
                    return Err(std::io::ErrorKind::AlreadyExists.into());
                }
                sync_completion_dir(stage_dir)?;
                std::fs::remove_file(&path)?;
            }
        }
    } else {
        #[cfg(windows)]
        if crate::bt_durability::require_local_ntfs(save_dir).is_ok() {
            // These names are registered scratch copies, never the sole
            // staged file. Reassert their absence without a volume handle.
            for scratch in [&path.with_extension("copying"), &path] {
                pending.verify_storage(save_dir, stage_dir)?;
                discard_windows_flat_scratch(scratch)?;
            }
            return pending.verify_storage(save_dir, stage_dir);
        }
        #[cfg(windows)]
        remove_flat_publication_scratch(&path.with_extension("copying"))?;
        remove_flat_publication_scratch(&path)?;
    }
    sync_completion_dir(pending.parent(save_dir, stage_dir))?;
    pending.verify_storage(save_dir, stage_dir)
}

#[cfg(windows)]
pub(super) fn discard_windows_flat_scratch(path: &Path) -> std::io::Result<()> {
    let mut discarded = path
        .file_name()
        .ok_or(std::io::ErrorKind::InvalidInput)?
        .to_os_string();
    discarded.push(".discard");
    let discarded = path.with_file_name(discarded);
    let stamp = if !flat_path_missing(path)? {
        FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::InvalidData)?
    } else if !flat_path_missing(&discarded)? {
        FlatFileStamp::read(&discarded)?.ok_or(std::io::ErrorKind::InvalidData)?
    } else {
        // An absent entry has no write-through receipt. Retire a new empty
        // file from the reserved name to establish durable absence on replay.
        let empty = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        FlatFileStamp::from_file(&empty)?
    };
    let confirmed = reassert_windows_flat_binding(&discarded, path, |_, observed| {
        Ok(stamp.same_file(observed))
    })?
    .ok_or_else(flat_publication_waiting)?;
    if !FlatFileStamp::read(&discarded)?.is_some_and(|observed| confirmed.same_owner(&observed)) {
        return Err(flat_publication_waiting());
    }
    // The owned tombstone is not recovery evidence once the public scratch
    // binding is retired. Physical removal is safe and idempotent.
    remove_flat_publication_scratch(&discarded)
}

pub(super) fn remove_flat_publication_scratch(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) fn prepare_private_publication(
    item: &CompletionMove,
    journal: &mut FlatCompletionPaths,
    name: &str,
    source: Option<String>,
    save: &impl Fn(&FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    let (save_dir, stage_dir) = item.flat_dirs()?;
    let storage = if let Some(storage) = &journal.direct_storage {
        storage.verify(save_dir, stage_dir, source.is_some())?;
        storage.clone()
    } else {
        FlatPublicationStorage::register(save_dir, stage_dir, source.is_some())?
    };
    #[cfg(windows)]
    let (staged, digest) =
        if source.is_some() && crate::bt_durability::require_local_ntfs(stage_dir).is_ok() {
            let stamp = FlatFileStamp::read(&item.src)?.ok_or_else(flat_publication_waiting)?;
            if stamp.len != item.expected_len
                || journal
                    .publishing
                    .get(name)
                    .is_some_and(|claim| !claim.same_file(&stamp))
            {
                return Err(flat_publication_waiting());
            }
            let digest = flat_move_digest(&item.src, &stamp)?;
            (Some(stamp), Some(digest))
        } else {
            (None, None)
        };
    #[cfg(not(windows))]
    let (staged, digest) = (None, None);
    let pending = FlatPrivatePublication {
        token: *uuid::Uuid::new_v4().as_bytes(),
        source,
        staged,
        ready: None,
        deletion_disarmed: false,
        digest,
        storage: Some(storage),
    };
    let path = pending.path(save_dir, stage_dir);
    pending.verify_storage(save_dir, stage_dir)?;
    journal.publishing.remove(name);
    if journal.publishing.is_empty() {
        journal.direct_storage = None;
    }
    journal
        .private_publications
        .insert(name.to_owned(), pending);
    save(journal)?;
    journal
        .private_publications
        .get(name)
        .ok_or(std::io::ErrorKind::InvalidData)?
        .verify_storage(save_dir, stage_dir)?;
    Ok(path)
}

pub(super) fn finish_private_publication(
    item: &CompletionMove,
    journal: &mut FlatCompletionPaths,
    name: &str,
    path: &Path,
    replace: bool,
    save: &impl Fn(&FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<()> {
    #[cfg(windows)]
    let file = crate::bt_durability::require_local_ntfs(flat_path_parent(path)?)
        .is_ok()
        .then(|| crate::bt_durability::open_rename_file(path))
        .transpose()?;
    #[cfg(windows)]
    let stamp = match &file {
        Some(file) => FlatFileStamp::from_file(file)?,
        None => FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::NotFound)?,
    };
    #[cfg(not(windows))]
    let stamp = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::NotFound)?;
    if stamp.len != item.expected_len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "staged file length changed during publication",
        ));
    }
    let digest = if let Some(staged) = journal
        .private_publications
        .get(name)
        .and_then(|pending| pending.staged.as_ref().zip(pending.digest.as_deref()))
    {
        #[cfg(windows)]
        if !staged
            .0
            .matches_ntfs_publication(path, &stamp, Some(staged.1))?
        {
            return Err(flat_publication_waiting());
        }
        #[cfg(not(windows))]
        if !staged.0.same_file(&stamp) {
            return Err(flat_publication_waiting());
        }
        None
    } else {
        Some(flat_move_digest(path, &stamp)?)
    };
    let pending = journal
        .private_publications
        .get_mut(name)
        .ok_or(std::io::ErrorKind::InvalidData)?;
    // On Windows the private name was installed by a write-through rename.
    #[cfg(not(windows))]
    sync_flat_move_dir(flat_path_parent(path)?)?;
    pending.ready = Some(stamp);
    if digest.is_some() {
        pending.digest = digest;
    }
    save(journal)?;
    let (save_dir, stage_dir) = item.flat_dirs()?;
    let pending = journal
        .private_publications
        .get(name)
        .ok_or(std::io::ErrorKind::InvalidData)?;
    pending.verify_storage(save_dir, stage_dir)?;
    if replace && !journal.owns_move_source(name, &item.dst) {
        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
    }
    #[cfg(windows)]
    if let Some(file) = file {
        crate::bt_durability::rename_open_file(&file, &item.dst, replace)?;
        // Read the identity after NTFS had a chance to tunnel creation time.
        let stamp = FlatFileStamp::from_file(&file)?;
        if !FlatFileStamp::read(&item.dst)?.is_some_and(|observed| stamp.same_file(&observed))
            || !flat_path_missing(path)?
        {
            return Err(flat_publication_waiting());
        }
        journal
            .private_publications
            .get_mut(name)
            .ok_or(std::io::ErrorKind::InvalidData)?
            .ready = Some(stamp);
        return Ok(());
    }
    publish_flat_path(path, &item.dst, replace)?;
    // tempfile's Unix link/unlink fallback reports success even when unlink
    // fails. Keep the journal entry until the scratch file is actually gone.
    #[cfg(not(windows))]
    pending.verify_storage(save_dir, stage_dir)?;
    #[cfg(not(windows))]
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error);
    }
    Ok(())
}

pub(super) fn publish_flat_completion_item(
    item: &CompletionMove,
    journal: &mut FlatCompletionPaths,
    verified: Option<&FlatFileStamp>,
    replace: bool,
    save: &impl Fn(&FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<CompletionMoveOutcome> {
    let name = item.flat_name()?;
    if verified.is_some() || replace {
        let owned = journal.owned_file(&name, &item.dst)?;
        if !owned.is_some_and(|stamp| verified.is_none_or(|before| before.same_file(&stamp))) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "flat completion destination changed during retry",
            ));
        }
    }
    if verified.is_some() {
        if item.src.exists() {
            remove_completion_src_residue(&item.src);
        }
        return Ok(CompletionMoveOutcome::PriorSuccess);
    }
    let Some(stamp) = FlatFileStamp::read(&item.src)? else {
        return Ok(CompletionMoveOutcome::MissingSource);
    };
    if journal.publishing.get(name.as_ref()) != Some(&stamp) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "staged file changed or could not be recorded before publication",
        ));
    }

    let error = if cfg!(windows) {
        // Keep the staged data on its volume until the final rename. If that
        // rename cannot go through, restore the staged name before copying.
        let source = item
            .src
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?
            .to_string_lossy();
        let private =
            prepare_private_publication(item, journal, &name, Some(source.into_owned()), save)?;
        #[cfg(windows)]
        let park = || {
            let pending = &journal.private_publications[name.as_ref()];
            if let Some(staged) = &pending.staged {
                let file = crate::bt_durability::open_rename_file(&item.src)?;
                if !staged.same_file(&FlatFileStamp::from_file(&file)?) {
                    return Err(flat_publication_waiting());
                }
                let (save_dir, stage_dir) = item.flat_dirs()?;
                pending.verify_storage(save_dir, stage_dir)?;
                crate::bt_durability::rename_open_file(&file, &private, false)
            } else {
                publish_flat_path(&item.src, &private, false)
            }
        };
        #[cfg(not(windows))]
        let park = || publish_flat_path(&item.src, &private, false);
        match park() {
            Ok(()) => {
                match finish_private_publication(item, journal, &name, &private, replace, save) {
                    Ok(()) => return Ok(CompletionMoveOutcome::Moved),
                    Err(error) => {
                        if flat_path_missing(&private)? {
                            // Rename might have succeeded before its identity
                            // could be read. Keep the armed recovery evidence.
                            return Err(error);
                        }
                        journal
                            .private_publications
                            .get_mut(name.as_ref())
                            .ok_or(std::io::ErrorKind::InvalidData)?
                            .ready = None;
                        save(journal)?;
                        let (save_dir, stage_dir) = item.flat_dirs()?;
                        let pending = journal
                            .private_publications
                            .get(name.as_ref())
                            .ok_or(std::io::ErrorKind::InvalidData)?;
                        cleanup_private_publication(pending, save_dir, stage_dir)?;
                        error
                    }
                }
            }
            Err(error) => {
                let pending = &journal.private_publications[name.as_ref()];
                if pending.staged.is_some() {
                    let (save_dir, stage_dir) = item.flat_dirs()?;
                    cleanup_private_publication(pending, save_dir, stage_dir)?;
                }
                error
            }
        }
    } else {
        let (save_dir, stage_dir) = item.flat_dirs()?;
        journal.verify_direct_storage(save_dir, stage_dir)?;
        match publish_flat_path(&item.src, &item.dst, replace) {
            Ok(()) => return Ok(CompletionMoveOutcome::Moved),
            Err(error) => error,
        }
    };
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        return Err(error);
    }
    log_info!(
        "[BT] flat publication copying '{}' after rename failed: {error}",
        item.src.display()
    );
    copy_flat_completion_item(item, journal, &name, replace, save)?;
    #[cfg(not(windows))]
    remove_completion_src_residue(&item.src);
    Ok(CompletionMoveOutcome::Moved)
}

pub(super) fn copy_flat_completion_item(
    item: &CompletionMove,
    journal: &mut FlatCompletionPaths,
    name: &str,
    replace: bool,
    save: &impl Fn(&FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // Copy on the destination volume, with the path recorded before any bytes
    // can be written. Never arm a short or interrupted copy for publication.
    let path = prepare_private_publication(item, journal, name, None, save)?;
    #[cfg(windows)]
    {
        // The UUID already registers both names. Do not arm a scratch name
        // until the namespace change itself has reached the destination disk.
        let copying = path.with_extension("copying");
        copy_flat_private(&item.src, &copying)?;
        publish_flat_path(&copying, &path, false)?;
    }
    #[cfg(not(windows))]
    copy_flat_private(&item.src, &path)?;
    finish_private_publication(item, journal, name, &path, replace, save)?;
    // Unix callers may unlink the original immediately after this returns.
    #[cfg(not(windows))]
    sync_flat_move_dir(flat_path_parent(&item.dst)?)?;
    Ok(())
}

pub(super) fn copy_flat_private(src: &Path, path: &Path) -> std::io::Result<()> {
    let copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    std::fs::copy(src, path)?;
    crate::output::flush_all_blocking(&copy)
}

impl FlatFileStamp {
    pub(crate) fn read(path: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let file = std::fs::File::open(path)?;
        Self::from_file(&file).map(Some)
    }

    pub(crate) fn from_file(file: &std::fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let identity = crate::file_hash::handle_file_identity(file)?;
        Ok(Self {
            identity,
            len: meta.len(),
            created: meta.created().ok(),
            modified: meta.modified().ok(),
        })
    }

    pub(super) fn same_file(&self, other: &Self) -> bool {
        self.identity.1 != 0 && self == other
    }

    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        // Contents and length can change in place; the task still owns the file.
        self.identity.1 != 0 && self.identity == other.identity && self.created == other.created
    }

    /// 已落位文件的归属：同一份文件，或只是所在的卷重新挂载过。
    fn still_owns(&self, current: &Self) -> bool {
        self.same_owner(current) || self.same_after_remount(current)
    }

    /// 重新挂载可能换设备号：文件编号、长度与时间都没变就仍是同一个文件。
    fn same_after_remount(&self, other: &Self) -> bool {
        self.identity.1 != 0 && self.identity.1 == other.identity.1 && self.same_metadata(other)
    }
    #[cfg(windows)]
    pub(crate) fn matches_ntfs_publication(
        &self,
        path: &Path,
        observed: &Self,
        digest: Option<&str>,
    ) -> std::io::Result<bool> {
        if self.same_file(observed) {
            return Ok(true);
        }
        // NTFS preserves the volume/file ID across rename, but the new
        // name may inherit a deleted file's cached creation timestamp.
        if self.identity.1 == 0
            || self.identity != observed.identity
            || self.len != observed.len
            || self.modified != observed.modified
        {
            return Ok(false);
        }
        match digest {
            Some(digest) => Ok(flat_move_digest(path, observed)? == digest),
            None => Ok(false),
        }
    }

    fn same_volume_and_metadata(&self, other: &Self) -> bool {
        self.identity.0 == other.identity.0 && self.same_metadata(other)
    }

    fn same_metadata(&self, other: &Self) -> bool {
        self.len == other.len && self.created == other.created && self.modified == other.modified
    }
}

impl FlatPublicationStorage {
    fn stage_anchor(stage_dir: &Path, save: [u8; 16]) -> PathBuf {
        stage_dir.join(format!(
            "{FLAT_STORAGE_ANCHOR}-{}",
            uuid::Uuid::from_bytes(save)
        ))
    }

    pub(super) fn register(
        save_dir: &Path,
        stage_dir: &Path,
        with_stage: bool,
    ) -> std::io::Result<Self> {
        let save = FlatMoveDir::read(save_dir)?;
        let stage = with_stage
            .then(|| FlatMoveDir::read(stage_dir))
            .transpose()?;
        let save_anchor =
            register_flat_storage_anchor(save_dir, &save_dir.join(FLAT_STORAGE_ANCHOR))?;
        #[cfg(not(windows))]
        sync_flat_move_dir(save_dir)?;
        let stage_anchor = if with_stage {
            let token = register_flat_storage_anchor(
                stage_dir,
                &Self::stage_anchor(stage_dir, save_anchor),
            )?;
            #[cfg(not(windows))]
            sync_flat_move_dir(stage_dir)?;
            Some(token)
        } else {
            None
        };
        let storage = Self {
            save,
            stage,
            anchors: Some(FlatPublicationAnchors {
                save: save_anchor,
                stage: stage_anchor,
            }),
        };
        if storage.verify(save_dir, stage_dir, with_stage)?
            || (with_stage && Some(FlatMoveDir::read(stage_dir)?) != storage.stage)
        {
            return Err(flat_publication_waiting());
        }
        Ok(storage)
    }

    /// Return whether the save identity changed after verifying the same
    /// on-volume witness and rechecking the directories observed during it.
    pub(super) fn verify(
        &self,
        save_dir: &Path,
        stage_dir: &Path,
        with_stage: bool,
    ) -> std::io::Result<bool> {
        let save = FlatMoveDir::read(save_dir)?;
        let stage = with_stage
            .then(|| FlatMoveDir::read(stage_dir))
            .transpose()?;
        if let Some(anchors) = &self.anchors {
            if read_flat_storage_anchor(&save_dir.join(FLAT_STORAGE_ANCHOR))? != Some(anchors.save)
                || (with_stage
                    && read_flat_storage_anchor(&Self::stage_anchor(stage_dir, anchors.save))?
                        != Some(anchors.stage.ok_or_else(flat_publication_waiting)?))
            {
                return Err(flat_publication_waiting());
            }
        } else if save.identity.1 == 0 || save != self.save || (with_stage && stage != self.stage) {
            // Legacy private intents have no witness to recognize a remount.
            return Err(flat_publication_waiting());
        }
        if FlatMoveDir::read(save_dir)? != save
            || (with_stage && Some(FlatMoveDir::read(stage_dir)?) != stage)
        {
            return Err(flat_publication_waiting());
        }
        Ok(save != self.save)
    }

    fn verify_for_deletion(
        &self,
        save_dir: &Path,
        stage_dir: &Path,
        with_stage: bool,
        finishing_purge: bool,
    ) -> std::io::Result<bool> {
        let with_stage = with_stage && !finishing_purge;
        // The task row may survive an interrupted stage purge. An absent
        // stage is conclusive only when it was on the verified save volume.
        let stage_already_removed = with_stage
            && self
                .stage
                .as_ref()
                .is_some_and(|stage| stage.identity.0 == self.save.identity.0)
            && flat_path_missing(stage_dir)?;
        self.verify(save_dir, stage_dir, with_stage && !stage_already_removed)
    }

    pub(super) fn deletion_anchor(&self, stage_dir: &Path) -> Option<(PathBuf, [u8; 16])> {
        let anchors = self.anchors.as_ref()?;
        Some((Self::stage_anchor(stage_dir, anchors.save), anchors.stage?))
    }
}

impl FlatPrivatePublication {
    fn verify_storage(&self, save_dir: &Path, stage_dir: &Path) -> std::io::Result<()> {
        let storage = self.storage.as_ref().ok_or_else(flat_publication_waiting)?;
        storage.verify(save_dir, stage_dir, self.source.is_some())?;
        Ok(())
    }

    fn parent<'a>(&self, save_dir: &'a Path, stage_dir: &'a Path) -> &'a Path {
        if self.source.is_some() {
            stage_dir
        } else {
            save_dir
        }
    }

    pub(super) fn path(&self, save_dir: &Path, stage_dir: &Path) -> PathBuf {
        self.parent(save_dir, stage_dir).join(format!(
            "{FLAT_PRIVATE_PUBLICATION_PREFIX}{}",
            uuid::Uuid::from_bytes(self.token)
        ))
    }

    fn deletion_bindings_consumed(
        &self,
        save_dir: &Path,
        stage_dir: &Path,
    ) -> std::io::Result<bool> {
        let private = self.path(save_dir, stage_dir);
        if !flat_path_missing(&private)? {
            return Ok(false);
        }
        if let Some(source) = &self.source {
            if !is_flat_name(source) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            flat_path_missing(&stage_dir.join(source))
        } else {
            flat_path_missing(&private.with_extension("copying"))
        }
    }

    fn matches_delete_binding(
        &self,
        path: &Path,
        observed: &FlatFileStamp,
        recorded: &FlatFileStamp,
    ) -> std::io::Result<bool> {
        if recorded.same_file(observed) {
            return Ok(true);
        }
        #[cfg(windows)]
        if crate::bt_durability::require_local_ntfs(flat_path_parent(path)?).is_ok() {
            return recorded.matches_ntfs_publication(path, observed, self.digest.as_deref());
        }
        #[cfg(not(windows))]
        let _ = path;
        Ok(false)
    }

    fn verify_delete_bindings(&self, save_dir: &Path, stage_dir: &Path) -> std::io::Result<()> {
        let verify = |path: &Path, proofs: [&Option<FlatFileStamp>; 2], unarmed: bool| {
            if unarmed {
                // The verified staging/scratch directory owns this private
                // name. An unarmed intent says nothing about the public name.
                return match std::fs::symlink_metadata(path) {
                    Ok(meta) if meta.is_file() => Ok(true),
                    Ok(_) => Err(flat_publication_waiting()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                };
            }
            if flat_path_missing(path)? {
                return Ok(false);
            }
            let observed = FlatFileStamp::read(path)?.ok_or_else(flat_publication_waiting)?;
            for recorded in proofs.into_iter().flatten() {
                if self.matches_delete_binding(path, &observed, recorded)? {
                    return Ok(true);
                }
            }
            Err(flat_publication_waiting())
        };
        let private = self.path(save_dir, stage_dir);
        if let Some(source) = &self.source {
            if !is_flat_name(source) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let proofs = [&self.staged, &self.ready];
            let original = stage_dir.join(source);
            let unarmed = self.staged.is_none() && self.ready.is_none();
            // FAT/exFAT can save an intent before parking either name, but
            // an atomic park cannot have left both names occupied.
            let private_exists = verify(&private, proofs, unarmed)?;
            let original_exists = verify(&original, proofs, unarmed)?;
            if unarmed && private_exists && original_exists {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
        } else {
            verify(&private, [&self.ready, &None], self.ready.is_none())?;
        }
        Ok(())
    }
}

impl FlatMoveDir {
    pub(crate) fn read(path: &Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        let (identity, meta) = {
            use std::os::unix::fs::MetadataExt as _;
            let meta = std::fs::metadata(path)?;
            ((meta.dev(), meta.ino()), meta)
        };
        #[cfg(not(unix))]
        let (identity, meta) = {
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt as _;
                use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
                options
                    .access_mode(0)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
            }
            let dir = options.open(path)?;
            (
                crate::file_hash::handle_file_identity(&dir)?,
                dir.metadata()?,
            )
        };
        if !meta.is_dir() {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
        Ok(Self {
            identity,
            created: meta.created().ok(),
        })
    }

    pub(crate) fn verify_marker_cleanup(
        dir: &Path,
        token: &[u8; 16],
        role: &str,
        expected: Option<&Self>,
    ) -> std::io::Result<Self> {
        let observed = Self::read(dir)?;
        if expected != Some(&observed)
            && !has_flat_move_marker(&flat_move_marker(dir, token, role))?
        {
            return Err(flat_move_waiting());
        }
        if Self::read(dir)? != observed {
            return Err(flat_move_waiting());
        }
        Ok(observed)
    }

    pub(crate) fn clean_marker(
        &self,
        dir: &Path,
        token: &[u8; 16],
        role: &str,
    ) -> std::io::Result<()> {
        if Self::read(dir)? != *self {
            return Err(flat_move_waiting());
        }
        let marker = flat_move_marker(dir, token, role);
        #[cfg(windows)]
        if crate::bt_durability::require_local_ntfs(dir).is_ok() {
            let pinned_path = dir.canonicalize()?;
            let pin = crate::bt_durability::pin_stage_parent(&pinned_path)?;
            if crate::file_hash::handle_file_identity(&pin)? != self.identity
                || pin.metadata()?.created().ok() != self.created
            {
                return Err(flat_move_waiting());
            }
            let marker = flat_move_marker(&pinned_path, token, role);
            // On replay the old public proof can already be gone without a
            // durable receipt of its unlink. Retire a fresh empty proof
            // through the same no-clobber write-through rename in that case.
            if flat_path_missing(&marker)? {
                create_flat_move_marker(&pinned_path, &marker)?;
            }
            let file = open_empty_flat_move_marker(&marker)?;
            let retired = marker.with_extension(format!("retired-{}", uuid::Uuid::new_v4()));
            crate::bt_durability::rename_open_file(&file, &retired, false)?;
            if Self::read(&retired)?.identity != crate::file_hash::handle_file_identity(&file)?
                || Self::read(dir)? != *self
            {
                return Err(flat_move_waiting());
            }
            drop(file);
            // The original proof name is durable; the private directory
            // cannot be used as a live move marker even if it resurfaces.
            return std::fs::remove_dir(retired);
        }
        if has_flat_move_marker(&marker)? {
            std::fs::remove_dir(marker)?;
        }
        sync_flat_move_dir(dir)?;
        if Self::read(dir)? != *self {
            return Err(flat_move_waiting());
        }
        Ok(())
    }
}

impl FlatMoveDirs {
    /// 仍是记录时的两个目录、只有设备号变了：所在的卷重新挂载过。换成别的目录（原磁盘离线）不算。
    pub(crate) fn remounted_since(&self, recorded: &Self) -> bool {
        let same = |now: &FlatMoveDir, then: &FlatMoveDir| {
            now.identity.1 == then.identity.1 && now.created == then.created
        };
        self != recorded
            && same(&self.source, &recorded.source)
            && same(&self.destination, &recorded.destination)
    }

    pub(crate) fn read(from: &Path, to: &Path) -> std::io::Result<Self> {
        let dirs = Self {
            source: FlatMoveDir::read(from)?,
            destination: FlatMoveDir::read(to)?,
        };
        let aliased = if dirs.source.identity.1 != 0 && dirs.destination.identity.1 != 0 {
            dirs.source.identity == dirs.destination.identity
        } else {
            std::fs::canonicalize(from)? == std::fs::canonicalize(to)?
        };
        if aliased {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "flat move source and destination are the same directory",
            ));
        }
        Ok(dirs)
    }
}

impl FlatRelocation {
    fn token(&self) -> std::io::Result<&[u8; 16]> {
        self.private
            .as_ref()
            .map(|private| &private.token)
            .ok_or_else(|| std::io::ErrorKind::InvalidData.into())
    }

    #[cfg(windows)]
    pub(super) fn source_tombstone(&self, from: &Path) -> std::io::Result<PathBuf> {
        Ok(from.join(format!(
            "{FLAT_PRIVATE_PUBLICATION_PREFIX}{}.retired",
            uuid::Uuid::from_bytes(*self.token()?)
        )))
    }

    pub(super) fn markers(&self, from: &Path, to: &Path) -> std::io::Result<[PathBuf; 2]> {
        Ok(flat_move_markers(from, to, self.token()?))
    }
}

#[cfg(windows)]
impl FlatStageRetirement {
    fn entry(file: &std::fs::File) -> std::io::Result<FlatMoveDir> {
        Ok(FlatMoveDir {
            identity: crate::file_hash::handle_file_identity(file)?,
            created: Some(file.metadata()?.created()?),
        })
    }
}

impl FlatStagePurge {
    fn new(directory: FlatMoveDir, parent: &FlatMoveDir, link: bool) -> Self {
        Self {
            same_save_volume: directory.identity.0 == parent.identity.0,
            directory,
            link,
            commit_nonce: *uuid::Uuid::new_v4().as_bytes(),
            retirement: None,
        }
    }

    #[cfg(windows)]
    pub(super) fn tombstone(&self, parent: &Path) -> PathBuf {
        parent.join(format!(
            "{FLAT_PRIVATE_PUBLICATION_PREFIX}{}.stage-retired",
            uuid::Uuid::from_bytes(self.commit_nonce)
        ))
    }

    #[cfg(windows)]
    fn clean_stage_tombstone(
        &self,
        path: &Path,
        verified: Option<std::fs::File>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::{delete_open_file, open_rename_file, open_rename_stage};
        use std::io::Read as _;

        let retirement = self
            .retirement
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let file = if let Some(file) = verified {
            file
        } else {
            match open_rename_stage(path) {
                Ok((file, link)) => {
                    if link != self.link || FlatStageRetirement::entry(&file)? != retirement.entry {
                        return Ok(());
                    }
                    file
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            }
        };
        if !self.link
            && let Some(anchors) = &retirement.anchor
            && let Some(token) = anchors.stage
        {
            let anchor = FlatPublicationStorage::stage_anchor(path, anchors.save);
            match open_rename_file(&anchor) {
                Ok(mut file) => {
                    let mut observed = [0; 16];
                    if file.metadata()?.len() != observed.len() as u64 {
                        return Err(flat_publication_waiting());
                    }
                    file.read_exact(&mut observed)?;
                    if token != observed {
                        return Err(flat_publication_waiting());
                    }
                    FlatCompletionPaths::verify_stage_anchor_only(path, &anchor)?;
                    delete_open_file(file)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        // An unrecognized or nonempty directory must never be removed
        // recursively. FileDispositionInfo rejects a nonempty directory.
        delete_open_file(file)
    }

    pub(super) fn inspect(
        previous: Option<&Self>,
        save_dir: &Path,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
    ) -> std::io::Result<FlatStageCleanup> {
        let link = match std::fs::symlink_metadata(stage_dir) {
            Ok(meta) => meta.file_type().is_symlink(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if previous.is_none_or(|purge| purge.link || purge.same_save_volume) {
                    return Ok(FlatStageCleanup::Absent);
                }
                return Err(flat_publication_waiting());
            }
            Err(error) => return Err(error),
        };
        if previous.is_some_and(|purge| purge.link != link) {
            return Err(flat_publication_waiting());
        }
        let directory = FlatMoveDir::read(stage_dir)?;
        if let Some((anchor, token)) = anchor {
            match read_flat_storage_anchor(anchor)? {
                // A surviving token proves the original staging even when
                // a remount has changed the identity in the old receipt.
                Some(observed) if observed == *token => {}
                None if !link && previous.is_some_and(|purge| purge.directory == directory) => {
                    return Ok(FlatStageCleanup::Empty(directory));
                }
                _ => return Err(flat_publication_waiting()),
            }
        } else if !link && previous.is_none() {
            return Ok(FlatStageCleanup::Unanchored);
        } else if !link || previous.is_some_and(|purge| purge.directory != directory) {
            return Err(flat_publication_waiting());
        }
        let save_directory = FlatMoveDir::read(save_dir)?;
        Ok(FlatStageCleanup::Witnessed {
            purge: Self::new(directory, &save_directory, link),
            save_directory,
        })
    }

    fn verify(
        &self,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
    ) -> std::io::Result<()> {
        if std::fs::symlink_metadata(stage_dir)?
            .file_type()
            .is_symlink()
            != self.link
            || FlatMoveDir::read(stage_dir)? != self.directory
        {
            return Err(flat_publication_waiting());
        }
        if let Some((path, token)) = anchor
            && read_flat_storage_anchor(path)? != Some(*token)
        {
            return Err(flat_publication_waiting());
        }
        Ok(())
    }

    fn prepare_contents(
        &self,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
        finishing: bool,
    ) -> std::io::Result<()> {
        self.verify(stage_dir, anchor)?;
        if !self.link {
            let (path, _) = anchor.ok_or(std::io::ErrorKind::InvalidData)?;
            if finishing {
                // A surviving anchor may refresh a receipt after remount,
                // but it cannot authorize a second recursive purge.
                FlatCompletionPaths::verify_stage_anchor_only(stage_dir, path)?;
            } else {
                FlatCompletionPaths::purge_stage_contents(stage_dir, Some(path))?;
            }
            self.verify(stage_dir, anchor)?;
        }
        Ok(())
    }
}

#[cfg(windows)]
impl FlatOutputRetirement {
    pub(super) fn tombstone(&self, parent: &Path) -> PathBuf {
        flat_output_tombstone(parent, self.token)
    }
}

#[cfg(windows)]
impl FlatOutputParent {
    fn pin(save_dir: &Path) -> std::io::Result<Self> {
        let path = save_dir.canonicalize()?;
        let pin = crate::bt_durability::pin_stage_parent(&path)?;
        let binding = FlatStageRetirement::entry(&pin)?;
        if binding.identity.1 == 0 || FlatMoveDir::read(save_dir)? != binding {
            return Err(flat_publication_waiting());
        }
        Ok(Self {
            path,
            binding,
            _pin: pin,
        })
    }
}

#[cfg(windows)]
impl FlatOutputCleanupProof {
    fn key(&self) -> String {
        format!(
            "{FLAT_OUTPUT_CLEANUP_PREFIX}{}",
            uuid::Uuid::from_bytes(self.token)
        )
    }
}

impl FlatCompletionPaths {
    pub(crate) async fn load(
        db: &Db,
        task_id: &str,
    ) -> Result<Option<Self>, crate::error::DbError> {
        let raw = db.get_config(&Self::config_key(task_id)).await?;
        Self::decode(task_id, raw.as_deref())
    }

    pub(crate) fn decode(
        task_id: &str,
        raw: Option<&str>,
    ) -> Result<Option<Self>, crate::error::DbError> {
        raw.map(|text| {
            serde_json::from_str(text).map_err(|error| {
                crate::error::DbError::InvalidConfig(format!(
                    "flat completion journal for {task_id}: {error}"
                ))
            })
        })
        .transpose()
    }

    pub(crate) async fn save(&self, db: &Db, task_id: &str) -> Result<(), DownloadError> {
        self.save_with(db, task_id, false).await
    }

    /// Persist proof before a storage operation can make it the only way to
    /// recover a staged name or recognize an already published output.
    pub(crate) async fn save_durable(&self, db: &Db, task_id: &str) -> Result<(), DownloadError> {
        self.save_with(db, task_id, true).await
    }

    async fn save_with(&self, db: &Db, task_id: &str, durable: bool) -> Result<(), DownloadError> {
        let json = self.encode().map_err(|error| {
            DownloadError::Other(format!("record flat completion paths: {error}"))
        })?;
        let key = Self::config_key(task_id);
        if durable {
            db.set_config_durable(&key, &json).await?;
        } else {
            db.set_config(&key, &json).await?;
        }
        Ok(())
    }

    pub(crate) fn config_key(task_id: &str) -> String {
        format!("bt_completion_flat_{task_id}")
    }

    pub(crate) fn encode(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub(crate) fn take_move_batch(&mut self) -> Option<([u8; 16], [FlatMoveDir; 2])> {
        self.move_batch.take().map(|batch| {
            let FlatMoveDirs {
                source,
                destination,
            } = batch.directories;
            (batch.token, [source, destination])
        })
    }

    pub(crate) fn prepare_move_batch(
        &mut self,
        from: &Path,
        to: &Path,
        names: &[String],
        stage: &Path,
        resume: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if self.deletion_pending() {
            return Err(flat_publication_waiting());
        }
        if self.move_batch.is_none() {
            let mut names = names
                .iter()
                .filter(|name| self.published_files.contains_key(*name) && from.join(name) != stage)
                .peekable();
            if names.peek().is_none() {
                return Ok(());
            }
            let directories = FlatMoveDirs::read(from, to)?;
            let mut prepared = Vec::new();
            for name in names {
                let src = from.join(name);
                let (path, stamp, at_destination) = match self.owned_file(name, &src)? {
                    Some(stamp) => (src, stamp, false),
                    None if resume => {
                        let dst = to.join(name);
                        let stamp = self
                            .owned_file(name, &dst)?
                            .ok_or_else(|| flat_move_unverified(name))?;
                        (dst, stamp, true)
                    }
                    // No longer ours before a fresh move touched any files.
                    // Leave it in place, as when the preview omits it.
                    None => continue,
                };
                let digest = flat_move_digest(&path, &stamp)?;
                prepared.push((
                    name,
                    stamp,
                    FlatMoveEntry {
                        digest,
                        at_destination,
                    },
                ));
            }
            if FlatMoveDirs::read(from, to)? != directories {
                return Err(flat_move_waiting());
            }
            let mut files = HashMap::with_capacity(prepared.len());
            for (name, stamp, entry) in prepared {
                *self
                    .published_files
                    .get_mut(name)
                    .ok_or_else(|| flat_move_unverified(name))? = stamp;
                files.insert(name.clone(), entry);
            }
            self.move_batch = Some(FlatMoveBatch {
                token: *uuid::Uuid::new_v4().as_bytes(),
                directories,
                armed: false,
                files,
            });
            save(self)?;
        }
        let batch = self
            .move_batch
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let directories = FlatMoveDirs::read(from, to)?;
        let source_changed = directories.source != batch.directories.source;
        let destination_changed = directories.destination != batch.directories.destination;
        for (dir, marker, changed) in [
            (
                from,
                flat_move_marker(from, &batch.token, "from"),
                source_changed,
            ),
            (
                to,
                flat_move_marker(to, &batch.token, "to"),
                destination_changed,
            ),
        ] {
            if !batch.armed && !changed {
                create_flat_move_marker(dir, &marker)?;
            }
            if !has_flat_move_marker(&marker)? {
                return Err(flat_move_waiting());
            }
        }
        let mut refreshed = Vec::new();
        if source_changed || destination_changed {
            for (name, entry) in &batch.files {
                let (dir, changed) = if entry.at_destination {
                    (to, destination_changed)
                } else {
                    (from, source_changed)
                };
                if !changed {
                    continue;
                }
                let path = dir.join(name);
                let recorded = self
                    .published_files
                    .get(name)
                    .ok_or_else(|| flat_move_unverified(name))?;
                let observed =
                    FlatFileStamp::read(&path)?.ok_or_else(|| flat_move_unverified(name))?;
                if !recorded.same_metadata(&observed)
                    || flat_move_digest(&path, &observed)? != entry.digest
                {
                    return Err(flat_move_unverified(name));
                }
                if !recorded.same_file(&observed) {
                    refreshed.push((name.as_str(), observed));
                }
            }
        }
        if FlatMoveDirs::read(from, to)? != directories {
            return Err(flat_move_waiting());
        }
        if !batch.armed || source_changed || destination_changed {
            for (name, stamp) in refreshed {
                *self
                    .published_files
                    .get_mut(name)
                    .ok_or_else(|| flat_move_unverified(name))? = stamp;
            }
            let batch = self
                .move_batch
                .as_mut()
                .ok_or(std::io::ErrorKind::InvalidData)?;
            batch.armed = true;
            batch.directories = directories;
            save(self)?;
        }
        Ok(())
    }

    fn relocation_matches_file(
        &self,
        path: &Path,
        recorded: &FlatFileStamp,
        observed: &FlatFileStamp,
        directory_changed: bool,
        renamed: bool,
    ) -> std::io::Result<bool> {
        if !directory_changed && recorded.same_file(observed) {
            return Ok(true);
        }
        #[cfg(windows)]
        if recorded.identity.0 == observed.identity.0
            && crate::bt_durability::require_local_ntfs(flat_path_parent(path)?).is_ok()
        {
            return recorded.matches_ntfs_publication(path, observed, self.relocation_digest()?);
        }
        let fallback = if directory_changed {
            recorded.same_metadata(observed)
        } else {
            renamed && recorded.same_volume_and_metadata(observed)
        };
        if !fallback {
            return Ok(false);
        }
        match self.relocation_digest()? {
            Some(digest) => Ok(flat_move_digest(path, observed)? == digest),
            None => Ok(!directory_changed),
        }
    }

    fn relocation_digest(&self) -> std::io::Result<Option<&str>> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        Ok(pending
            .proof
            .as_ref()
            .and_then(|proof| proof.digest.as_deref())
            .or_else(|| {
                self.move_batch
                    .as_ref()
                    .and_then(|batch| batch.files.get(&pending.name))
                    .map(|entry| entry.digest.as_str())
            }))
    }

    fn relocation_matches_link_pair(
        &self,
        path: &Path,
        other: &Path,
        recorded: &FlatFileStamp,
        observed: &FlatFileStamp,
        remounted: bool,
    ) -> std::io::Result<bool> {
        if !FlatFileStamp::read(other)?.is_some_and(|stamp| observed.same_file(&stamp))
            || !recorded.same_metadata(observed)
        {
            return Ok(false);
        }
        match self.relocation_digest()? {
            Some(digest) => Ok((remounted || recorded.same_file(observed))
                && flat_move_digest(path, observed)? == digest),
            None => Ok(!remounted && recorded.same_file(observed)),
        }
    }

    fn relocation_markers(&self, from: &Path, to: &Path) -> std::io::Result<[PathBuf; 2]> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if let Some(batch) = &self.move_batch
            && pending
                .proof
                .as_ref()
                .is_some_and(|proof| proof.digest.is_none())
        {
            if pending.reverse {
                let [original, target] = flat_move_markers(to, from, &batch.token);
                return Ok([target, original]);
            }
            return Ok(flat_move_markers(from, to, &batch.token));
        }
        pending.markers(from, to)
    }

    pub(super) fn plan_publications(&mut self, moves: &[CompletionMove]) -> std::io::Result<()> {
        let mut claims = moves.iter().filter_map(|item| {
            let name = item.dst.file_name()?.to_str()?;
            let stamp = FlatFileStamp::read(&item.src).ok()??;
            (stamp.len == item.expected_len).then_some((item, name, stamp))
        });
        if let Some((item, name, stamp)) = claims.next() {
            let (save_dir, stage_dir) = item.flat_dirs()?;
            self.direct_storage =
                Some(FlatPublicationStorage::register(save_dir, stage_dir, true)?);
            self.publishing.insert(name.to_owned(), stamp);
            self.publishing
                .extend(claims.map(|(_, name, stamp)| (name.to_owned(), stamp)));
        }
        Ok(())
    }

    fn verify_direct_storage(&self, save_dir: &Path, stage_dir: &Path) -> std::io::Result<bool> {
        self.direct_storage
            .as_ref()
            .ok_or_else(flat_publication_waiting)?
            .verify(save_dir, stage_dir, true)
    }

    /// Observe ownership without touching disk data (also used by Move storage's
    /// live preview). Save the reconciled journal before cleaning private files.
    pub(crate) fn reconcile(&mut self, save_dir: &Path, stage_dir: &Path) -> std::io::Result<bool> {
        if self.deletion_pending() {
            return Err(flat_publication_waiting());
        }
        // A disconnected mount (with or without a placeholder directory)
        // cannot tell us whether the original staged name was consumed.
        let legacy_direct = !self.publishing.is_empty() && self.direct_storage.is_none();
        let direct_remounted =
            self.direct_storage.is_some() && self.verify_direct_storage(save_dir, stage_dir)?;
        for pending in self.private_publications.values() {
            pending.verify_storage(save_dir, stage_dir)?;
        }
        let mut published = false;
        for (name, stamp) in self.publishing.drain() {
            if !is_flat_name(&name) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            if let Some(dst) = FlatFileStamp::read(&save_dir.join(&name))?
                && (stamp.same_file(&dst) || (direct_remounted && stamp.same_after_remount(&dst)))
            {
                self.published_files.insert(name, dst);
                published = true;
            } else if legacy_direct {
                // Old records have no mount witness; only a positive file
                // identity at the original staged name can resolve this one.
                let staged = self
                    .names
                    .iter()
                    .filter(|(_, target)| *target == &name)
                    .find_map(|(path, _)| path.to_str().filter(|part| is_flat_name(part)));
                if let Some(staged) = staged
                    && FlatFileStamp::read(&stage_dir.join(staged))?
                        .is_some_and(|current| stamp.same_file(&current))
                {
                    continue;
                }
                return Err(flat_publication_waiting());
            }
        }
        for (name, pending) in &mut self.private_publications {
            if let Some(stamp) = pending.ready.take()
                && is_flat_name(name)
            {
                let path = save_dir.join(name);
                let Some(dst) = FlatFileStamp::read(&path)? else {
                    continue;
                };
                // Windows filesystems such as FAT can change the file ID when
                // a directory entry moves. The consumed, journaled private
                // source distinguishes publication from an occupied destination.
                #[cfg(windows)]
                let local_ntfs = stamp.identity.0 == dst.identity.0
                    && crate::bt_durability::require_local_ntfs(save_dir).is_ok();
                #[cfg(not(windows))]
                let local_ntfs = false;
                let proven = if stamp.same_file(&dst) {
                    true
                } else if !pending.deletion_bindings_consumed(save_dir, stage_dir)? {
                    false
                } else if local_ntfs {
                    #[cfg(windows)]
                    {
                        stamp.matches_ntfs_publication(&path, &dst, pending.digest.as_deref())?
                    }
                    #[cfg(not(windows))]
                    false
                } else if stamp.same_metadata(&dst) {
                    match &pending.digest {
                        Some(digest) => flat_move_digest(&path, &dst)? == *digest,
                        None => stamp.same_volume_and_metadata(&dst),
                    }
                } else {
                    false
                };
                if proven {
                    self.published_files.insert(name.clone(), dst);
                    published = true;
                }
            }
        }
        Ok(published)
    }

    #[cfg(windows)]
    pub(super) fn replay_windows_publications(
        &mut self,
        save_dir: &Path,
        stage_dir: &Path,
    ) -> std::io::Result<()> {
        self.replay_windows_publications_with_rename(
            save_dir,
            stage_dir,
            crate::bt_durability::rename_open_file,
        )
    }

    #[cfg(windows)]
    pub(super) fn replay_windows_publications_with_rename(
        &mut self,
        save_dir: &Path,
        stage_dir: &Path,
        rename: impl Fn(&std::fs::File, &Path, bool) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let mut confirmed = Vec::new();
        for (name, pending) in &self.private_publications {
            pending.verify_storage(save_dir, stage_dir)?;
            if let Some(source) = &pending.source
                && (pending.staged.is_some()
                    || crate::bt_durability::require_local_ntfs(stage_dir).is_ok())
            {
                if !is_flat_name(source) || !is_flat_name(name) {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                let original = stage_dir.join(source);
                let public = save_dir.join(name);
                let private = pending.path(save_dir, stage_dir);
                if let Some(ready) = &pending.ready {
                    if flat_path_missing(&original)?
                        && let Some(stamp) = reassert_windows_flat_binding_with_parked_rename(
                            &public,
                            &private,
                            |path, observed| {
                                ready.matches_ntfs_publication(
                                    path,
                                    observed,
                                    pending.digest.as_deref(),
                                )
                            },
                            |file, dst| match rename(file, dst, false) {
                                // Only the first rename of a proven parked file may
                                // decline publication. Restore it below so the next
                                // completion attempt can fall back to copying.
                                Err(error)
                                    if error.kind() == std::io::ErrorKind::CrossesDevices =>
                                {
                                    Ok(false)
                                }
                                result => result.map(|()| true),
                            },
                        )?
                    {
                        pending.verify_storage(save_dir, stage_dir)?;
                        confirmed.push((name.clone(), Some(stamp)));
                        continue;
                    }
                    if let Some(dst) = FlatFileStamp::read(&public)?
                        && ready.matches_ntfs_publication(
                            &public,
                            &dst,
                            pending.digest.as_deref(),
                        )?
                    {
                        // The final name looks owned, but another staged
                        // binding prevented safe replay.
                        return Err(flat_publication_waiting());
                    }
                }
                cleanup_private_publication(pending, save_dir, stage_dir)?;
                confirmed.push((name.clone(), None));
                continue;
            }
            let Some(ready) = &pending.ready else {
                continue;
            };
            if !is_flat_name(name) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let public = save_dir.join(name);
            let private = pending.path(save_dir, stage_dir);
            if pending.source.is_none() && !flat_path_missing(&private.with_extension("copying"))? {
                continue;
            }
            if let Some(stamp) =
                reassert_windows_flat_binding(&public, &private, |path, observed| {
                    ready.matches_ntfs_publication(path, observed, pending.digest.as_deref())
                })?
            {
                pending.verify_storage(save_dir, stage_dir)?;
                confirmed.push((name.clone(), Some(stamp)));
            }
        }
        for (name, stamp) in confirmed {
            // The final binding or the original staged binding is durable.
            self.private_publications.remove(&name);
            if let Some(stamp) = stamp {
                self.published_files.insert(name, stamp);
            }
        }
        Ok(())
    }

    pub(crate) async fn recover(
        mut self,
        db: &Db,
        task_id: &str,
        save_dir: PathBuf,
        stage_dir: PathBuf,
    ) -> Result<Self, DownloadError> {
        if self.deletion_pending() {
            return Err(flat_publication_waiting().into());
        }
        if self.publishing.is_empty() && self.private_publications.is_empty() {
            return Ok(self);
        }
        let (this, save_dir, stage_dir) = tokio::task::spawn_blocking(move || {
            let had_direct = !self.publishing.is_empty();
            let legacy_dirs = (had_direct && self.direct_storage.is_none())
                .then(|| FlatMoveDirs::read(&stage_dir, &save_dir))
                .transpose()?;
            #[cfg(windows)]
            self.replay_windows_publications(&save_dir, &stage_dir)?;
            // 登记发布前目标名是空的：现在的空文件是发布中途被杀留下的占位。
            for (name, stamp) in &self.publishing {
                if stamp.len > 0 && is_flat_name(name) {
                    discard_empty_placeholder(&save_dir.join(name))?;
                }
            }
            if self.reconcile(&save_dir, &stage_dir)? {
                // The final name must be durable before disarming cleanup
                // evidence or removing an extra link to the private file.
                sync_completion_dir(&save_dir)?;
                if had_direct {
                    sync_completion_dir(&stage_dir)?;
                }
            }
            if let Some(dirs) = legacy_dirs
                && FlatMoveDirs::read(&stage_dir, &save_dir)? != dirs
            {
                return Err(flat_publication_waiting());
            }
            if had_direct && self.direct_storage.is_some() {
                self.verify_direct_storage(&save_dir, &stage_dir)?;
                self.direct_storage = None;
            }
            for pending in self.private_publications.values() {
                pending.verify_storage(&save_dir, &stage_dir)?;
            }
            Ok::<_, std::io::Error>((self, save_dir, stage_dir))
        })
        .await
        .map_err(|error| DownloadError::Other(error.to_string()))??;
        // Disarm the intents durably before removing a private source, so
        // another interruption cannot make cleanup look like publication.
        this.save_durable(db, task_id).await?;
        if this.private_publications.is_empty() {
            return Ok(this);
        }
        let this = tokio::task::spawn_blocking(move || {
            let mut this = this;
            for pending in this.private_publications.values() {
                cleanup_private_publication(pending, &save_dir, &stage_dir)?;
            }
            this.private_publications.clear();
            Ok::<_, std::io::Error>(this)
        })
        .await
        .map_err(|error| DownloadError::Other(error.to_string()))??;
        this.save_durable(db, task_id).await?;
        Ok(this)
    }

    pub(crate) fn tracked_deletion_names(&self) -> impl Iterator<Item = &str> {
        self.names
            .values()
            .chain(self.published_files.keys())
            .chain(self.publishing.keys())
            .chain(self.private_publications.keys())
            .map(String::as_str)
    }

    pub(crate) fn tracks_deletion_name(&self, name: &str) -> bool {
        self.published_files.contains_key(name)
            || self.publishing.contains_key(name)
            || self.private_publications.contains_key(name)
            || self.names.values().any(|own_name| own_name == name)
    }

    pub(crate) fn deletion_pending(&self) -> bool {
        self.stage_purge.is_some()
            || self.output_retirement.is_some()
            || self
                .private_publications
                .values()
                .any(|pending| pending.deletion_disarmed)
    }

    /// Delete never restores or publishes a private staged file. Keep the
    /// journal until the caller deletes the task row after successful cleanup.
    pub(crate) async fn cleanup_for_deletion(
        self,
        db: &Db,
        task_id: &str,
        save_dir: &str,
        disposition: FlatDeletionDisposition,
    ) -> Result<(), DownloadError> {
        // 仅删记录而保存目录已不在（被删或磁盘不再接回）：没有可清理的，不能挡住删除。
        // 改目录还没收尾时例外：日志记着旧目录里的文件，要等新目录接回。
        if matches!(disposition, FlatDeletionDisposition::KeepOutputs)
            && self.relocation.is_none()
            && self.move_batch.is_none()
            && tokio::fs::metadata(save_dir)
                .await
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            && db
                .get_config(&format!("{}{task_id}", crate::db::EDIT_JOURNAL_PREFIX))
                .await?
                .is_none()
        {
            return Ok(());
        }
        let runtime = tokio::runtime::Handle::current();
        let db = db.clone();
        let stage_dir = bt_stage_dir(save_dir, task_id);
        let save_dir = PathBuf::from(save_dir);
        let journal_key = Self::config_key(task_id);
        tokio::task::spawn_blocking(move || {
            #[cfg(windows)]
            let mut registered_output = None;
            self.delete_flat_files(&save_dir, &stage_dir, disposition, |paths| {
                let json = paths.encode().map_err(std::io::Error::other)?;
                #[cfg(windows)]
                if let Some(retired) = paths
                    .output_retirement
                    .as_ref()
                    .filter(|retired| retired.settled && registered_output != Some(retired.token))
                {
                    let cleanup = FlatOutputCleanup {
                        save_dir: Cow::Borrowed(save_dir.as_path()),
                        proof: FlatOutputCleanupProof {
                            token: retired.token,
                            parent: retired.parent.clone(),
                            entry: retired.entry.clone(),
                            commit_nonce: *uuid::Uuid::new_v4().as_bytes(),
                        },
                    };
                    let key = cleanup.proof.key();
                    let proof = serde_json::to_string(&cleanup).map_err(std::io::Error::other)?;
                    runtime
                        .block_on(
                            db.commit_config_cleanup_handoff([
                                (&journal_key, &json),
                                (&key, &proof),
                            ]),
                        )
                        .map_err(std::io::Error::other)?;
                    registered_output = Some(retired.token);
                    return Ok(());
                }
                runtime
                    .block_on(db.set_config_durable(&journal_key, &json))
                    .map_err(std::io::Error::other)
            })
        })
        .await
        .map_err(|error| DownloadError::Other(error.to_string()))??;
        Ok(())
    }

    pub(super) fn delete_flat_files(
        mut self,
        save_dir: &Path,
        stage_dir: &Path,
        disposition: FlatDeletionDisposition,
        mut save: impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if self.relocation.is_some() || self.move_batch.is_some() {
            return Err(flat_move_waiting());
        }
        let finishing = self.stage_purge.is_some();
        let mut has_stage_witness = self.direct_storage.is_some();
        let mut anchor = None;
        #[cfg(windows)]
        let mut stage_anchors = self
            .direct_storage
            .as_ref()
            .and_then(|storage| storage.anchors.clone());
        let direct_remounted = if let Some(storage) = &self.direct_storage {
            anchor = storage.deletion_anchor(stage_dir);
            storage.verify_for_deletion(save_dir, stage_dir, true, finishing)?
        } else {
            false
        };
        for pending in self.private_publications.values() {
            let storage = pending
                .storage
                .as_ref()
                .ok_or_else(flat_publication_waiting)?;
            let with_stage = pending.source.is_some() || storage.stage.is_some();
            has_stage_witness |= with_stage;
            storage.verify_for_deletion(save_dir, stage_dir, with_stage, finishing)?;
            if anchor.is_none() {
                anchor = storage.deletion_anchor(stage_dir);
                #[cfg(windows)]
                if anchor.is_some() {
                    stage_anchors = storage.anchors.clone();
                }
            }
            if !finishing || pending.source.is_none() {
                pending.verify_delete_bindings(save_dir, stage_dir)?;
            }
        }
        let stage_cleanup = if self
            .stage_purge
            .as_ref()
            .is_some_and(|purge| purge.retirement.is_some())
        {
            FlatStageCleanup::Retiring
        } else if has_stage_witness {
            FlatStagePurge::inspect(
                self.stage_purge.as_ref(),
                save_dir,
                stage_dir,
                anchor.as_ref(),
            )?
        } else if finishing {
            return Err(std::io::ErrorKind::InvalidData.into());
        } else if flat_path_missing(stage_dir)? {
            FlatStageCleanup::Absent
        } else {
            FlatStageCleanup::Unanchored
        };
        #[cfg(windows)]
        let local_ntfs = match crate::bt_durability::require_local_ntfs(save_dir) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => false,
            Err(error) => return Err(error),
        };
        #[cfg(windows)]
        let fallback = match local_ntfs {
            true if !finishing || !matches!(stage_cleanup, FlatStageCleanup::Absent) => None,
            false if matches!(stage_cleanup, FlatStageCleanup::Retiring) => {
                return Err(std::io::ErrorKind::Unsupported.into());
            }
            // Non-NTFS storage (or a legacy already-unlinked NTFS stage)
            // needs a working volume barrier. Prove it before deleting.
            _ => {
                let directory = FlatMoveDir::read(save_dir)?;
                let volume = match crate::bt_durability::WindowsVolumeBarrier::open(save_dir) {
                    Ok(volume) => Some(volume),
                    // 非 NTFS 卷的屏障需要管理员权限，网络盘则没有：普通用户也要能删，
                    // 与 [`sync_completion_dir`] 同口径。
                    Err(error) if !local_ntfs => {
                        log_warn!("[BT] cannot flush '{}': {error}", save_dir.display());
                        None
                    }
                    Err(error) => return Err(error),
                };
                if FlatMoveDir::read(save_dir)? != directory {
                    return Err(flat_publication_waiting());
                }
                if let Some(volume) = &volume {
                    volume.sync()?;
                }
                Some((directory, volume))
            }
        };
        #[cfg(not(any(unix, windows)))]
        crate::bt_durability::sync_dir(save_dir)?;
        let names = match disposition {
            FlatDeletionDisposition::Files(names) => Some(names),
            FlatDeletionDisposition::KeepOutputs => None,
        };
        #[cfg(windows)]
        let mut names = names;
        #[cfg(windows)]
        let output_parent = if local_ntfs
            && (self.output_retirement.is_some() || names.as_ref().is_some_and(|n| !n.is_empty()))
        {
            Some(FlatOutputParent::pin(save_dir)?)
        } else {
            None
        };
        #[cfg(windows)]
        if let Some(pending) = self.output_retirement.as_ref() {
            let parent = output_parent
                .as_ref()
                .ok_or(std::io::ErrorKind::Unsupported)?;
            let permitted = names
                .as_mut()
                .is_some_and(|names| names.remove(&pending.name));
            if !pending.settled && !permitted {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "finish the interrupted output deletion before keeping its files",
                ));
            }
            self.finish_output_retirement(parent, None, &mut save)?;
        }
        #[cfg(not(windows))]
        if self.output_retirement.is_some() {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        if let Some(names) = names {
            // Prove public ownership before deleting any scratch name.
            for name in names {
                if !is_flat_name(&name) {
                    continue;
                }
                if let Some((path, stamp)) =
                    self.deletion_output(save_dir, stage_dir, &name, direct_remounted)?
                {
                    #[cfg(windows)]
                    if let Some(parent) = &output_parent {
                        self.retire_output(parent, name, &stamp, &mut save)?;
                        continue;
                    }
                    remove_flat_deletion_output(&path, &stamp)?;
                }
            }
        }
        // Removing staging ourselves cannot provide evidence that an
        // interrupted publication consumed one of its own private names.
        if self.disarm_deletion_proofs(save_dir, stage_dir)? {
            save(&self)?;
        }
        for pending in self.private_publications.values() {
            if pending.source.is_none() {
                cleanup_private_publication(pending, save_dir, stage_dir)?;
            }
        }
        #[cfg(windows)]
        let sync_parent = match fallback {
            Some((directory, volume)) => {
                let verify_parent = move || {
                    if FlatMoveDir::read(save_dir)? != directory {
                        return Err(flat_publication_waiting());
                    }
                    Ok(())
                };
                verify_parent()?;
                move || {
                    verify_parent()?;
                    volume.as_ref().map_or(Ok(()), |volume| volume.sync())
                }
            }
            None => {
                let anchors = match &stage_cleanup {
                    FlatStageCleanup::Witnessed { purge, .. } if !purge.link => stage_anchors,
                    _ => None,
                };
                return self.finish_stage_ntfs(
                    stage_cleanup,
                    save_dir,
                    stage_dir,
                    anchor.as_ref(),
                    anchors,
                    &mut save,
                );
            }
        };
        #[cfg(not(windows))]
        let sync_parent = || crate::bt_durability::sync_dir(save_dir);
        self.finish_stage_unlink(
            stage_cleanup,
            save_dir,
            stage_dir,
            anchor.as_ref(),
            save,
            sync_parent,
        )
    }

    #[cfg(windows)]
    fn retire_output(
        &mut self,
        parent: &FlatOutputParent,
        name: String,
        stamp: &FlatFileStamp,
        save: &mut impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::open_rename_file;

        let file = match open_rename_file(&parent.path.join(&name)) {
            Ok(file) => file,
            // A foreign reparse point/nonfile or absence is not ours.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let entry = FlatFileStamp::from_file(&file)?;
        if !stamp.same_owner(&entry) {
            return Ok(());
        }
        self.output_retirement = Some(FlatOutputRetirement {
            name,
            token: *uuid::Uuid::new_v4().as_bytes(),
            parent: parent.binding.clone(),
            entry,
            settled: false,
        });
        save(self)?;
        self.finish_output_retirement(parent, Some(file), save)
    }

    #[cfg(windows)]
    fn finish_output_retirement(
        &mut self,
        parent: &FlatOutputParent,
        opened: Option<std::fs::File>,
        save: &mut impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::{delete_open_file, open_rename_file, rename_open_file};

        let pending = self
            .output_retirement
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if pending.parent != parent.binding || !is_flat_name(&pending.name) {
            return Err(flat_publication_waiting());
        }
        let tombstone = pending.tombstone(&parent.path);
        if pending.settled {
            // Also register a cleanup proof when replaying an older settled
            // journal written before independent receipts were available.
            save(self)?;
            return unlink_owned_output_tombstone(&tombstone, &pending.entry);
        }
        let public = parent.path.join(&pending.name);
        let file = if let Some(file) = opened {
            file
        } else {
            let parked = flat_path_missing(&public)?;
            let file = open_rename_file(if parked { &tombstone } else { &public })?;
            if !pending.entry.same_owner(&FlatFileStamp::from_file(&file)?) {
                return Err(flat_publication_waiting());
            }
            if parked {
                // Reassert the retirement using the exact journaled file.
                // Appearance of either name is not a durability receipt.
                rename_open_file(&file, &public, false)?;
            }
            file
        };
        rename_open_file(&file, &tombstone, false)?;
        if !flat_path_missing(&public)? {
            return Err(flat_publication_waiting());
        }
        let pending = self
            .output_retirement
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        pending.entry = FlatFileStamp::from_file(&file)?;
        pending.settled = true;
        // Commit the independent cleanup receipt with settlement before
        // attempting an unlink that can be lost even after this task is gone.
        save(self)?;
        delete_open_file(file)
    }

    pub(super) fn finish_stage_unlink(
        &mut self,
        cleanup: FlatStageCleanup,
        save_dir: &Path,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
        save: impl FnOnce(&Self) -> std::io::Result<()>,
        sync_parent: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let finishing = self.stage_purge.is_some();
        match cleanup {
            FlatStageCleanup::Unanchored => match std::fs::remove_dir_all(stage_dir) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
            FlatStageCleanup::Absent => Ok(()),
            FlatStageCleanup::Retiring => Err(std::io::ErrorKind::Unsupported.into()),
            FlatStageCleanup::Empty(directory) => {
                // An ID may be recycled after the anchor is gone. Never
                // recurse or delete any entries using the receipt alone.
                if std::fs::symlink_metadata(stage_dir)?
                    .file_type()
                    .is_symlink()
                    || FlatMoveDir::read(stage_dir)? != directory
                {
                    return Err(flat_publication_waiting());
                }
                std::fs::remove_dir(stage_dir)
            }
            FlatStageCleanup::Witnessed {
                purge,
                save_directory,
            } => {
                if FlatMoveDir::read(save_dir)? != save_directory {
                    return Err(flat_publication_waiting());
                }
                purge.prepare_contents(stage_dir, anchor, finishing)?;
                self.stage_purge = Some(purge);
                // Retry the journal barrier before dropping any witness.
                save(self)?;
                let purge = self
                    .stage_purge
                    .as_ref()
                    .ok_or(std::io::ErrorKind::InvalidData)?;
                if FlatMoveDir::read(save_dir)? != save_directory {
                    return Err(flat_publication_waiting());
                }
                purge.verify(stage_dir, anchor)?;
                if purge.link {
                    #[cfg(windows)]
                    {
                        std::fs::remove_dir(stage_dir)
                    }
                    #[cfg(not(windows))]
                    {
                        std::fs::remove_file(stage_dir)
                    }
                } else {
                    let (path, _) = anchor.ok_or(std::io::ErrorKind::InvalidData)?;
                    std::fs::remove_file(path)?;
                    std::fs::remove_dir(stage_dir)
                }
            }
        }?;
        // Absence on replay may be the result of an earlier unlink whose
        // directory barrier failed. Keep the task journal until this succeeds.
        sync_parent()
    }

    #[cfg(windows)]
    fn finish_stage_ntfs(
        &mut self,
        cleanup: FlatStageCleanup,
        save_dir: &Path,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
        anchors: Option<FlatPublicationAnchors>,
        save: &mut impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::{open_rename_stage, pin_stage_parent};

        if matches!(cleanup, FlatStageCleanup::Absent) {
            // No earlier unlink is pending: this task never armed retirement.
            return Ok(());
        }
        let pinned_path = save_dir.canonicalize()?;
        let pin = pin_stage_parent(&pinned_path)?;
        let parent = FlatStageRetirement::entry(&pin)?;
        let verify_parent = || {
            if parent.identity.1 == 0 || FlatMoveDir::read(save_dir)? != parent {
                return Err(flat_publication_waiting());
            }
            Ok(())
        };
        verify_parent()?;
        let stage_name = stage_dir
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let stage = pinned_path.join(stage_name);
        let open_stage = || {
            let (file, link) = open_rename_stage(&stage)?;
            let entry = FlatStageRetirement::entry(&file)?;
            if entry.identity.1 == 0 || entry.identity.0 != parent.identity.0 {
                return Err(flat_publication_waiting());
            }
            Ok((file, link, entry))
        };

        let (file, entry, mut purge, anchors) = match cleanup {
            FlatStageCleanup::Absent => return Ok(()),
            FlatStageCleanup::Retiring => {
                self.commit_stage_retirement(&pinned_path, &stage, &parent, None, save)?;
                return verify_parent();
            }
            FlatStageCleanup::Unanchored => {
                let (file, link, entry) = open_stage()?;
                if !link {
                    Self::purge_stage_contents(&stage, None)?;
                }
                let purge = FlatStagePurge::new(entry.clone(), &parent, link);
                (file, entry, purge, None)
            }
            FlatStageCleanup::Empty(directory) => {
                let (file, link, entry) = open_stage()?;
                if link || entry != directory {
                    return Err(flat_publication_waiting());
                }
                if std::fs::read_dir(&stage)?.next().transpose()?.is_some() {
                    return Err(std::io::ErrorKind::DirectoryNotEmpty.into());
                }
                let purge = FlatStagePurge::new(directory, &parent, false);
                (file, entry, purge, None)
            }
            FlatStageCleanup::Witnessed {
                purge,
                save_directory,
            } => {
                let (file, link, entry) = open_stage()?;
                if save_directory != parent
                    || purge.link != link
                    || (!link && purge.directory != entry)
                {
                    return Err(flat_publication_waiting());
                }
                let anchor = anchor
                    .map(|(path, token)| {
                        let name = path.file_name().ok_or(std::io::ErrorKind::InvalidData)?;
                        Ok::<_, std::io::Error>((stage.join(name), *token))
                    })
                    .transpose()?;
                purge.prepare_contents(&stage, anchor.as_ref(), self.stage_purge.is_some())?;
                (file, entry, purge, if link { None } else { anchors })
            }
        };
        purge.retirement = Some(FlatStageRetirement {
            parent: parent.clone(),
            entry,
            anchor: anchors,
            settled: false,
        });
        verify_parent()?;
        self.stage_purge = Some(purge);
        // Arm the no-follow binding before the original name can disappear.
        save(self)?;
        self.commit_stage_retirement(&pinned_path, &stage, &parent, Some(file), save)?;
        verify_parent()
    }

    #[cfg(windows)]
    fn commit_stage_retirement(
        &mut self,
        parent_path: &Path,
        stage: &Path,
        parent: &FlatMoveDir,
        original: Option<std::fs::File>,
        save: &mut impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::{open_rename_stage, rename_open_file};

        let purge = self
            .stage_purge
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let tombstone = purge.tombstone(parent_path);
        let retirement = purge
            .retirement
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if *parent != retirement.parent {
            return Err(flat_publication_waiting());
        }
        let tomb_handle = if retirement.settled {
            None
        } else {
            let file = if let Some(file) = original {
                file
            } else {
                let parked = flat_path_missing(stage)?;
                let (file, link) = open_rename_stage(if parked { &tombstone } else { stage })?;
                if link != purge.link || FlatStageRetirement::entry(&file)? != retirement.entry {
                    return Err(flat_publication_waiting());
                }
                if parked {
                    // Do not infer that a previous call finished its barrier.
                    // Reassert the rename using the exact recorded tombstone.
                    rename_open_file(&file, stage, false)?;
                }
                file
            };
            rename_open_file(&file, &tombstone, false)?;
            if !flat_path_missing(stage)? {
                return Err(flat_publication_waiting());
            }
            retirement.settled = true;
            // From here replay no longer needs either the original or the
            // tombstone to be present, even if physical cleanup is interrupted.
            save(self)?;
            Some(file)
        };
        if !flat_path_missing(stage)? {
            return Err(flat_publication_waiting());
        }
        let purge = self
            .stage_purge
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if let Err(error) = purge.clean_stage_tombstone(&tombstone, tomb_handle) {
            // The original name is durably retired. Cleanup of the private
            // entry may fail, but must never recurse on a replay target.
            log_warn!(
                "[bt] unable to clean retired staging name {:?}: {}",
                tombstone,
                error
            );
        }
        Ok(())
    }

    fn is_stage_anchor(entry: &std::fs::DirEntry, anchor: &Path) -> bool {
        let name = entry.file_name();
        anchor.file_name().is_some_and(|anchor_name| {
            if cfg!(windows) {
                name.as_encoded_bytes()
                    .eq_ignore_ascii_case(anchor_name.as_encoded_bytes())
            } else {
                name.as_os_str() == anchor_name
            }
        })
    }

    fn purge_stage_contents(stage_dir: &Path, anchor: Option<&Path>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(stage_dir)? {
            let entry = entry?;
            if anchor.is_some_and(|path| Self::is_stage_anchor(&entry, path)) {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type()?;
            let is_dir = file_type.is_dir();
            #[cfg(windows)]
            let is_dir = {
                use std::os::windows::fs::FileTypeExt as _;
                is_dir || file_type.is_symlink_dir()
            };
            if is_dir {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
            }
        }
        if let Some(anchor) = anchor {
            Self::verify_stage_anchor_only(stage_dir, anchor)?;
        }
        #[cfg(unix)]
        sync_flat_move_dir(stage_dir)?;
        Ok(())
    }

    fn verify_stage_anchor_only(stage_dir: &Path, anchor: &Path) -> std::io::Result<()> {
        let mut remaining = std::fs::read_dir(stage_dir)?;
        if !remaining
            .next()
            .transpose()?
            .as_ref()
            .is_some_and(|entry| Self::is_stage_anchor(entry, anchor))
            || remaining.next().transpose()?.is_some()
        {
            return Err(std::io::ErrorKind::DirectoryNotEmpty.into());
        }
        Ok(())
    }

    fn disarm_deletion_proofs(
        &mut self,
        save_dir: &Path,
        stage_dir: &Path,
    ) -> std::io::Result<bool> {
        let mut changed = false;
        for pending in self.private_publications.values_mut() {
            if pending.ready.is_some()
                && !pending.deletion_disarmed
                && !pending.deletion_bindings_consumed(save_dir, stage_dir)?
            {
                pending.deletion_disarmed = true;
                changed = true;
            }
        }
        Ok(changed)
    }

    fn deletion_output(
        &self,
        save_dir: &Path,
        stage_dir: &Path,
        name: &str,
        direct_remounted: bool,
    ) -> std::io::Result<Option<(PathBuf, FlatFileStamp)>> {
        let path = save_dir.join(name);
        let observed = FlatFileStamp::read(&path)?;
        let ready = self
            .private_publications
            .get(name)
            .and_then(|pending| Some((pending, pending.ready.as_ref()?)));
        if let Some(stamp) = &observed {
            if self
                .published_files
                .get(name)
                .is_some_and(|owned| owned.still_owns(stamp))
                || self.publishing.get(name).is_some_and(|staged| {
                    staged.same_file(stamp)
                        || (direct_remounted && staged.same_after_remount(stamp))
                })
            {
                return Ok(observed.map(|stamp| (path, stamp)));
            }
            if let Some((pending, ready)) = ready
                && pending.matches_delete_binding(&path, stamp, ready)?
            {
                return Ok(observed.map(|stamp| (path, stamp)));
            }
        }
        let Some((pending, ready)) = ready else {
            return Ok(None);
        };
        if pending.deletion_disarmed
            || (observed.is_none() && flat_path_missing(&path)?)
            || !pending.deletion_bindings_consumed(save_dir, stage_dir)?
        {
            return Ok(None);
        }
        if let Some(observed) = observed {
            let rename_changes_id = flat_deletion_rename_can_change_file_id(save_dir)?;
            // A different nonzero ID on the same stable-ID volume is a
            // replacement, not an ambiguous interrupted publication.
            if !rename_changes_id
                && ready.identity.0 == observed.identity.0
                && ready.identity.1 != 0
                && observed.identity.1 != 0
                && ready.identity.1 != observed.identity.1
            {
                return Ok(None);
            }
            // Only FAT/exFAT may substitute consumed names, matching metadata
            // and content for an ID, on already verified storage.
            if rename_changes_id
                && ready.same_volume_and_metadata(&observed)
                && let Some(digest) = &pending.digest
                && flat_move_digest(&path, &observed)? == *digest
            {
                return Ok(Some((path, observed)));
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("could not verify ownership of interrupted flat publication '{name}'"),
        ))
    }

    pub(super) fn record_published(&mut self, item: &CompletionMove) -> std::io::Result<()> {
        let name = item.flat_name()?;
        let observed = FlatFileStamp::read(&item.dst)?;
        let recorded = self.publishing.get(name.as_ref());
        let private = self.private_publications.get(name.as_ref());
        let ready = private.and_then(|pending| pending.ready.as_ref());
        let proven = match observed {
            Some(dst)
                if recorded.is_some_and(|stamp| stamp.same_file(&dst))
                    || ready.is_some_and(|stamp| stamp.same_file(&dst)) =>
            {
                Some(dst)
            }
            #[cfg(windows)]
            Some(dst)
                if ready.is_some_and(|stamp| stamp.same_volume_and_metadata(&dst))
                    && crate::bt_durability::rename_can_change_file_id(flat_path_parent(
                        &item.dst,
                    )?)? =>
            {
                Some(dst)
            }
            _ => None,
        };
        let Some(stamp) = proven else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "published file changed before its identity could be recorded",
            ));
        };
        if let Some(private) = private {
            let (save_dir, stage_dir) = item.flat_dirs()?;
            // Windows publishes both staged files and scratch copies with
            // write-through renames and leaves the duplicate staging to cleanup.
            if !cfg!(windows) {
                sync_flat_move_dir(save_dir)?;
                sync_flat_move_dir(stage_dir)?;
            }
            private.verify_storage(save_dir, stage_dir)?;
        } else {
            let (save_dir, stage_dir) = item.flat_dirs()?;
            sync_flat_move_dir(save_dir)?;
            sync_flat_move_dir(stage_dir)?;
            self.verify_direct_storage(save_dir, stage_dir)?;
        }
        self.publishing.remove(name.as_ref());
        if self.publishing.is_empty() {
            self.direct_storage = None;
        }
        self.private_publications.remove(name.as_ref());
        self.rejected.remove(name.as_ref());
        self.published_files.insert(name.into_owned(), stamp);
        Ok(())
    }

    pub(super) fn owned_file(
        &self,
        name: &str,
        path: &Path,
    ) -> std::io::Result<Option<FlatFileStamp>> {
        let Some(published) = self.published_files.get(name) else {
            return Ok(None);
        };
        Ok(FlatFileStamp::read(path)?.filter(|current| published.still_owns(current)))
    }

    pub(crate) fn owns_move_source(&self, name: &str, path: &Path) -> bool {
        self.owned_file(name, path)
            .is_ok_and(|stamp| stamp.is_some())
    }

    pub(crate) fn replace_edit_owner(
        &mut self,
        name: &str,
        source: &FlatFileStamp,
        target: FlatFileStamp,
    ) -> std::io::Result<()> {
        if self.relocation_pending() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let owner = self
            .published_files
            .get_mut(name)
            .filter(|owner| owner.still_owns(source))
            .ok_or(std::io::ErrorKind::InvalidData)?;
        *owner = target;
        Ok(())
    }

    pub(crate) fn relocation_pending(&self) -> bool {
        self.relocation.is_some()
    }

    pub(crate) fn recover_relocation(
        &mut self,
        from: &Path,
        to: &Path,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        self.recover_relocation_with_sync(from, to, save, sync_flat_move_dir)
    }

    pub(super) fn recover_relocation_with_sync(
        &mut self,
        from: &Path,
        to: &Path,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
        sync_dir: impl Fn(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        let Some(pending) = &self.relocation else {
            return Ok(false);
        };
        if !is_flat_name(&pending.name) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let (from, to) = if pending.reverse {
            (to, from)
        } else {
            (from, to)
        };
        let directories = FlatMoveDirs::read(from, to)?;
        let (source_remounted, destination_remounted) =
            self.check_relocation_dirs(from, to, &directories, save)?;
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if let Some(FlatMoveProof {
            phase: FlatMovePhase::Settled { published },
            ..
        }) = &pending.proof
        {
            let published = *published;
            let (dir, remounted) = if published {
                (to, destination_remounted)
            } else {
                (from, source_remounted)
            };
            let path = dir.join(&pending.name);
            let recorded = self
                .published_files
                .get(&pending.name)
                .ok_or(std::io::ErrorKind::InvalidData)?;
            let observed = FlatFileStamp::read(&path)?.ok_or(std::io::ErrorKind::NotFound)?;
            if remounted {
                let markers = self.relocation_markers(from, to)?;
                if !has_flat_move_marker(&markers[usize::from(published)])?
                    || !self.relocation_matches_file(&path, recorded, &observed, true, false)?
                {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                self.published_files.insert(pending.name.clone(), observed);
                self.relocation
                    .as_mut()
                    .ok_or(std::io::ErrorKind::InvalidData)?
                    .directories = Some(directories);
                save(self)?;
            } else if !recorded.same_owner(&observed) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            self.finish_relocation(from, to, published, save)?;
            return Ok(published);
        }
        let src = from.join(&pending.name);
        let dst = to.join(&pending.name);
        let private = pending.private.as_ref().map(|state| state.path(to, from));
        // 搬移开始前这两个名字都是空的，占位只会是改名中途被杀留下的。内容还在另一个名字下
        // 才删，否则恢复认不出占位，每次都失败。
        let holds_content = |path: &Path| {
            pending.source.len > 0
                && std::fs::symlink_metadata(path)
                    .is_ok_and(|meta| meta.is_file() && meta.len() == pending.source.len)
        };
        if pending.rename_to_private
            && let Some(private) = private.as_deref()
            && holds_content(&src)
        {
            discard_empty_placeholder(private)?;
        }
        if holds_content(&src) || private.as_deref().is_some_and(holds_content) {
            discard_empty_placeholder(&dst)?;
        }
        let just_published = if pending.rename_to_private {
            self.advance_rename(
                &src,
                &dst,
                private.as_deref().ok_or(std::io::ErrorKind::InvalidData)?,
                source_remounted,
                destination_remounted,
                save,
            )?
        } else {
            #[cfg(windows)]
            let replayed = if let Some(private) = private.as_deref() {
                self.replay_windows_relocation_copy(&src, &dst, private, save)?
            } else {
                None
            };
            #[cfg(not(windows))]
            let replayed = None;
            replayed
        };
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let existing_private = match private.as_deref() {
            Some(path) if !flat_path_missing(path)? => Some(path),
            _ => None,
        };
        if pending.directories.is_none()
            && let Some(private) = &pending.private
            && match &private.ready {
                Some(stamp) => stamp.identity.0 != directories.destination.identity.0,
                None => existing_private.is_none(),
            }
        {
            // Older copy intents did not identify the destination directory.
            // Do not discard ambiguous evidence on an unverified mount.
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "cannot identify the destination of the interrupted flat copy",
            ));
        }
        let destination = match FlatFileStamp::read(&dst)? {
            Some(stamp) => {
                let proven = match &pending.private {
                    None => pending.source.same_file(&stamp),
                    Some(publication) => match (&publication.ready, existing_private) {
                        (Some(ready), Some(path)) => self.relocation_matches_link_pair(
                            &dst,
                            path,
                            just_published.as_ref().unwrap_or(ready),
                            &stamp,
                            destination_remounted,
                        )?,
                        (Some(ready), None) => {
                            just_published
                                .as_ref()
                                .is_some_and(|current| current.same_file(&stamp))
                                || self.relocation_matches_file(
                                    &dst,
                                    ready,
                                    &stamp,
                                    destination_remounted,
                                    true,
                                )?
                        }
                        (None, _) => false,
                    },
                };
                proven.then_some(stamp)
            }
            None => None,
        };
        if pending.rename_to_private && destination.is_none() {
            // The private name can hold the sole copy. Never disarm or
            // discard it like a scratch copy.
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let source = FlatFileStamp::read(&src)?;
        let source_unchanged = match &source {
            Some(stamp) => {
                // A rename only leaves both public names via link/unlink,
                // never via a distinct copy of the source.
                (!pending.rename_to_private
                    || destination.as_ref().is_some_and(|dst| dst.same_file(stamp)))
                    && self.relocation_matches_file(
                        &src,
                        &pending.source,
                        stamp,
                        source_remounted,
                        false,
                    )?
            }
            None => false,
        };
        if !source_unchanged
            && (destination.is_none()
                || source
                    .as_ref()
                    .is_some_and(|src| pending.source.same_owner(src)))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "flat move source changed before relocation could be confirmed",
            ));
        }
        // In particular, do not mistake two aliases of a directory entry
        // for two hard links, one of which can be removed.
        if FlatMoveDirs::read(from, to)? != directories {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        let published = destination.is_some();
        let write_through = cfg!(windows)
            && matches!(pending.write_through, Some(FlatWriteThrough::Parked))
            && just_published.is_some()
            && existing_private.is_none()
            && flat_path_missing(&src)?;
        let write_through_copy = cfg!(windows)
            && matches!(pending.write_through, Some(FlatWriteThrough::Copied))
            && pending.proof.is_some()
            && existing_private.is_none();
        if published && !write_through && !write_through_copy {
            // Publication must reach the destination volume before a copy
            // can be the only remaining file.
            sync_dir(to)?;
            #[cfg(windows)]
            // Preflight the source before any unlink: a destination volume's
            // flush permission says nothing about access to the source volume.
            if source_unchanged {
                sync_dir(from)?;
            }
        }
        #[cfg(windows)]
        let local_scratch = !published
            && private.is_some()
            && !pending.rename_to_private
            && crate::bt_durability::require_local_ntfs(to).is_ok();
        #[cfg(not(windows))]
        let local_scratch = false;
        #[cfg(windows)]
        if !published && existing_private.is_some() && !local_scratch {
            sync_dir(to)?;
        }
        if let Some(private) = existing_private {
            if let Some(ready) = pending
                .private
                .as_ref()
                .and_then(|entry| entry.ready.as_ref())
            {
                let stamp = FlatFileStamp::read(private)?.ok_or(std::io::ErrorKind::InvalidData)?;
                let owned = if let Some(published) = &destination {
                    published.same_file(&stamp)
                } else {
                    self.relocation_matches_file(
                        private,
                        ready,
                        &stamp,
                        destination_remounted,
                        false,
                    )?
                };
                if !owned {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
            }
            // An unconsumed copy must never become evidence of publication
            // through cleanup. Disarm it durably before deleting it.
            if destination.is_none() {
                self.relocation
                    .as_mut()
                    .and_then(|entry| entry.private.as_mut())
                    .ok_or(std::io::ErrorKind::InvalidData)?
                    .ready = None;
                save(self)?;
            }
            if !local_scratch {
                std::fs::remove_file(private)?;
            }
        }
        #[cfg(windows)]
        if local_scratch {
            // The original still owns the bytes. Reassert retirement of the
            // reserved scratch binding even if the previous unlink is visible.
            discard_windows_flat_scratch(
                private.as_deref().ok_or(std::io::ErrorKind::InvalidData)?,
            )?;
        }
        if !local_scratch && (existing_private.is_some() || !published) {
            // If the private name was already missing on replay, the
            // publication sync above also covers an earlier unlink.
            sync_dir(to)?;
        }
        #[cfg(windows)]
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        #[cfg(windows)]
        let retired_source = if published && write_through_copy {
            let tombstone = pending.source_tombstone(from)?;
            // If interrupted after retirement, restore the known tombstone
            // to the unoccupied old name and retire it again. This reasserts
            // the unlink itself, not just the existence of some sibling.
            reassert_windows_flat_binding(&tombstone, &src, |path, stamp| {
                pending
                    .source
                    .matches_ntfs_publication(path, stamp, self.relocation_digest()?)
            })?
        } else {
            None
        };
        #[cfg(not(windows))]
        let retired_source: Option<FlatFileStamp> = None;
        if published && !write_through && retired_source.is_none() {
            if source_unchanged {
                #[cfg(windows)]
                if write_through_copy {
                    sync_dir(from)?;
                }
                std::fs::remove_file(&src)?;
            }
            // Replay can see an unlink that has not reached stable storage.
            sync_dir(from)?;
        }
        if FlatMoveDirs::read(from, to)? != directories {
            return Err(flat_move_waiting());
        }
        let pending = self
            .relocation
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if let Some(retired) = retired_source {
            pending.source = retired;
        }
        if let Some(stamp) = destination.or_else(|| source.filter(|_| source_unchanged)) {
            self.published_files.insert(pending.name.clone(), stamp);
        }
        if let Some(proof) = &mut pending.proof {
            proof.phase = FlatMovePhase::Settled { published };
            save(self)?;
        }
        self.finish_relocation(from, to, published, save)?;
        Ok(published)
    }

    fn check_relocation_dirs(
        &mut self,
        from: &Path,
        to: &Path,
        directories: &FlatMoveDirs,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<(bool, bool)> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let changed = pending
            .directories
            .as_ref()
            .map_or((false, false), |recorded| {
                (
                    recorded.source != directories.source,
                    recorded.destination != directories.destination,
                )
            });

        match pending.proof.as_ref().map(|proof| &proof.phase) {
            None if changed.0 || changed.1 => Err(flat_move_waiting()),
            None | Some(FlatMovePhase::Settled { .. }) => Ok(changed),
            Some(phase) => {
                let markers = self.relocation_markers(from, to)?;
                if *phase == FlatMovePhase::Preparing && !changed.0 && !changed.1 {
                    for (dir, marker) in [from, to].into_iter().zip(&markers) {
                        create_flat_move_marker(dir, marker)?;
                    }
                }
                if !has_flat_move_marker(&markers[0])?
                    || !has_flat_move_marker(&markers[1])?
                    || FlatMoveDirs::read(from, to)? != *directories
                {
                    return Err(flat_move_waiting());
                }
                if *phase == FlatMovePhase::Preparing {
                    self.relocation
                        .as_mut()
                        .and_then(|pending| pending.proof.as_mut())
                        .ok_or(std::io::ErrorKind::InvalidData)?
                        .phase = FlatMovePhase::Armed;
                    save(self)?;
                }
                Ok(changed)
            }
        }
    }

    fn finish_relocation(
        &mut self,
        from: &Path,
        to: &Path,
        published: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        #[cfg(windows)]
        if published
            && let Some(pending) = &self.relocation
            && matches!(pending.write_through, Some(FlatWriteThrough::Copied))
        {
            let tombstone = pending.source_tombstone(from)?;
            if let Some(stamp) = FlatFileStamp::read(&tombstone)? {
                if !pending.source.same_owner(&stamp)
                    || pending.directories.as_ref() != Some(&FlatMoveDirs::read(from, to)?)
                {
                    return Err(flat_move_unverified(&pending.name));
                }
                // Settled confirms the public unlink. Physical cleanup can
                // retry without ever deleting an unowned tombstone.
                remove_flat_publication_scratch(&tombstone)?;
            }
        }
        let pending = self
            .relocation
            .take()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        // Settle the batch's expected side and disarm the per-file intent in
        // one journal write. The move-wide markers remain armed.
        let old_side = if published {
            self.move_batch
                .as_mut()
                .and_then(|batch| batch.files.get_mut(&pending.name))
                .map(|entry| std::mem::replace(&mut entry.at_destination, !pending.reverse))
        } else {
            None
        };
        if let Err(error) = save(self) {
            if let Some(old_side) = old_side
                && let Some(entry) = self
                    .move_batch
                    .as_mut()
                    .and_then(|batch| batch.files.get_mut(&pending.name))
            {
                entry.at_destination = old_side;
            }
            self.relocation = Some(pending);
            return Err(error);
        }
        // Only old standalone intents have their own markers. Clearing the
        // intent must be durable before cleanup can remove its evidence.
        if pending
            .proof
            .as_ref()
            .is_some_and(|proof| proof.digest.is_some())
            && let Err(error) =
                cleanup_flat_move_markers(from, to, pending.token()?, pending.directories.as_ref())
        {
            log_warn!("[BT] clean obsolete flat move markers: {error}");
        }
        Ok(())
    }

    pub(crate) fn relocate(
        &mut self,
        name: &str,
        from: &Path,
        to: &Path,
        reverse: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
        #[cfg(test)] force_copy: bool,
    ) -> std::io::Result<bool> {
        let (source_dir, dest_dir) = if reverse { (to, from) } else { (from, to) };
        let src = source_dir.join(name);
        let dst = dest_dir.join(name);
        let batch_entry = self
            .move_batch
            .as_ref()
            .and_then(|batch| batch.files.get(name));
        if self.move_batch.is_some()
            && batch_entry.is_none_or(|entry| entry.at_destination != reverse)
        {
            return Ok(false);
        }
        let Some(source) = self.owned_file(name, &src)? else {
            if batch_entry.is_some() {
                return Err(flat_move_unverified(name));
            }
            return Ok(false);
        };
        if batch_entry.is_some()
            && !self
                .published_files
                .get(name)
                .is_some_and(|recorded| recorded.same_file(&source))
        {
            return Err(flat_move_unverified(name));
        }
        let directories = FlatMoveDirs::read(source_dir, dest_dir)?;
        if !flat_path_missing(&dst)? {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        #[cfg(not(test))]
        let force_copy = false;
        let rename_to_private =
            !force_copy && directories.source.identity.0 == directories.destination.identity.0;
        #[cfg(windows)]
        if crate::bt_durability::require_local_ntfs(source_dir).is_err()
            || crate::bt_durability::require_local_ntfs(dest_dir).is_err()
        {
            sync_flat_move_dir(source_dir)?;
            sync_flat_move_dir(dest_dir)?;
        }
        let private = FlatPrivatePublication {
            token: *uuid::Uuid::new_v4().as_bytes(),
            source: None,
            staged: None,
            ready: None,
            deletion_disarmed: false,
            digest: None,
            storage: None,
        };
        let private_path = private.path(dest_dir, source_dir);
        let proof = FlatMoveProof {
            digest: if batch_entry.is_some() {
                None
            } else {
                Some(flat_move_digest(&src, &source)?)
            },
            phase: if batch_entry.is_some() {
                FlatMovePhase::Armed
            } else {
                FlatMovePhase::Preparing
            },
        };
        self.relocation = Some(FlatRelocation {
            name: name.to_owned(),
            reverse,
            source,
            directories: Some(directories),
            rename_to_private,
            write_through: None,
            private: Some(private),
            proof: Some(proof),
        });
        save(self)?;
        let directories = FlatMoveDirs::read(source_dir, dest_dir)?;
        self.check_relocation_dirs(source_dir, dest_dir, &directories, save)?;
        let publication = if rename_to_private {
            Ok(())
        } else {
            self.copy_relocation(&src, &dst, &private_path, save)
        };
        if self.recover_relocation(from, to, save)? {
            return Ok(true);
        }
        publication?;
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "flat move destination changed before publication could be confirmed",
        ))
    }

    fn advance_rename(
        &mut self,
        src: &Path,
        dst: &Path,
        path: &Path,
        source_remounted: bool,
        destination_remounted: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<Option<FlatFileStamp>> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let private = pending
            .private
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let needs_ready_stamp = private.ready.is_none();
        if needs_ready_stamp {
            let freshly_parked = if flat_path_missing(path)? {
                if !flat_path_missing(dst)? {
                    return Err(std::io::ErrorKind::AlreadyExists.into());
                }
                let current = FlatFileStamp::read(src)?.ok_or(std::io::ErrorKind::InvalidData)?;
                if !self.relocation_matches_file(
                    src,
                    &pending.source,
                    &current,
                    source_remounted,
                    false,
                )? {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                match publish_flat_path(src, path, false) {
                    Ok(()) => true,
                    Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                        #[cfg(windows)]
                        if crate::bt_durability::require_local_ntfs(flat_path_parent(src)?).is_err()
                            || crate::bt_durability::require_local_ntfs(flat_path_parent(dst)?)
                                .is_err()
                        {
                            sync_flat_move_dir(flat_path_parent(src)?)?;
                            sync_flat_move_dir(flat_path_parent(dst)?)?;
                        }
                        self.relocation
                            .as_mut()
                            .ok_or(std::io::ErrorKind::InvalidData)?
                            .rename_to_private = false;
                        save(self)?;
                        self.copy_relocation(src, dst, path, save)?;
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
            } else {
                false
            };
            let stamp = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::InvalidData)?;
            if destination_remounted || !pending.source.same_file(&stamp) {
                let proven = if flat_path_missing(src)? {
                    self.relocation_matches_file(
                        path,
                        &pending.source,
                        &stamp,
                        destination_remounted,
                        true,
                    )?
                } else {
                    self.relocation_matches_link_pair(
                        path,
                        src,
                        &pending.source,
                        &stamp,
                        destination_remounted,
                    )?
                };
                if !proven {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
            }
            #[cfg(windows)]
            let write_through = crate::bt_durability::require_local_ntfs(flat_path_parent(src)?)
                .is_ok()
                && crate::bt_durability::require_local_ntfs(flat_path_parent(path)?).is_ok();
            #[cfg(not(windows))]
            let write_through = {
                let _ = freshly_parked;
                false
            };
            #[cfg(windows)]
            let (freshly_parked, stamp) = if write_through && !freshly_parked {
                match reassert_windows_flat_binding(path, src, |file, observed| {
                    pending.source.matches_ntfs_publication(
                        file,
                        observed,
                        self.relocation_digest()?,
                    )
                })? {
                    Some(confirmed) => (true, confirmed),
                    None => (freshly_parked, stamp),
                }
            } else {
                (freshly_parked, stamp)
            };
            if !(write_through && freshly_parked) && (cfg!(windows) || pending.proof.is_some()) {
                sync_flat_move_dir(flat_path_parent(path)?)?;
                sync_flat_move_dir(flat_path_parent(src)?)?;
            }
            self.arm_relocation(stamp, write_through, save)?;
        }
        #[cfg(windows)]
        if let Some(pending) = &self.relocation
            && matches!(pending.write_through, Some(FlatWriteThrough::Parked))
            && flat_path_missing(src)?
            && let Some(ready) = pending
                .private
                .as_ref()
                .and_then(|private| private.ready.as_ref())
            && let Some(stamp) = reassert_windows_flat_binding(dst, path, |file, observed| {
                ready.matches_ntfs_publication(file, observed, self.relocation_digest()?)
            })?
        {
            return Ok(Some(stamp));
        }
        if !flat_path_missing(path)? && flat_path_missing(dst)? {
            let ready = self
                .relocation
                .as_ref()
                .and_then(|pending| pending.private.as_ref())
                .and_then(|private| private.ready.as_ref())
                .ok_or(std::io::ErrorKind::InvalidData)?;
            let stamp = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::InvalidData)?;
            if !self.relocation_matches_file(
                path,
                ready,
                &stamp,
                destination_remounted && !needs_ready_stamp,
                false,
            )? {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            publish_flat_path(path, dst, false)?;
            return Ok(Some(stamp));
        }
        Ok(None)
    }

    #[cfg(windows)]
    fn replay_windows_relocation_copy(
        &mut self,
        source: &Path,
        destination: &Path,
        private: &Path,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<Option<FlatFileStamp>> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if pending.proof.is_none()
            || pending.write_through.is_some()
            || crate::bt_durability::require_local_ntfs(flat_path_parent(source)?).is_err()
        {
            return Ok(None);
        }
        let Some(ready) = pending
            .private
            .as_ref()
            .and_then(|private| private.ready.as_ref())
        else {
            return Ok(None);
        };
        if let Some(stamp) =
            reassert_windows_flat_binding(destination, private, |file, observed| {
                ready.matches_ntfs_publication(file, observed, self.relocation_digest()?)
            })?
        {
            let pending = self
                .relocation
                .as_mut()
                .ok_or(std::io::ErrorKind::InvalidData)?;
            pending.write_through = Some(FlatWriteThrough::Copied);
            save(self)?;
            return Ok(Some(stamp));
        }
        Ok(None)
    }

    fn copy_relocation(
        &mut self,
        src: &Path,
        dst: &Path,
        path: &Path,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        copy_flat_private(src, path)?;
        let stamp = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::NotFound)?;
        let current = FlatFileStamp::read(src)?;
        if stamp.len != pending.source.len
            || !current
                .as_ref()
                .is_some_and(|src| pending.source.same_file(src))
        {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        self.arm_relocation(stamp, false, save)?;
        #[cfg(windows)]
        if self
            .replay_windows_relocation_copy(src, dst, path, save)?
            .is_some()
        {
            return Ok(());
        }
        publish_flat_path(path, dst, false)
    }

    fn arm_relocation(
        &mut self,
        stamp: FlatFileStamp,
        write_through_parked: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let arm = |paths: &mut Self, ready, write_through| -> std::io::Result<_> {
            let relocation = paths
                .relocation
                .as_mut()
                .ok_or(std::io::ErrorKind::InvalidData)?;
            let private = relocation
                .private
                .as_mut()
                .ok_or(std::io::ErrorKind::InvalidData)?;
            Ok((
                std::mem::replace(&mut private.ready, ready),
                std::mem::replace(&mut relocation.write_through, write_through),
            ))
        };
        let (ready, write_through) = arm(
            self,
            Some(stamp),
            write_through_parked.then_some(FlatWriteThrough::Parked),
        )?;
        if let Err(error) = save(self) {
            // 日志没记下就不算就绪：随后的恢复若据内存里的标记发布，下次启动认不出这份目标。
            arm(self, ready, write_through)?;
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn check_relocated_destination(&self, name: &str, to: &Path) -> std::io::Result<()> {
        // A resumed journaled output may already be at the destination.
        // Never treat an unverifiable source as moved just because it exists.
        if self
            .move_batch
            .as_ref()
            .is_some_and(|batch| !batch.files.contains_key(name))
        {
            return Ok(());
        }
        if let Some(owner) = self.published_files.get(name)
            && !FlatFileStamp::read(&to.join(name))?.is_some_and(|stamp| owner.same_owner(&stamp))
        {
            return Err(flat_move_unverified(name));
        }
        Ok(())
    }

    pub(super) fn verification_stamp(&self, item: &CompletionMove) -> Option<FlatFileStamp> {
        let name = item.flat_name().ok()?;
        if self.rejected.contains(name.as_ref()) {
            return None;
        }
        self.owned_file(&name, &item.dst)
            .ok()?
            .filter(|stamp| stamp.len == item.expected_len && stamp.modified.is_some())
    }

    pub(super) fn reject_destinations(&mut self, paths: &HashSet<PathBuf>) {
        self.rejected.extend(
            paths
                .iter()
                .filter_map(|path| Some(path.file_name()?.to_str()?.to_owned())),
        );
    }

    pub(crate) fn moved_names(&self, save_dir: &Path) -> std::io::Result<Vec<String>> {
        let mut names = Vec::new();
        for name in self.published_files.keys() {
            if is_flat_name(name) && self.owned_file(name, &save_dir.join(name))?.is_some() {
                names.push(name.clone());
            }
        }
        Ok(names)
    }

    pub(super) fn retry_paths(
        &self,
        selected: &[CompletionFileSpec],
        save_dir: &Path,
        stage_dir: &Path,
        claimed: &HashSet<String>,
    ) -> HashMap<PathBuf, String> {
        let mut destinations = HashSet::new();
        selected
            .iter()
            .filter_map(|file| {
                let name = self.names.get(&file.relative_path)?;
                let folded = name.to_lowercase();
                let src = stage_dir.join(&file.relative_path);
                if !is_flat_name(name)
                    || claimed.contains(&folded)
                    || !self
                        .owned_file(name, &save_dir.join(name))
                        .is_ok_and(|stamp| stamp.is_some())
                    || !destinations.insert(folded)
                {
                    return None;
                }
                Some((src, name.clone()))
            })
            .collect()
    }
}
