use std::fs::File;
use std::path::Path;

use cap_std::fs::{Dir, Metadata, MetadataExt, OpenOptions, OpenOptionsExt};

use super::{Checked, Id};

pub(super) fn valid_path(path: &Path) -> bool {
    // POSIX permits implementation-defined semantics for two initial slashes.
    !path.as_os_str().as_encoded_bytes().starts_with(b"//")
}

pub(super) fn options(directory: bool, _output: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    let mut flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY;
    if directory {
        flags |= libc::O_DIRECTORY;
    }
    options.read(true).custom_flags(flags);
    options
}

pub(super) fn access(dir: &Dir, output: bool) -> Checked<()> {
    // The O_RDONLY directory handle established read access. Looking up '.'
    // additionally requires search permission. Never create a probe file: the
    // actual download open remains authoritative for ACLs and read-only mounts.
    let meta = dir.symlink_metadata(".").map_err(|_| "permission")?;
    if output && meta.permissions().readonly() {
        return Err("permission");
    }
    Ok(())
}

pub(super) fn plain(meta: &Metadata) -> bool {
    !meta.is_symlink() && (!meta.is_file() || meta.nlink() == 1)
}

pub(super) fn matches(before: &Metadata, opened: &Metadata) -> bool {
    before.dev() == opened.dev() && before.ino() == opened.ino()
}

pub(super) fn id(file: &File, meta: &Metadata) -> Checked<(Id, u64)> {
    if meta.ino() == 0 {
        return Err("identity");
    }
    let id = Id {
        device: meta.dev(),
        index: meta.ino(),
        // Not every Unix filesystem exposes birth time. ctime cannot stand in
        // for it: creating any child would invalidate the directory grant.
        birth: if meta.is_dir() {
            crate::file_hash::directory_birth(file)
        } else {
            meta.created().ok().map(cap_std::time::SystemTime::into_std)
        },
    };
    Ok((id, meta.nlink()))
}

pub(super) fn changed(meta: &Metadata) -> (i64, i64) {
    (meta.ctime(), meta.ctime_nsec())
}
