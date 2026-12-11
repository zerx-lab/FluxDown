//! Publish relocated task files without overwriting targets or removing the old copy before commit.
#[cfg(feature = "bt")]
use crate::bt_downloader::{FlatCompletionPaths, FlatFileStamp};
use crate::db::Db;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
#[cfg(feature = "bt")]
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

pub(crate) const JOURNAL_PREFIX: &str = "task_edit_move_";

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct MovePlan {
    pub task_id: String,
    pub old_dir: String,
    pub old_name: String,
    pub new_dir: String,
    pub new_name: String,
    pub pairs: Vec<(PathBuf, PathBuf)>,
    pub created: Vec<PathBuf>,
    #[cfg(feature = "bt")]
    #[serde(default, skip_serializing_if = "FlatEditCopies::is_empty")]
    pub flat: FlatEditCopies,
}

#[cfg(feature = "bt")]
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct FlatEditCopies {
    #[serde(skip)]
    names: HashSet<String>,
    files: BTreeMap<PathBuf, FlatEditFile>,
}

#[cfg(feature = "bt")]
#[derive(Serialize, Deserialize)]
struct FlatEditFile {
    source: FlatFileStamp,
    target: FlatFileStamp,
}

#[cfg(feature = "bt")]
impl FlatEditCopies {
    pub(crate) fn new(names: HashSet<String>) -> Self {
        Self {
            names,
            ..Default::default()
        }
    }

    fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Derive the replacement from the open-handle proof recorded by publication,
    /// not from an arbitrary file now present at the new path.
    pub(crate) async fn replacement(
        &self,
        db: &Db,
        task_id: &str,
    ) -> Result<Option<(String, String, String)>, String> {
        if self.is_empty() {
            return Ok(None);
        }
        let key = format!("bt_completion_flat_{task_id}");
        let old = db
            .get_config(&key)
            .await
            .map_err(|e| format!("{e:#}"))?
            .ok_or("missing flat torrent ownership journal")?;
        let mut journal: FlatCompletionPaths = serde_json::from_str(&old)
            .map_err(|e| format!("flat torrent ownership journal: {e}"))?;
        for (path, file) in &self.files {
            let stamp = owned_stamp(path, &file.target)
                .await?
                .ok_or("published flat torrent target changed")?;
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("invalid flat torrent target name")?;
            journal
                .replace_edit_owner(name, &file.source, stamp)
                .map_err(|e| e.to_string())?;
        }
        let new = serde_json::to_string(&journal).map_err(|e| e.to_string())?;
        Ok(Some((key, old, new)))
    }
}

impl MovePlan {
    pub fn key(&self) -> String {
        format!("{JOURNAL_PREFIX}{}", self.task_id)
    }

    async fn save(&self, db: &Db) -> Result<(), String> {
        let raw = serde_json::to_string(self).map_err(|e| format!("move journal: {e}"))?;
        db.set_config(&self.key(), &raw)
            .await
            .map_err(|e| format!("move journal: {e:#}"))
    }

    /// The old files remain authoritative until the metadata transaction succeeds.
    pub async fn publish(&mut self, db: &Db, cancel: &CancellationToken) -> Result<(), String> {
        self.publish_with(
            db,
            cancel,
            #[cfg(feature = "bt")]
            false,
        )
        .await
    }

    #[cfg(all(test, feature = "bt"))]
    pub(crate) async fn publish_copy(
        &mut self,
        db: &Db,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.publish_with(db, cancel, true).await
    }

    async fn publish_with(
        &mut self,
        db: &Db,
        cancel: &CancellationToken,
        #[cfg(feature = "bt")] force_copy: bool,
    ) -> Result<(), String> {
        if self.pairs.is_empty() {
            return Ok(());
        }
        for (_, target) in &self.pairs {
            if tokio::fs::try_exists(target)
                .await
                .map_err(|e| format!("move: {e}"))?
            {
                return Err("target-exists".into());
            }
        }
        self.save(db).await?;
        tokio::fs::create_dir_all(&self.new_dir)
            .await
            .map_err(|e| format!("move: {e}"))?;
        for (source, target) in &self.pairs {
            if cancel.is_cancelled() {
                return Err("edit-cancelled".into());
            }
            #[cfg(feature = "bt")]
            if source
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| self.flat.names.contains(name))
            {
                let (file, input, output) =
                    create_flat_destination(source, target, force_copy).await?;
                self.flat.files.insert(target.clone(), file);
                self.created.push(target.clone());
                self.save(db).await?;
                if let Some(output) = output {
                    tokio::select! {
                        () = cancel.cancelled() => return Err("edit-cancelled".into()),
                        result = copy_open_file(input, output) => result?,
                    }
                }
                continue;
            }
            let meta = tokio::fs::symlink_metadata(source)
                .await
                .map_err(|e| format!("move: {e}"))?;
            if meta.is_dir() {
                tokio::fs::create_dir(target)
                    .await
                    .map_err(|e| format!("move: {e}"))?;
                self.created.push(target.clone());
                self.save(db).await?;
                copy_directory(source, target, cancel).await?;
            } else {
                let output = create_destination(source, target).await?;
                self.created.push(target.clone());
                self.save(db).await?;
                if let Some(output) = output {
                    tokio::select! {
                        () = cancel.cancelled() => return Err("edit-cancelled".into()),
                        result = copy_file(source, output) => result?,
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn rollback(&self, db: &Db) -> Result<(), String> {
        for target in self.created.iter().rev() {
            #[cfg(feature = "bt")]
            if let Some(file) = self.flat.files.get(target)
                && owned_stamp(target, &file.target).await?.is_none()
            {
                continue;
            }
            match remove_entry(target).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("move rollback: {e}")),
            }
        }
        db.delete_config(&self.key())
            .await
            .map_err(|e| format!("move rollback journal: {e:#}"))
    }

    pub async fn clean_sources(&self, db: &Db) -> Result<(), String> {
        for (source, _target) in &self.pairs {
            #[cfg(feature = "bt")]
            if let Some(file) = self.flat.files.get(_target) {
                if owned_stamp(source, &file.source).await?.is_none() {
                    continue;
                }
                if owned_stamp(_target, &file.target).await?.is_none() {
                    return Err("move source cleanup: published flat torrent target changed".into());
                }
            }
            match remove_entry(source).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("move source cleanup: {e}")),
            }
        }
        db.delete_config(&self.key())
            .await
            .map_err(|e| format!("move cleanup journal: {e:#}"))
    }
}

pub(crate) async fn recover(db: &Db) -> Result<(), String> {
    for (_, raw) in db
        .list_config_with_prefix(JOURNAL_PREFIX)
        .await
        .map_err(|e| format!("move recovery: {e:#}"))?
    {
        let plan: MovePlan =
            serde_json::from_str(&raw).map_err(|_| "invalid task relocation journal")?;
        let task = db
            .load_task_by_id(&plan.task_id)
            .await
            .map_err(|e| format!("move recovery: {e:#}"))?;
        if task.is_some_and(|t| t.save_dir == plan.new_dir && t.file_name == plan.new_name) {
            plan.clean_sources(db).await?;
        } else {
            plan.rollback(db).await?;
        }
    }
    Ok(())
}

async fn remove_entry(path: &std::path::Path) -> Result<(), std::io::Error> {
    let meta = tokio::fs::symlink_metadata(path).await?;
    if meta.is_dir() {
        tokio::fs::remove_dir_all(path).await
    } else {
        tokio::fs::remove_file(path).await
    }
}

#[cfg(feature = "bt")]
async fn owned_stamp(path: &Path, owner: &FlatFileStamp) -> Result<Option<FlatFileStamp>, String> {
    let path = path.to_owned();
    let stamp = tokio::task::spawn_blocking(move || FlatFileStamp::read(&path))
        .await
        .map_err(|e| format!("move: {e}"))?
        .map_err(|e| format!("move: {e}"))?;
    Ok(stamp.filter(|stamp| owner.same_owner(stamp)))
}

#[cfg(feature = "bt")]
async fn create_flat_destination(
    source: &Path,
    target: &Path,
    force_copy: bool,
) -> Result<(FlatEditFile, tokio::fs::File, Option<tokio::fs::File>), String> {
    let (source, target) = (source.to_owned(), target.to_owned());
    tokio::task::spawn_blocking(move || {
        if !std::fs::symlink_metadata(&source)?.is_file() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let input = std::fs::File::open(&source)?;
        let from = FlatFileStamp::from_file(&input)?;
        let linked = if force_copy {
            false
        } else {
            match std::fs::hard_link(&source, &target) {
                Ok(()) => true,
                Err(error) if hard_link_can_copy(&error) => false,
                Err(error) => return Err(error),
            }
        };
        let (to, output) = if linked {
            let to = FlatFileStamp::read(&target)?
                .filter(|stamp| from.same_owner(stamp))
                .ok_or(std::io::ErrorKind::InvalidData)?;
            (to, None)
        } else {
            let output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)?;
            let to = FlatFileStamp::from_file(&output)?;
            (to, Some(tokio::fs::File::from_std(output)))
        };
        Ok::<_, std::io::Error>((
            FlatEditFile {
                source: from,
                target: to,
            },
            tokio::fs::File::from_std(input),
            output,
        ))
    })
    .await
    .map_err(|e| format!("move: {e}"))?
    .map_err(|e| format!("move: {e}"))
}

fn hard_link_can_copy(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::CrossesDevices
            | std::io::ErrorKind::Unsupported
            | std::io::ErrorKind::PermissionDenied
    )
}

async fn create_destination(
    source: &std::path::Path,
    target: &std::path::Path,
) -> Result<Option<tokio::fs::File>, String> {
    match tokio::fs::hard_link(source, target).await {
        Ok(()) => Ok(None),
        Err(error) if hard_link_can_copy(&error) => tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .await
            .map(Some)
            .map_err(|e| format!("move: {e}")),
        Err(error) => Err(format!("move: {error}")),
    }
}

async fn copy_file(source: &std::path::Path, output: tokio::fs::File) -> Result<(), String> {
    let input = tokio::fs::File::open(source)
        .await
        .map_err(|e| format!("move: {e}"))?;
    copy_open_file(input, output).await
}

async fn copy_open_file(
    mut input: tokio::fs::File,
    mut output: tokio::fs::File,
) -> Result<(), String> {
    tokio::io::copy(&mut input, &mut output)
        .await
        .map_err(|e| format!("move: {e}"))?;
    output
        .set_permissions(
            input
                .metadata()
                .await
                .map_err(|e| format!("move: {e}"))?
                .permissions(),
        )
        .await
        .map_err(|e| format!("move: {e}"))?;
    output.flush().await.map_err(|e| format!("move: {e}"))?;
    output.sync_all().await.map_err(|e| format!("move: {e}"))
}

async fn copy_directory(
    source: &std::path::Path,
    target: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let mut pending = vec![(source.to_owned(), target.to_owned())];
    while let Some((source, target)) = pending.pop() {
        let mut entries = tokio::fs::read_dir(&source)
            .await
            .map_err(|e| format!("move: {e}"))?;
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| format!("move: {e}"))?
        {
            if cancel.is_cancelled() {
                return Err("edit-cancelled".into());
            }
            let kind = entry.file_type().await.map_err(|e| format!("move: {e}"))?;
            let destination = target.join(entry.file_name());
            if kind.is_symlink() || (!kind.is_dir() && !kind.is_file()) {
                return Err("unsupported-task-file-type".into());
            }
            if kind.is_dir() {
                tokio::fs::create_dir(&destination)
                    .await
                    .map_err(|e| format!("move: {e}"))?;
                pending.push((entry.path(), destination));
            } else if let Some(output) = create_destination(&entry.path(), &destination).await? {
                let source = entry.path();
                tokio::select! {
                    () = cancel.cancelled() => return Err("edit-cancelled".into()),
                    result = copy_file(&source, output) => result?,
                }
            }
        }
        tokio::fs::set_permissions(
            &target,
            tokio::fs::metadata(&source)
                .await
                .map_err(|e| format!("move: {e}"))?
                .permissions(),
        )
        .await
        .map_err(|e| format!("move: {e}"))?;
    }
    Ok(())
}
