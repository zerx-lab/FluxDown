//! 已完成任务落盘文件的哈希（`daemon.task.hash` 与「下载完成后计算哈希」）。
//!
//! 结果以与任务 `checksum` 相同的 `algo=hex` 形式存入 `tasks.file_hash`，随任务行发布。
//! 只哈希单个常规文件。读盘和写回在 actor 外进行，以计算开始时的 `completed_at`
//! 作代际；宿主 actor 只发布仍属于同一完成记录的结果。

use std::io::Read;
use std::path::Path;

/// 支持的摘要算法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAlgorithm {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl HashAlgorithm {
    /// 解析算法名：大小写不敏感，接受 `sha-256` / `sha256` 等写法。
    ///
    /// # Examples
    ///
    /// ```
    /// use fluxdown_engine::file_hash::HashAlgorithm;
    ///
    /// assert_eq!(HashAlgorithm::parse("SHA-256"), Some(HashAlgorithm::Sha256));
    /// assert_eq!(HashAlgorithm::parse("crc32"), None);
    /// ```
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "md5" => Some(Self::Md5),
            "sha1" | "sha-1" => Some(Self::Sha1),
            "sha256" | "sha-256" => Some(Self::Sha256),
            "sha512" | "sha-512" => Some(Self::Sha512),
            _ => None,
        }
    }

    /// 规范名（`algo=hex` 中的 `algo`）。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha256 => "sha256",
            Self::Sha512 => "sha512",
        }
    }

    /// 十六进制摘要长度。
    #[must_use]
    pub fn hex_len(self) -> usize {
        match self {
            Self::Md5 => 32,
            Self::Sha1 => 40,
            Self::Sha256 => 64,
            Self::Sha512 => 128,
        }
    }
}

/// 已记录的实际摘要及本次核对的结论（只计算时无结论）。
#[derive(Debug, PartialEq, Eq)]
pub struct FileHashResult {
    pub file_hash: String,
    pub matches: Option<bool>,
}

/// 哈希无法开始或中途终止。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileHashError {
    #[error("task not found")]
    NotFound,
    #[error("expected hash must contain exactly {0} hexadecimal digits")]
    InvalidExpectedHash(usize),
    #[error("only completed tasks whose download is a single existing file can be hashed")]
    NotEligible,
    #[error("a hash is already being computed for this task")]
    Busy,
    #[error("the task or its file changed while the file was being hashed")]
    Stale,
    #[error("hashing cancelled")]
    Cancelled,
    #[error("hashing failed: {0}")]
    Failed(String),
}

/// 一次哈希作业的结果，回流宿主 actor 发布任务行。
#[derive(Debug)]
pub struct FileHashOutcome {
    pub(crate) task_id: String,
    /// 计算开始时任务的 `completed_at`（写回代际）。
    pub(crate) completed_at: String,
    pub(crate) save_dir: String,
    pub(crate) file_name: String,
    pub(crate) expected_hash: Option<String>,
    pub(crate) guard: crate::task_jobs::TaskJobGuard,
    /// The digest (`algo=hex`) already recorded by the worker.
    pub(crate) result: Result<String, FileHashError>,
}

impl FileHashOutcome {
    /// 作业所属任务。
    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    pub(crate) async fn persist(
        &self,
        db: &crate::db::Db,
        path: std::path::PathBuf,
        spec: &str,
        verified: VerifiedFile,
    ) -> Result<(), FileHashError> {
        let token = self.guard.token();
        let _publication = tokio::select! {
            biased;
            () = token.cancelled() => return Err(FileHashError::Cancelled),
            guard = db.lock_reuse_publication() => guard,
        };
        // Keep the original file handle alive through the conditional update.
        let _verified = tokio::task::spawn_blocking(move || {
            verified.recheck(&path)?;
            Ok::<_, FileHashError>(verified)
        })
        .await
        .map_err(|error| FileHashError::Failed(format!("hash identity check failed: {error}")))??;
        if token.is_cancelled() {
            return Err(FileHashError::Cancelled);
        }
        let updated = db
            .commit_task_file_hash(
                &self.task_id,
                &self.completed_at,
                (&self.save_dir, &self.file_name),
                spec,
            )
            .await
            .map_err(|error| FileHashError::Failed(format!("{error:#}")))?;
        updated.then_some(()).ok_or(FileHashError::Stale)
    }
}

/// 读取缓冲：与校验和路径一致的 1 MiB。
const READ_CHUNK: usize = 1024 * 1024;

/// 阻塞地计算 `path` 的摘要，返回小写十六进制；每读一块轮询一次 `is_cancelled`。
/// 路径不存在或不是常规文件（目录产物）为 [`FileHashError::NotEligible`]。
#[cfg(test)]
pub(crate) fn hash_file(
    path: &Path,
    algorithm: HashAlgorithm,
    is_cancelled: impl Fn() -> bool,
) -> Result<String, FileHashError> {
    hash_verified_file(path, algorithm, is_cancelled).map(|(digest, _)| digest)
}

/// Keep the handle alive to pin the original identity, and keep the version
/// read before hashing to detect subsequent writes to that same file.
#[derive(Debug)]
pub(crate) struct VerifiedFile {
    file: std::fs::File,
    version: std::fs::Metadata,
    // std's Windows Metadata omits ChangeTime. Capture it before reading,
    // not from the still-open handle after the candidate may have changed.
    #[cfg(windows)]
    stamp: PersistentFileVersion,
}

pub(crate) fn hash_verified_file(
    path: &Path,
    algorithm: HashAlgorithm,
    is_cancelled: impl Fn() -> bool,
) -> Result<(String, VerifiedFile), FileHashError> {
    let before = std::fs::metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            FileHashError::NotEligible
        } else {
            hash_io_error("stat", path, error)
        }
    })?;
    if !before.is_file() {
        return Err(FileHashError::NotEligible);
    }
    let verified = VerifiedFile::open(path, &before)?;
    let file = &verified.file;
    let hash = match algorithm {
        HashAlgorithm::Md5 => digest_reader::<md5::Md5>(file, &is_cancelled),
        HashAlgorithm::Sha1 => digest_reader::<sha1::Sha1>(file, &is_cancelled),
        HashAlgorithm::Sha256 => digest_reader::<sha2::Sha256>(file, &is_cancelled),
        HashAlgorithm::Sha512 => digest_reader::<sha2::Sha512>(file, &is_cancelled),
    }?;
    verified.recheck(path)?;
    Ok((hash, verified))
}

impl VerifiedFile {
    pub(crate) fn len(&self) -> u64 {
        self.version.len()
    }

    fn open(path: &Path, before: &std::fs::Metadata) -> Result<Self, FileHashError> {
        let file = std::fs::File::open(path).map_err(|error| hash_io_error("open", path, error))?;
        let version = file
            .metadata()
            .map_err(|error| hash_io_error("stat", path, error))?;
        if !same_file_version(before, &version) {
            return Err(FileHashError::Stale);
        }
        Ok(Self {
            #[cfg(windows)]
            stamp: PersistentFileVersion::of(&file)
                .map_err(|error| hash_io_error("identify", path, error))?,
            file,
            version,
        })
    }

    pub(crate) fn capture(path: &Path) -> Result<Self, FileHashError> {
        let before =
            std::fs::symlink_metadata(path).map_err(|error| hash_io_error("stat", path, error))?;
        if !before.is_file() {
            return Err(FileHashError::NotEligible);
        }
        let captured = Self::open(path, &before)?;
        captured
            .recheck_stage(path)
            .map_err(|error| hash_io_error("identify", path, error))?;
        Ok(captured)
    }

    #[cfg(not(unix))]
    fn matches_handle(&self, file: &std::fs::File) -> std::io::Result<bool> {
        #[cfg(windows)]
        return Ok(self.stamp == PersistentFileVersion::of(file)?);
        #[cfg(not(windows))]
        same_file(&self.file, file)
    }

    /// Destructive staging operations must not act on a symlink, even if it
    /// happens to resolve to the file we observed.
    pub(crate) fn recheck_stage(&self, path: &Path) -> std::io::Result<()> {
        let current = std::fs::symlink_metadata(path)?;
        if !same_file_version(&self.version, &current) {
            return Err(std::io::Error::other(FileHashError::Stale));
        }
        #[cfg(not(unix))]
        {
            let file = std::fs::File::open(path)?;
            if !self.matches_handle(&file)? {
                return Err(std::io::Error::other(FileHashError::Stale));
            }
        }
        Ok(())
    }

    pub(crate) fn same_version(&self, other: &Self) -> std::io::Result<bool> {
        if !same_file_version(&self.version, &other.version) {
            return Ok(false);
        }
        #[cfg(unix)]
        return Ok(true);
        #[cfg(windows)]
        return Ok(self.stamp == other.stamp);
        #[cfg(not(any(unix, windows)))]
        same_file(&self.file, &other.file)
    }

    pub(crate) fn recheck(&self, path: &Path) -> Result<(), FileHashError> {
        self.recheck_metadata(path).map(drop)
    }

    pub(crate) fn recheck_metadata(&self, path: &Path) -> Result<std::fs::Metadata, FileHashError> {
        let stale_if_missing = |operation, error: std::io::Error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                FileHashError::Stale
            } else {
                hash_io_error(operation, path, error)
            }
        };
        let current = std::fs::metadata(path).map_err(|error| stale_if_missing("stat", error))?;
        if !same_file_version(&self.version, &current) {
            return Err(FileHashError::Stale);
        }
        // Unix metadata already includes the device and inode. Windows needs
        // an open handle to check the volume and file index.
        #[cfg(not(unix))]
        {
            let file =
                std::fs::File::open(path).map_err(|error| stale_if_missing("open", error))?;
            if !self
                .matches_handle(&file)
                .map_err(|error| hash_io_error("identify", path, error))?
            {
                return Err(FileHashError::Stale);
            }
        }
        Ok(current)
    }
}

/// A durable file stamp; replacing a file or editing it in place need not
/// change either its modification time or length.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum PersistentFileVersion {
    Unix {
        device: u64,
        inode: u64,
        len: u64,
        modified: (i64, i64),
        changed: (i64, i64),
    },
    Windows {
        identity: (u32, u32, u32),
        len: u64,
        modified: i64,
        changed: i64,
    },
}

impl PersistentFileVersion {
    pub(crate) fn of(file: &std::fs::File) -> std::io::Result<Self> {
        let metadata = file.metadata()?;
        #[cfg(unix)]
        {
            Ok(Self::unix(&metadata))
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
            };
            let identity = windows_file_identity(file)?;
            let mut info = std::mem::MaybeUninit::<FILE_BASIC_INFO>::uninit();
            // SAFETY: the file handle is live and the buffer is sized for FileBasicInfo.
            if unsafe {
                GetFileInformationByHandleEx(
                    file.as_raw_handle() as _,
                    FileBasicInfo,
                    info.as_mut_ptr().cast(),
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: the successful query initialized the complete buffer.
            let info = unsafe { info.assume_init() };
            Ok(Self::Windows {
                identity,
                len: metadata.len(),
                modified: info.LastWriteTime,
                changed: info.ChangeTime,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = metadata;
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

    #[cfg(unix)]
    fn unix(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self::Unix {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

#[cfg(feature = "plugins")]
pub(crate) type FileIdentity = (u64, u64);

/// Identify regular files without relying on their pathname or mutable timestamps.
#[cfg(feature = "plugins")]
pub(crate) fn file_identity(
    path: &Path,
    metadata: &std::fs::Metadata,
    require_hardlinks: bool,
) -> std::io::Result<Option<FileIdentity>> {
    if !metadata.is_file() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let _ = path;
        Ok((!require_hardlinks || metadata.nlink() > 1).then(|| (metadata.dev(), metadata.ino())))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let file = std::fs::OpenOptions::new().access_mode(0).open(path)?;
        let info = windows_file_info(&file)?;
        Ok((!require_hardlinks || info.nNumberOfLinks > 1).then(|| {
            (
                u64::from(info.dwVolumeSerialNumber),
                u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
            )
        }))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, require_hardlinks);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(windows)]
fn windows_file_identity(file: &std::fs::File) -> std::io::Result<(u32, u32, u32)> {
    let info = windows_file_info(file)?;
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

#[cfg(windows)]
fn windows_file_info(
    file: &std::fs::File,
) -> std::io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the borrowed handle is live and the output is read only on success.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: success means the API initialized the complete output.
    Ok(unsafe { info.assume_init() })
}

/// A file version that can be stored in a checkpoint across process restarts.
/// This is deliberately stronger than a timestamp and length: replacing a
/// file or editing it in place need not change either of those.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum PersistentFileVersion {
    Unix {
        device: u64,
        inode: u64,
        len: u64,
        modified: (i64, i64),
        changed: (i64, i64),
    },
    Windows {
        identity: (u32, u32, u32),
        len: u64,
        modified: i64,
        changed: i64,
    },
}

impl PersistentFileVersion {
    /// A rename can change ctime, but cannot change the file's identity or contents.
    pub(crate) fn same_after_rename(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Unix {
                    device,
                    inode,
                    len,
                    modified,
                    ..
                },
                Self::Unix {
                    device: other_device,
                    inode: other_inode,
                    len: other_len,
                    modified: other_modified,
                    ..
                },
            ) => {
                (device, inode, len, modified)
                    == (other_device, other_inode, other_len, other_modified)
            }
            (
                Self::Windows {
                    identity,
                    len,
                    modified,
                    ..
                },
                Self::Windows {
                    identity: other_identity,
                    len: other_len,
                    modified: other_modified,
                    ..
                },
            ) => (identity, len, modified) == (other_identity, other_len, other_modified),
            _ => false,
        }
    }

    pub(crate) async fn capture(path: &Path) -> std::io::Result<Option<Self>> {
        let metadata = match tokio::fs::symlink_metadata(path).await {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        {
            Ok(Some(Self::unix(&metadata)))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            use std::os::windows::io::AsRawHandle as _;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_BASIC_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FileBasicInfo,
                GetFileInformationByHandleEx,
            };
            let path = path.to_owned();
            tokio::task::spawn_blocking(move || {
                let file = match std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(path)
                {
                    Ok(file) => file,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(error) => return Err(error),
                };
                let opened = file.metadata()?;
                if !same_file_version(&metadata, &opened) {
                    return Ok(None);
                }
                let identity = windows_file_identity(&file)?;
                let mut info = std::mem::MaybeUninit::<FILE_BASIC_INFO>::uninit();
                // SAFETY: the handle is live; the buffer is correctly sized for FileBasicInfo.
                if unsafe {
                    GetFileInformationByHandleEx(
                        file.as_raw_handle() as _,
                        FileBasicInfo,
                        info.as_mut_ptr().cast(),
                        std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                    )
                } == 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                // SAFETY: a successful query initialized the complete buffer.
                let info = unsafe { info.assume_init() };
                Ok(Some(Self::Windows {
                    identity,
                    len: opened.len(),
                    modified: info.LastWriteTime,
                    changed: info.ChangeTime,
                }))
            })
            .await?
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = metadata;
            Ok(None)
        }
    }

    #[cfg(unix)]
    fn unix(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt as _;
        Self::Unix {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Unix { len, .. } | Self::Windows { len, .. } => *len,
        }
    }
}

#[cfg(windows)]
fn windows_file_identity(file: &std::fs::File) -> std::io::Result<(u32, u32, u32)> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: the borrowed handle is live and the output is read only on success.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) } == 0 {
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

pub(crate) fn same_file(a: &std::fs::File, b: &std::fs::File) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let (a, b) = (a.metadata()?, b.metadata()?);
        Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
    }
    #[cfg(windows)]
    {
        Ok(windows_file_identity(a)? == windows_file_identity(b)?)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (a, b);
        Ok(false)
    }
}

#[cfg(windows)]
fn same_file_version(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.is_file()
        && b.is_file()
        && a.len() == b.len()
        && a.modified()
            .is_ok_and(|time| b.modified().is_ok_and(|other| other == time))
        && a.created()
            .is_ok_and(|time| b.created().is_ok_and(|other| other == time))
}

fn digest_reader<D: sha2::Digest>(
    mut reader: impl Read,
    is_cancelled: &impl Fn() -> bool,
) -> Result<String, FileHashError> {
    let mut hasher = D::new();
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        if is_cancelled() {
            return Err(FileHashError::Cancelled);
        }
        let read = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(FileHashError::Failed(format!("read: {error}"))),
        };
        hasher.update(buf.get(..read).unwrap_or_default());
    }
    Ok(hex::encode(hasher.finalize()))
}

/// `algo=hex` 形式的哈希记录。
#[must_use]
pub(crate) fn hash_spec(algorithm: HashAlgorithm, hex: &str) -> String {
    format!("{}={hex}", algorithm.as_str())
}

#[cfg(test)]
mod tests {
    use super::{FileHashError, HashAlgorithm, hash_file};

    /// 测试夹具目录：随返回值释放时删除。
    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("cleanup {}: {error}", self.0.display());
            }
        }
    }

    fn temp_file(bytes: &[u8]) -> (TempDir, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("fluxdown-file-hash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("tempdir");
        let path = dir.join("data.bin");
        std::fs::write(&path, bytes).expect("write");
        (TempDir(dir), path)
    }

    #[cfg(windows)]
    #[test]
    fn restored_mtime_does_not_hide_an_in_place_rewrite_during_or_after_hashing() {
        use super::{VerifiedFile, hash_verified_file};
        use std::io::Write as _;

        let (_dir, path) = temp_file(b"abc");
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let rewrite = || {
            // A separate Windows clock tick, even with the default 15.6 ms timer.
            std::thread::sleep(std::time::Duration::from_millis(32));
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .write_all(b"xyz")
                .unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            assert_eq!(
                std::fs::metadata(&path).unwrap().modified().unwrap(),
                modified
            );
        };
        let (_, original) = hash_verified_file(&path, HashAlgorithm::Sha256, || false).unwrap();
        let reads = std::cell::Cell::new(0);
        let result = hash_verified_file(&path, HashAlgorithm::Sha256, || {
            reads.set(reads.get() + 1);
            if reads.get() == 2 {
                rewrite();
            }
            false
        });
        assert!(matches!(result, Err(FileHashError::Stale)));
        assert_eq!(original.recheck(&path), Err(FileHashError::Stale));
        assert!(original.recheck_stage(&path).is_err());
        let rewritten = VerifiedFile::capture(&path).unwrap();
        assert!(super::same_file(&original.file, &rewritten.file).unwrap());
        assert!(super::same_file_version(
            &original.version,
            &rewritten.version
        ));
        assert!(!original.same_version(&rewritten).unwrap());
    }

    /// 已知测试向量：四种算法对 "abc" 的摘要。
    #[test]
    fn digests_match_reference_vectors() {
        let (_dir, path) = temp_file(b"abc");
        let cases = [
            (HashAlgorithm::Md5, "900150983cd24fb0d6963f7d28e17f72"),
            (
                HashAlgorithm::Sha1,
                "a9993e364706816aba3e25717850c26c9cd0d89d",
            ),
            (
                HashAlgorithm::Sha256,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                HashAlgorithm::Sha512,
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                 2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
            ),
        ];
        for (algorithm, expected) in cases {
            let hex = hash_file(&path, algorithm, || false).expect("hash");
            assert_eq!(hex, expected, "{algorithm:?}");
            assert_eq!(hex.len(), algorithm.hex_len());
        }
    }

    /// 取消即停；文件不存在或是目录（多文件产物）不可哈希。
    #[test]
    fn cancelled_missing_and_directory_targets_are_rejected() {
        let (dir, path) = temp_file(b"abc");
        assert_eq!(
            hash_file(&path, HashAlgorithm::Sha256, || true),
            Err(FileHashError::Cancelled)
        );
        assert_eq!(
            hash_file(&dir.0.join("gone.bin"), HashAlgorithm::Sha256, || false),
            Err(FileHashError::NotEligible)
        );
        assert_eq!(
            hash_file(&dir.0, HashAlgorithm::Sha256, || false),
            Err(FileHashError::NotEligible)
        );
    }
}
