//! Local subscription snapshots. Only the filesystem anchor is opened with ambient
//! authority. Every subsequent lookup is a single component relative to a handle.
use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use cap_std::fs::{Dir, Metadata};
use sha2::{Digest, Sha256};

use crate::file_hash::DirectoryMedia;

#[cfg(unix)]
#[path = "subscription_folder/unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "subscription_folder/windows.rs"]
mod platform;
#[cfg(test)]
mod tests;

const MAX_ENTRIES: usize = 2048;
const MAX_DIRECTORIES: usize = 128;
const MAX_DEPTH: usize = 8;
const MAX_FILES: usize = 128;
const MAX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_LINKS: usize = 4096;
const QUIET: Duration = Duration::from_secs(1);

/// 盘换过也看不出来，不能授权自动导入。
const UNVERIFIABLE_VOLUME: &str = "folderVolumeUnsupported";

type Checked<T> = Result<T, &'static str>;

pub(crate) struct FolderFile {
    pub name: String,
    pub identity: String,
    pub revision: String,
    pub bytes: Vec<u8>,
    pub torrent: bool,
    pub nested: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Id {
    device: u64,
    index: u64,
    birth: Option<SystemTime>,
}

impl Id {
    fn aliases(self, other: Self) -> bool {
        // Birth time guards persisted identities against inode reuse. Do not
        // rely on it to prove disjointness (it is mutable on Windows).
        self.device == other.device && self.index == other.index
    }

    fn token(self) -> String {
        let birth = self.birth.map(timestamp);
        format!("{}:{}:{birth:?}", self.device, self.index)
    }

    fn grant_token(self) -> String {
        crate::file_hash::directory_grant_token(self.device, self.index, self.birth)
    }
}

fn timestamp(time: SystemTime) -> i128 {
    let (sign, elapsed) = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(elapsed) => (1, elapsed),
        Err(error) => (-1, error.duration()),
    };
    sign * (i128::from(elapsed.as_secs()) * 1_000_000_000 + i128::from(elapsed.subsec_nanos()))
}

struct Root {
    dir: Dir,
    id: Id,
    ancestors: Vec<Id>,
}

fn open_dir(
    parent: &Dir,
    name: &std::ffi::OsStr,
    before: &Metadata,
    output: bool,
) -> Checked<(Dir, Id)> {
    if !before.is_dir() || !platform::plain(before) {
        return Err("identity");
    }
    let file = parent
        .open_with(name, &platform::options(true, output))
        .map_err(|_| "permission")?
        .into_std();
    let meta = Metadata::from_file(&file).map_err(|_| "permission")?;
    if !meta.is_dir() || !platform::plain(&meta) || !platform::matches(before, &meta) {
        return Err("identity");
    }
    let id = platform::id(&file, &meta)?.0;
    Ok((Dir::from_std_file(file), id))
}

fn root(path: &Path, output: bool) -> Checked<Root> {
    if !path.is_absolute() || path.to_str().is_none() || !platform::valid_path(path) {
        return Err("identity");
    }
    let anchor = path.ancestors().last().ok_or("identity")?;
    let mut dir =
        Dir::open_ambient_dir(anchor, cap_std::ambient_authority()).map_err(|_| "permission")?;
    let mut parts = path
        .strip_prefix(anchor)
        .map_err(|_| "identity")?
        .components()
        .peekable();
    let mut ancestors = Vec::new();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err("identity");
        };
        let before = dir.symlink_metadata(name).map_err(|_| "permission")?;
        let (child, id) = open_dir(&dir, name, &before, output && parts.peek().is_none())?;
        if ancestors.iter().any(|other| id.aliases(*other)) {
            return Err("identity");
        }
        ancestors.push(id);
        dir = child;
    }
    let id = *ancestors.last().ok_or("identity")?;
    #[cfg(unix)]
    platform::access(&dir, output)?;
    Ok(Root { dir, id, ancestors })
}

pub(crate) struct GrantTokens {
    pub current: String,
    /// `None` when an old grant must never upgrade without the user.
    pub legacy: Option<String>,
    /// The input is on a disk whose replacement only shows in its attachment
    /// number: after a remount the user has to confirm the grant again.
    pub removable: bool,
}

/// Simulated attachment numbers by path; tests cannot mount a FAT disk.
#[cfg(test)]
pub(crate) static TEST_MEDIA: std::sync::Mutex<std::collections::BTreeMap<PathBuf, String>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn media(path: &Path, dir: &Dir) -> Checked<Option<String>> {
    #[cfg(test)]
    if let Ok(media) = TEST_MEDIA.lock()
        && let Some(token) = media.get(path)
    {
        return Ok(Some(token.clone()));
    }
    let _path = path;
    let file = dir.try_clone().map_err(|_| "permission")?.into_std_file();
    match crate::file_hash::directory_media(&file) {
        DirectoryMedia::Persistent => Ok(None),
        DirectoryMedia::Attached(token) => Ok(Some(token)),
        DirectoryMedia::Unverifiable => Err(UNVERIFIABLE_VOLUME),
    }
}

/// Stands in for the numbers of a directory on a disk that does not keep them.
fn volume(path: &Path, dir: &Dir) -> Checked<Option<String>> {
    #[cfg(test)]
    if TEST_MEDIA
        .lock()
        .is_ok_and(|media| media.contains_key(path))
    {
        return Ok(Some("filesystem:test".to_owned()));
    }
    let _path = path;
    let file = dir.try_clone().map_err(|_| "permission")?.into_std_file();
    Ok(crate::file_hash::directory_volume_token(&file))
}

fn inspect(input: &Path, output: &Path, data: &Path) -> Checked<(Root, GrantTokens)> {
    let mut source = root(input, false)?;
    let target = root(output, true)?;
    let state = root(data, false)?;
    for (a, b) in [(&source, &target), (&source, &state), (&target, &state)] {
        if a.ancestors.iter().any(|id| id.aliases(b.id))
            || b.ancestors.iter().any(|id| id.aliases(a.id))
        {
            return Err("identity");
        }
    }
    // Only the input decides what gets imported. Where numbers do not survive a
    // remount, every root is matched by path and filesystem instead, so that a
    // remounted download disk needs no confirmation.
    let attached = media(input, &source.dir)?;
    let mut digest = Sha256::new();
    let mut legacy = Sha256::new();
    for (path, root) in [(input, &source), (output, &target), (data, &state)] {
        digest.update(path.as_os_str().as_encoded_bytes());
        digest.update([0]);
        digest.update(volume(path, &root.dir)?.unwrap_or_else(|| root.id.grant_token()));
        digest.update([0]);

        // Match the previous digest exactly, including its original metadata
        // created() result (which on musl may differ from statx BTIME).
        let meta = root.dir.dir_metadata().map_err(|_| "permission")?;
        let old = Id {
            birth: meta.created().ok().map(cap_std::time::SystemTime::into_std),
            ..root.id
        };
        legacy.update(path.as_os_str().as_encoded_bytes());
        legacy.update([0]);
        legacy.update(old.token());
        legacy.update([0]);
    }
    if let Some(token) = &attached {
        digest.update(token);
    }
    // A same-device alias below the grant must not lead back to a protected
    // root or to one of its ancestors.
    source.ancestors.extend(target.ancestors);
    source.ancestors.extend(state.ancestors);
    Ok((
        source,
        GrantTokens {
            current: hex::encode(digest.finalize()),
            legacy: attached.is_none().then(|| hex::encode(legacy.finalize())),
            removable: attached.is_some(),
        },
    ))
}

pub(crate) fn identities(input: &Path, output: &Path, data: &Path) -> Result<GrantTokens, String> {
    Ok(inspect(input, output, data)?.1)
}

#[cfg(test)]
pub(crate) fn identity(input: &Path, output: &Path, data: &Path) -> Result<String, String> {
    Ok(identities(input, output, data)?.current)
}

#[derive(Eq, PartialEq)]
struct Stamp {
    id: Id,
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

fn stamp(file: &File, meta: &Metadata, device: u64) -> Checked<Option<Stamp>> {
    if !meta.is_file() || !platform::plain(meta) {
        return Ok(None);
    }
    let (id, links) = platform::id(file, meta)?;
    if links != 1 || id.device != device {
        return Ok(None);
    }
    Ok(Some(Stamp {
        id,
        size: meta.len(),
        modified: meta.modified().map_err(|_| "permission")?.into_std(),
        #[cfg(unix)]
        changed: platform::changed(meta),
    }))
}

fn lookup_error(error: io::Error) -> &'static str {
    if transient(&error) {
        "unstable"
    } else {
        "permission"
    }
}

fn open(dir: &Dir, device: u64, name: &str, before: &Metadata) -> Checked<Option<(File, Stamp)>> {
    if !before.is_file() || !platform::plain(before) {
        return Ok(None);
    }
    let file = dir
        .open_with(name, &platform::options(false, false))
        .map_err(lookup_error)?
        .into_std();
    let meta = Metadata::from_file(&file).map_err(|_| "permission")?;
    if !platform::matches(before, &meta) {
        return Err("unstable");
    }
    Ok(stamp(&file, &meta, device)?.map(|stamp| (file, stamp)))
}

fn transient(error: &io::Error) -> bool {
    #[cfg(windows)]
    if error.raw_os_error() == Some(32) {
        // ERROR_SHARING_VIOLATION: a writer hasn't closed the file yet.
        return true;
    }
    error.kind() == io::ErrorKind::NotFound
}

#[derive(Eq, PartialEq)]
struct Candidate {
    directory: usize,
    name: String,
    stamp: Stamp,
    torrent: bool,
}

#[derive(Eq, PartialEq)]
struct DirectoryState {
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

fn directory_state(dir: &Dir) -> Checked<DirectoryState> {
    let meta = dir.dir_metadata().map_err(|_| "permission")?;
    if !meta.is_dir() || !platform::plain(&meta) {
        return Err("identity");
    }
    Ok(DirectoryState {
        modified: meta.modified().map_err(|_| "permission")?.into_std(),
        #[cfg(unix)]
        changed: platform::changed(&meta),
    })
}

#[derive(Eq, PartialEq)]
struct Directory {
    path: PathBuf,
    id: Id,
    depth: usize,
    state: DirectoryState,
}

impl Directory {
    fn new(handle: &Dir, path: PathBuf, id: Id, depth: usize) -> Checked<Self> {
        let state = directory_state(handle)?;
        Ok(Self {
            path,
            id,
            depth,
            state,
        })
    }
}

#[derive(Eq, PartialEq)]
struct Snapshot {
    directories: Vec<Directory>,
    files: Vec<Candidate>,
}

struct Tree {
    snapshot: Snapshot,
    handles: Vec<Dir>,
}

impl Tree {
    fn check_directories(&self) -> Checked<()> {
        for (dir, handle) in self.snapshot.directories.iter().zip(&self.handles) {
            if directory_state(handle)? != dir.state {
                return Err("unstable");
            }
        }
        Ok(())
    }

    fn reopen(&self, directory: usize, name: &str) -> Checked<Option<(File, Stamp)>> {
        let handle = &self.handles[directory];
        let before = handle.symlink_metadata(name).map_err(lookup_error)?;
        open(
            handle,
            self.snapshot.directories[directory].id.device,
            name,
            &before,
        )
    }
}

fn names(dir: &Dir, remaining: &mut usize) -> Checked<Vec<String>> {
    let mut names = Vec::new();
    for entry in dir.entries().map_err(|_| "permission")? {
        *remaining = remaining.checked_sub(1).ok_or("limit")?;
        let Ok(name) = entry.map_err(lookup_error)?.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.')
            || name.contains(['/', '\\', ':'])
            || name.chars().any(char::is_control)
            || (cfg!(windows) && name.ends_with([' ', '.']))
        {
            continue;
        }
        names.push(name);
    }
    names.sort_unstable();
    Ok(names)
}

fn snapshot(root: Root, input: &Path, recursive: bool) -> Checked<Tree> {
    let mut directories = vec![Directory::new(&root.dir, input.to_owned(), root.id, 0)?];
    let mut handles = vec![root.dir];
    let mut files = Vec::new();
    let mut remaining = MAX_ENTRIES;
    let mut total = 0;
    // Breadth first, sorted within each parent: existing root files always win
    // when a child announces the same item.
    let mut index = 0;
    while index < directories.len() {
        for name in names(&handles[index], &mut remaining)? {
            let dir = &directories[index];
            let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
            let torrent = ext.eq_ignore_ascii_case("torrent");
            let supported = torrent || ext.eq_ignore_ascii_case("txt");
            if !recursive && !supported {
                continue;
            }
            let before = handles[index]
                .symlink_metadata(&name)
                .map_err(lookup_error)?;
            if recursive && before.is_dir() && platform::plain(&before) {
                if directories.len() >= MAX_DIRECTORIES || dir.depth >= MAX_DEPTH {
                    return Err("limit");
                }
                let (handle, id) = open_dir(&handles[index], name.as_ref(), &before, false)?;
                if id.device != root.id.device
                    || root.ancestors.iter().any(|other| id.aliases(*other))
                    || directories.iter().any(|other| id.aliases(other.id))
                {
                    return Err("identity");
                }
                directories.push(Directory::new(
                    &handle,
                    dir.path.join(name),
                    id,
                    dir.depth + 1,
                )?);
                handles.push(handle);
                continue;
            }
            if !supported {
                continue;
            }
            let Some((_, stamp)) = open(&handles[index], dir.id.device, &name, &before)? else {
                continue;
            };
            let limit = if torrent { 4 * 1024 * 1024 } else { 256 * 1024 };
            if stamp.size == 0 || stamp.size > limit {
                continue;
            }
            total += stamp.size;
            if total > MAX_BYTES || files.len() >= MAX_FILES {
                return Err("limit");
            }
            files.push(Candidate {
                directory: index,
                name,
                stamp,
                torrent,
            });
        }
        index += 1;
    }
    let tree = Tree {
        snapshot: Snapshot { directories, files },
        handles,
    };
    tree.check_directories()?;
    Ok(tree)
}

fn read_stable(tree: &Tree, candidate: Candidate) -> Checked<Option<FolderFile>> {
    let Candidate {
        directory,
        name,
        stamp: expected,
        torrent,
    } = candidate;
    let Some((file, current)) = tree.reopen(directory, &name)? else {
        return Ok(None);
    };
    if expected != current {
        return Ok(None);
    }
    let len = usize::try_from(current.size).map_err(|_| "limit")?;
    let mut bytes = Vec::with_capacity(len + 1);
    (&file)
        .take(current.size + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "permission")?;
    let after = Metadata::from_file(&file).map_err(|_| "permission")?;
    if bytes.len() != len
        || stamp(&file, &after, current.id.device)?.as_ref() != Some(&current)
        || tree
            .reopen(directory, &name)?
            .is_none_or(|(_, last)| last != current)
    {
        return Ok(None);
    }
    let revision = format!("{}:{}", len, timestamp(current.modified));
    Ok(Some(FolderFile {
        name,
        identity: current.id.token(),
        revision,
        bytes,
        torrent,
        nested: directory != 0,
    }))
}

pub(crate) fn scan(
    input: &Path,
    output: &Path,
    data: &Path,
    expected: &str,
    recursive: bool,
) -> Result<(Vec<FolderFile>, Vec<PathBuf>), String> {
    let (root, token) = inspect(input, output, data)?;
    if token.current != expected {
        return Err("identity".into());
    }
    let live = root.ancestors.clone();
    let first = snapshot(root, input, recursive)?.snapshot;
    let observe = || -> Checked<Tree> {
        let (root, token) = inspect(input, output, data)?;
        if token.current != expected {
            return Err("identity");
        }
        if root.ancestors != live {
            return Err("unstable");
        }
        snapshot(root, input, recursive)
    };
    if !first.files.is_empty() {
        // One quiet window for all candidates, without locking individual files.
        std::thread::sleep(QUIET);
    }
    let mut tree = observe()?;
    if first != tree.snapshot {
        return Err("unstable".into());
    }
    drop(first);
    let mut result = Vec::with_capacity(tree.snapshot.files.len());
    let mut links = 0;
    for candidate in std::mem::take(&mut tree.snapshot.files) {
        let Some(file) = read_stable(&tree, candidate)? else {
            return Err("unstable".into());
        };
        if !file.torrent {
            let lines = file
                .bytes
                .split(|b| *b == b'\n')
                .filter(|line| !line.is_empty() && *line != b"\r")
                .count();
            if lines > 256 {
                continue;
            }
            links += lines;
            if links > MAX_LINKS {
                return Err("limit".into());
            }
        }
        result.push(file);
    }
    tree.check_directories()?;
    let (root, token) = inspect(input, output, data)?;
    if token.current != expected {
        return Err("identity".into());
    }
    if root.ancestors != live {
        return Err("unstable".into());
    }
    let paths = tree
        .snapshot
        .directories
        .into_iter()
        .map(|dir| dir.path)
        .collect();
    Ok((result, paths))
}
