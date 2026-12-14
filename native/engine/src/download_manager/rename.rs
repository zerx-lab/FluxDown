//! Same-directory moves: never replace a competing name, including on rollback.
use std::fs::File;
use std::io;
use std::path::Path;

pub(super) struct Source {
    file: File,
    alias: bool,
}

impl Source {
    pub(super) async fn open(path: &Path, alias: bool) -> io::Result<Self> {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            Ok(Self {
                file: open_regular(&path)?,
                alias,
            })
        })
        .await?
    }

    pub(super) async fn publish(&self, from: &Path, to: &Path) -> io::Result<()> {
        let file = self.file.try_clone()?;
        let alias = self.alias;
        let (from, to) = (from.to_owned(), to.to_owned());
        tokio::task::spawn_blocking(move || {
            let owned_move = |src: &Path, dst: &Path| {
                if !crate::file_hash::same_file(&file, &open_regular(src)?)? {
                    return Err(io::Error::other("rename source replaced"));
                }
                exclusive(src, dst)
            };
            if !alias {
                return owned_move(&from, &to);
            }
            // On a case-insensitive volume the target initially aliases the source.
            // Use an exclusive intermediate name rather than a replacing rename.
            let temporary = from.with_file_name(format!(".fdrename-{}", uuid::Uuid::new_v4()));
            owned_move(&from, &temporary)?;
            if let Err(error) = owned_move(&temporary, &to) {
                if let Err(rollback) = owned_move(&temporary, &from) {
                    return Err(io::Error::other(format!(
                        "{error}; rollback {}: {rollback}",
                        temporary.display()
                    )));
                }
                return Err(error);
            }
            Ok(())
        })
        .await?
    }
}

fn open_regular(path: &Path) -> io::Result<File> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("rename requires a regular file"));
    }
    File::open(path)
}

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
    use super::Source;
    use crate::download_manager::tests::FiletrackTestDir;
    use std::fs;

    #[tokio::test]
    async fn competing_create_and_replaced_rollback_source_are_preserved() {
        let dir = FiletrackTestDir::new("rename_competing_create");
        let old = dir.0.join("old");
        let new = dir.0.join("new");
        fs::write(&old, b"original").unwrap();
        let plan = Source::open(&old, false).await.unwrap();
        fs::write(&new, b"concurrent").unwrap();
        assert!(plan.publish(&old, &new).await.is_err());
        assert_eq!(fs::read(&new).unwrap(), b"concurrent");
        fs::remove_file(&new).unwrap();
        plan.publish(&old, &new).await.unwrap();
        fs::write(&old, b"reclaimed").unwrap();
        assert!(plan.publish(&new, &old).await.is_err());
        assert_eq!(fs::read(&old).unwrap(), b"reclaimed");
        assert_eq!(fs::read(&new).unwrap(), b"original");
        fs::remove_file(&old).unwrap();
        fs::rename(&new, dir.0.join("saved")).unwrap();
        fs::write(&new, b"unrelated").unwrap();
        assert!(plan.publish(&new, &old).await.is_err());
        assert_eq!(fs::read(&new).unwrap(), b"unrelated");
        assert!(!old.exists());
    }
}
