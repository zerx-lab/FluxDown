//! 路径安全判断：重叠、受保护路径、临时文件后缀与目录创建。

use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;

/// Paths that an in-flight disk operation can still remove or rewrite.
#[derive(Default)]
pub(crate) struct IntermediateOutputs(Mutex<Vec<Weak<Path>>>);

impl IntermediateOutputs {
    pub(crate) fn protect(&self, path: PathBuf) -> Arc<Path> {
        let path: Arc<Path> = path.into();
        self.register(std::iter::once(Arc::downgrade(&path)));
        path
    }

    /// Register a batch with one prune and one mutex acquisition.
    #[cfg(feature = "bt")]
    pub(crate) fn protect_many(&self, paths: Vec<PathBuf>) -> Vec<Arc<Path>> {
        let paths: Vec<_> = paths.into_iter().map(Arc::<Path>::from).collect();
        self.register(paths.iter().map(Arc::downgrade));
        paths
    }

    fn register(&self, new_paths: impl Iterator<Item = Weak<Path>>) {
        let mut paths = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        paths.retain(|path| path.strong_count() != 0);
        paths.extend(new_paths);
    }

    pub(crate) fn has_live_paths(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|path| path.strong_count() != 0)
    }

    pub(crate) fn live_paths(&self) -> Vec<Arc<Path>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }

    pub(crate) async fn contains(&self, path: &Path) -> bool {
        self.contains_except(path, None).await
    }

    pub(crate) async fn contains_except(&self, path: &Path, own: Option<&Arc<Path>>) -> bool {
        let paths = self.live_paths();
        for protected in paths {
            if own.is_some_and(|own| Arc::ptr_eq(own, &protected)) {
                continue;
            }
            if paths_overlap(&protected, path).await {
                return true;
            }
        }
        false
    }

    /// Unlike `contains`, also protect deletion or relocation of an ancestor.
    /// A not-yet-created destination can still be reached through aliases.
    pub(crate) async fn overlaps(&self, path: &Path) -> bool {
        overlaps_protected_paths(self.live_paths(), path).await
    }
}

pub(crate) async fn overlaps_protected_paths(paths: Vec<Arc<Path>>, path: &Path) -> bool {
    if paths.is_empty() {
        return false;
    }
    let overlap = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
    if paths.iter().any(|root| overlap(root, path)) {
        return true;
    }
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let Ok(path) = canonicalize_lenient(&path) else {
            return false;
        };
        paths
            .iter()
            .any(|root| canonicalize_lenient(root).is_ok_and(|root| overlap(&root, &path)))
    })
    .await
    .unwrap_or(true)
}

/// Resolve the nearest existing ancestor when the leaf does not exist yet.
pub(crate) fn canonicalize_lenient(path: &Path) -> std::io::Result<PathBuf> {
    let mut rest = Vec::new();
    let mut current = path;
    loop {
        match fs::canonicalize(current) {
            Ok(mut resolved) => {
                for component in rest.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (current.parent(), current.file_name()) else {
                    return Err(error);
                };
                rest.push(name.to_os_string());
                current = parent;
            }
            Err(error) => return Err(error),
        }
    }
}

/// `root` can be the containing directory of a reused file (e.g. a BT artifact).
pub(crate) async fn paths_overlap(root: &Path, file: &Path) -> bool {
    if root == file || file.starts_with(root) {
        return true;
    }
    let Ok(root) = tokio::fs::canonicalize(root).await else {
        return false;
    };
    tokio::fs::canonicalize(file)
        .await
        .is_ok_and(|file| file.starts_with(root))
}

/// 文件跟踪：构造 completed 任务的目标磁盘路径。`file_name` 为空或不安全
/// （未命名 magnet、路径穿越等）时返回 `None`——无法可靠判定存在性，跳过。
pub(crate) fn task_target_path(save_dir: &str, file_name: &str) -> Option<PathBuf> {
    if file_name.is_empty() || !is_safe_file_name(file_name) {
        return None;
    }
    Some(PathBuf::from(save_dir).join(file_name))
}

/// Returns true only when `name` is safe to join onto a base directory for
/// deletion purposes.  Rejects every value that would make `save_dir.join(name)`
/// resolve to anything other than a direct child of `save_dir`:
///   1. empty string    → `save_dir.join("")` == `save_dir` itself
///   2. absolute path    → `PathBuf::join` silently replaces `save_dir` entirely
///   3. `..` component    → path traversal that escapes `save_dir`
///   4. `.` (CurDir)      → `save_dir.join(".")` normalises back to `save_dir`,
///      so `name == "."` would target the save directory
///      itself (e.g. the user's Downloads folder).  Without
///      this guard the BT delete path could `remove_dir_all`
///      the entire save directory.
///   5. Windows `Prefix`  → drive-relative names like `C:foo` would replace the
///      `save_dir` drive component.
pub(crate) fn is_safe_file_name(name: &str) -> bool {
    use std::path::Component;
    if name.is_empty() {
        return false;
    }
    let p = std::path::Path::new(name);
    !p.is_absolute()
        && !p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir
                    | Component::RootDir
                    | Component::CurDir
                    | Component::Prefix(_)
            )
        })
}

/// Temporary file extension used during download (like Chrome's `.crdownload`).
/// The file is renamed to the final name only after all data is verified.
pub const TEMP_EXT: &str = ".fdownloading";

/// Ensure that an output directory exists, preserving the original IO kind
/// while adding the directory and operation to the error message.
pub(crate) async fn ensure_dir(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|source| with_output_context("create output directory", dir, source))
}

/// Ensure the parent directory for an output path exists.
pub(crate) async fn ensure_parent(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    ensure_dir(parent).await
}

pub(crate) fn file_name(path: &Path) -> io::Result<&str> {
    path.file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid output file name"))
}

pub(crate) async fn regular_file_bytes(path: &Path) -> io::Result<Option<i64>> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_file() => Ok(i64::try_from(metadata.len()).ok()),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(any(feature = "bt", test))]
/// Synchronous counterpart used by blocking protocol completion paths.
pub(crate) fn ensure_dir_sync(dir: &Path) -> io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)
        .map_err(|source| with_output_context("create output directory", dir, source))
}

pub(crate) fn with_output_context(operation: &str, path: &Path, source: io::Error) -> io::Error {
    io::Error::new(
        source.kind(),
        format!("{operation} '{}': {source}", path.display()),
    )
}
