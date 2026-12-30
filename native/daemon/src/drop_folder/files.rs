//! Descriptor-relative access only. The watcher is a wakeup, never a source of paths.
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use fluxdown_engine::drop_input::{DropLine, parse};
use fluxdown_engine::file_hash::{
    DirectoryMedia, directory_birth, directory_grant_token, directory_media,
    directory_volume_token, sha256_hex,
};
use rustix::fs::{Access, AtFlags, Dir, FileType, Mode, OFlags, accessat, open, openat, statat};
use rustix::io::Errno;

pub(super) type Checked<T> = Result<T, &'static str>;
const DIRECTORY: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC)
    .union(OFlags::RDONLY);
const MAX_TOTAL: u64 = 32 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Paths {
    pub input: PathBuf,
    pub output: PathBuf,
    pub data: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Id(u64, u64);

struct Root {
    file: File,
    id: Id,
    ancestors: Vec<Id>,
}

fn id(file: &File) -> Checked<Id> {
    let m = file.metadata().map_err(|_| "permission")?;
    Ok(Id(m.dev(), m.ino()))
}

fn root(path: &Path) -> Checked<Root> {
    if !path.is_absolute() || path.to_str().is_none() {
        return Err("identity");
    }
    let mut file = File::from(open("/", DIRECTORY, Mode::empty()).map_err(|_| "permission")?);
    let mut ancestors = Vec::new();
    for part in path.components().skip(1) {
        let Component::Normal(name) = part else {
            return Err("identity");
        };
        file = File::from(
            openat(&file, name, DIRECTORY, Mode::empty()).map_err(|e| match e {
                Errno::LOOP | Errno::NOTDIR => "identity",
                _ => "permission",
            })?,
        );
        ancestors.push(id(&file)?);
    }
    Ok(Root {
        file,
        id: *ancestors.last().ok_or("identity")?,
        ancestors,
    })
}

/// Linux before 5.8 has no `faccessat2`, and rustix can only emulate `EACCESS`
/// alone. A name swapped for a symlink between the caller's `NOFOLLOW` open and
/// this fallback can skew the answer, but contents are only read from descriptors
/// opened with `NOFOLLOW` and matched by device and inode.
fn check_access(mut access: impl FnMut(AtFlags) -> Result<(), Errno>) -> Result<(), Errno> {
    match access(AtFlags::EACCESS | AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOSYS) => access(AtFlags::EACCESS),
        result => result,
    }
}

fn require_read_only(dir: &File, name: &OsStr) -> Checked<()> {
    match check_access(|flags| accessat(dir, name, Access::WRITE_OK, flags)) {
        Err(Errno::ACCESS | Errno::ROFS | Errno::PERM) => Ok(()),
        _ => Err("permission"),
    }
}

pub(super) struct Grant {
    pub identity: String,
    pub legacy_identity: String,
    pub target: String,
    dir: File,
    device: u64,
    mounts: [Id; 3],
}

impl Paths {
    pub fn inspect(&self) -> Checked<Grant> {
        let input = root(&self.input)?;
        let output = root(&self.output)?;
        let data = root(&self.data.canonicalize().map_err(|_| "permission")?)?;
        for (a, b) in [(&input, &output), (&input, &data), (&output, &data)] {
            if a.ancestors.contains(&b.id) || b.ancestors.contains(&a.id) {
                return Err("identity");
            }
        }
        require_read_only(&input.file, OsStr::new("."))?;
        accessat(
            &input.file,
            ".",
            Access::READ_OK | Access::EXEC_OK,
            AtFlags::EACCESS,
        )
        .map_err(|_| "permission")?;
        accessat(
            &output.file,
            ".",
            Access::WRITE_OK | Access::EXEC_OK,
            AtFlags::EACCESS,
        )
        .map_err(|_| "permission")?;
        // A swapped FAT or exFAT disk can look identical to the authorized one, so its
        // grant covers a single attachment and must be renewed by the user afterwards.
        let attached = match directory_media(&input.file) {
            DirectoryMedia::Persistent => None,
            DirectoryMedia::Attached(token) => Some(token),
            DirectoryMedia::Unverifiable => return Err("identity"),
        };
        // Numbers that change with a remount would make this grant unusable.
        let token = |root: &Root| {
            directory_volume_token(&root.file).unwrap_or_else(|| {
                directory_grant_token(root.id.0, root.id.1, directory_birth(&root.file))
            })
        };
        let mut identity = sha256_hex(
            format!(
                "{:?}:{}:{:?}:{}",
                self.input,
                token(&input),
                self.output,
                token(&output)
            )
            .as_bytes(),
        );
        // Exact historical digest: do not drop the device for old grants.
        let mut legacy_identity = sha256_hex(
            format!(
                "{:?}:{:?}:{:?}:{:?}",
                self.input, input.id, self.output, output.id
            )
            .as_bytes(),
        );
        if let Some(token) = attached {
            identity = sha256_hex(format!("{identity}:{token}").as_bytes());
            legacy_identity.clone_from(&identity);
        }
        let target = sha256_hex(
            self.output
                .canonicalize()
                .map_err(|_| "identity")?
                .as_os_str()
                .as_bytes(),
        );
        Ok(Grant {
            identity,
            legacy_identity,
            target,
            dir: input.file,
            device: input.id.0,
            mounts: [input.id, output.id, data.id],
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Stamp {
    id: Id,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

fn stamp(file: &File) -> Checked<Stamp> {
    let m = file.metadata().map_err(|_| "permission")?;
    if !m.is_file() || m.nlink() != 1 {
        return Err("invalid");
    }
    Ok(Stamp {
        id: Id(m.dev(), m.ino()),
        len: m.len(),
        modified: (m.mtime(), m.mtime_nsec()),
        changed: (m.ctime(), m.ctime_nsec()),
    })
}

pub(super) struct Entry {
    pub name: OsString,
    pub label: String,
    pub stamps: Checked<(Stamp, Stamp)>,
    torrent: bool,
}

impl Grant {
    // Never carry a live read across a mount change even if its persisted
    // grant still matches. A new round can safely reopen the same directories.
    pub fn same_mounts(&self, other: &Self) -> bool {
        self.mounts == other.mounts
    }

    pub fn watch_identity(&self) -> (u64, u64) {
        (self.mounts[0].0, self.mounts[0].1)
    }

    fn regular(&self, name: &OsStr, limit: u64) -> Checked<(File, Stamp)> {
        let stat = statat(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|e| {
            if e == Errno::NOENT {
                "incomplete"
            } else {
                "permission"
            }
        })?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err("invalid");
        }
        let file = File::from(
            openat(
                &self.dir,
                name,
                OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC
                    | OFlags::NONBLOCK
                    | OFlags::NOCTTY,
                Mode::empty(),
            )
            .map_err(|_| "permission")?,
        );
        let s = stamp(&file)?;
        if s.id.0 != self.device
            || i128::from(stat.st_dev) != i128::from(s.id.0)
            || stat.st_ino != s.id.1
        {
            return Err("identity");
        }
        if s.len > limit {
            return Err("limit");
        }
        require_read_only(&self.dir, name)?;
        Ok((file, s))
    }

    pub fn entries(&self) -> Checked<Vec<Entry>> {
        let mut names = HashSet::new();
        for entry in Dir::read_from(&self.dir).map_err(|_| "permission")? {
            let entry = entry.map_err(|_| "permission")?;
            let name = entry.file_name().to_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            if names.len() >= 2048 {
                return Err("limit");
            }
            names.insert(OsStr::from_bytes(name).to_owned());
        }
        let mut entries = Vec::new();
        let mut total = 0;
        let mut pairs = 0;
        for name in &names {
            let bytes = name.as_bytes();
            let torrent = bytes.ends_with(b".torrent");
            if !torrent && !bytes.ends_with(b".txt") {
                continue;
            }
            let mut marker = name.clone();
            marker.push(".ready");
            let label = sha256_hex(bytes).chars().take(12).collect();
            let stamps = if names.contains(&marker) {
                pairs += 1;
                if pairs > 128 {
                    return Err("limit");
                }
                self.pair(name, torrent)
                    .map(|((_, data), (_, ready))| (data, ready))
            } else {
                Err("incomplete")
            };
            if let Ok((data, _)) = &stamps {
                total += data.len;
                if total > MAX_TOTAL {
                    return Err("limit");
                }
            }
            entries.push(Entry {
                name: name.clone(),
                label,
                stamps,
                torrent,
            });
        }
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    fn pair(&self, name: &OsStr, torrent: bool) -> Checked<((File, Stamp), (File, Stamp))> {
        let mut marker = name.to_owned();
        marker.push(".ready");
        Ok((
            self.regular(name, if torrent { 4 * 1024 * 1024 } else { 256 * 1024 })?,
            self.regular(&marker, 66)?,
        ))
    }

    pub fn read(&self, entry: &Entry) -> Checked<Vec<DropLine>> {
        let expected = entry.stamps.as_ref().map_err(|e| *e)?;
        let ((data, a), (marker, b)) = self.pair(&entry.name, entry.torrent)?;
        if a != expected.0 || b != expected.1 {
            return Err("incomplete");
        }
        let bytes = read_stable(data, &a)?;
        let ready = read_stable(marker, &b)?;
        let text = std::str::from_utf8(&ready).map_err(|_| "invalid")?;
        let text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text);
        if !sha256_hex(&bytes).eq_ignore_ascii_case(text) {
            return Err("incomplete");
        }
        let ((_, after), (_, published)) = self.pair(&entry.name, entry.torrent)?;
        if a != after || b != published {
            return Err("incomplete");
        }
        parse(bytes, entry.torrent)
    }
}

fn read_stable(file: File, expected: &Stamp) -> Checked<Vec<u8>> {
    let mut bytes = Vec::with_capacity(usize::try_from(expected.len).map_err(|_| "limit")?);
    let n = (&file)
        .take(expected.len + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "permission")?;
    if n as u64 != expected.len || stamp(&file)? != *expected {
        return Err("incomplete");
    }
    Ok(bytes)
}

#[cfg(test)]
#[test]
fn access_check_falls_back_only_when_the_syscall_is_missing() {
    let run = |first: Result<(), Errno>, second: Result<(), Errno>| {
        let mut calls = Vec::new();
        let result = check_access(|flags| {
            calls.push(flags);
            if calls.len() == 1 { first } else { second }
        });
        (result, calls)
    };
    let strict = AtFlags::EACCESS | AtFlags::SYMLINK_NOFOLLOW;
    for answer in [Ok(()), Err(Errno::ACCESS), Err(Errno::ROFS)] {
        assert_eq!(run(answer, Err(Errno::IO)), (answer, vec![strict]));
        assert_eq!(
            run(Err(Errno::NOSYS), answer),
            (answer, vec![strict, AtFlags::EACCESS])
        );
    }
}
