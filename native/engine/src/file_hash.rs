//! 已完成任务落盘文件的哈希（`daemon.task.hash` 与「下载完成后计算哈希」）。
//!
//! 结果以与任务 `checksum` 相同的 `algo=hex` 形式存入 `tasks.file_hash`，随任务行发布。
//! 只哈希单个常规文件。读盘和写回在 actor 外进行，以计算开始时的 `completed_at`
//! 作代际；宿主 actor 只发布仍属于同一完成记录的结果。

use std::fs;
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
    /// 读完内容后写入的摘要。
    digest: Option<(HashAlgorithm, String)>,
    // std's Windows Metadata omits ChangeTime. Capture it before reading,
    // not from the still-open handle after the candidate may have changed.
    #[cfg(windows)]
    stamp: PersistentFileVersion,
}

/// 只有属性变了时最多重读几遍。
pub(crate) const MAX_REREADS: u32 = 2;

pub(crate) fn hash_verified_file(
    path: &Path,
    algorithm: HashAlgorithm,
    is_cancelled: impl Fn() -> bool,
) -> Result<(String, VerifiedFile), FileHashError> {
    let mut rereads = 0;
    loop {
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
        let mut verified = VerifiedFile::open(path, &before)?;
        let file = &verified.file;
        let hash = match algorithm {
            HashAlgorithm::Md5 => digest_reader::<md5::Md5>(file, &is_cancelled),
            HashAlgorithm::Sha1 => digest_reader::<sha1::Sha1>(file, &is_cancelled),
            HashAlgorithm::Sha256 => digest_reader::<sha2::Sha256>(file, &is_cancelled),
            HashAlgorithm::Sha512 => digest_reader::<sha2::Sha512>(file, &is_cancelled),
        }?;
        match verified.recheck(path) {
            Ok(()) => {
                verified.digest = Some((algorithm, hash.clone()));
                return Ok((hash, verified));
            }
            // iOS 在创建后几百毫秒内给「文件」应用里可见的文件补文档编号，NAS 索引会写扩展
            // 属性：只改状态变更时间，内容没动，重读一遍就能核对上。
            Err(FileHashError::Stale)
                if rereads < MAX_REREADS && verified.only_attributes_changed(path) =>
            {
                rereads += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

impl VerifiedFile {
    /// 还是同一个文件，长度与修改时间都没变。
    fn only_attributes_changed(&self, path: &Path) -> bool {
        let current = std::fs::File::open(path).and_then(|file| PersistentFileVersion::of(&file));
        match (self.persistent_version(), current) {
            (Some(version), Ok(current)) => version.same_after_rename(&current),
            _ => false,
        }
    }

    /// 改名或删除之前确认暂存文件还是当初那一份。只有属性变了时重读内容，摘要一致就改认
    /// 新的版本。
    fn confirm_stage(&mut self, path: &Path) -> std::io::Result<()> {
        let Err(stale) = self.recheck_stage(path) else {
            return Ok(());
        };
        if !fs::symlink_metadata(path)?.is_file() || !self.only_attributes_changed(path) {
            return Err(stale);
        }
        let Some((algorithm, digest)) = &self.digest else {
            return Err(stale);
        };
        let (current, verified) =
            hash_verified_file(path, *algorithm, || false).map_err(std::io::Error::other)?;
        if current != *digest {
            return Err(stale);
        }
        *self = verified;
        Ok(())
    }

    #[cfg(feature = "bt")]
    pub(crate) fn handle(&self) -> &std::fs::File {
        &self.file
    }

    pub(crate) fn len(&self) -> u64 {
        self.version.len()
    }

    pub(crate) fn persistent_version(&self) -> Option<PersistentFileVersion> {
        #[cfg(unix)]
        {
            Some(PersistentFileVersion::unix(&self.version))
        }
        #[cfg(windows)]
        {
            Some(self.stamp.clone())
        }
        #[cfg(not(any(unix, windows)))]
        {
            None
        }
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
            digest: None,
        })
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

/// 已打开文件的创建时间；文件系统或内核不提供时返回 `None`。
///
/// Linux 直接调用 statx：标准库只在 glibc 上读取它，musl 构建（服务端、NAS 与 Docker 包）的
/// `Metadata::created()` 恒为 `Unsupported`。两种构建取到的值相同，断点可以互认。
pub(crate) fn birthtime(file: &fs::File) -> std::io::Result<Option<std::time::SystemTime>> {
    #[cfg(test)]
    if hidden_birthtime::contains(file)? {
        return Ok(None);
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::io::Errno;
        match linux_birth(file, Path::new(""), rustix::fs::AtFlags::EMPTY_PATH) {
            // 4.11 以前的内核没有 statx；旧容器运行时的 seccomp 会用 EPERM 拒绝它。
            Err(Errno::NOSYS | Errno::PERM | Errno::OPNOTSUPP) => Ok(None),
            birth => Ok(birth?),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        match file.metadata()?.created() {
            Ok(time) => Ok(Some(time)),
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// inode 和设备号是否会在首次写入或重新挂载后变化，因而不能单独证明文件换没换。
///
/// FAT / exFAT 的盘上没有 inode：macOS 取起始簇号，写入首个字节就变；Linux 在加载时临时分配，
/// 重新挂载就变。FUSE 与 SMB 的编号可能同样是临时的。取不到创建时间（Android、旧内核）时也没有
/// 可靠身份。返回 `true` 时调用方须改按完整内容核对。Windows 恒为 `false`。
pub(crate) fn volatile_file_ids(file: &fs::File) -> std::io::Result<bool> {
    if !cfg!(unix) {
        return Ok(false);
    }
    if birthtime(file)?.is_none() {
        return Ok(true);
    }
    #[cfg(target_os = "linux")]
    {
        Ok(volatile_ids_on_linux(i128::from(
            rustix::fs::fstatfs(file)?.f_type,
        )))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(volatile_ids_on_macos(
            &rustix::fs::fstatfs(file)?.f_fstypename,
        ))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Ok(false)
    }
}

/// 见 [`volatile_file_ids`]；路径不存在时返回错误。
pub(crate) async fn volatile_path_ids(path: &Path) -> std::io::Result<bool> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || volatile_file_ids(&fs::File::open(path)?))
        .await
        .map_err(std::io::Error::other)?
}

#[cfg(target_os = "linux")]
fn volatile_ids_on_linux(filesystem: i128) -> bool {
    const FUSE_SUPER_MAGIC: i128 = 0x6573_5546;
    const CIFS_SUPER_MAGIC: i128 = 0xFF53_4D42;
    const SMB2_SUPER_MAGIC: i128 = 0xFE53_4D42;
    // 32 位平台的 `f_type` 有符号，高位为 1 的值会读成负数。
    let filesystem = filesystem & 0xFFFF_FFFF;
    !birth_identifies_directory(filesystem)
        || matches!(
            filesystem,
            FUSE_SUPER_MAGIC | CIFS_SUPER_MAGIC | SMB2_SUPER_MAGIC
        )
}

#[cfg(any(target_os = "macos", test))]
fn volatile_ids_on_macos(filesystem: &[std::ffi::c_char]) -> bool {
    // macFUSE 会在类型后面附上具体文件系统名，只比较前缀。
    let starts = |name: &[u8]| {
        filesystem.len() >= name.len()
            && filesystem
                .iter()
                .zip(name)
                .all(|(unit, byte)| unit.to_ne_bytes()[0] == *byte)
    };
    !birth_identifies_directory_on(filesystem)
        || [&b"smbfs"[..], b"macfuse", b"osxfuse"]
            .into_iter()
            .any(starts)
}

/// 测试里让指定文件表现得像在不提供创建时间的系统上。
#[cfg(test)]
pub(crate) mod hidden_birthtime {
    use super::PersistentFileVersion;
    use std::sync::{Mutex, PoisonError};

    static FILES: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

    fn id(file: &std::fs::File) -> std::io::Result<Option<(u64, u64)>> {
        Ok(match PersistentFileVersion::of(file)? {
            PersistentFileVersion::Unix { device, inode, .. } => Some((device, inode)),
            PersistentFileVersion::Windows { .. } => None,
        })
    }

    pub(super) fn contains(file: &std::fs::File) -> std::io::Result<bool> {
        let id = id(file)?;
        let files = FILES.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(id.is_some_and(|id| files.contains(&id)))
    }

    /// 离开作用域即撤销；须先于文件删除，以免 inode 复用影响并行测试。
    #[cfg(unix)]
    pub(crate) struct Hidden((u64, u64));

    #[cfg(unix)]
    pub(crate) fn hide(path: &std::path::Path) -> std::io::Result<Hidden> {
        let id = id(&std::fs::File::open(path)?)?
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::Unsupported))?;
        FILES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(id);
        Ok(Hidden(id))
    }

    #[cfg(unix)]
    impl Drop for Hidden {
        fn drop(&mut self) {
            let mut files = FILES.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(index) = files.iter().position(|id| *id == self.0) {
                files.swap_remove(index);
            }
        }
    }
}

/// A durable file stamp; replacing a file or editing it in place need not
/// change either its modification time or length.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
            Self::windows(file, metadata.len())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = metadata;
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }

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

    /// 同一个对象，长度与修改时间都没变，最多改过属性：iOS 会给刚建的文件补文档编号，NAS 索引与
    /// 备份软件会写扩展属性，都只动状态变更时间。内容是否没变由调用方另行保证。
    pub(crate) fn same_media(&self, other: &Self) -> bool {
        let identified = match self {
            Self::Unix { inode, .. } => *inode != 0,
            Self::Windows { identity, .. } => identity.1 != 0 || identity.2 != 0,
        };
        self == other || (identified && self.same_after_rename(other))
    }

    /// A remount may change the device number, never the inode or length.
    /// This is only a candidate; callers must also verify birthtime and bytes.
    pub(crate) fn remount_candidate(&self, other: &Self) -> bool {
        matches!((self, other), (
            Self::Unix { device, inode, len, .. },
            Self::Unix { device: other_device, inode: other_inode, len: other_len, .. }
        ) if device != other_device && *inode != 0 && inode == other_inode && len == other_len)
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
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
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
                Self::windows(&file, opened.len()).map(Some)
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

    #[cfg(windows)]
    fn windows(file: &std::fs::File, len: u64) -> std::io::Result<Self> {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
        };
        let identity = windows_file_info(file)?;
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
            identity: (
                identity.dwVolumeSerialNumber,
                identity.nFileIndexHigh,
                identity.nFileIndexLow,
            ),
            len,
            modified: info.LastWriteTime,
            changed: info.ChangeTime,
        })
    }

    pub(crate) fn len(&self) -> u64 {
        match self {
            Self::Unix { len, .. } | Self::Windows { len, .. } => *len,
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
        Ok(
            (!require_hardlinks || info.nNumberOfLinks > 1)
                .then(|| windows_storage_identity(&info)),
        )
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, require_hardlinks);
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(windows)]
fn windows_storage_identity(
    info: &windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION,
) -> (u64, u64) {
    (
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    )
}

#[cfg(windows)]
pub(crate) fn windows_file_info(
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

pub(crate) fn same_file(a: &std::fs::File, b: &std::fs::File) -> std::io::Result<bool> {
    #[cfg(any(unix, windows))]
    {
        Ok(handle_file_identity(a)? == handle_file_identity(b)?)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (a, b);
        Ok(false)
    }
}

#[cfg(any(unix, windows, feature = "bt"))]
pub(crate) fn handle_file_identity(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = file.metadata()?;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        Ok(windows_storage_identity(&windows_file_info(file)?))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

fn hash_io_error(operation: &str, path: &Path, error: std::io::Error) -> FileHashError {
    FileHashError::Failed(format!("{operation} {}: {error}", path.display()))
}

pub(crate) fn same_file_version(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        a.is_file()
            && b.is_file()
            && PersistentFileVersion::unix(a) == PersistentFileVersion::unix(b)
    }
    #[cfg(not(unix))]
    {
        a.is_file()
            && b.is_file()
            && a.len() == b.len()
            && a.modified()
                .is_ok_and(|time| b.modified().is_ok_and(|other| other == time))
            && a.created()
                .is_ok_and(|time| b.created().is_ok_and(|other| other == time))
    }
}

/// 该文件系统的目录创建时间能否用来识别目录。参数是 `statfs` 的 `f_type`。
///
/// Linux 对两种文件系统都报告支持创建时间，但根目录的值不可用：vfat 恒为 0，换盘后
/// 看不出区别；exFAT 取挂载时刻，同一只盘重新挂载就变。
#[cfg(target_os = "linux")]
fn birth_identifies_directory(filesystem: i128) -> bool {
    const MSDOS_SUPER_MAGIC: i128 = 0x4d44;
    const EXFAT_SUPER_MAGIC: i128 = 0x2011_BAB0;
    !matches!(filesystem, MSDOS_SUPER_MAGIC | EXFAT_SUPER_MAGIC)
}

/// 同上，参数是 macOS `statfs` 的 `f_fstypename`（以 NUL 结尾）。
///
/// macOS 的 FAT 根目录没有卷标时，日期固定为 1980-01-01，换盘后看不出区别；
/// exFAT 与 Linux 一致，不采用根目录的创建时间。
#[cfg(any(target_os = "macos", test))]
fn birth_identifies_directory_on(filesystem: &[std::ffi::c_char]) -> bool {
    let is = |name: &[u8]| {
        filesystem
            .iter()
            .map(|unit| unit.to_ne_bytes()[0])
            .take_while(|byte| *byte != 0)
            .eq(name.iter().copied())
    };
    !is(b"msdos") && !is(b"exfat")
}

/// 直接 statx 取 BTIME；文件系统不提供时为 `Ok(None)`。
#[cfg(target_os = "linux")]
fn linux_birth(
    base: impl rustix::fd::AsFd,
    path: &Path,
    flags: rustix::fs::AtFlags,
) -> rustix::io::Result<Option<std::time::SystemTime>> {
    use rustix::fs::{StatxFlags, statx};
    use std::time::{Duration, SystemTime};
    let stat = statx(base, path, flags, StatxFlags::BTIME)?;
    if stat.stx_mask & StatxFlags::BTIME.bits() == 0 {
        return Ok(None);
    }
    let birth = stat.stx_btime;
    let seconds = Duration::from_secs(birth.tv_sec.unsigned_abs());
    let base = if birth.tv_sec < 0 {
        SystemTime::UNIX_EPOCH.checked_sub(seconds)
    } else {
        SystemTime::UNIX_EPOCH.checked_add(seconds)
    };
    let nanos = Duration::from_nanos(u64::from(birth.tv_nsec));
    Ok(base.and_then(|time| time.checked_add(nanos)))
}

/// 普通文件的创建时间，不跟随符号链接；`meta` 是同一路径刚读到的元数据。
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn file_birth(path: &Path, meta: &fs::Metadata) -> Option<std::time::SystemTime> {
    #[cfg(target_os = "linux")]
    if let Ok(Some(birth)) =
        linux_birth(rustix::fs::CWD, path, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
    {
        return Some(birth);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = path;
    meta.created().ok()
}

/// 从已经打开的目录读取创建时间。Linux 的 musl std 元数据可能缺少 created，
/// 直接 statx 取 BTIME；没有创建时间的文件系统不得用随子目录更新的 ctime 替代。
/// FAT / exFAT 和无法确定文件系统时（Linux、macOS）返回 `None`，由调用方改用设备号。
pub fn directory_birth(file: &fs::File) -> Option<std::time::SystemTime> {
    #[cfg(target_os = "linux")]
    {
        if !birth_identifies_directory(i128::from(rustix::fs::fstatfs(file).ok()?.f_type)) {
            return None;
        }
        if let Ok(Some(birth)) = linux_birth(file, Path::new(""), rustix::fs::AtFlags::EMPTY_PATH) {
            return Some(birth);
        }
    }
    #[cfg(target_os = "macos")]
    if !birth_identifies_directory_on(&rustix::fs::fstatfs(file).ok()?.f_fstypename) {
        return None;
    }
    file.metadata().ok()?.created().ok()
}

/// 目录所在的盘换过之后，目录自身的身份能不能看出来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectoryMedia {
    /// 目录的编号与创建时间足以识别，见 [`directory_grant_token`]。
    Persistent,
    /// 认不出换盘的文件系统（FAT、exFAT 等）：另附本次接入的编号，拔插、换盘或重启后都会变。
    Attached(String),
    /// 既认不出换盘，也取不到接入编号：不能用于无人确认的自动导入。
    Unverifiable,
}

/// 判断换盘后能否看出来，并为看不出来的盘取得本次接入的编号。
///
/// Linux 用块设备的 `diskseq`（内核 5.15 起，每次接入或换介质递增，重启后重新计数，所以
/// 与启动编号合用）。它属于磁盘而不是挂载，容器和其他挂载命名空间里读到的相同。exFAT 根目录
/// 的创建时间就是挂载时刻，一并计入。macOS 没有不用 unsafe 就能取得的同类编号。
/// Windows 的卷序列号在格式化时生成，已经随目录身份核对。
pub fn directory_media(file: &fs::File) -> DirectoryMedia {
    #[cfg(target_os = "linux")]
    {
        linux_directory_media(file)
    }
    #[cfg(target_os = "macos")]
    {
        match rustix::fs::fstatfs(file) {
            Ok(stat) if birth_identifies_directory_on(&stat.f_fstypename) => {
                DirectoryMedia::Persistent
            }
            _ => DirectoryMedia::Unverifiable,
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _file = file;
        DirectoryMedia::Persistent
    }
}

#[cfg(target_os = "linux")]
fn linux_directory_media(file: &fs::File) -> DirectoryMedia {
    use std::os::unix::fs::MetadataExt as _;
    let (Ok(stat), Ok(meta)) = (rustix::fs::fstatfs(file), file.metadata()) else {
        return DirectoryMedia::Unverifiable;
    };
    let kind = i128::from(stat.f_type);
    let (major, minor) = (rustix::fs::major(meta.dev()), rustix::fs::minor(meta.dev()));
    if !volatile_directory_ids(kind, major) {
        return DirectoryMedia::Persistent;
    }
    let attached = || {
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let device = fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")).ok()?;
        // Partitions have no diskseq of their own; their parent is the disk.
        let sequence = [Some(device.as_path()), device.parent()]
            .into_iter()
            .flatten()
            .find_map(|dir| fs::read_to_string(dir.join("diskseq")).ok())?;
        // Not `meta.created()`: std lacks it on musl, which the server release uses.
        let mounted = linux_birth(file, Path::new(""), rustix::fs::AtFlags::EMPTY_PATH)
            .ok()
            .flatten();
        attachment_token(&boot, &sequence, mounted)
    };
    attached().map_or(DirectoryMedia::Unverifiable, DirectoryMedia::Attached)
}

#[cfg(target_os = "linux")]
fn attachment_token(
    boot: &str,
    sequence: &str,
    mounted: Option<std::time::SystemTime>,
) -> Option<String> {
    let sequence = sequence.trim().parse::<u64>().ok()?;
    let boot = boot.trim();
    let mounted = mounted
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_nanos());
    (!boot.is_empty()).then(|| format!("boot:{boot}:disk:{sequence}:mount:{mounted}"))
}

/// 该目录的 inode 或设备号会不会随重新挂载变化，不能写进持久授权。
///
/// FAT / exFAT 没有磁盘上的 inode；fuseblk（ntfs-3g、fuse-exfat）与网络类 FUSE 的类型相同，
/// 只有前者带真实块设备号。
#[cfg(target_os = "linux")]
fn volatile_directory_ids(filesystem: i128, major: u32) -> bool {
    const FUSE_SUPER_MAGIC: i128 = 0x6573_5546;
    !birth_identifies_directory(filesystem) || filesystem == FUSE_SUPER_MAGIC && major != 0
}

/// 编号不稳定的盘（见 [`directory_media`]）返回文件系统类型，持久授权用它代替编号：同一路径
/// 重新挂载后仍然匹配；盘没挂上时露出的下层目录类型不同，不会匹配。其他盘返回 `None`。
/// 它认不出换盘，来源目录还要核对 [`directory_media`]。
pub fn directory_volume_token(file: &fs::File) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt as _;
        let kind = i128::from(rustix::fs::fstatfs(file).ok()?.f_type);
        let major = rustix::fs::major(file.metadata().ok()?.dev());
        volatile_directory_ids(kind, major).then(|| format!("filesystem:{kind:x}"))
    }
    #[cfg(target_os = "macos")]
    {
        let name = rustix::fs::fstatfs(file).ok()?.f_fstypename;
        (!birth_identifies_directory_on(&name)).then(|| "filesystem:fat".to_owned())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _file = file;
        None
    }
}

/// 持久目录授权只认同一路径下的编号和创建时间。设备号可在重启/重新挂载后变化，
/// 只在无法取得创建时间时作保守回退；运行中的文件读取和别名判断须另外检查设备号。
pub fn directory_grant_token(
    device: u64,
    index: u64,
    birth: Option<std::time::SystemTime>,
) -> String {
    match birth {
        Some(time) => {
            let (sign, elapsed) = match time.duration_since(std::time::SystemTime::UNIX_EPOCH) {
                Ok(duration) => (1, duration),
                Err(error) => (-1, error.duration()),
            };
            let nanos = sign
                * (i128::from(elapsed.as_secs()) * 1_000_000_000
                    + i128::from(elapsed.subsec_nanos()));
            format!("inode:{index}:birth:{nanos}")
        }
        None => format!("device:{device}:inode:{index}"),
    }
}

/// 内存数据的 SHA-256，小写十六进制。
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(bytes))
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

/// 在同一次阻塞操作里确认暂存文件仍是当初那一份（没有版本可核对时略过），再执行 `act`。
pub(crate) async fn act_on_stage(
    path: &Path,
    verified: &mut Option<VerifiedFile>,
    act: impl FnOnce(&Path) -> std::io::Result<()> + Send + 'static,
) -> std::io::Result<()> {
    let mut version = verified.take();
    let path = path.to_path_buf();
    let (result, version) = tokio::task::spawn_blocking(move || {
        let result = version
            .as_mut()
            .map_or(Ok(()), |version| version.confirm_stage(&path))
            .and_then(|()| act(&path));
        (result, version)
    })
    .await
    .map_err(std::io::Error::other)?;
    *verified = version;
    result
}

/// Check the version and remove it in the same blocking operation.
pub(crate) async fn remove_staged_file(path: &Path, claimed: VerifiedFile) -> std::io::Result<()> {
    act_on_stage(path, &mut Some(claimed), |path| fs::remove_file(path)).await
}

#[cfg(test)]
mod tests {
    use super::{FileHashError, HashAlgorithm, hash_file};

    #[cfg(target_os = "linux")]
    #[test]
    fn attachment_token_changes_with_the_disk_the_mount_and_the_boot() {
        use std::time::{Duration, UNIX_EPOCH};
        let token = super::attachment_token;
        let original = token("boot-a\n", "7\n", Some(UNIX_EPOCH));
        assert!(original.is_some());
        assert_eq!(original, token("boot-a", "7", None));
        for other in [
            token("boot-a", "8", Some(UNIX_EPOCH)),
            token("boot-b", "7", Some(UNIX_EPOCH)),
            token("boot-a", "7", Some(UNIX_EPOCH + Duration::from_secs(9))),
        ] {
            assert!(other.is_some());
            assert_ne!(original, other);
        }
        // Without evidence the caller must refuse, not fall back to a device number.
        assert_eq!(token("boot-a", "", None), None);
        assert_eq!(token("", "7", None), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn vfat_creation_time_never_identifies_a_directory() {
        assert!(!super::birth_identifies_directory(0x4d44));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exfat_creation_time_never_identifies_a_directory() {
        assert!(!super::birth_identifies_directory(0x2011_BAB0));
        // ext4、btrfs 仍使用创建时间。
        assert!(super::birth_identifies_directory(0xEF53));
        assert!(super::birth_identifies_directory(0x9123_683E));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_disks_without_stable_numbers_are_matched_by_filesystem() {
        const FUSE: i128 = 0x6573_5546;
        assert!(super::volatile_directory_ids(0x4d44, 8));
        assert!(super::volatile_directory_ids(0x2011_BAB0, 8));
        // ntfs-3g has a real block device; network FUSE mounts do not.
        assert!(super::volatile_directory_ids(FUSE, 8));
        assert!(!super::volatile_directory_ids(FUSE, 0));
        assert!(!super::volatile_directory_ids(0xEF53, 8));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_disks_with_volatile_file_ids_are_recognised() {
        for kind in [
            0x4d44,
            0x2011_BAB0,
            0x6573_5546,
            0xFF53_4D42,
            0xFE53_4D42,
            // `f_type` read as a signed 32-bit value.
            i128::from(0xFF53_4D42_u32.cast_signed()),
        ] {
            assert!(super::volatile_ids_on_linux(kind), "{kind:x}");
        }
        for kind in [0xEF53, 0x9123_683E, 0x5846_5342, 0x0102_1994] {
            assert!(!super::volatile_ids_on_linux(kind), "{kind:x}");
        }
    }

    #[test]
    fn macos_disks_with_volatile_file_ids_are_recognised() {
        let field = |name: &[u8]| {
            let mut field = [0; 16];
            for (unit, byte) in field.iter_mut().zip(name) {
                *unit = std::ffi::c_char::from_ne_bytes([*byte]);
            }
            field
        };
        for name in [
            &b"msdos"[..],
            b"exfat",
            b"smbfs",
            b"macfuse",
            b"osxfuse_ntfs",
        ] {
            assert!(super::volatile_ids_on_macos(&field(name)));
        }
        for name in [&b"apfs"[..], b"hfs", b"nfs"] {
            assert!(!super::volatile_ids_on_macos(&field(name)));
        }
    }

    #[test]
    fn macos_fat_creation_time_never_identifies_a_directory() {
        // 与 `f_fstypename` 一样定长，NUL 之后的内容不参与比较。
        let field = |name: &[u8]| {
            let mut field = [0; 16];
            for (unit, byte) in field.iter_mut().zip(name) {
                *unit = std::ffi::c_char::from_ne_bytes([*byte]);
            }
            field
        };
        for name in [&b"msdos"[..], b"exfat", b"msdos\0left"] {
            assert!(!super::birth_identifies_directory_on(&field(name)));
        }
        for name in [&b"apfs"[..], b"hfs", b"smbfs", b"msdosfs"] {
            assert!(super::birth_identifies_directory_on(&field(name)));
        }
    }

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
        use super::hash_verified_file;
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
        // 重读得到改写后的摘要，不会留下旧的。
        assert_eq!(
            result.map(|(digest, _)| digest),
            hash_file(&path, HashAlgorithm::Sha256, || false)
        );
        assert_eq!(original.recheck(&path), Err(FileHashError::Stale));
        assert!(original.recheck_stage(&path).is_err());
        let (_, rewritten) = hash_verified_file(&path, HashAlgorithm::Sha256, || false).unwrap();
        assert!(super::same_file(&original.file, &rewritten.file).unwrap());
        assert!(super::same_file_version(
            &original.version,
            &rewritten.version
        ));
    }

    /// 哈希期间只改属性（iOS 分配文档编号、索引服务写扩展属性）不算改动，改内容仍算。
    #[cfg(unix)]
    #[test]
    fn attribute_changes_while_hashing_are_tolerated_but_edits_are_not() {
        use super::hash_verified_file;
        use std::os::unix::fs::PermissionsExt as _;

        let (_dir, path) = temp_file(b"abc");
        let expected = hash_file(&path, HashAlgorithm::Sha256, || false);
        let during = |change: &dyn Fn() -> std::io::Result<()>| {
            let reads = std::cell::Cell::new(0);
            hash_verified_file(&path, HashAlgorithm::Sha256, || {
                reads.set(reads.get() + 1);
                if reads.get() == 2 {
                    assert!(change().is_ok());
                }
                false
            })
            .map(|(digest, _)| digest)
        };
        let chmod = || std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        assert_eq!(during(&chmod), expected);
        let edit = || std::fs::write(&path, b"abcd");
        assert_eq!(during(&edit), Err(FileHashError::Stale));
    }

    /// 改名前：只改属性可以继续；改了内容（长度与修改时间都改回原样）或换成链接都要拒绝。
    #[cfg(unix)]
    #[test]
    fn a_stage_is_confirmed_by_content_after_an_attribute_change()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::hash_verified_file;
        use std::os::unix::fs::PermissionsExt as _;

        // 部分文件系统的时间戳粒度是几毫秒，隔开才看得出变化。
        let tick = || std::thread::sleep(std::time::Duration::from_millis(32));
        let (dir, path) = temp_file(b"abc");
        let modified = std::fs::metadata(&path)?.modified()?;
        let (_, mut read) = hash_verified_file(&path, HashAlgorithm::Sha256, || false)?;

        tick();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        assert!(read.recheck_stage(&path).is_err());
        read.confirm_stage(&path)?;
        read.recheck_stage(&path)?;

        let moved = dir.0.join("moved.bin");
        std::fs::rename(&path, &moved)?;
        std::os::unix::fs::symlink(&moved, &path)?;
        assert!(read.confirm_stage(&path).is_err());
        std::fs::rename(&moved, &path)?;

        tick();
        std::fs::write(&path, b"xyz")?;
        std::fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(modified)?;
        assert!(read.confirm_stage(&path).is_err());
        Ok(())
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

    /// musl 与 glibc 构建必须取到同一个创建时间，否则换包后断点对不上。
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn statx_birthtime_matches_the_standard_library() {
        let (_dir, path) = temp_file(b"abc");
        let file = std::fs::File::open(&path).expect("open");
        let expected = file.metadata().expect("stat").created().ok();
        assert_eq!(super::birthtime(&file).expect("statx"), expected);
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
