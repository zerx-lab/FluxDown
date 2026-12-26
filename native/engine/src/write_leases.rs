//! 完成钩子与外部工具正在写入的路径登记：复用、搬移与哈希据此避让。

use crate::file_hash::FileIdentity;
use crate::file_hash::file_identity;
use crate::path_guard::canonicalize_lenient;
#[cfg(feature = "bt")]
use crate::path_guard::overlaps_protected_paths;
use crate::path_guard::paths_overlap;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

#[derive(Clone, Default)]
pub(crate) struct CompletionHookOutputs(Arc<CompletionHookState>);

#[derive(Default)]
pub(crate) struct CompletionHookState {
    paths: Mutex<Vec<Arc<Path>>>,
    tools: Mutex<Vec<Arc<ToolWriteScope>>>,
    finished: tokio::sync::Notify,
}

// Register before releasing the publication gate. Until the first actual
// conflict check, an uninspected scope prevents opportunistic reuse without
// walking the user's download tree.
pub(crate) struct ToolWriteScope {
    work: PathBuf,
    area: tokio::sync::OnceCell<Arc<ToolWriteArea>>,
}

impl ToolWriteScope {
    async fn inspect(&self) -> io::Result<&Arc<ToolWriteArea>> {
        self.area
            .get_or_try_init(|| async {
                let work = self.work.clone();
                tokio::task::spawn_blocking(move || ToolWriteArea::observe(work).map(Arc::new))
                    .await?
            })
            .await
    }
}

/// Relative tool arguments and implicit outputs stay under the working
/// directory. Also account for existing aliases that can write outside it.
pub(crate) struct ToolWriteArea {
    roots: Vec<PathBuf>,
    aliases: HashSet<FileIdentity>,
}

impl ToolWriteArea {
    fn observe(work: PathBuf) -> io::Result<Self> {
        let work = canonicalize_lenient(&work)?;
        let mut roots = vec![work.clone()];
        let mut aliases = HashSet::new();
        let mut directories = vec![work];
        let mut visited = HashSet::new();
        while let Some(dir) = directories.pop() {
            if !visited.insert(dir.clone()) {
                continue;
            }
            let entries = match fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                let metadata = entry.metadata()?;
                #[cfg(windows)]
                let is_alias = {
                    use std::os::windows::fs::MetadataExt as _;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                };
                #[cfg(not(windows))]
                let is_alias = metadata.is_symlink();
                // Track a file symlink's target path as well as its current
                // identity: a later publication could replace the target.
                // Unresolved aliases cannot be classified safely.
                let (path, metadata) = if is_alias {
                    let resolved = fs::canonicalize(path)?;
                    if !resolved.starts_with(&roots[0]) && !roots.contains(&resolved) {
                        roots.push(resolved.clone());
                    }
                    let metadata = fs::metadata(&resolved)?;
                    (resolved, metadata)
                } else {
                    (path, metadata)
                };
                if metadata.is_dir() {
                    directories.push(path);
                } else if let Some(identity) = file_identity(&path, &metadata, !is_alias)? {
                    aliases.insert(identity);
                }
            }
        }
        Ok(Self { roots, aliases })
    }

    pub(crate) async fn contains(self: &Arc<Self>, path: &Path) -> io::Result<bool> {
        self.conflicts(path, false).await
    }

    pub(crate) async fn overlaps(self: &Arc<Self>, path: &Path) -> io::Result<bool> {
        self.conflicts(path, true).await
    }

    fn overlaps_root(&self, path: &Path, descendants: bool) -> bool {
        self.roots
            .iter()
            .any(|root| path.starts_with(root) || descendants && root.starts_with(path))
    }

    async fn conflicts(self: &Arc<Self>, path: &Path, descendants: bool) -> io::Result<bool> {
        if self.overlaps_root(path, descendants) {
            return Ok(true);
        }
        let area = Arc::clone(self);
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            let path = canonicalize_lenient(&path)?;
            if area.overlaps_root(&path, descendants) {
                return Ok(true);
            }
            if area.aliases.is_empty() {
                return Ok(false);
            }
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(error) => return Err(error),
            };
            if descendants && metadata.is_dir() {
                let moving = Self::observe(path)?;
                return Ok(!area.aliases.is_disjoint(&moving.aliases));
            }
            Ok(file_identity(&path, &metadata, false)?
                .is_some_and(|identity| area.aliases.contains(&identity)))
        })
        .await?
    }
}

impl CompletionHookOutputs {
    pub(crate) fn protect(&self, path: PathBuf) -> CompletionHookOutput {
        let path = Arc::<Path>::from(path);
        self.0
            .paths
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(path.clone());
        CompletionHookOutput {
            path,
            state: self.0.clone(),
        }
    }

    pub(crate) fn protect_tool(&self, work: PathBuf) -> ToolWriteLease {
        let scope = Arc::new(ToolWriteScope {
            work,
            area: tokio::sync::OnceCell::new(),
        });
        self.0
            .tools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(scope.clone());
        ToolWriteLease {
            scope,
            state: self.0.clone(),
        }
    }

    // BT publication must distinguish actual conflicts from unrelated tools.
    // A tool can start during inspection, so recheck while holding the same
    // gate the bridge takes to register its lease.
    #[cfg(feature = "bt")]
    pub(crate) async fn lock_for_move<'a>(
        &self,
        gate: &'a tokio::sync::Mutex<()>,
    ) -> io::Result<tokio::sync::MutexGuard<'a, ()>> {
        loop {
            let publication = gate.lock().await;
            let finished = self.0.finished.notified();
            let pending = self
                .0
                .tools
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|scope| scope.area.get().is_none())
                .cloned();
            let Some(scope) = pending else {
                return Ok(publication);
            };
            drop(publication);
            if let Err(error) = scope.inspect().await {
                // If the tree is inaccessible, wait for the writer to retire
                // rather than guessing at aliases or failing an unrelated BT job.
                tracing::debug!(%error, "waiting for uninspectable plugin tool to finish");
                finished.await;
            }
        }
    }

    fn live_tools(&self) -> Vec<Arc<ToolWriteScope>> {
        self.0
            .tools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn live_paths(&self) -> Vec<Arc<Path>> {
        self.0
            .paths
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn hook_contains(&self, path: &Path) -> bool {
        for root in self.live_paths() {
            if paths_overlap(&root, path).await {
                return true;
            }
        }
        false
    }

    pub(crate) async fn contains(&self, path: &Path) -> bool {
        if self.hook_contains(path).await {
            return true;
        }
        for scope in self.live_tools() {
            let Some(area) = scope.area.get() else {
                return true;
            };
            if area.contains(path).await.unwrap_or(true) {
                return true;
            }
        }
        false
    }

    #[cfg(feature = "bt")]
    pub(crate) async fn overlaps(&self, path: &Path) -> bool {
        if overlaps_protected_paths(self.live_paths(), path).await {
            return true;
        }
        for scope in self.live_tools() {
            let Some(area) = scope.area.get() else {
                return true;
            };
            if area.overlaps(path).await.unwrap_or(true) {
                return true;
            }
        }
        false
    }

    pub(crate) async fn wait_for(&self, path: &Path) {
        loop {
            let finished = self.0.finished.notified();
            if !self.hook_contains(path).await && !self.inspect_tool_conflicts(path).await {
                return;
            }
            finished.await;
        }
    }

    // Hashing can inspect a live tool off-actor without taking the publication
    // gate. An unknown scope must not delay every hash until its tool exits.
    async fn inspect_tool_conflicts(&self, path: &Path) -> bool {
        for scope in self.live_tools() {
            if paths_overlap(&scope.work, path).await {
                return true;
            }
            let area = match scope.inspect().await {
                Ok(area) => area,
                Err(error) => {
                    tracing::debug!(%error, "waiting for uninspectable plugin tool to finish");
                    return true;
                }
            };
            if area.contains(path).await.unwrap_or(true) {
                return true;
            }
        }
        false
    }
}

pub(crate) struct CompletionHookOutput {
    path: Arc<Path>,
    state: Arc<CompletionHookState>,
}

impl Drop for CompletionHookOutput {
    fn drop(&mut self) {
        self.state
            .paths
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|path| !Arc::ptr_eq(path, &self.path));
        self.state.finished.notify_waiters();
    }
}

pub(crate) struct ToolWriteLease {
    scope: Arc<ToolWriteScope>,
    state: Arc<CompletionHookState>,
}

impl ToolWriteLease {
    pub(crate) async fn inspect(&self) -> io::Result<&Arc<ToolWriteArea>> {
        self.scope.inspect().await
    }
}

impl Drop for ToolWriteLease {
    fn drop(&mut self) {
        self.state
            .tools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|scope| !Arc::ptr_eq(scope, &self.scope));
        self.state.finished.notify_waiters();
    }
}
