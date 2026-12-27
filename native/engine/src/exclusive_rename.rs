//! 不覆盖改名：发布成品与用户重命名共用。目标已存在时返回 `AlreadyExists`，不动对方的文件。
use std::io;
use std::path::Path;

/// 把 `from` 改名为 `to`，绝不覆盖已有文件，成功后落盘目录项。阻塞调用。
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rename_with(exclusive, from, to)
}

fn rename_with(
    native: impl FnOnce(&Path, &Path) -> io::Result<()>,
    from: &Path,
    to: &Path,
) -> io::Result<()> {
    // Android 的 seccomp 名单随系统版本不同，被禁的系统调用会直接杀进程，不在发布路径上尝试。
    let renamed = if cfg!(target_os = "android") {
        rename_over_placeholder(from, to)
    } else {
        match native(from, to) {
            // exFAT / FAT32 / 部分网络盘与旧内核不支持原子不覆盖改名，错误码各不相同；
            // 占位方案同样不覆盖，真实错误由它原样报出。
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                rename_over_placeholder(from, to)
            }
            result => result,
        }
    };
    renamed?;
    sync_parent(to);
    Ok(())
}

/// `create_new` 独占创建 0 字节占位，再改名盖到自己的占位上。失败时清掉占位，
/// 否则它会永久占住最终名。
fn rename_over_placeholder(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map(drop)?;
    std::fs::rename(from, to).inspect_err(|_| {
        if let Err(error) = std::fs::remove_file(to)
            && error.kind() != io::ErrorKind::NotFound
        {
            crate::logger::report_warning("rename", "remove failed rename placeholder", &error);
        }
    })
}

/// 改名已生效，目录落盘失败只影响掉电后的可见性。
#[cfg(unix)]
fn sync_parent(path: &Path) {
    let Some(dir) = path.parent() else {
        return;
    };
    if let Err(error) = std::fs::File::open(dir).and_then(|dir| dir.sync_all()) {
        crate::logger::report_warning("rename", "sync directory after rename", &error);
    }
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) {}

// std::fs::rename replaces existing files. A create_new placeholder followed
// by rename is also replaceable; hard links are not supported on all volumes.
#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_vendor = "apple")]
    // SAFETY: both paths are live, NUL-terminated C strings for this synchronous call.
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: renameat2 takes two (dirfd, live C path) pairs and an integer flag.
    // The syscall also works on Android levels without a bionic renameat2 symbol.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        units.push(0);
        Ok(units)
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both UTF-16 buffers are live and terminated; flags exclude replacement.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(
    windows,
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android"
)))]
fn exclusive(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to)?;
    std::fs::remove_file(from)
}

#[cfg(test)]
mod tests {
    use super::{rename_noreplace, rename_with};
    use std::io;

    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new() -> io::Result<Self> {
            let dir =
                std::env::temp_dir().join(format!("fluxdown_rename_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!("remove test directory: {error}");
            }
        }
    }

    /// 卷不支持不覆盖改名时仍能发布，且同样不覆盖。
    #[test]
    fn unsupported_volume_falls_back_without_replacing() -> io::Result<()> {
        let dir = Dir::new()?;
        let (from, to) = (dir.0.join("a.tmp"), dir.0.join("a.bin"));
        for kind in [
            io::ErrorKind::Unsupported,
            io::ErrorKind::InvalidInput,
            io::ErrorKind::PermissionDenied,
        ] {
            std::fs::write(&from, b"new")?;
            rename_with(|_, _| Err(kind.into()), &from, &to)?;
            assert_eq!(std::fs::read(&to)?, b"new");
            assert!(!from.exists());

            std::fs::write(&from, b"late")?;
            let raced = rename_with(|_, _| Err(kind.into()), &from, &to);
            assert_eq!(
                raced.map_err(|error| error.kind()),
                Err(io::ErrorKind::AlreadyExists)
            );
            assert_eq!(std::fs::read(&to)?, b"new");
            assert_eq!(std::fs::read(&from)?, b"late");
            std::fs::remove_file(&to)?;
        }
        Ok(())
    }

    #[test]
    fn taken_name_is_reported_and_kept() -> io::Result<()> {
        let dir = Dir::new()?;
        let (from, to) = (dir.0.join("a.tmp"), dir.0.join("a.bin"));
        std::fs::write(&from, b"new")?;
        std::fs::write(&to, b"old")?;
        let raced = rename_noreplace(&from, &to);
        assert_eq!(
            raced.map_err(|error| error.kind()),
            Err(io::ErrorKind::AlreadyExists)
        );
        assert_eq!(std::fs::read(&to)?, b"old");
        Ok(())
    }

    /// 改名失败不得留下占住最终名的空文件。
    #[test]
    fn failed_rename_leaves_no_placeholder() -> io::Result<()> {
        let dir = Dir::new()?;
        let to = dir.0.join("a.bin");
        let missing = rename_noreplace(&dir.0.join("missing"), &to);
        assert_eq!(
            missing.map_err(|error| error.kind()),
            Err(io::ErrorKind::NotFound)
        );
        assert!(!to.exists());
        Ok(())
    }
}
