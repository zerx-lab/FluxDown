use std::fs::File;
use std::path::{Component, Path, Prefix};

use cap_std::fs::{Metadata, MetadataExt, OpenOptions, OpenOptionsExt};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ADD_FILE, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_TRAVERSE,
};

use super::{Checked, Id};

pub(super) fn valid_path(path: &Path) -> bool {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return false;
    };
    // Exclude UNC, device namespaces, drive-relative and alternate stream paths.
    matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        && components.next() == Some(Component::RootDir)
        && components.all(|part| match part {
            Component::Normal(name) => name
                .to_str()
                .is_some_and(|text| !text.contains([':', '/']) && !text.ends_with([' ', '.'])),
            _ => false,
        })
}

pub(super) fn options(directory: bool, output: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    if directory {
        // No FILE_SHARE_DELETE while the parent is used for relative lookups.
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        if output {
            options.access_mode(FILE_GENERIC_READ | FILE_ADD_FILE | FILE_TRAVERSE);
        }
    } else {
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ);
    }
    options
}

pub(super) fn plain(meta: &Metadata) -> bool {
    meta.file_attributes()
        & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE | FILE_ATTRIBUTE_OFFLINE)
        == 0
}

pub(super) fn matches(before: &Metadata, opened: &Metadata) -> bool {
    before.creation_time() == opened.creation_time()
        && (before.is_dir()
            || (before.last_write_time() == opened.last_write_time()
                && before.file_size() == opened.file_size()))
}

pub(super) fn id(file: &File, meta: &Metadata) -> Checked<(Id, u64)> {
    let info = crate::file_hash::windows_file_info(file).map_err(|_| "permission")?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if index == 0 || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("identity");
    }
    let id = Id {
        device: u64::from(info.dwVolumeSerialNumber),
        index,
        birth: Some(meta.created().map_err(|_| "identity")?.into_std()),
    };
    Ok((id, u64::from(info.nNumberOfLinks)))
}
