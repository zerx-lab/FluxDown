use std::{io, path::Path};

/// Persist namespace changes in `dir`, or return an error if no barrier completed.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    use std::os::{fd::AsRawFd as _, unix::fs::OpenOptionsExt as _};

    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(dir)?;
    // SAFETY: `dir` owns the open directory descriptor for the duration of fsync.
    if unsafe { libc::fsync(dir.as_raw_fd()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Persist namespace changes using Windows' documented volume-wide flush.
#[cfg(windows)]
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    WindowsVolumeBarrier::open(dir)?.sync()
}

#[cfg(windows)]
pub(crate) struct WindowsVolumeBarrier(std::fs::File);

#[cfg(windows)]
impl WindowsVolumeBarrier {
    pub(crate) fn open(dir: &Path) -> io::Result<Self> {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt as _;

        with_local_volume(dir, |_, name| {
            // A write handle to the volume (not its root directory) requires
            // administration. A directory-handle flush is not a substitute.
            std::fs::OpenOptions::new()
                .write(true)
                .open(OsString::from_wide(name))
                .map(Self)
        })
    }

    pub(crate) fn sync(&self) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Storage::FileSystem::FlushFileBuffers;

        // SAFETY: `self.0` owns the volume write handle during the flush.
        if unsafe { FlushFileBuffers(self.0.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Check the filesystem prerequisite for local NTFS write-through renames.
#[cfg(windows)]
pub(crate) fn require_local_ntfs(dir: &Path) -> io::Result<()> {
    with_local_volume(dir, |dir, _| require_ntfs(dir))
}

/// Open the exact file to verify and later rename. This checks the opened leaf, not
/// a pathname stat that could race with the open. Parent junctions can be traversed.
/// Verify content through this handle. It has no data-write access, so callers
/// that are publishing newly written content must flush that content separately.
#[cfg(windows)]
pub(crate) fn open_rename_file(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let file = open_rename_entry(path, 0)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    with_volume_guid(&file, |_| require_ntfs(&file))?;
    Ok(file)
}

/// Open and bind a real local NTFS directory without following the leaf.
#[cfg(windows)]
pub(crate) fn open_rename_directory(path: &Path) -> io::Result<std::fs::File> {
    let (file, link) = open_rename_stage(path)?;
    if link {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    with_volume_guid(&file, |_| Ok(()))?;
    Ok(file)
}

/// Open a real directory or a directory link, binding the link itself.
/// The caller must also verify the local NTFS parent; this checks the
/// filesystem through the no-follow handle rather than resolving its name.
#[cfg(windows)]
pub(crate) fn open_rename_stage(path: &Path) -> io::Result<(std::fs::File, bool)> {
    use std::os::windows::fs::{FileTypeExt as _, MetadataExt as _};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    };

    let file = open_rename_entry(path, FILE_FLAG_BACKUP_SEMANTICS)?;
    let metadata = file.metadata()?;
    let link = metadata.file_type().is_symlink_dir();
    if !link
        && (!metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    require_ntfs(&file)?;
    Ok((file, link))
}

#[cfg(windows)]
fn open_rename_entry(path: &Path, flags: u32) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Foundation::GENERIC_READ;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ,
    };

    rename_leaf(path)?;
    // Prevent changing or replacing this leaf between verification and rename.
    // FileRenameInfo itself requires DELETE access.
    std::fs::OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(flags | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH)
        .open(path)
}

/// Keep the resolved parent of a staged entry stable through its rename.
#[cfg(windows)]
pub(crate) fn pin_stage_parent(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let dir = std::fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = dir.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    with_volume_guid(&dir, |_| require_ntfs(&dir))?;
    Ok(dir)
}

/// Rename the same verified handle returned by an `open_rename_*` helper.
/// `dst` is a pathname, not a verified directory handle. Windows rejects
/// cross-volume renames and, with `replace == false`, existing targets.
///
/// [CreateFileW's caching contract] explicitly includes rename metadata in NTFS's
/// write-through flush. This is not a flush of earlier buffered file data or other
/// namespace operations, and assumes the storage stack honors write-through.
///
/// [CreateFileW's caching contract]: https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew#caching-behavior
#[cfg(windows)]
pub(crate) fn rename_open_file(file: &std::fs::File, dst: &Path, replace: bool) -> io::Result<()> {
    use std::mem::{align_of, offset_of, size_of};
    use std::os::windows::{ffi::OsStrExt as _, io::AsRawHandle as _};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle,
    };

    let leaf = rename_leaf(dst)?;
    let parent = dst.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let dst = parent.canonicalize()?.join(leaf);
    let name_len = dst.as_os_str().encode_wide().count();
    if name_len > 32_767 {
        return Err(io::ErrorKind::InvalidInput.into());
    }

    // FILE_RENAME_INFO has a trailing variable-length WCHAR field. Use the SDK
    // binding offsets and align inside the allocation; the zeroed RootDirectory
    // selects an absolute destination. FileNameLength omits the trailing NUL.
    // https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_rename_info
    const WCHAR: usize = size_of::<u16>();
    const ALIGN: usize = align_of::<FILE_RENAME_INFO>();
    const LENGTH: usize = offset_of!(FILE_RENAME_INFO, FileNameLength) / WCHAR;
    const NAME: usize = offset_of!(FILE_RENAME_INFO, FileName) / WCHAR;
    let len = size_of::<FILE_RENAME_INFO>() / WCHAR + name_len;
    let mut buffer = vec![0u16; len + ALIGN / WCHAR - 1];
    let offset = buffer.as_ptr().align_offset(ALIGN);
    let info = &mut buffer[offset..offset + len];
    info[0] = u16::from(replace);
    let [a, b, c, d] = ((name_len * WCHAR) as u32).to_ne_bytes();
    info[LENGTH] = u16::from_ne_bytes([a, b]);
    info[LENGTH + 1] = u16::from_ne_bytes([c, d]);
    for (unit, wide) in info[NAME..].iter_mut().zip(dst.as_os_str().encode_wide()) {
        *unit = wide;
    }

    // SAFETY: `file` keeps the source handle live. `info` is aligned for
    // FILE_RENAME_INFO and contains the whole declared UTF-16 name and its NUL.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.as_ptr().cast(),
            (len * WCHAR) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn rename_leaf(path: &Path) -> io::Result<&std::ffi::OsStr> {
    use std::os::windows::ffi::OsStrExt as _;

    let leaf = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    // These functions rename files, not NTFS alternate data streams.
    if leaf.encode_wide().any(|c| c == 0 || c == u16::from(b':')) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(leaf)
}

#[cfg(windows)]
fn filesystem_name(file: &std::fs::File) -> io::Result<[u16; 261]> {
    use std::os::windows::io::AsRawHandle as _;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;

    let mut fs_name = [0u16; 261];
    // SAFETY: `file` keeps the handle live; only the writable name buffer is requested.
    if unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(fs_name)
}

#[cfg(windows)]
fn require_ntfs(file: &std::fs::File) -> io::Result<()> {
    let fs_name = filesystem_name(file)?;
    if fs_name[..5].iter().copied().ne("NTFS\0".encode_utf16()) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "path is not on a local NTFS volume",
        ));
    }
    Ok(())
}

/// The directory-entry-based file IDs of these filesystems can change
/// during rename. Do not use metadata as an identity on unknown volumes.
#[cfg(windows)]
pub(crate) fn rename_can_change_file_id(dir: &Path) -> io::Result<bool> {
    with_local_volume(dir, |file, _| {
        let fs_name = filesystem_name(file)?;
        Ok(["FAT\0", "FAT32\0", "exFAT\0"].into_iter().any(|name| {
            fs_name[..name.len()]
                .iter()
                .zip(name.bytes())
                .all(|(&wide, ascii)| {
                    u8::try_from(wide).is_ok_and(|unit| unit.eq_ignore_ascii_case(&ascii))
                })
        }))
    })
}

/// Unlink the exact file opened and verified by the caller. The handle's
/// DELETE access is retained until the disposition is installed.
#[cfg(windows)]
pub(crate) fn delete_open_file(file: std::fs::File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };

    let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the verified handle and correctly sized disposition remain
    // valid throughout the call. Dropping the handle completes the unlink.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    drop(file);
    Ok(())
}

#[cfg(windows)]
fn with_local_volume<T>(
    dir: &Path,
    use_volume: impl FnOnce(&std::fs::File, &[u16]) -> io::Result<T>,
) -> io::Result<T> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    // Resolve the volume through the opened directory so junctions and mounted folders
    // cannot select the volume containing the original path prefix.
    let dir = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    if !dir.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    with_volume_guid(&dir, |name| use_volume(&dir, name))
}

#[cfg(windows)]
fn with_volume_guid<T>(
    file: &std::fs::File,
    use_volume: impl FnOnce(&[u16]) -> io::Result<T>,
) -> io::Result<T> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Foundation::ERROR_PATH_NOT_FOUND;
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_GUID};

    let mut stack = [0u16; 260];
    let mut heap = Vec::new();
    loop {
        let path = if heap.is_empty() {
            &mut stack[..]
        } else {
            heap.as_mut_slice()
        };
        // SAFETY: `file` stays open and `path` provides the supplied count of writable UTF-16 units.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                VOLUME_NAME_GUID,
            )
        } as usize;
        if len == 0 {
            let error = io::Error::last_os_error();
            // GetFinalPathNameByHandleW reports this for shares without volume GUIDs.
            return Err(
                if error.raw_os_error() == Some(ERROR_PATH_NOT_FOUND as i32) {
                    io::Error::new(io::ErrorKind::Unsupported, "path has no local volume GUID")
                } else {
                    error
                },
            );
        }
        if len < path.len() {
            let name = volume_device_name(&path[..len]).ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "path has no local volume GUID")
            })?;
            return use_volume(name);
        }
        // When the buffer is too short, Windows returns the required size including NUL.
        heap.resize(len, 0);
    }
}

#[cfg(windows)]
fn volume_device_name(path: &[u16]) -> Option<&[u16]> {
    // GetFinalPathNameByHandleW(VOLUME_NAME_GUID) returns `\\?\Volume{GUID}\...`.
    // CreateFileW opens the volume only when the separator after the GUID is omitted.
    const PREFIX: &[u8] = br"\\?\Volume{";
    const END: usize = PREFIX.len() + 36 + 1;
    let name = path.get(..END)?;
    if !name[..PREFIX.len()]
        .iter()
        .copied()
        .eq(PREFIX.iter().copied().map(u16::from))
        || name[END - 1] != u16::from(b'}')
        || path.get(END) != Some(&u16::from(b'\\'))
    {
        return None;
    }
    Some(name)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn sync_dir(_dir: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::{open_rename_file, rename_open_file, volume_device_name};

    #[test]
    fn verified_rename_keeps_the_source_bound_and_does_not_clobber() {
        use std::{fs, io::Read as _};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("目标");
        let moved_away = dir.path().join("moved-away");
        let source_link = dir.path().join("source-link");
        fs::write(&source, b"verified").unwrap();
        fs::hard_link(&source, &source_link).unwrap();
        fs::write(&target, b"collision").unwrap();

        let file = open_rename_file(&source).unwrap();
        let mut bytes = [0; 8];
        (&file).read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"verified");
        assert!(fs::rename(&source, &moved_away).is_err());
        assert_eq!(
            rename_open_file(&file, &target, false).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&source).unwrap(), b"verified");
        assert_eq!(fs::read(&target).unwrap(), b"collision");

        rename_open_file(&file, &target, true).unwrap();
        drop(file);
        assert_eq!(
            fs::symlink_metadata(&source).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(fs::read(&target).unwrap(), b"verified");
        fs::write(&target, b"same file").unwrap();
        assert_eq!(fs::read(&source_link).unwrap(), b"same file");
    }

    #[test]
    fn volume_device_name_opens_volume_not_its_root_directory() {
        let device: Vec<_> = r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}"
            .encode_utf16()
            .collect();
        for suffix in [r"\", r"\下载\bits"] {
            let path: Vec<_> = device
                .iter()
                .copied()
                .chain(suffix.encode_utf16())
                .collect();
            assert_eq!(volume_device_name(&path), Some(device.as_slice()));
        }
        let remote: Vec<_> = r"\\?\UNC\server\share\01234567-89ab-cdef-0123-456789abcdef\bits"
            .encode_utf16()
            .collect();
        assert_eq!(volume_device_name(&remote), None);
    }
}
