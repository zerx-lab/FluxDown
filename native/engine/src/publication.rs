//! 发布产物期间的占用凭证与硬链接判断。

use crate::db::{Db, EDIT_JOURNAL_PREFIX};
use crate::path_guard::canonicalize_lenient;
use crate::path_guard::paths_overlap;
use crate::path_guard::task_target_path;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

/// A disk worker's exclusive access against new reuse links until a file
/// publication, destructive operation, or its rollback is committed.
pub(crate) struct ReusePublication<'a> {
    db: &'a Db,
    _guard: tokio::sync::MutexGuard<'a, ()>,
}

impl<'a> ReusePublication<'a> {
    pub(crate) async fn lock(db: &'a Db) -> Self {
        Self {
            db,
            _guard: db.lock_reuse_publication().await,
        }
    }

    /// Register the actual name before releasing the publication lock. Keeping
    /// the returned path alive protects just that file during a lengthy remux.
    pub(crate) fn protect_intermediate(&self, path: PathBuf) -> Arc<Path> {
        self.db.intermediate_outputs.protect(path)
    }

    pub(crate) async fn is_protected(&self, path: &Path) -> bool {
        self.is_protected_except(path, None).await
    }

    pub(crate) async fn is_protected_except(&self, path: &Path, own: Option<&Arc<Path>>) -> bool {
        self.db
            .intermediate_outputs
            .contains_except(path, own)
            .await
            || self.is_moving(path).await
            || is_linked_path(self.db, path, &[]).await
    }

    pub(crate) async fn is_moving(&self, path: &Path) -> bool {
        self.db.is_bt_move_path(path).await
    }

    pub(crate) async fn ensure_not_moving(&self, path: &Path) -> std::io::Result<()> {
        if self.is_moving(path).await {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                format!("a BT storage move is in progress at {}", path.display()),
            ));
        }
        Ok(())
    }

    pub(crate) async fn remove_unlinked_file(&self, path: &Path) -> std::io::Result<()> {
        if self.is_protected(path).await {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "file is used by another download",
            ));
        }
        tokio::fs::remove_file(path).await
    }
}

/// Fail closed for destructive operations. Compare on the actual file system
/// so a linked path cannot be removed through another spelling or its parent.
pub(crate) async fn is_linked_path(db: &Db, path: &Path, exclude: &[String]) -> bool {
    let links = match db.reused_file_paths().await {
        Ok(links) => links,
        Err(error) => {
            tracing::warn!(%error, "could not check for references to an existing download");
            return true;
        }
    };
    linked_path_in(&links, path, exclude).await
}

pub(crate) async fn linked_path_in(
    links: &[(String, String, String)],
    path: &Path,
    exclude: &[String],
) -> bool {
    for (id, dir, name) in links {
        if !exclude.contains(id)
            && let Some(link) = task_target_path(dir, name)
            && paths_overlap(path, &link).await
        {
            return true;
        }
    }
    false
}

/// 改路径日志里与占用判断有关的部分：每个文件的旧位置与新位置。
#[derive(serde::Deserialize)]
struct EditedPaths {
    pairs: Vec<(PathBuf, PathBuf)>,
}

/// Check journals while holding the publication gate, before leasing paths
/// that will remain in use after the gate is released.
pub(crate) async fn ensure_no_path_edits<'a>(
    db: &Db,
    paths: impl Iterator<Item = &'a Path>,
) -> Result<(), String> {
    let edits = db
        .list_config_with_prefix(EDIT_JOURNAL_PREFIX)
        .await
        .map_err(|error| format!("cannot check file relocations: {error}"))?;
    if edits.is_empty() {
        return Ok(());
    }
    let paths: Vec<_> = paths.map(Path::to_owned).collect();
    tokio::task::spawn_blocking(move || {
        let paths: Vec<_> = paths
            .into_iter()
            .map(|path| {
                let resolved = canonicalize_lenient(&path).ok();
                (path, resolved)
            })
            .collect();
        let overlap = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
        for (_, raw) in edits {
            let plan: EditedPaths = serde_json::from_str(&raw)
                .map_err(|_| "invalid file relocation journal".to_owned())?;
            for target in plan.pairs.iter().flat_map(|(from, to)| [from, to]) {
                let resolved = canonicalize_lenient(target).ok();
                for (path, resolved_path) in &paths {
                    if overlap(path, target)
                        || resolved
                            .as_ref()
                            .zip(resolved_path.as_ref())
                            .is_some_and(|(target, path)| overlap(path, target))
                    {
                        return Err(format!("file operations are busy at {}", path.display()));
                    }
                }
            }
        }
        Ok(())
    })
    .await
    .map_err(|error| format!("cannot check file relocations: {error}"))?
}
