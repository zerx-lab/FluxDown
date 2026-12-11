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
    use std::ffi::OsString;
    use std::fs::OpenOptions;
    use std::os::windows::{ffi::OsStringExt as _, io::AsRawHandle as _};
    use windows_sys::Win32::Storage::FileSystem::FlushFileBuffers;

    with_local_volume(dir, |_, name| {
        // A write handle to the volume (not its root directory) requires administrative
        // privileges. No directory-handle or file-handle flush substitutes for this barrier.
        // https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-flushfilebuffers
        let volume = OpenOptions::new()
            .write(true)
            .open(OsString::from_wide(name))?;
        // SAFETY: `volume` owns the write handle for the duration of FlushFileBuffers.
        if unsafe { FlushFileBuffers(volume.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })
}

/// Check the filesystem prerequisite for local NTFS write-through renames.
#[cfg(windows)]
pub(crate) fn require_local_ntfs(dir: &Path) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle as _;
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationByHandleW;

    with_local_volume(dir, |dir, _| {
        let mut fs_name = [0u16; 261];
        // SAFETY: `dir` keeps the handle live; only the writable name buffer is requested.
        if unsafe {
            GetVolumeInformationByHandleW(
                dir.as_raw_handle(),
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
        if fs_name[..5].iter().copied().ne("NTFS\0".encode_utf16()) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "directory is not on a local NTFS volume",
            ));
        }
        Ok(())
    })
}

#[cfg(windows)]
fn with_local_volume<T>(
    dir: &Path,
    use_volume: impl FnOnce(&std::fs::File, &[u16]) -> io::Result<T>,
) -> io::Result<T> {
    use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
    use windows_sys::Win32::Foundation::ERROR_PATH_NOT_FOUND;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, GetFinalPathNameByHandleW, VOLUME_NAME_GUID,
    };

    // Resolve the volume through the opened directory so junctions and mounted folders
    // cannot select the volume containing the original path prefix.
    let dir = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    if !dir.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }

    let mut stack = [0u16; 260];
    let mut heap = Vec::new();
    loop {
        let path = if heap.is_empty() {
            &mut stack[..]
        } else {
            heap.as_mut_slice()
        };
        // SAFETY: `dir` stays open and `path` provides the supplied count of writable UTF-16 units.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                dir.as_raw_handle(),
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
                    io::Error::new(
                        io::ErrorKind::Unsupported,
                        "directory has no local volume GUID",
                    )
                } else {
                    error
                },
            );
        }
        if len < path.len() {
            let name = volume_device_name(&path[..len]).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "directory has no local volume GUID",
                )
            })?;
            return use_volume(&dir, name);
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
    use super::volume_device_name;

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
