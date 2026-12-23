//! A one-use capability pins the actual download process's directory across confirmation.
use cap_std::fs::{Dir, OpenOptions};
use fluxdown_protocol::download_diagnostics::Finding;
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

struct Pin {
    dir: Dir,
    path: PathBuf,
    deadline: Instant,
    wall: SystemTime,
    stop: tokio_util::sync::DropGuard,
    permit: tokio::sync::OwnedSemaphorePermit,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OpenError {
    Unavailable,
    Busy,
}

#[derive(Clone)]
pub(crate) struct Checks {
    pins: Arc<Mutex<HashMap<String, Pin>>>,
    capacity: Arc<tokio::sync::Semaphore>,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            pins: Default::default(),
            capacity: Arc::new(tokio::sync::Semaphore::new(128)),
        }
    }
}

impl Checks {
    pub(crate) async fn open(&self, path: PathBuf) -> Result<String, OpenError> {
        if !path.is_absolute() {
            return Err(OpenError::Unavailable);
        }
        // A timed-out RPC cannot stop an in-flight filesystem operation.
        let permit = self
            .capacity
            .clone()
            .try_acquire_owned()
            .map_err(|_| OpenError::Busy)?;
        let (path, dir, permit) = tokio::task::spawn_blocking(move || {
            Dir::open_ambient_dir(&path, cap_std::ambient_authority())
                .map(|dir| (path, dir, permit))
        })
        .await
        .map_err(|_| OpenError::Busy)?
        .map_err(|_| OpenError::Unavailable)?;
        let key = Uuid::new_v4().to_string();
        let deadline = Instant::now() + Duration::from_secs(60);
        let stop = CancellationToken::new();
        let mut pins = self.pins.lock().unwrap_or_else(PoisonError::into_inner);
        pins.insert(
            key.clone(),
            Pin {
                dir,
                path,
                deadline,
                wall: SystemTime::now(),
                stop: stop.clone().drop_guard(),
                permit,
            },
        );
        let weak = Arc::downgrade(&self.pins);
        let expired = key.clone();
        tokio::spawn(async move {
            tokio::select! { ()=stop.cancelled()=>{}, ()=tokio::time::sleep_until(deadline)=>{
                if let Some(pins)=weak.upgrade(){pins.lock().unwrap_or_else(PoisonError::into_inner).remove(&expired);}
            }}
        });
        Ok(key)
    }
    pub(crate) fn discard(&self, key: &str) {
        self.pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }
    pub(crate) async fn run(&self, key: &str) -> Option<Finding> {
        let pin = self
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)?;
        drop(pin.stop);
        let cancel = CancellationToken::new();
        let _cancel = cancel.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            let _permit = pin.permit;
            if Instant::now() >= pin.deadline || pin.wall.elapsed().ok()? >= Duration::from_secs(60)
            {
                return None;
            }
            Some(write_probe(&pin.dir, &pin.path, &cancel))
        })
        .await
        .ok()?
    }
}
#[cfg(unix)]
fn same_directory(dir: &Dir, path: &Path) -> std::io::Result<bool> {
    use cap_std::fs::MetadataExt;
    let original = dir.dir_metadata()?;
    let current = Dir::open_ambient_dir(path, cap_std::ambient_authority())?.dir_metadata()?;
    Ok(original.dev() == current.dev() && original.ino() == current.ino())
}

#[cfg(windows)]
fn same_directory(dir: &Dir, path: &Path) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    fn identity(dir: &Dir) -> std::io::Result<(u64, [u8; 16])> {
        let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
        let size = std::mem::size_of::<FILE_ID_INFO>() as u32;
        // SAFETY: dir keeps the handle live and the aligned buffer holds a FILE_ID_INFO.
        if unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                FileIdInfo,
                info.as_mut_ptr().cast(),
                size,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: success initializes both fields for FileIdInfo.
        let info = unsafe { info.assume_init() };
        Ok((info.VolumeSerialNumber, info.FileId.Identifier))
    }
    let current = Dir::open_ambient_dir(path, cap_std::ambient_authority())?;
    Ok(identity(dir)? == identity(&current)?)
}

fn write_probe(dir: &Dir, directory: &Path, cancel: &CancellationToken) -> Finding {
    let path = format!(".fluxdown-probe-{}", Uuid::new_v4());
    let mut result = Finding {
        code: "directoryFailed".into(),
        layer: "device".into(),
        level: "error".into(),
        ..Finding::default()
    };
    if cancel.is_cancelled()
        || !matches!(same_directory(dir, directory), Ok(true))
        || cancel.is_cancelled()
    {
        return result;
    }
    let mut file = match dir.open_with(&path, OpenOptions::new().create_new(true).write(true)) {
        Ok(file) => file,
        Err(error) => {
            tracing::debug!(kind = ?error.kind(), "directory probe creation failed");
            return result;
        }
    };
    let written = if cancel.is_cancelled() {
        Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "cancelled",
        ))
    } else {
        file.write_all(b"FluxDown").and_then(|()| file.flush())
    };
    drop(file);
    if let Err(error) = dir.remove_file(&path) {
        tracing::warn!(kind = ?error.kind(), "directory probe cleanup failed");
        result.code = "directoryCleanup".into();
    } else if let Err(error) = written {
        tracing::debug!(kind = ?error.kind(), "directory probe write failed");
    } else if !cancel.is_cancelled() && matches!(same_directory(dir, directory), Ok(true)) {
        result.code = "directoryOk".into();
        result.level = "ok".into();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pinned(path: &Path) -> Dir {
        Dir::open_ambient_dir(path, cap_std::ambient_authority()).expect("open test directory")
    }

    #[cfg(unix)]
    #[test]
    fn replacing_a_confirmed_symlink_refuses_the_probe() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("fluxdown-diag-test-{}", Uuid::new_v4()));
        let link = root.join("selected");
        let other = root.join("other");
        std::fs::create_dir_all(&other).expect("second directory");
        symlink(&root, &link).expect("select root");
        let dir = pinned(&link);
        std::fs::remove_file(&link).expect("unlink");
        symlink(&other, &link).expect("replace");
        let result = write_probe(&dir, &link, &CancellationToken::new());
        std::fs::remove_file(link).expect("cleanup link");
        std::fs::remove_dir(other).expect("empty other directory");
        std::fs::remove_dir(root).expect("empty original directory");
        assert_eq!(result.code, "directoryFailed");
    }

    #[test]
    fn cancelled_write_probe_creates_nothing() {
        let directory = std::env::temp_dir().join(format!("fluxdown-diag-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).expect("test directory");
        let cancel = CancellationToken::new();
        cancel.cancel();
        write_probe(&pinned(&directory), &directory, &cancel);
        assert_eq!(
            std::fs::read_dir(&directory)
                .expect("read directory")
                .count(),
            0
        );
        std::fs::remove_dir(&directory).expect("cleanup");
    }

    #[test]
    fn directory_probe_never_falls_back_to_parent_and_cleans_owned_file() {
        let directory = std::env::temp_dir().join(format!("fluxdown-diag-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).expect("test directory");
        let cancel = CancellationToken::new();
        assert_eq!(
            write_probe(&pinned(&directory), &directory.join("missing"), &cancel).code,
            "directoryFailed"
        );
        assert_eq!(
            write_probe(&pinned(&directory), &directory, &cancel).code,
            "directoryOk"
        );
        assert_eq!(
            std::fs::read_dir(&directory)
                .expect("read directory")
                .count(),
            0
        );
        std::fs::remove_dir(&directory).expect("cleanup");
    }

    #[tokio::test]
    async fn capacity_precedes_io_and_missing_paths_do_not_issue_pins() {
        let checks = Checks {
            capacity: Arc::new(tokio::sync::Semaphore::new(1)),
            ..Default::default()
        };
        let dir = std::env::temp_dir();
        let missing = dir.join(Uuid::new_v4().to_string());
        let key = checks.open(dir.clone()).await.expect("open");
        assert_eq!(checks.open(missing.clone()).await, Err(OpenError::Busy));
        checks.discard(&key);
        assert_eq!(checks.open(missing).await, Err(OpenError::Unavailable));
        let key = checks.open(dir).await.expect("slot released");
        assert_eq!(checks.run(&key).await.expect("probe").code, "directoryOk");
        assert_eq!(checks.capacity.available_permits(), 1);
    }

    #[tokio::test]
    async fn pins_are_single_use_and_revocable() {
        let checks = Checks::default();
        let dir = std::env::temp_dir();
        let key = checks.open(dir.clone()).await.expect("open");
        assert_eq!(checks.run(&key).await.expect("check").code, "directoryOk");
        assert!(checks.run(&key).await.is_none());
        let other = checks.open(dir).await.expect("open");
        checks.discard(&other);
        assert!(checks.run(&other).await.is_none());
    }
}
