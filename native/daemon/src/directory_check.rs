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
    use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    fn extended(dir: &Dir) -> std::io::Result<(u64, [u8; 16])> {
        let mut info = MaybeUninit::<FILE_ID_INFO>::uninit();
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
    fn basic(dir: &Dir) -> std::io::Result<(u32, u32, u32)> {
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: dir keeps the handle live and the output is read only on success.
        if unsafe { GetFileInformationByHandle(dir.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: success means the API initialized the complete output.
        let info = unsafe { info.assume_init() };
        Ok((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }
    let current = Dir::open_ambient_dir(path, cap_std::ambient_authority())?;
    same_identity(dir, &current, extended, basic)
}

/// Both sides always use the same kind of identity: if either lacks the extended one
/// (FAT32, exFAT), both are read again with the basic one. Other errors refuse the match.
#[cfg(any(windows, test))]
fn same_identity<D, E: PartialEq, B: PartialEq>(
    original: &D,
    current: &D,
    extended: impl Fn(&D) -> std::io::Result<E>,
    basic: impl Fn(&D) -> std::io::Result<B>,
) -> std::io::Result<bool> {
    // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_INVALID_PARAMETER
    const UNSUPPORTED: [i32; 3] = [1, 50, 87];
    match extended(original).and_then(|id| Ok(id == extended(current)?)) {
        Err(error)
            if error
                .raw_os_error()
                .is_some_and(|code| UNSUPPORTED.contains(&code)) =>
        {
            Ok(basic(original)? == basic(current)?)
        }
        result => result,
    }
}

fn still_selected(dir: &Dir, path: &Path) -> bool {
    same_directory(dir, path).unwrap_or_else(|error| {
        tracing::warn!(
            kind = ?error.kind(),
            code = ?error.raw_os_error(),
            "directory probe identity check failed"
        );
        false
    })
}

fn write_probe(dir: &Dir, directory: &Path, cancel: &CancellationToken) -> Finding {
    let path = format!(".fluxdown-probe-{}", Uuid::new_v4());
    let mut result = Finding {
        code: "directoryFailed".into(),
        layer: "device".into(),
        level: "error".into(),
        ..Finding::default()
    };
    if cancel.is_cancelled() || !still_selected(dir, directory) || cancel.is_cancelled() {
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
    } else if !cancel.is_cancelled() && still_selected(dir, directory) {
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
    fn volumes_without_extended_identity_compare_the_basic_one() {
        use std::io::{Error, Result};
        // (extended identity or OS error, basic identity)
        type Fake = (std::result::Result<u8, i32>, u8);
        fn compare(original: Fake, current: Fake) -> Result<bool> {
            same_identity(
                &original,
                &current,
                |dir| dir.0.map_err(Error::from_raw_os_error),
                |dir| Ok(dir.1),
            )
        }
        for code in [1, 50, 87] {
            assert!(compare((Err(code), 7), (Err(code), 7)).expect("same directory"));
            assert!(!compare((Err(code), 7), (Err(code), 8)).expect("replaced directory"));
            // One side alone must not mix the two kinds.
            assert!(compare((Ok(1), 7), (Err(code), 7)).expect("basic on both sides"));
            assert!(!compare((Ok(1), 7), (Err(code), 1)).expect("basic on both sides"));
        }
        assert!(compare((Ok(1), 7), (Ok(1), 8)).expect("extended identity wins"));
        assert!(!compare((Ok(1), 7), (Ok(2), 7)).expect("extended identity wins"));
        let denied = compare((Err(5), 7), (Err(5), 7)).expect_err("other errors refuse");
        assert_eq!(denied.raw_os_error(), Some(5));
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
