//! 混流暂存目录的回执：任务删除或重启后据此回收。

use crate::file_hash::PersistentFileVersion;
use serde::Deserialize;
use serde::Serialize;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::sync::Weak;

pub(crate) const SCRATCH_RECEIPT_PREFIX: &str = "remux_workspace_";

pub(crate) async fn reclaim_scratch_receipt(receipt: &str) -> io::Result<()> {
    let receipt: ScratchReceipt = serde_json::from_str(receipt).map_err(io::Error::other)?;
    tokio::task::spawn_blocking(move || receipt.reclaim()).await?
}

pub(crate) fn scratch_receipt_key(task_id: &str) -> String {
    format!("{SCRATCH_RECEIPT_PREFIX}{task_id}")
}

pub(crate) type WorkspaceLock = tokio::sync::Mutex<()>;

pub(crate) static WORKSPACE_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Weak<WorkspaceLock>>>> =
    LazyLock::new(Mutex::default);

pub(crate) fn workspace_lock(scratch: &Path) -> Arc<WorkspaceLock> {
    let mut locks = WORKSPACE_LOCKS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(lock) = locks.get(scratch).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(WorkspaceLock::default());
    locks.insert(scratch.to_owned(), Arc::downgrade(&lock));
    lock
}

pub(crate) const SCRATCH_OWNER: &str = ".owner";

pub(crate) fn scratch_path(save_dir: &Path, nonce: uuid::Uuid) -> PathBuf {
    save_dir.join(format!(".fdremux-{nonce}"))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ScratchReceipt {
    pub(crate) save_dir: PathBuf,
    pub(crate) nonce: String,
    pub(crate) owner: PersistentFileVersion,
}

impl ScratchReceipt {
    pub(crate) fn reclaim(&self) -> io::Result<()> {
        let nonce = uuid::Uuid::parse_str(&self.nonce).map_err(io::Error::other)?;
        reclaim_scratch(&scratch_path(&self.save_dir, nonce), &self.owner)
    }
}

pub(crate) fn create_scratch(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir(path)?;
    let marker = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path.join(SCRATCH_OWNER))?;
    lock_if_supported(&marker)?;
    Ok(marker)
}

/// 只有别的进程占着才算失败：Android 的共享存储与部分网络盘不支持文件锁，那里靠
/// `engine.lock` 保证只有一个引擎，靠 [`workspace_lock`]（封装）与运行登记（录制）保证
/// 同一任务不并行。
pub(crate) fn lock_if_supported(file: &std::fs::File) -> io::Result<()> {
    unless_contended(fs2::FileExt::try_lock_exclusive(file))
}

fn unless_contended(locked: io::Result<()>) -> io::Result<()> {
    locked.or_else(|error| {
        if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            return Err(error);
        }
        tracing::debug!(%error, "remux scratch is on storage without file locks");
        Ok(())
    })
}

pub(crate) fn open_scratch_marker(path: &Path) -> io::Result<std::fs::File> {
    if !std::fs::symlink_metadata(path)?.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let marker = path.join(SCRATCH_OWNER);
    if !std::fs::symlink_metadata(&marker)?.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(marker)
}

pub(crate) fn remove_owned_scratch(path: &Path, owner: &std::fs::File) -> io::Result<()> {
    let marker = open_scratch_marker(path)?;
    if crate::file_hash::same_file(&marker, owner)? {
        // Leave the ownership stamp in place if removing a staged copy fails.
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_name() != SCRATCH_OWNER {
                if entry.file_type()?.is_dir() {
                    std::fs::remove_dir_all(entry.path())?;
                } else {
                    std::fs::remove_file(entry.path())?;
                }
            }
        }
        std::fs::remove_file(path.join(SCRATCH_OWNER))?;
        std::fs::remove_dir(path)?;
    }
    Ok(())
}

pub(crate) fn reclaim_scratch(path: &Path, expected: &PersistentFileVersion) -> io::Result<()> {
    let marker = match open_scratch_marker(path) {
        Ok(marker) => marker,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if &PersistentFileVersion::of(&marker)? != expected {
        return Ok(());
    }
    // A second process may still be using the same workspace.
    lock_if_supported(&marker)?;
    remove_owned_scratch(path, &marker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_without_locks_is_usable_but_a_held_lock_is_not() {
        // Android 共享存储的 flock 返回 `ErrorKind::Unsupported`（ENOSYS）。
        assert!(unless_contended(Err(io::ErrorKind::Unsupported.into())).is_ok());
        assert!(unless_contended(Err(fs2::lock_contended_error())).is_err());
    }
}
