//! Publish relocated task files without overwriting targets or removing the old copy before commit.
use crate::db::EDIT_JOURNAL_PREFIX;
use crate::db::{DashRawVideo, Db};
use crate::error::DbError;
use crate::file_hash::PersistentFileVersion;
use crate::publication::linked_path_in;
#[cfg(all(feature = "bt", windows))]
use crate::{
    bt_downloader::reassert_windows_flat_binding,
    bt_durability::{
        open_rename_directory, open_rename_file, rename_open_file, require_local_ntfs,
    },
    file_hash::handle_file_identity,
};
#[cfg(feature = "bt")]
use crate::{
    bt_downloader::{FlatCompletionPaths, FlatFileStamp, FlatMoveDirs, flat_move_digest},
    bt_durability::sync_dir,
};
use serde::{Deserialize, Serialize};
#[cfg(feature = "bt")]
use std::collections::HashSet;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

/// 达到此大小的文件在复制前先把归属写进日志，中断后不必比对内容就能清理。
const PROOF_BEFORE_COPY_LEN: u64 = 8 * 1024 * 1024;
/// 启动时就地比对的残留上限；更大的交给后台，不拖住启动。
const INLINE_COMPARE_LEN: u64 = 64 * 1024 * 1024;
const COMPARE_CHUNK: usize = 256 * 1024;

#[cfg(feature = "bt")]
pub(crate) type SyncDir = fn(&Path) -> std::io::Result<()>;

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct MovePlan {
    pub task_id: String,
    pub old_dir: String,
    pub old_name: String,
    pub new_dir: String,
    pub new_name: String,
    pub pairs: Vec<(PathBuf, PathBuf)>,
    pub created: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    regular: BTreeMap<PathBuf, RegularCopy>,
    #[cfg(feature = "bt")]
    #[serde(default, skip_serializing_if = "FlatEditCopies::is_empty")]
    pub flat: FlatEditCopies,
    // Committed with the new task path. Recovery only needs the file proof.
    #[serde(skip)]
    pub(crate) raw_video: Option<(PathBuf, DashRawVideo)>,
}

#[derive(Serialize, Deserialize)]
struct RegularCopy {
    source_path: PathBuf,
    source: EntryStamp,
    target: EntryStamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_version: Option<PersistentFileVersion>,
}

#[derive(Serialize, Deserialize)]
struct EntryStamp {
    identity: (u64, u64),
    directory: bool,
    len: u64,
    created: Option<std::time::SystemTime>,
    modified: Option<std::time::SystemTime>,
}

impl EntryStamp {
    fn from_file(file: &std::fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_dir() && !meta.is_file() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        #[cfg(any(unix, windows))]
        let identity = crate::file_hash::handle_file_identity(file)?;
        #[cfg(not(any(unix, windows)))]
        let identity = (0, 0);
        if identity.1 == 0 {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        Ok(Self {
            identity,
            directory: meta.is_dir(),
            len: meta.len(),
            created: meta.created().ok(),
            modified: meta.modified().ok(),
        })
    }

    fn same_owner(&self, observed: &Self) -> bool {
        self.identity == observed.identity
            && self.directory == observed.directory
            && self.created == observed.created
    }

    fn same_version(&self, observed: &Self) -> bool {
        self.same_owner(observed)
            && (self.directory || (self.len == observed.len && self.modified == observed.modified))
    }
}

#[cfg(feature = "bt")]
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct FlatEditCopies {
    #[serde(skip)]
    names: HashSet<String>,
    #[serde(skip)]
    prepared: Option<(String, String, String)>,
    files: BTreeMap<PathBuf, FlatEditFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directories: Option<FlatMoveDirs>,
    #[serde(default)]
    cleanup_armed: bool,
}

#[cfg(feature = "bt")]
#[derive(Serialize, Deserialize)]
struct FlatEditFile {
    source: FlatFileStamp,
    target: FlatFileStamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    copy_digest: Option<String>,
    #[cfg(windows)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows: Option<WindowsFlatEdit>,
}

#[cfg(all(feature = "bt", windows))]
#[derive(Serialize, Deserialize)]
struct WindowsFlatEdit {
    token: [u8; 16],
    retired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tombstone: Option<FlatFileStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    publication: Option<WindowsFlatEditPublication>,
}

#[cfg(all(feature = "bt", windows))]
#[derive(Serialize, Deserialize)]
struct WindowsFlatEditPublication {
    identity: (u64, u64),
    digest: String,
}

#[cfg(all(feature = "bt", windows))]
impl WindowsFlatEdit {
    fn sibling(&self, path: &Path, role: &str) -> PathBuf {
        let id = uuid::Uuid::from_bytes(self.token);
        path.with_file_name(format!(".fluxdown-flat-edit-{id}-{role}"))
    }
}

#[cfg(feature = "bt")]
struct CopyProof {
    source: FlatFileStamp,
    target: FlatFileStamp,
    digest: Option<String>,
}

#[cfg(feature = "bt")]
#[derive(PartialEq, Eq)]
struct CopyVersion {
    stamp: FlatFileStamp,
    // On Unix a same-length write can restore mtime, but still changes ctime.
    #[cfg(unix)]
    changed: (i64, i64),
}

#[cfg(feature = "bt")]
impl CopyVersion {
    #[cfg(unix)]
    fn read(path: &Path) -> std::io::Result<Option<Self>> {
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let file = match std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ELOOP) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Ok(None);
        }
        Ok(Some(Self {
            stamp: FlatFileStamp::from_file(&file)?,
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }))
    }

    #[cfg(not(unix))]
    fn read(path: &Path) -> std::io::Result<Option<Self>> {
        Ok(FlatFileStamp::read(path)?.map(|stamp| Self { stamp }))
    }
}

#[cfg(feature = "bt")]
struct VerifiedCopy {
    source: Option<CopyVersion>,
    target: CopyVersion,
    // Deny Windows writes and renames until the verified source is retired.
    #[cfg(windows)]
    _target_pin: Option<std::fs::File>,
}

#[cfg(feature = "bt")]
impl FlatEditFile {
    /// 新位置的副本已不在、被换掉，或内容与搬移时不同。
    fn target_changed(&self, target: &Path) -> std::io::Result<bool> {
        let Some(copy) = FlatFileStamp::read(target)?.filter(|stamp| self.target.same_owner(stamp))
        else {
            return Ok(true);
        };
        // 硬链接的两个名字是同一份内容。
        if copy == self.target || self.source.same_owner(&self.target) {
            return Ok(false);
        }
        match self.proof().digest {
            Some(digest) => Ok(flat_move_digest(target, &copy)? != digest),
            None => Ok(false),
        }
    }

    /// 新位置的副本已不在、被换掉，或任一份的内容与搬移时不同。
    fn edited_after_copy(&self, source: &Path, target: &Path) -> std::io::Result<bool> {
        if self.target_changed(target)? {
            return Ok(true);
        }
        if self.source.same_owner(&self.target) {
            return Ok(false);
        }
        let Some(digest) = self.proof().digest else {
            return Ok(false);
        };
        match FlatFileStamp::read(source)?.filter(|stamp| self.source.same_owner(stamp)) {
            Some(original) if original != self.source => {
                Ok(flat_move_digest(source, &original)? != digest)
            }
            _ => Ok(false),
        }
    }
    fn proof(&self) -> CopyProof {
        let digest = self.copy_digest.as_ref();
        #[cfg(windows)]
        let digest = digest.or_else(|| {
            self.windows
                .as_ref()?
                .publication
                .as_ref()
                .map(|p| &p.digest)
        });
        CopyProof {
            source: self.source.clone(),
            target: self.target.clone(),
            digest: digest.cloned(),
        }
    }
}

#[cfg(feature = "bt")]
impl CopyProof {
    fn verify(&self, source: &Path, target: &Path) -> std::io::Result<VerifiedCopy> {
        let proof = self.verify_from(source, target, &self.source, flat_move_digest)?;
        proof.verify_bindings(source, target)?;
        Ok(proof)
    }

    fn verify_from(
        &self,
        source: &Path,
        target: &Path,
        source_owner: &FlatFileStamp,
        mut digest: impl FnMut(&Path, &FlatFileStamp) -> std::io::Result<String>,
    ) -> std::io::Result<VerifiedCopy> {
        let original =
            CopyVersion::read(source)?.filter(|version| source_owner.same_owner(&version.stamp));
        // Hard links share bytes. For a separate copy, hash the source first so
        // a target write during that read cannot escape the final target hash.
        let linked = self.source.same_owner(&self.target);
        let source_digest = if !linked {
            original
                .as_ref()
                .map(|version| digest(source, &version.stamp))
                .transpose()?
        } else {
            None
        };
        if let (Some(expected), Some(actual)) = (&self.digest, &source_digest)
            && expected != actual
        {
            return Err(flat_target_changed());
        }

        #[cfg(windows)]
        let target_pin = (!linked)
            .then(|| pin_windows_flat_target(target))
            .transpose()?;
        #[cfg(windows)]
        let observed = match &target_pin {
            Some(handle) => Some(CopyVersion {
                stamp: FlatFileStamp::from_file(handle)?,
            }),
            None => CopyVersion::read(target)?,
        };
        #[cfg(not(windows))]
        let observed = CopyVersion::read(target)?;
        let observed = observed
            .filter(|version| self.target.same_owner(&version.stamp))
            .ok_or_else(flat_target_changed)?;
        if !linked {
            // Older copy journals are usable only while the source still exists.
            let expected = self
                .digest
                .as_deref()
                .or(source_digest.as_deref())
                .ok_or_else(flat_target_changed)?;
            if digest(target, &observed.stamp)? != expected {
                return Err(flat_target_changed());
            }
        }
        Ok(VerifiedCopy {
            source: original,
            target: observed,
            #[cfg(windows)]
            _target_pin: target_pin,
        })
    }
}

#[cfg(feature = "bt")]
impl VerifiedCopy {
    fn verify_bindings(&self, source: &Path, target: &Path) -> std::io::Result<()> {
        if let Some(original) = &self.source
            && CopyVersion::read(source)?.as_ref() != Some(original)
        {
            return Err(flat_target_changed());
        }
        if CopyVersion::read(target)?.as_ref() != Some(&self.target) {
            return Err(flat_target_changed());
        }
        Ok(())
    }
}

#[cfg(feature = "bt")]
impl FlatEditCopies {
    pub(crate) fn new(names: HashSet<String>) -> Self {
        Self {
            names,
            ..Default::default()
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    fn tracks(&self, source: &Path) -> bool {
        source
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| self.names.contains(name))
    }

    pub(crate) async fn prepare_replacement(
        &mut self,
        db: &Db,
        task: &str,
        from: &str,
        to: &str,
    ) -> Result<(), String> {
        self.prepared = self.replacement(db, task, from, to).await?;
        Ok(())
    }

    /// Derive the replacement from the open-handle proof recorded by publication,
    /// not from an arbitrary file now present at the new path.
    pub(crate) async fn replacement(
        &mut self,
        db: &Db,
        task_id: &str,
        from: &str,
        to: &str,
    ) -> Result<Option<(String, String, String)>, String> {
        if self.is_empty() {
            return Ok(None);
        }
        if let Some(prepared) = self.prepared.take() {
            return Ok(Some(prepared));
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
            let source =
                Path::new(from).join(path.file_name().ok_or("invalid flat torrent target name")?);
            let destination = path.clone();
            let proof = file.proof();
            let stamp = flat_io(move || {
                proof
                    .verify(&source, &destination)
                    .map(|proof| proof.target.stamp)
            })
            .await?;
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("invalid flat torrent target name")?;
            journal
                .replace_edit_owner(name, &file.source, stamp)
                .map_err(|e| e.to_string())?;
        }
        let observed = read_flat_directories(from, to).await?;
        if self.directories.as_ref() != Some(&observed) {
            return Err(flat_directories_changed().to_string());
        }
        let new = serde_json::to_string(&journal).map_err(|e| e.to_string())?;
        Ok(Some((key, old, new)))
    }
}

impl MovePlan {
    pub(crate) fn new(
        old: &crate::model::TaskInfo,
        new: &crate::model::TaskInfo,
        pairs: Vec<(PathBuf, PathBuf)>,
        #[cfg(feature = "bt")] flat: FlatEditCopies,
    ) -> Self {
        Self {
            task_id: old.task_id.clone(),
            old_dir: old.save_dir.clone(),
            old_name: old.file_name.clone(),
            new_dir: new.save_dir.clone(),
            new_name: new.file_name.clone(),
            pairs,
            #[cfg(feature = "bt")]
            flat,
            ..Self::default()
        }
    }

    pub(crate) fn journal_key(task_id: &str) -> String {
        format!("{EDIT_JOURNAL_PREFIX}{task_id}")
    }

    pub fn key(&self) -> String {
        Self::journal_key(&self.task_id)
    }

    #[cfg(feature = "bt")]
    pub(crate) fn arm_flat_cleanup(&mut self) -> Result<String, serde_json::Error> {
        self.flat.cleanup_armed = true;
        serde_json::to_string(self)
    }

    pub(crate) async fn verify_raw_video(&self) -> Result<(), DbError> {
        if let Some((path, video)) = &self.raw_video
            && !video.matches_file(path).await?
        {
            return Err(std::io::Error::other("relocated DASH video changed before commit").into());
        }
        Ok(())
    }

    async fn save(&self, db: &Db) -> Result<(), String> {
        let raw = serde_json::to_string(self).map_err(|e| format!("move journal: {e}"))?;
        db.set_config(&self.key(), &raw)
            .await
            .map_err(|e| format!("move journal: {e:#}"))
    }

    #[cfg(feature = "bt")]
    async fn save_flat_proof(&self, db: &Db) -> Result<(), String> {
        let raw = serde_json::to_string(self).map_err(|e| format!("move journal: {e}"))?;
        db.set_config_durable(&self.key(), &raw)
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
            #[cfg(feature = "bt")]
            sync_dir,
        )
        .await
    }

    pub(crate) async fn publish_with(
        &mut self,
        db: &Db,
        cancel: &CancellationToken,
        #[cfg(feature = "bt")] force_copy: bool,
        #[cfg(feature = "bt")] sync_directory: SyncDir,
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
        {
            let _publication = db.lock_reuse_publication().await;
            let links = db
                .reused_file_paths()
                .await
                .map_err(|error| format!("move: {error:#}"))?;
            for (source, target) in &self.pairs {
                if db.is_bt_move_path(source).await || db.is_bt_move_path(target).await {
                    return Err("edit-busy".into());
                }
                // 生成计划时别的任务可能刚落位、还没登记归属：在锁内按同一口径再查一次。目录用
                // 库里存的原文，`Path::parent` 会丢掉末尾斜杠而查不到。
                if linked_path_in(&links, source, &[]).await
                    || path_claimed(db, &self.task_id, &self.old_dir, source).await?
                {
                    return Err("shared-source-file".into());
                }
                if linked_path_in(&links, target, &[]).await {
                    return Err("target-exists".into());
                }
            }
            self.save(db).await?;
        }
        #[cfg(feature = "bt")]
        let tracks_flat_destination = if self
            .pairs
            .iter()
            .any(|(source, _)| self.flat.tracks(source))
        {
            let (from, to) = (PathBuf::from(&self.old_dir), PathBuf::from(&self.new_dir));
            let directories = flat_io(move || {
                #[cfg(windows)]
                {
                    require_local_ntfs(&from)?;
                    with_windows_move_destination(&to, |published| {
                        let directories = FlatMoveDirs::read(&from, published)?;
                        verify_flat_directories(&from, &to, &directories)?;
                        Ok(directories)
                    })
                }
                #[cfg(not(windows))]
                {
                    // Flush after publication, so the same pass also persists
                    // the new file names in the destination directory.
                    std::fs::create_dir_all(&to)?;
                    FlatMoveDirs::read(&from, &to)
                }
            })
            .await?;
            self.flat.directories = Some(directories);
            true
        } else {
            false
        };
        #[cfg(feature = "bt")]
        let needs_directory = !tracks_flat_destination;
        #[cfg(not(feature = "bt"))]
        let needs_directory = true;
        if needs_directory {
            tokio::fs::create_dir_all(&self.new_dir)
                .await
                .map_err(|e| format!("move: {e}"))?;
        }
        let primary = Path::new(&self.old_dir).join(&self.old_name);
        for index in 0..self.pairs.len() {
            if cancel.is_cancelled() {
                return Err("edit-cancelled".into());
            }
            let source = &self.pairs[index].0;
            #[cfg(feature = "bt")]
            if self.flat.tracks(source) {
                let target = &self.pairs[index].1;
                #[cfg(windows)]
                let windows = WindowsFlatEdit {
                    token: *uuid::Uuid::new_v4().as_bytes(),
                    retired: false,
                    tombstone: None,
                    publication: None,
                };
                #[cfg(windows)]
                let private = windows.sibling(target, "copy");
                #[cfg(windows)]
                let destination = &private;
                #[cfg(not(windows))]
                let destination = target;
                let (file, input, output) =
                    create_flat_destination(source, destination, force_copy).await?;
                #[cfg(windows)]
                let file = FlatEditFile {
                    windows: Some(windows),
                    ..file
                };
                self.flat.files.insert(target.clone(), file);
                self.created.push(target.clone());
                self.save_flat_proof(db).await?;
                #[cfg(not(windows))]
                if let Some(output) = output {
                    let (written, digest) = copy_flat_file(input, output, cancel).await?;
                    let file = self
                        .flat
                        .files
                        .get_mut(target)
                        .ok_or("missing flat copy proof")?;
                    // exFAT / FAT32 首次落盘会换 inode：失败时回滚也要按现在的归属认领。
                    file.target = written;
                    file.copy_digest = Some(digest?);
                    self.save_flat_proof(db).await?;
                } else {
                    crate::output::flush_all(&input)
                        .await
                        .map_err(|e| format!("move: {e}"))?;
                }
                #[cfg(windows)]
                {
                    let output = output.ok_or("missing flat copy handle")?;
                    let (_, digest) = copy_flat_file(input, output, cancel).await?;
                    let digest = digest?;
                    let (handle, private_stamp, identity) = flat_io(move || {
                        let handle = open_rename_file(&private)?;
                        let stamp = FlatFileStamp::from_file(&handle)?;
                        let identity = handle_file_identity(&handle)?;
                        Ok((handle, stamp, identity))
                    })
                    .await?;
                    let file = self
                        .flat
                        .files
                        .get_mut(target)
                        .ok_or("missing flat target proof")?;
                    if !file.target.same_owner(&private_stamp) || identity.1 == 0 {
                        return Err(flat_target_changed().to_string());
                    }
                    file.windows
                        .as_mut()
                        .ok_or("missing Windows flat target proof")?
                        .publication = Some(WindowsFlatEditPublication { identity, digest });
                    // Save an independent witness before the rename can change
                    // the creation timestamp and invalidate the private stamp.
                    self.save_flat_proof(db).await?;
                    let published = target.clone();
                    let stamp = flat_io(move || {
                        rename_open_file(&handle, &published, false)?;
                        // NTFS may preserve an earlier creation timestamp when
                        // a name is reused. Trust the original handle, not the
                        // timestamp saved while the file was still private.
                        let stamp = FlatFileStamp::from_file(&handle)?;
                        if !owns_file(&published, &stamp)? {
                            return Err(flat_target_changed());
                        }
                        Ok(stamp)
                    })
                    .await?;
                    let file = self
                        .flat
                        .files
                        .get_mut(target)
                        .ok_or("missing flat target proof")?;
                    if !file.target.same_owner(&stamp) {
                        file.target = stamp;
                        self.save(db).await?;
                    }
                }
                continue;
            }
            let is_primary = source == &primary;
            if let Err(error) = copy_regular_tree(db, self, index, is_primary, cancel).await {
                if let Err(journal) = self.save(db).await {
                    return Err(format!("{error}; preserve rollback journal: {journal}"));
                }
                return Err(error);
            }
            self.save(db).await?;
        }
        #[cfg(feature = "bt")]
        if tracks_flat_destination {
            let (from, to) = (PathBuf::from(&self.old_dir), PathBuf::from(&self.new_dir));
            let directories = flat_io(move || {
                #[cfg(windows)]
                let _ = sync_directory;
                let directories = FlatMoveDirs::read(&from, &to)?;
                #[cfg(not(windows))]
                sync_move_destination(&to, sync_directory)?;
                verify_flat_directories(&from, &to, &directories)?;
                Ok(directories)
            })
            .await?;
            if self.flat.directories.as_ref() != Some(&directories) {
                return Err(flat_directories_changed().to_string());
            }
        }
        Ok(())
    }

    /// 从日志里去掉符合条件的目标，回滚不再处理它们。
    fn forget_targets(&mut self, matches: impl Fn(&Path) -> bool) {
        self.regular.retain(|path, _| !matches(path));
        self.created.retain(|path| !matches(path));
    }

    /// 不是副本的残留连同所在目录原样留下。
    fn leave_in_place(&mut self, target: &Path) {
        crate::log_info!(
            "[task-edit] {}: leaving {} in place, it is not a copy made by the interrupted move",
            self.task_id,
            target.display()
        );
        self.forget_targets(|path| target.starts_with(path) || path.starts_with(target));
    }

    /// 记录之后卷是否重新挂载、换了设备号。目录读不到（磁盘未挂载）时报错，日志留到下次。
    #[cfg(feature = "bt")]
    async fn flat_volumes_remounted(&self) -> Result<bool, String> {
        let Some(recorded) = self
            .flat
            .directories
            .as_ref()
            .filter(|_| !cfg!(windows) && !self.flat.is_empty())
        else {
            return Ok(false);
        };
        let observed = read_flat_directories(&self.old_dir, &self.new_dir).await?;
        Ok(observed.remounted_since(recorded))
    }

    /// 新位置已生效、成品都在，而旧目录整个没了（用户删掉或拔了盘）：没有可清理的，任务解锁。
    #[cfg(feature = "bt")]
    async fn release_vanished_flat_sources(&mut self) -> Result<(), String> {
        let exists = async |path: &Path| {
            tokio::fs::try_exists(path)
                .await
                .map_err(|error| format!("move cleanup: {error}"))
        };
        if self.flat.is_empty() || exists(Path::new(&self.old_dir)).await? {
            return Ok(());
        }
        for target in self.flat.files.keys() {
            if !exists(target).await? {
                return Ok(());
            }
        }
        let flat = std::mem::take(&mut self.flat);
        self.pairs.retain(|(source, target)| {
            let tracked = flat.files.contains_key(target);
            if tracked {
                keep_source(source, "its folder no longer exists");
            }
            !tracked
        });
        Ok(())
    }

    /// 新位置已生效、清理旧文件前重新挂载换了设备号：归属再也核对不上，旧文件原样留下，任务解锁。
    #[cfg(feature = "bt")]
    async fn keep_remounted_flat_sources(&mut self) -> Result<(), String> {
        if !self.flat_volumes_remounted().await? {
            return Ok(());
        }
        let flat = std::mem::take(&mut self.flat);
        self.pairs.retain(|(source, target)| {
            let tracked = flat.files.contains_key(target);
            if tracked {
                keep_source(source, "its volume was remounted during the move");
            }
            !tracked
        });
        Ok(())
    }

    /// 旧文件已归别的任务：留给对方，本任务解锁。
    #[cfg(feature = "bt")]
    async fn keep_claimed_flat_sources(&mut self, db: &Db) -> Result<(), String> {
        let mut claimed = HashSet::new();
        for (source, target) in &self.pairs {
            let Some(file) = self.flat.files.get(target) else {
                continue;
            };
            // 旧文件已改成待删名：清理按文件身份删它，原名下的文件不受影响。
            #[cfg(windows)]
            if let Some(windows) = &file.windows
                && tokio::fs::try_exists(windows.sibling(source, "retired"))
                    .await
                    .map_err(|error| format!("move cleanup: {error}"))?
            {
                continue;
            }
            #[cfg(not(windows))]
            let _ = file;
            if path_claimed(db, &self.task_id, &self.old_dir, source).await? {
                keep_source(source, "it now belongs to another task");
                claimed.insert(target.clone());
            }
        }
        self.flat
            .files
            .retain(|target, _| !claimed.contains(target));
        self.pairs.retain(|(_, target)| !claimed.contains(target));
        Ok(())
    }

    /// 新位置已生效、旧文件还没清完时，用户删掉或改过了其中一份：旧文件原样留下，任务解锁。
    /// 目录读不到时报错、换成别的目录时交给后面的清理拒绝，日志都留到下次。
    #[cfg(feature = "bt")]
    fn keep_sources_of_changed_copies(&mut self) -> std::io::Result<()> {
        let (from, to) = (Path::new(&self.old_dir), Path::new(&self.new_dir));
        let Some(directories) = &self.flat.directories else {
            return Ok(());
        };
        if FlatMoveDirs::read(from, to)? != *directories {
            return Ok(());
        }
        let mut changed = HashSet::new();
        for (source, target) in &self.pairs {
            let Some(file) = self.flat.files.get(target) else {
                continue;
            };
            #[cfg(windows)]
            if let Some(windows) = &file.windows {
                let retired = windows.sibling(source, "retired");
                match std::fs::symlink_metadata(&retired) {
                    // 旧文件已改名待删：新副本被改过就改回原名（原名已被占用则留在待删名下），
                    // 否则交给清理流程。
                    Ok(_) => {
                        let owner = windows.tombstone.as_ref().unwrap_or(&file.source);
                        if owns_file(&retired, owner)? && file.target_changed(target)? {
                            let kept = match std::fs::symlink_metadata(source) {
                                Ok(_) => retired.as_path(),
                                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                    rename_open_file(&open_rename_file(&retired)?, source, false)?;
                                    source.as_path()
                                }
                                Err(error) => return Err(error),
                            };
                            keep_source(kept, "the new copy was changed after the move");
                            changed.insert(target.clone());
                        }
                        continue;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                // 旧文件已不在：没有可删的，不必再过需要管理员权限的卷屏障。
                if !owns_file(source, &file.source)? {
                    changed.insert(target.clone());
                    continue;
                }
            }
            if file.edited_after_copy(source, target)? {
                keep_source(source, "a copy was changed after the move");
                changed.insert(target.clone());
            }
        }
        verify_flat_directories(from, to, directories)?;
        self.flat
            .files
            .retain(|target, _| !changed.contains(target));
        self.pairs.retain(|(_, target)| !changed.contains(target));
        Ok(())
    }

    pub async fn rollback(self, db: &Db) -> Result<(), String> {
        let key = self.key();
        #[cfg(all(feature = "bt", not(windows)))]
        let sync_flat_target = !self.flat.is_empty();
        remove_regular_entries(db, &self.task_id, &self.regular, false).await?;
        for target in self.created.iter().rev() {
            if self.regular.contains_key(target) {
                continue;
            }
            #[cfg(feature = "bt")]
            if self.flat.files.contains_key(target) {
                continue;
            }
            require_unbound(target).await?;
        }
        #[cfg(all(feature = "bt", windows))]
        let mut flat_files = self.flat.files;
        #[cfg(feature = "bt")]
        for (source, target) in self.pairs.iter().rev() {
            #[cfg(windows)]
            let file = flat_files.remove(target);
            #[cfg(not(windows))]
            let file = self.flat.files.get(target);
            if let Some(file) = file {
                if path_claimed(db, &self.task_id, &self.new_dir, target).await? {
                    return Err("move rollback: target now belongs to another task".into());
                }
                if owned_stamp(source, &file.source).await?.as_ref() != Some(&file.source) {
                    return Err("move rollback: original flat file changed or missing".into());
                }
                #[cfg(windows)]
                if let Some(windows) = file.windows {
                    let target = target.clone();
                    flat_io(move || {
                        let private = windows.sibling(&target, "copy");
                        let publication = windows.publication.as_ref();
                        // A proved private copy means the public name was not
                        // published, or an earlier rollback already retired it.
                        if !remove_windows_flat_copy(&private, &file.target, publication, None)? {
                            remove_windows_flat_copy(
                                &target,
                                &file.target,
                                publication,
                                Some(&private),
                            )?;
                        }
                        Ok(())
                    })
                    .await?;
                    continue;
                }
                if owned_stamp(target, &file.target).await?.is_some() {
                    remove_known_entry(target, false).await?;
                }
            }
        }
        #[cfg(all(feature = "bt", not(windows)))]
        if sync_flat_target {
            let (from, to) = (PathBuf::from(self.old_dir), PathBuf::from(self.new_dir));
            let directories = self.flat.directories;
            flat_io(move || {
                if let Some(directories) = &directories {
                    verify_flat_directories(&from, &to, directories)?;
                }
                sync_dir(&to)?;
                if let Some(directories) = &directories {
                    verify_flat_directories(&from, &to, directories)?;
                }
                Ok(())
            })
            .await?;
        }
        db.delete_config(&key)
            .await
            .map_err(|e| format!("move rollback journal: {e:#}"))
    }

    pub async fn clean_sources(self, db: &Db) -> Result<(), String> {
        self.clean_sources_with(
            db,
            #[cfg(feature = "bt")]
            sync_dir,
        )
        .await
    }

    async fn clean_sources_with(
        self,
        db: &Db,
        #[cfg(feature = "bt")] sync_directory: SyncDir,
    ) -> Result<(), String> {
        #[cfg(feature = "bt")]
        let mut plan = self;
        #[cfg(not(feature = "bt"))]
        let plan = self;
        #[cfg(feature = "bt")]
        plan.keep_claimed_flat_sources(db).await?;
        #[cfg(feature = "bt")]
        if !plan.flat.is_empty() {
            let legacy = plan.flat.directories.is_none();
            if legacy {
                plan = flat_io(move || {
                    plan.prepare_legacy_flat_cleanup(sync_directory)?;
                    Ok(plan)
                })
                .await?;
            }
            if legacy || !plan.flat.cleanup_armed {
                // Older edits did not durably commit the handoff. Persist a
                // changed record before retiring any source; this also syncs
                // the preceding task location and ownership writes.
                plan.flat.cleanup_armed = true;
                plan.save_flat_proof(db).await?;
            }
            #[cfg(windows)]
            let windows = plan.flat.files.values().any(|file| file.windows.is_some());
            #[cfg(not(windows))]
            let windows = false;
            if !windows {
                plan = flat_io(move || {
                    plan.clean_flat_sources(sync_directory, flat_move_digest)?;
                    Ok(plan)
                })
                .await?;
            }
            #[cfg(windows)]
            if windows {
                plan = plan.clean_windows_flat_sources(db, sync_directory).await?;
            }
        }
        for (source, target) in &plan.pairs {
            #[cfg(feature = "bt")]
            if plan.flat.files.contains_key(target) {
                continue;
            }
            if !plan.regular.contains_key(target) {
                require_unbound(source).await?;
            }
        }
        remove_regular_entries(db, &plan.task_id, &plan.regular, true).await?;
        db.delete_config(&plan.key())
            .await
            .map_err(|e| format!("move cleanup journal: {e:#}"))
    }

    #[cfg(feature = "bt")]
    fn prepare_legacy_flat_cleanup(&mut self, sync_directory: SyncDir) -> std::io::Result<()> {
        let (from, to) = (Path::new(&self.old_dir), Path::new(&self.new_dir));
        let directories = FlatMoveDirs::read(from, to)?;
        let mut source_verified = false;
        for (source, target) in &self.pairs {
            if let Some(file) = self.flat.files.get(target) {
                source_verified |= owns_file(source, &file.source)?;
                sync_owned_file(target, &file.target)?;
            }
        }
        if !source_verified {
            return Err(flat_directories_changed());
        }
        // Older publishers did not flush these names and did not record
        // which ancestors were created for the edit.
        sync_legacy_target_directories(to, sync_directory)?;
        verify_flat_directories(from, to, &directories)?;
        self.flat.directories = Some(directories);
        Ok(())
    }

    #[cfg(feature = "bt")]
    fn clean_flat_sources(
        &self,
        sync_directory: SyncDir,
        mut digest: impl FnMut(&Path, &FlatFileStamp) -> std::io::Result<String>,
    ) -> std::io::Result<()> {
        let (from, to) = (Path::new(&self.old_dir), Path::new(&self.new_dir));
        let directories = self
            .flat
            .directories
            .as_ref()
            .ok_or_else(flat_directories_changed)?;
        verify_flat_directories(from, to, directories)?;
        #[cfg(windows)]
        sync_directory(from)?;
        for (source, target) in &self.pairs {
            if let Some(file) = self.flat.files.get(target) {
                let proof = file
                    .proof()
                    .verify_from(source, target, &file.source, &mut digest)?;
                verify_flat_directories(from, to, directories)?;
                proof.verify_bindings(source, target)?;
                if proof.source.is_some() {
                    match std::fs::remove_file(source) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        // An absent name after a restart does not mean an earlier unlink
        // reached stable storage. Verify and flush the original directory.
        verify_flat_directories(from, to, directories)?;
        sync_directory(from)?;
        verify_flat_directories(from, to, directories)
    }

    #[cfg(all(feature = "bt", windows))]
    async fn clean_windows_flat_sources(
        mut self,
        db: &Db,
        sync_directory: SyncDir,
    ) -> Result<Self, String> {
        for index in 0..self.pairs.len() {
            let Some(file) = self.flat.files.get(&self.pairs[index].1) else {
                continue;
            };
            let windows = file
                .windows
                .as_ref()
                .ok_or("missing flat retirement proof")?;
            if !windows.retired {
                self = flat_io(move || {
                    self.retire_windows_flat_source(index, sync_directory)?;
                    Ok(self)
                })
                .await?;
                // Record the successful namespace barrier before removing its
                // tombstone, so replay can distinguish a later absent name.
                self.save_flat_proof(db).await?;
            }
        }
        flat_io(move || {
            self.remove_windows_flat_tombstones()?;
            Ok(self)
        })
        .await
    }

    #[cfg(all(feature = "bt", windows))]
    fn retire_windows_flat_source(
        &mut self,
        index: usize,
        sync_directory: SyncDir,
    ) -> std::io::Result<()> {
        let (from, to) = (Path::new(&self.old_dir), Path::new(&self.new_dir));
        let directories = self
            .flat
            .directories
            .as_ref()
            .ok_or_else(flat_directories_changed)?;
        let (source, target) = &self.pairs[index];
        let file = self
            .flat
            .files
            .get_mut(target)
            .ok_or_else(flat_target_changed)?;
        verify_flat_directories(from, to, directories)?;
        let proof = file.proof().verify(source, target)?;
        let windows = file.windows.as_mut().ok_or_else(flat_directories_changed)?;
        let tombstone = windows.sibling(source, "retired");
        let reasserted = if require_local_ntfs(from).is_ok() {
            reassert_windows_flat_binding(&tombstone, source, |path, stamp| {
                let verified = if path == source {
                    proof.source.as_ref().map(|version| &version.stamp) == Some(stamp)
                } else {
                    // Renaming over a previously used name can change NTFS creation time.
                    // The pre-rename ID, metadata and copy digest prove the same source.
                    file.source.same_owner(stamp)
                        || file.source.matches_ntfs_publication(
                            path,
                            stamp,
                            windows
                                .publication
                                .as_ref()
                                .map(|proof| proof.digest.as_str()),
                        )?
                };
                verify_flat_directories(from, to, directories)?;
                proof.verify_bindings(source, target)?;
                Ok(verified)
            })?
        } else {
            None
        };
        if let Some(stamp) = reasserted {
            if !owns_file(&tombstone, &stamp)?
                || owns_file(source, &stamp)?
                || owns_file(source, &file.source)?
            {
                return Err(flat_directories_changed());
            }
            windows.tombstone = Some(stamp);
        } else {
            if owns_file(source, &file.source)? {
                return Err(flat_directories_changed());
            }
            // 原名已被别的文件占用、旧文件在待删名下：改名已经发生。同一个 NTFS 卷按顺序
            // 记元数据日志，之后的删除不会先于它生效，断电最多多留一份旧文件。
            let parked = require_local_ntfs(from).is_ok()
                && source.try_exists()?
                && owns_file(&tombstone, &file.source)?;
            if !parked {
                // A missing source without a proved tombstone still needs a real
                // barrier. Do not infer durable retirement from absence alone.
                sync_directory(from)?;
            }
        }
        verify_flat_directories(from, to, directories)?;
        windows.retired = true;
        Ok(())
    }

    #[cfg(all(feature = "bt", windows))]
    fn remove_windows_flat_tombstones(&self) -> std::io::Result<()> {
        let (from, to) = (Path::new(&self.old_dir), Path::new(&self.new_dir));
        let directories = self
            .flat
            .directories
            .as_ref()
            .ok_or_else(flat_directories_changed)?;
        verify_flat_directories(from, to, directories)?;
        for (source, target) in &self.pairs {
            let Some(file) = self.flat.files.get(target) else {
                continue;
            };
            let windows = file.windows.as_ref().ok_or_else(flat_directories_changed)?;
            let owner = windows.tombstone.as_ref().unwrap_or(&file.source);
            let tombstone = windows.sibling(source, "retired");
            let handle = if owns_file(&tombstone, owner)? {
                Some(open_rename_file(&tombstone)?)
            } else {
                None
            };
            // A durable retirement proves the source rename, not that the
            // published copy still contains the verified bytes.
            let proof = file
                .proof()
                .verify_from(&tombstone, target, owner, flat_move_digest)?;
            verify_flat_directories(from, to, directories)?;
            if owns_file(source, &file.source)? || owns_file(source, owner)? {
                return Err(flat_directories_changed());
            }
            let handle = match (handle, &proof.source) {
                (Some(handle), Some(version))
                    if FlatFileStamp::from_file(&handle)? == version.stamp =>
                {
                    Some(handle)
                }
                (None, None) => None,
                _ => return Err(flat_directories_changed()),
            };
            proof.verify_bindings(&tombstone, target)?;
            if let Some(handle) = handle {
                crate::bt_durability::delete_open_file(handle)?;
            }
        }
        verify_flat_directories(from, to, directories)
    }
}

#[cfg(test)]
pub(crate) async fn recover(db: &Db) -> Result<(), String> {
    recover_with(
        db,
        #[cfg(feature = "bt")]
        sync_dir,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn recover_with(
    db: &Db,
    #[cfg(feature = "bt")] sync_directory: SyncDir,
) -> Result<(), String> {
    let (deferred, _, first_error) = recover_journals(
        db,
        None,
        #[cfg(feature = "bt")]
        sync_directory,
    )
    .await;
    assert!(deferred.is_empty());
    first_error.map_or(Ok(()), Err)
}

/// 收拾上次中断的搬移，失败的保留日志。返回要另用 [`recover_task`] 收拾的任务：要整份读的，
/// 与这次没收拾成的。
pub(crate) async fn recover_at_startup(db: &Db) -> (Vec<String>, Vec<String>) {
    let (deferred, failed, _) = recover_journals(
        db,
        Some(INLINE_COMPARE_LEN),
        #[cfg(feature = "bt")]
        sync_dir,
    )
    .await;
    (deferred, failed)
}

/// 收拾一个任务上次中断的搬移，不限残留大小；取消时保留日志，下次启动再来。
pub(crate) async fn recover_task(
    db: &Db,
    task_id: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let key = MovePlan::journal_key(task_id);
    let Some(raw) = db
        .get_config(&key)
        .await
        .map_err(|e| format!("move recovery: {e:#}"))?
    else {
        return Ok(());
    };
    recover_journal(
        db,
        &key,
        &raw,
        &mut None,
        cancel,
        #[cfg(feature = "bt")]
        sync_dir,
    )
    .await
    .map(|_settled| ())
}

/// 从比对额度里扣掉 `len`，不够时返回 `false`；`None` 不限。
fn spend(budget: &mut Option<u64>, len: u64) -> bool {
    let Some(left) = budget else {
        return true;
    };
    match left.checked_sub(len) {
        Some(rest) => {
            *left = rest;
            true
        }
        None => false,
    }
}

/// 逐份处理日志，返回推迟的任务、失败的任务与第一个错误；每个错误都已记日志。全部日志共用一份
/// 比对额度。
async fn recover_journals(
    db: &Db,
    mut budget: Option<u64>,
    #[cfg(feature = "bt")] sync_directory: SyncDir,
) -> (Vec<String>, Vec<String>, Option<String>) {
    let mut first_error = None;
    let mut failed = Vec::new();
    let mut deferred = Vec::new();
    let journals = match db.list_config_with_prefix(EDIT_JOURNAL_PREFIX).await {
        Ok(journals) => journals,
        Err(error) => {
            let error = format!("move recovery: {error:#}");
            crate::log_error!("[task-edit] list relocation journals: {error}");
            first_error = Some(error);
            Vec::new()
        }
    };
    let cancel = CancellationToken::new();
    for (key, raw) in journals {
        let result = recover_journal(
            db,
            &key,
            &raw,
            &mut budget,
            &cancel,
            #[cfg(feature = "bt")]
            sync_directory,
        )
        .await;
        match result {
            Ok(true) => {}
            Ok(false) => deferred.extend(key.strip_prefix(EDIT_JOURNAL_PREFIX).map(str::to_owned)),
            Err(error) => {
                crate::log_error!("[task-edit] retain journal {key}: {error}");
                failed.extend(key.strip_prefix(EDIT_JOURNAL_PREFIX).map(str::to_owned));
                first_error.get_or_insert(error);
            }
        }
    }
    (deferred, failed, first_error)
}

/// 返回 `false` 表示要整份读的超出 `budget`，日志原样保留。
async fn recover_journal(
    db: &Db,
    key: &str,
    raw: &str,
    budget: &mut Option<u64>,
    cancel: &CancellationToken,
    #[cfg(feature = "bt")] sync_directory: SyncDir,
) -> Result<bool, String> {
    let mut plan: MovePlan =
        serde_json::from_str(raw).map_err(|_| "invalid task relocation journal")?;
    if plan.key() != key {
        return Err("mismatched task relocation journal".into());
    }
    let Some(task) = db
        .load_task_by_id(&plan.task_id)
        .await
        .map_err(|e| format!("move recovery: {e:#}"))?
    else {
        // 仅删记录时文件原样留下，日志已没有要解锁的任务。
        db.delete_config(key)
            .await
            .map_err(|e| format!("move recovery: {e:#}"))?;
        return Ok(true);
    };
    let committed = task.save_dir == plan.new_dir && task.file_name == plan.new_name;
    if !committed && (task.save_dir != plan.old_dir || task.file_name != plan.old_name) {
        return Err("move recovery: task no longer matches either journal location".into());
    }
    #[cfg(feature = "bt")]
    if plan.flat.cleanup_armed && !committed {
        return Err("armed task relocation has no matching committed task".into());
    }
    if committed {
        // 核对扁平文件要整份读新旧两份。
        #[cfg(feature = "bt")]
        if budget.is_some() && !plan.flat.is_empty() {
            return Ok(false);
        }
        #[cfg(feature = "bt")]
        plan.release_vanished_flat_sources().await?;
        #[cfg(feature = "bt")]
        plan.keep_remounted_flat_sources().await?;
        #[cfg(feature = "bt")]
        let plan = flat_io(move || {
            plan.keep_sources_of_changed_copies()?;
            Ok(plan)
        })
        .await?;
        plan.clean_sources_with(
            db,
            #[cfg(feature = "bt")]
            sync_directory,
        )
        .await?;
    } else {
        if !discard_unproved_copies(db, &mut plan, budget, cancel).await? {
            return Ok(false);
        }
        plan.rollback(db).await?;
    }
    Ok(true)
}

const NO_OWNERSHIP_PROOF: &str = "move recovery: journal has no ownership proof";

fn recovery_io(error: std::io::Error) -> String {
    format!("move recovery: {error}")
}

/// 清掉归属没记进日志、或记下后已对不上的目标（exFAT / FAT32 首次写入会换 inode，重新挂载会
/// 换设备号）。只删内容是源文件开头部分的；源文件仍在时，其余残留原样留下并从日志除名，任务
/// 照常留在旧位置。源文件不在时残留可能是唯一的副本，报错并保留日志。
///
/// 返回 `false` 表示残留超出 `budget`，没有比对。
async fn discard_unproved_copies(
    db: &Db,
    plan: &mut MovePlan,
    budget: &mut Option<u64>,
    cancel: &CancellationToken,
) -> Result<bool, String> {
    #[cfg(feature = "bt")]
    let remounted = plan.flat_volumes_remounted().await?;
    for root in plan.pairs.clone() {
        #[cfg(feature = "bt")]
        if plan.flat.files.contains_key(&root.1) {
            // Windows 的副本在私有名下，由回滚按文件 ID 和摘要认领。
            if !cfg!(windows)
                && !discard_unproved_flat_copy(db, plan, &root, remounted, budget, cancel).await?
            {
                return Ok(false);
            }
            continue;
        }
        let mut pending = vec![root.clone()];
        let mut directories = Vec::new();
        while let Some((source, target)) = pending.pop() {
            let original = open_entry(&source).await.map_err(recovery_io)?;
            let Some((copy, stamp)) = open_entry(&target).await.map_err(recovery_io)? else {
                if original.is_some() {
                    plan.forget_targets(|path| path.starts_with(&target));
                }
                continue;
            };
            let Some((original, original_stamp)) = original else {
                if target == root.1 || plan.regular.contains_key(&target) {
                    return Err(NO_OWNERSHIP_PROOF.into());
                }
                // 目录里多出来的文件（如系统生成的 `.DS_Store`）不是这次搬移留下的。
                plan.leave_in_place(&target);
                continue;
            };
            let proved = plan.regular.get(&target).is_some_and(|recorded| {
                recorded.target.same_owner(&stamp) && recorded.source.same_version(&original_stamp)
            });
            if !proved {
                plan.forget_targets(|path| path == target);
            }
            if original_stamp.directory != stamp.directory
                || path_claimed(db, &plan.task_id, parent_dir(&target)?, &target).await?
            {
                plan.leave_in_place(&target);
                continue;
            }
            if !stamp.directory {
                if proved {
                    continue;
                }
                let copied = if original_stamp.same_owner(&stamp) {
                    drop((original, copy));
                    is_separate_link(&source, &target).await?
                } else if !spend(budget, stamp.len) {
                    return Ok(false);
                } else {
                    is_leading_copy(original, copy, cancel).await?
                };
                if !copied
                    || !discard_copy(
                        db,
                        &plan.task_id,
                        (&source, &original_stamp),
                        (&target, &stamp),
                    )
                    .await?
                {
                    plan.leave_in_place(&target);
                }
                continue;
            }
            if !proved {
                directories.push(target.clone());
            }
            drop((original, copy));
            let mut entries = tokio::fs::read_dir(&target).await.map_err(recovery_io)?;
            while let Some(entry) = entries.next_entry().await.map_err(recovery_io)? {
                pending.push((source.join(entry.file_name()), entry.path()));
            }
        }
        for directory in directories.iter().rev() {
            match tokio::fs::remove_dir(directory).await {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => return Err(recovery_io(error)),
            }
        }
    }
    Ok(true)
}

/// 同一个文件的两个路径是否是两个硬链接。指向同一个名字时返回 `false`：删掉的就是唯一的文件。
async fn is_separate_link(source: &Path, target: &Path) -> Result<bool, String> {
    let source = tokio::fs::canonicalize(source).await.map_err(recovery_io)?;
    let target = tokio::fs::canonicalize(target).await.map_err(recovery_io)?;
    Ok(source != target)
}

/// 扁平文件复制途中被强杀：日志里只有空文件时的归属，换过 inode 就认不出半成品；重新挂载还会让
/// 源文件和目录的身份一起对不上。内容是源文件开头部分的才删，其余留在原处；重新挂载过的从日志
/// 除名，否则回滚每次都会失败。源文件不在时不动，由回滚报错并保留日志。
///
/// 返回 `false` 表示超出 `budget`，没有比对。
#[cfg(feature = "bt")]
async fn discard_unproved_flat_copy(
    db: &Db,
    plan: &mut MovePlan,
    (source, target): &(PathBuf, PathBuf),
    remounted: bool,
    budget: &mut Option<u64>,
    cancel: &CancellationToken,
) -> Result<bool, String> {
    let Some(file) = plan.flat.files.get(target) else {
        return Ok(true);
    };
    if !remounted && owned_stamp(target, &file.target).await?.is_some() {
        return Ok(true);
    }
    let Some((original, original_stamp)) = open_entry(source).await.map_err(recovery_io)? else {
        return Ok(true);
    };
    if original_stamp.directory {
        return Ok(true);
    }
    if let Some((copy, stamp)) = open_entry(target).await.map_err(recovery_io)?
        && !stamp.directory
    {
        let copied = if original_stamp.same_owner(&stamp) {
            drop((original, copy));
            is_separate_link(source, target).await?
        } else if !spend(budget, stamp.len) {
            return Ok(false);
        } else {
            is_leading_copy(original, copy, cancel).await?
        };
        if copied {
            discard_copy(
                db,
                &plan.task_id,
                (source, &original_stamp),
                (target, &stamp),
            )
            .await?;
        }
    }
    if remounted {
        plan.flat.files.remove(target);
        plan.forget_targets(|path| path == target);
    }
    Ok(true)
}

/// 比对可能持续数分钟：持发布锁确认两边都没变、路径也没被别的任务占用，再删副本。
/// 返回 `false` 表示路径已属于别的任务，没有删。
async fn discard_copy(
    db: &Db,
    task_id: &str,
    (source, source_stamp): (&Path, &EntryStamp),
    (target, target_stamp): (&Path, &EntryStamp),
) -> Result<bool, String> {
    let _publication = db.lock_reuse_publication().await;
    for (path, expected) in [(source, source_stamp), (target, target_stamp)] {
        let unchanged = open_entry(path)
            .await
            .map_err(recovery_io)?
            .is_some_and(|(_, observed)| expected.same_version(&observed));
        if !unchanged {
            return Err("move recovery: files changed while being compared".into());
        }
    }
    if path_claimed(db, task_id, parent_dir(target)?, target).await? {
        return Ok(false);
    }
    remove_known_entry(target, false).await?;
    Ok(true)
}

/// `copy` 的内容是否是 `source` 的开头部分（含完整副本与空文件）。
async fn is_leading_copy(
    source: tokio::fs::File,
    copy: tokio::fs::File,
    cancel: &CancellationToken,
) -> Result<bool, String> {
    use std::io::Read as _;

    let (mut source, mut copy) = (source.into_std().await, copy.into_std().await);
    let cancel = cancel.clone();
    let compared: std::io::Result<bool> = tokio::task::spawn_blocking(move || {
        let mut expected = vec![0; COMPARE_CHUNK];
        let mut actual = vec![0; COMPARE_CHUNK];
        loop {
            if cancel.is_cancelled() {
                return Err(std::io::Error::other("comparison cancelled"));
            }
            let len = copy.read(&mut actual)?;
            if len == 0 {
                return Ok(true);
            }
            match source.read_exact(&mut expected[..len]) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false);
                }
                Err(error) => return Err(error),
            }
            if expected[..len] != actual[..len] {
                return Ok(false);
            }
        }
    })
    .await
    .map_err(|error| format!("move recovery: {error}"))?;
    compared.map_err(|error| format!("move recovery: {error}"))
}

async fn open_entry(path: &Path) -> std::io::Result<Option<(tokio::fs::File, EntryStamp)>> {
    let meta = match tokio::fs::symlink_metadata(path).await {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !meta.is_file() && !meta.is_dir() {
        return Err(std::io::Error::other("unsupported task file type"));
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    options.custom_flags(
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS
            | windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
    );
    let file = options.open(path).await?;
    let file = file.into_std().await;
    let stamp = EntryStamp::from_file(&file)?;
    Ok(Some((tokio::fs::File::from_std(file), stamp)))
}

async fn require_entry(path: &Path) -> std::io::Result<(tokio::fs::File, EntryStamp)> {
    open_entry(path)
        .await?
        .ok_or_else(|| std::io::ErrorKind::NotFound.into())
}

async fn require_unbound(path: &Path) -> Result<(), String> {
    match tokio::fs::symlink_metadata(path).await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("move recovery: {error}")),
        Ok(_) => Err(NO_OWNERSHIP_PROOF.into()),
    }
}

async fn remove_known_entry(path: &Path, directory: bool) -> Result<(), String> {
    let result = if directory {
        // Only remove a directory once its recorded children are gone.
        tokio::fs::remove_dir(path).await
    } else {
        tokio::fs::remove_file(path).await
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        // 登记过的子项都已先删：剩下的是别人放进来的文件（如 `.DS_Store`），连目录一起留下。
        Err(error) if directory && error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(error) => Err(format!("move cleanup: {error}")),
    }
}

fn parent_dir(path: &Path) -> Result<&str, String> {
    path.parent()
        .and_then(Path::to_str)
        .ok_or_else(|| "move: invalid parent path".into())
}

/// 没起跑过的同名任务不算：它的名字只是候选，算进来会留下旧文件，或让任务一直锁在搬移日志上。
async fn path_claimed(db: &Db, id: &str, dir: &str, path: &Path) -> Result<bool, String> {
    let name = crate::path_guard::file_name(path).map_err(|e| format!("move: {e}"))?;
    // 库里的保存目录按原文比较，可能带末尾斜杠，`Path::parent` 得到的不带。
    let base = dir.trim_end_matches(std::path::is_separator);
    let mut spellings = vec![dir.to_owned()];
    for spelling in [
        base.to_owned(),
        format!("{base}/"),
        format!("{base}{}", std::path::MAIN_SEPARATOR),
    ] {
        if !spelling.is_empty() && !spellings.contains(&spelling) {
            spellings.push(spelling);
        }
    }
    for dir in &spellings {
        let owners = db
            .list_file_owners(dir, name)
            .await
            .map_err(|e| format!("move: {e:#}"))?;
        if owners.iter().any(|owner| owner != id) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 新位置已生效，旧文件却不能确认是多余的副本：留给用户，不再为它保留搬移日志，否则任务会
/// 一直不能删除、改名或重下。
fn keep_source(path: &Path, reason: &str) {
    crate::logger::log_warn!(
        "[task-edit] keeping {} after the move: {reason}",
        path.display()
    );
}

async fn remove_regular_entries(
    db: &Db,
    task_id: &str,
    copies: &BTreeMap<PathBuf, RegularCopy>,
    committed: bool,
) -> Result<(), String> {
    // Child names sort after their parents. Remove only recorded entries.
    for (target, copy) in copies.iter().rev() {
        let (keep, keep_stamp, remove, remove_stamp) = if committed {
            (target, &copy.target, &copy.source_path, &copy.source)
        } else {
            (&copy.source_path, &copy.source, target, &copy.target)
        };
        if path_claimed(db, task_id, parent_dir(remove)?, remove).await? {
            if committed {
                keep_source(remove, "it now belongs to another task");
                continue;
            }
            return Err("move cleanup: path now belongs to another task".into());
        }
        let observed = open_entry(remove)
            .await
            .map_err(|e| format!("move cleanup: {e}"))?;
        // 新位置已生效、旧文件也已不在：没有可清理的，新文件之后被用户怎样处理都与搬移无关。
        if committed && observed.is_none() {
            continue;
        }
        let retained = open_entry(keep)
            .await
            .map_err(|error| format!("move recovery: retained copy unavailable: {error}"))?;
        let Some((_, retained)) = retained else {
            // 新目录还在、只是文件没了：用户删掉或移走了它，旧文件是仅剩的一份。目录也不在时
            // 可能是磁盘未挂载，保留日志下次再看。
            let root = keep
                .ancestors()
                .skip(1)
                .find(|dir| !copies.contains_key(*dir));
            if committed
                && let Some(root) = root
                && tokio::fs::try_exists(root)
                    .await
                    .map_err(|error| format!("move recovery: {error}"))?
            {
                keep_source(remove, "the moved copy is gone");
                continue;
            }
            return Err("move recovery: retained copy unavailable".into());
        };
        // 副本已在上次中断的恢复里删掉，日志还留着旧归属：源文件在就够了。
        if observed.is_none() {
            continue;
        }
        if !keep_stamp.same_version(&retained) {
            if committed {
                keep_source(remove, "the moved copy has changed since");
                continue;
            }
            return Err("move recovery: retained copy changed".into());
        }
        if committed
            && let Some(expected) = &copy.target_version
            && PersistentFileVersion::capture(keep)
                .await
                .map_err(|error| format!("move recovery: {error}"))?
                .as_ref()
                != Some(expected)
        {
            keep_source(remove, "the moved video has changed since");
            continue;
        }
        let Some((_, observed)) = observed else {
            continue;
        };
        if committed {
            if !remove_stamp.same_version(&observed) {
                keep_source(remove, "it has changed since the move");
                continue;
            }
        } else if !remove_stamp.same_owner(&observed) {
            return Err("move cleanup: copy changed".into());
        }
        remove_known_entry(remove, remove_stamp.directory).await?;
    }
    Ok(())
}

#[cfg(feature = "bt")]
async fn flat_io<T: Send + 'static>(
    run: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(run)
        .await
        .map_err(|e| format!("move: {e}"))?
        .map_err(|e| format!("move: {e}"))
}

/// Persist a Move Storage destination before any journal can refer to it.
/// This does not depend on the source existing, including for empty moves.
#[cfg(feature = "bt")]
pub(crate) fn prepare_move_destination(
    to: &Path,
    #[cfg(not(windows))] sync_directory: SyncDir,
) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        with_windows_move_destination(to, |_| Ok(()))
    }
    #[cfg(not(windows))]
    {
        std::fs::create_dir_all(to)?;
        sync_move_destination(to, sync_directory)
    }
}

#[cfg(all(feature = "bt", not(windows)))]
fn sync_move_destination(to: &Path, sync_directory: SyncDir) -> std::io::Result<()> {
    let resolved = to.canonicalize()?;
    // An earlier attempt may have created the entire chain before a barrier
    // failed. Existence does not establish which of the parent entries stuck.
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt as _;
    #[cfg(unix)]
    let device = resolved.metadata()?.dev();
    for dir in resolved.ancestors() {
        #[cfg(unix)]
        if dir.metadata()?.dev() != device {
            // The destination's mount root has no entry in the parent FS.
            break;
        }
        sync_directory(dir)?;
    }
    Ok(())
}

#[cfg(all(feature = "bt", windows))]
fn missing_directories(path: &Path) -> std::io::Result<usize> {
    for (missing, ancestor) in path.ancestors().enumerate() {
        match std::fs::metadata(ancestor) {
            Ok(_) => return Ok(missing),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::ErrorKind::NotFound.into())
}

#[cfg(all(feature = "bt", windows))]
fn with_windows_move_destination<T>(
    to: &Path,
    finish: impl FnOnce(&Path) -> std::io::Result<T>,
) -> std::io::Result<T> {
    use std::{io::ErrorKind, path::Component};

    let missing = missing_directories(to)?;
    let existing = to.ancestors().nth(missing).ok_or(ErrorKind::NotFound)?;
    let suffix = to
        .strip_prefix(existing)
        .map_err(|_| ErrorKind::InvalidInput)?;
    let mut parent = existing.canonicalize()?;
    let mut pins = Vec::with_capacity(missing + 1);
    pins.push(open_windows_flat_directory(&parent, false)?);
    // Unsupported filesystems fail closed; do not require a privileged
    // volume handle for ordinary local NTFS or create directories elsewhere.
    require_local_ntfs(&parent)?;
    for component in suffix.components() {
        let Component::Normal(name) = component else {
            return Err(ErrorKind::InvalidInput.into());
        };
        // Publish each component with its own no-clobber write-through rename.
        // An interrupted attempt can only leave a prefix published this way;
        // retrying from that prefix does not skip a deferred ancestor barrier.
        let scratch = tempfile::tempdir_in(&parent)?;
        let original = open_rename_directory(scratch.path())?;
        let identity = handle_file_identity(&original)?;
        let scratch = scratch.keep();
        parent.push(name);
        let result = rename_open_file(&original, &parent, false);
        drop(original);
        if let Err(error) = result {
            if open_windows_flat_directory(&scratch, true)
                .and_then(|dir| handle_file_identity(&dir))
                .is_ok_and(|current| current == identity)
                && let Err(cleanup) = std::fs::remove_dir(&scratch)
            {
                tracing::warn!(path = %scratch.display(), %cleanup, "could not remove unpublished move directory");
            }
            return Err(error);
        }
        let published = open_windows_flat_directory(&parent, false)?;
        if handle_file_identity(&published)? != identity {
            return Err(flat_directories_changed());
        }
        // Hold each exact ancestor binding until the complete path is proved.
        pins.push(published);
    }
    if to.canonicalize()? != parent {
        return Err(flat_directories_changed());
    }
    finish(&parent)
}

#[cfg(all(feature = "bt", windows))]
fn open_windows_flat_directory(path: &Path, share_delete: bool) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let directory = std::fs::OpenOptions::new()
        .access_mode(if share_delete { 0 } else { FILE_LIST_DIRECTORY })
        .share_mode(
            FILE_SHARE_READ | FILE_SHARE_WRITE | if share_delete { FILE_SHARE_DELETE } else { 0 },
        )
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = directory.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    Ok(directory)
}

#[cfg(feature = "bt")]
fn sync_legacy_target_directories(path: &Path, sync_directory: SyncDir) -> std::io::Result<()> {
    let resolved = std::fs::canonicalize(path)?;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt as _;
    #[cfg(unix)]
    let device = std::fs::metadata(&resolved)?.dev();
    for dir in resolved.ancestors() {
        #[cfg(unix)]
        if std::fs::metadata(dir)?.dev() != device {
            break;
        }
        sync_directory(dir)?;
    }
    Ok(())
}

#[cfg(feature = "bt")]
async fn read_flat_directories(from: &str, to: &str) -> Result<FlatMoveDirs, String> {
    let (from, to) = (PathBuf::from(from), PathBuf::from(to));
    flat_io(move || FlatMoveDirs::read(&from, &to)).await
}

#[cfg(feature = "bt")]
fn verify_flat_directories(from: &Path, to: &Path, expected: &FlatMoveDirs) -> std::io::Result<()> {
    if FlatMoveDirs::read(from, to)? == *expected {
        Ok(())
    } else {
        Err(flat_directories_changed())
    }
}

#[cfg(feature = "bt")]
fn flat_directories_changed() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "flat Properties cleanup is waiting for its original storage",
    )
}

#[cfg(feature = "bt")]
fn flat_target_changed() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "published flat torrent target changed",
    )
}

#[cfg(all(feature = "bt", windows))]
fn pin_windows_flat_target(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };

    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(flat_target_changed());
    }
    Ok(file)
}

#[cfg(all(feature = "bt", windows))]
fn remove_windows_flat_copy(
    path: &Path,
    owner: &FlatFileStamp,
    publication: Option<&WindowsFlatEditPublication>,
    retire_to: Option<&Path>,
) -> std::io::Result<bool> {
    use sha2::{Digest as _, Sha256};
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Ok(false);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    let file = match open_rename_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !owner.same_owner(&FlatFileStamp::from_file(&file)?) {
        let Some(publication) = publication else {
            return Ok(false);
        };
        if handle_file_identity(&file)? != publication.identity {
            return Ok(false);
        }
        let mut digest = Sha256::new();
        std::io::copy(&mut &file, &mut digest)?;
        if hex::encode(digest.finalize()) != publication.digest {
            return Ok(false);
        }
    }
    if let Some(private) = retire_to {
        // Durably remove the public binding before dropping its journal.
        rename_open_file(&file, private, false)?;
    }
    crate::bt_durability::delete_open_file(file)?;
    Ok(true)
}

#[cfg(feature = "bt")]
fn owns_file(path: &Path, owner: &FlatFileStamp) -> std::io::Result<bool> {
    Ok(FlatFileStamp::read(path)?.is_some_and(|current| owner.same_owner(&current)))
}

#[cfg(feature = "bt")]
fn sync_owned_file(path: &Path, owner: &FlatFileStamp) -> std::io::Result<()> {
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(flat_target_changed());
    }
    // FlushFileBuffers requires GENERIC_WRITE for a regular file on Windows.
    let file = std::fs::File::options()
        .read(true)
        .write(cfg!(windows))
        .open(path)?;
    if !owner.same_owner(&FlatFileStamp::from_file(&file)?) {
        return Err(flat_target_changed());
    }
    crate::output::flush_all_blocking(&file)
}

#[cfg(feature = "bt")]
async fn owned_stamp(path: &Path, owner: &FlatFileStamp) -> Result<Option<FlatFileStamp>, String> {
    let path = path.to_owned();
    let stamp = flat_io(move || FlatFileStamp::read(&path)).await?;
    Ok(stamp.filter(|stamp| owner.same_owner(stamp)))
}

#[cfg(feature = "bt")]
async fn create_flat_destination(
    source: &Path,
    target: &Path,
    force_copy: bool,
) -> Result<(FlatEditFile, tokio::fs::File, Option<tokio::fs::File>), String> {
    let (source, target) = (source.to_owned(), target.to_owned());
    flat_io(move || {
        if !std::fs::symlink_metadata(&source)?.is_file() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let input = std::fs::File::open(&source)?;
        let from = FlatFileStamp::from_file(&input)?;
        let linked = if cfg!(windows) || force_copy {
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
                copy_digest: None,
                #[cfg(windows)]
                windows: None,
            },
            tokio::fs::File::from_std(input),
            output,
        ))
    })
    .await
}

pub(crate) fn source_error(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound {
        "missing-source-file".into()
    } else {
        format!("move: {error}")
    }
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
    source: &Path,
    target: &Path,
) -> Result<Option<tokio::fs::File>, String> {
    match tokio::fs::hard_link(source, target).await {
        Ok(()) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err("target-exists".into())
        }
        Err(error) if hard_link_can_copy(&error) => create_copy_destination(target).await.map(Some),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && matches!(tokio::fs::symlink_metadata(source).await, Err(e) if e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Err(source_error(error))
        }
        Err(error) => Err(format!("move: {error}")),
    }
}

async fn create_copy_destination(target: &Path) -> Result<tokio::fs::File, String> {
    match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .await
    {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err("target-exists".into())
        }
        Err(error) => Err(format!("move: {error}")),
    }
}

async fn copy_open_file(
    input: &mut tokio::fs::File,
    output: &mut tokio::fs::File,
) -> Result<(), String> {
    tokio::io::copy(input, output)
        .await
        .map_err(|e| format!("move: {e}"))?;
    finish_copy(input, output).await
}

/// 返回写完（或中断）后目标的归属，以及复制结果（内容摘要）。
#[cfg(feature = "bt")]
async fn copy_flat_file(
    mut input: tokio::fs::File,
    mut output: tokio::fs::File,
    cancel: &CancellationToken,
) -> Result<(FlatFileStamp, Result<String, String>), String> {
    use sha2::{Digest as _, Sha256};
    use tokio::io::AsyncReadExt as _;

    let mut digest = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    let result = async {
        loop {
            if cancel.is_cancelled() {
                return Err("edit-cancelled".into());
            }
            let len = input
                .read(&mut buf)
                .await
                .map_err(|e| format!("move: {e}"))?;
            if len == 0 {
                break;
            }
            let chunk = &buf[..len];
            digest.update(chunk);
            output
                .write_all(chunk)
                .await
                .map_err(|e| format!("move: {e}"))?;
        }
        finish_copy(&input, &mut output).await
    }
    .await;
    // Settle a pending Tokio write even on cancellation or read failure.
    // Publication and rollback both reopen this leaf without write sharing.
    let output = output.into_std().await;
    let interrupted = result.is_err();
    let written = flat_io(move || {
        // exFAT / FAT32 要落盘后 inode 才定下来；写不下去的盘照样取现在的归属。
        if interrupted && let Err(error) = output.sync_all() {
            tracing::debug!(%error, "flush interrupted flat copy");
        }
        FlatFileStamp::from_file(&output)
    })
    .await?;
    Ok((written, result.map(|()| hex::encode(digest.finalize()))))
}

async fn finish_copy(input: &tokio::fs::File, output: &mut tokio::fs::File) -> Result<(), String> {
    let metadata = input.metadata().await.map_err(|e| format!("move: {e}"))?;
    let modified = metadata.modified();
    output.flush().await.map_err(|e| format!("move: {e}"))?;
    // 换盘不改变文件时间（「使用服务器文件时间」）；目标盘不支持时照常搬完。
    // 先于权限：源文件只读时，部分系统不再允许改时间。
    let writer = output
        .try_clone()
        .await
        .map_err(|e| format!("move: {e}"))?
        .into_std()
        .await;
    let kept = tokio::task::spawn_blocking(move || writer.set_modified(modified?))
        .await
        .map_err(|e| format!("move: {e}"))?;
    if let Err(error) = kept {
        tracing::debug!(%error, "moved file keeps its copy time");
    }
    output
        .set_permissions(metadata.permissions())
        .await
        .map_err(|e| format!("move: {e}"))?;
    crate::output::flush_all(output)
        .await
        .map_err(|e| format!("move: {e}"))?;
    Ok(())
}

async fn copy_regular_tree(
    db: &Db,
    plan: &mut MovePlan,
    index: usize,
    is_primary: bool,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let mut pending = vec![plan.pairs[index].clone()];
    let mut directories = Vec::new();
    let mut root = true;
    while let Some((source, target)) = pending.pop() {
        if cancel.is_cancelled() {
            return Err("edit-cancelled".into());
        }
        let is_root = std::mem::take(&mut root);
        if !is_root {
            if path_claimed(db, &plan.task_id, parent_dir(&source)?, &source).await? {
                return Err("shared-source-file".into());
            }
            if path_claimed(db, &plan.task_id, parent_dir(&target)?, &target).await? {
                return Err("target-exists".into());
            }
        }
        let (input, source_stamp) = require_entry(&source).await.map_err(source_error)?;
        let directory = source_stamp.directory;
        let long_copy = source_stamp.len >= PROOF_BEFORE_COPY_LEN;
        let video = if is_root && is_primary && !directory {
            db.dash_pair_video_checkpoint(&plan.task_id)
                .await
                .map_err(|e| format!("move: {e}"))?
                .validated(&source)
                .await
                .map_err(|e| format!("move: {e}"))?
        } else {
            None
        };
        let output = if directory {
            tokio::fs::create_dir(&target)
                .await
                .map_err(|e| format!("move: {e}"))?;
            None
        } else if video.is_some() {
            // Removing either hard link would invalidate the raw video checkpoint.
            Some(create_copy_destination(&target).await?)
        } else {
            create_destination(&source, &target).await?
        };
        plan.created.push(target.clone());
        let (published, target_stamp) = require_entry(&target)
            .await
            .map_err(|e| format!("move: {e}"))?;
        let output = if let Some(output) = output {
            let output = output.into_std().await;
            let stamp = EntryStamp::from_file(&output).map_err(|e| format!("move: {e}"))?;
            if !target_stamp.same_owner(&stamp) {
                return Err("move: target binding changed during publication".into());
            }
            Some(tokio::fs::File::from_std(output))
        } else {
            None
        };
        if !directory && output.is_none() && !source_stamp.same_version(&target_stamp) {
            return Err("move: source binding changed during publication".into());
        }
        let copy = RegularCopy {
            source_path: source.clone(),
            source: source_stamp,
            target: target_stamp,
            target_version: None,
        };
        plan.regular.insert(target.clone(), copy);
        if video.is_some() || (output.is_some() && long_copy) {
            // Record ownership before the long copy so recovery can unlink
            // a partly written target while leaving its source checkpoint intact.
            // Shorter copies are settled by comparing them with their source.
            plan.save(db).await?;
        }
        let copy = plan.regular.get_mut(&target).ok_or("missing copy proof")?;
        if directory {
            let permissions = input.metadata().await.map_err(source_error)?.permissions();
            directories.push((target.clone(), permissions));
            let mut entries = tokio::fs::read_dir(&source).await.map_err(source_error)?;
            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|e| format!("move: {e}"))?
            {
                pending.push((entry.path(), target.join(entry.file_name())));
            }
        } else if let Some(mut output) = output {
            let mut input = input;
            let result = tokio::select! {
                () = cancel.cancelled() => Err("edit-cancelled".into()),
                result = copy_open_file(&mut input, &mut output) => result,
            };
            // A cancelled Tokio write can still hold the file open during rollback.
            let output = output.into_std().await;
            let written = EntryStamp::from_file(&output).map_err(|e| format!("move: {e}"))?;
            if let Err(error) = result {
                // exFAT / FAT32 首次写入会换 inode：回滚要按现在的归属认领半成品。
                copy.target = written;
                return Err(error);
            }
            drop(output);
            let (published, observed) = require_entry(&target)
                .await
                .map_err(|e| format!("move: {e}"))?;
            if !written.same_version(&observed) || copy.source.len != observed.len {
                return Err("move: target binding changed during publication".into());
            }
            let (_, source_now) = require_entry(&source).await.map_err(source_error)?;
            if !copy.source.same_version(&source_now) {
                return Err("move: source changed during publication".into());
            }
            if let Some(video) = video {
                let version = PersistentFileVersion::of(&published.into_std().await)
                    .map_err(|error| format!("move: {error}"))?;
                let video = video
                    .relocated(&source, &target)
                    .await
                    .map_err(|error| format!("move: {error}"))?;
                if PersistentFileVersion::capture(&target)
                    .await
                    .map_err(|error| format!("move: {error}"))?
                    .as_ref()
                    != Some(&version)
                {
                    return Err("move: relocated DASH video changed during publication".into());
                }
                copy.target_version = Some(version);
                plan.raw_video = Some((target, video));
            }
            copy.target = observed;
        } else {
            #[cfg(unix)]
            crate::output::flush_all(&published)
                .await
                .map_err(|e| format!("move: {e}"))?;
            #[cfg(not(unix))]
            drop(published);
        }
    }
    for (path, permissions) in directories.into_iter().rev() {
        let (directory, observed) = require_entry(&path)
            .await
            .map_err(|e| format!("move: {e}"))?;
        if !plan.regular[&path].target.same_owner(&observed) {
            return Err("move: target directory changed during publication".into());
        }
        #[cfg(unix)]
        {
            directory
                .set_permissions(permissions)
                .await
                .map_err(|e| format!("move: {e}"))?;
            crate::output::flush_all(&directory)
                .await
                .map_err(|e| format!("move: {e}"))?;
        }
        #[cfg(not(unix))]
        tokio::fs::set_permissions(&path, permissions)
            .await
            .map_err(|e| format!("move: {e}"))?;
        #[cfg(not(unix))]
        drop(directory);
    }
    #[cfg(unix)]
    sync_regular_destination(&plan.pairs[index].1).await?;
    Ok(())
}

#[cfg(unix)]
async fn sync_regular_destination(target: &Path) -> Result<(), String> {
    let target = tokio::fs::canonicalize(target)
        .await
        .map_err(|e| format!("move: {e}"))?;
    let (_, stamp) = require_entry(&target).await.map_err(source_error)?;
    for parent in target.ancestors().skip(1) {
        let (directory, parent_stamp) = require_entry(parent).await.map_err(source_error)?;
        if stamp.identity.0 != parent_stamp.identity.0 {
            break;
        }
        crate::output::flush_all(&directory)
            .await
            .map_err(|e| format!("move: {e}"))?;
    }
    Ok(())
}

#[cfg(all(test, any(unix, windows)))]
mod regular_tests {
    use super::{Db, MovePlan, recover};
    use crate::file_exists::ExistsDecision;
    use crate::task_edit::PreparedEdit;
    use std::path::Path;
    use tokio_util::sync::CancellationToken;

    fn move_fixture(root: &Path, name: &str) -> std::io::Result<MovePlan> {
        let from = root.join("from");
        let to = root.join("to");
        std::fs::create_dir(&from)?;
        Ok(MovePlan {
            task_id: "ordinary-move".into(),
            old_dir: from.to_string_lossy().into_owned(),
            new_dir: to.to_string_lossy().into_owned(),
            old_name: name.into(),
            new_name: name.into(),
            pairs: vec![(from.join(name), to.join(name))],
            ..MovePlan::default()
        })
    }

    /// 跨盘改目录走复制：文件时间要跟着走，否则「使用服务器文件时间」失效。
    #[tokio::test]
    async fn a_copied_file_keeps_its_modification_time() -> Result<(), Box<dyn std::error::Error>> {
        use tokio::io::AsyncWriteExt as _;

        let root = std::env::temp_dir().join(format!("fluxdown-mtime-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let source = std::fs::File::create(root.join("source"))?;
        source.set_modified(modified)?;
        drop(source);
        let input = tokio::fs::File::open(root.join("source")).await?;
        let mut output = tokio::fs::File::create(root.join("target")).await?;
        output.write_all(b"bytes").await?;
        super::finish_copy(&input, &mut output).await?;
        drop(output);
        assert_eq!(
            std::fs::metadata(root.join("target"))?.modified()?,
            modified
        );
        std::fs::remove_dir_all(&root)?;
        Ok(())
    }

    async fn edit_for_move(
        db: &Db,
        plan: &MovePlan,
    ) -> Result<PreparedEdit, Box<dyn std::error::Error>> {
        let original = db
            .load_task_by_id(&plan.task_id)
            .await?
            .ok_or("missing move fixture")?;
        let mut updated = original.clone();
        updated.save_dir.clone_from(&plan.new_dir);
        updated.file_name.clone_from(&plan.new_name);
        Ok(PreparedEdit {
            original,
            updated,
            cookies: String::new(),
            referrer: String::new(),
            headers: Default::default(),
            profile: None,
            reconnect: false,
            relocate: true,
        })
    }

    #[tokio::test]
    async fn task_edit_registers_only_the_partial_it_published() {
        for publish_partial in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut plan = move_fixture(root.path(), "download.bin").unwrap();
            let old_partial = format!("download (1).bin{}", crate::path_guard::TEMP_EXT);
            let new_partial = format!("renamed.bin{}", crate::path_guard::TEMP_EXT);
            plan.new_name = "renamed.bin".into();
            plan.pairs.clear();
            if publish_partial {
                let source = Path::new(&plan.old_dir).join(&old_partial);
                std::fs::write(&source, b"partial").unwrap();
                plan.pairs
                    .push((source, Path::new(&plan.new_dir).join(&new_partial)));
            } else {
                std::fs::create_dir(&plan.new_dir).unwrap();
                std::fs::write(Path::new(&plan.new_dir).join(&old_partial), b"foreign").unwrap();
            }
            let db = Db::connect("sqlite::memory:").await.unwrap();
            db.seed_builtin_queues().await.unwrap();
            db.insert_task(
                &plan.task_id,
                "https://example.com/download.bin",
                &plan.old_name,
                &plan.old_dir,
                1,
                7,
                "",
                crate::model::MAIN_QUEUE_ID,
                "",
                2,
            )
            .await
            .unwrap();
            sqlx::query("UPDATE tasks SET http_partial_name = $1 WHERE id = $2")
                .bind(&old_partial)
                .bind(&plan.task_id)
                .execute(db.pool())
                .await
                .unwrap();
            db.record_http_resume_identity(&plan.task_id, "!", false)
                .await
                .unwrap();
            db.insert_segments(&plan.task_id, &[(0, 0, 9)])
                .await
                .unwrap();
            db.update_segment_progress(&plan.task_id, 0, 7)
                .await
                .unwrap();
            let edit = edit_for_move(&db, &plan).await.unwrap();
            plan.publish(&db, &CancellationToken::new()).await.unwrap();
            db.commit_task_edit(&edit, Some(&mut plan)).await.unwrap();
            let stored = db.load_cleanup_task(&plan.task_id).await.unwrap().unwrap();
            assert_eq!(stored.save_dir, plan.new_dir);
            if publish_partial {
                assert_eq!(stored.http_partial_name, new_partial);
                assert_eq!(db.http_resume_identity(&plan.task_id).await.unwrap(), "!");
                let segments = db.load_segments(&plan.task_id).await.unwrap();
                assert_eq!(segments[0].downloaded_bytes, 7);
                assert_eq!(
                    std::fs::read(Path::new(&plan.new_dir).join(new_partial)).unwrap(),
                    b"partial",
                );
            } else {
                assert!(stored.http_partial_name.is_empty());
                assert!(
                    db.http_resume_identity(&plan.task_id)
                        .await
                        .unwrap()
                        .is_empty()
                );
                assert!(db.load_segments(&plan.task_id).await.unwrap().is_empty());
                assert_eq!(
                    std::fs::read(Path::new(&plan.new_dir).join(old_partial)).unwrap(),
                    b"foreign",
                );
            }
        }
    }

    #[tokio::test]
    async fn raw_video_checkpoint_survives_relocation_recovery() {
        for committed in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut plan = move_fixture(root.path(), "video.mp4").unwrap();
            let (source, target) = plan.pairs[0].clone();
            std::fs::write(&source, b"raw video").unwrap();
            let db = Db::connect("sqlite::memory:").await.unwrap();
            db.seed_builtin_queues().await.unwrap();
            db.insert_task(
                &plan.task_id,
                "https://example.com/video.mp4",
                &plan.old_name,
                &plan.old_dir,
                1,
                9,
                "",
                crate::model::MAIN_QUEUE_ID,
                "",
                2,
            )
            .await
            .unwrap();
            db.record_dash_pair_video_output(&plan.task_id, &source, 9, "")
                .await
                .unwrap();
            let edit = edit_for_move(&db, &plan).await.unwrap();
            plan.publish(&db, &CancellationToken::new()).await.unwrap();
            if committed {
                db.commit_task_edit(&edit, Some(&mut plan)).await.unwrap();
            }
            let key = plan.key();
            drop(plan);
            recover(&db).await.unwrap();

            let (kept, removed) = if committed {
                (target, source)
            } else {
                (source, target)
            };
            assert_eq!(std::fs::read(&kept).unwrap(), b"raw video");
            assert!(!removed.exists());
            assert_eq!(
                db.validated_pair_video_bytes(&edit.original.task_id, &kept)
                    .await
                    .unwrap(),
                Some(9),
            );
            assert_eq!(db.get_config(&key).await.unwrap(), None);
        }
    }

    #[tokio::test]
    async fn task_edit_refuses_a_source_reused_after_planning() {
        let root = tempfile::tempdir().unwrap();
        let mut plan = move_fixture(root.path(), "data.bin").unwrap();
        let (source, target) = plan.pairs[0].clone();
        std::fs::write(&source, b"retained").unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        db.insert_task(
            "reuse",
            "https://example.com/data.bin",
            &plan.old_name,
            &plan.old_dir,
            1,
            8,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            3,
        )
        .await
        .unwrap();
        db.set_exists_decision("reuse", ExistsDecision::Reuse.as_db())
            .await
            .unwrap();

        assert_eq!(
            plan.publish(&db, &CancellationToken::new()).await,
            Err("shared-source-file".into()),
        );
        assert_eq!(std::fs::read(source).unwrap(), b"retained");
        assert!(!target.exists());
        assert_eq!(db.get_config(&plan.key()).await.unwrap(), None);
    }

    /// 新位置生效后文件又被改动：两份都留下，但日志必须清掉，任务不能一直锁着。
    #[tokio::test]
    async fn a_changed_file_after_a_committed_move_does_not_lock_the_task() {
        for change_target in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut plan = move_fixture(root.path(), "data.bin").unwrap();
            let (source, target) = plan.pairs[0].clone();
            std::fs::write(&source, b"download").unwrap();
            let db = Db::connect("sqlite::memory:").await.unwrap();
            db.seed_builtin_queues().await.unwrap();
            db.insert_task(
                &plan.task_id,
                "https://example.com/data.bin",
                &plan.old_name,
                &plan.new_dir,
                1,
                8,
                "",
                crate::model::MAIN_QUEUE_ID,
                "",
                3,
            )
            .await
            .unwrap();
            plan.publish(&db, &CancellationToken::new()).await.unwrap();
            let key = plan.key();
            drop(plan);
            let changed = if change_target { &target } else { &source };
            std::fs::write(changed, b"edited by the user").unwrap();

            recover(&db).await.unwrap();
            assert_eq!(std::fs::read(changed).unwrap(), b"edited by the user");
            assert!(source.exists() && target.exists());
            assert_eq!(db.get_config(&key).await.unwrap(), None);
        }
    }

    #[tokio::test]
    async fn ordinary_move_recovery_preserves_the_last_copy() {
        for committed in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut plan = move_fixture(root.path(), "data.bin").unwrap();
            let (source, target) = plan.pairs[0].clone();
            std::fs::write(&source, b"download").unwrap();
            let db = Db::connect("sqlite::memory:").await.unwrap();
            db.seed_builtin_queues().await.unwrap();
            let stored_dir = if committed {
                &plan.new_dir
            } else {
                &plan.old_dir
            };
            db.insert_task(
                &plan.task_id,
                "https://example.com/data.bin",
                &plan.old_name,
                stored_dir,
                1,
                8,
                "",
                crate::model::MAIN_QUEUE_ID,
                "",
                3,
            )
            .await
            .unwrap();
            plan.publish(&db, &CancellationToken::new()).await.unwrap();
            let key = plan.key();
            drop(plan);
            let retained = if committed {
                std::fs::remove_file(target).unwrap();
                source
            } else {
                std::fs::remove_file(source).unwrap();
                target
            };
            // 新位置已生效时留下旧文件并放开任务；未生效时任务还指着缺失的源文件，日志必须留着。
            assert_eq!(recover(&db).await.is_ok(), committed);
            assert_eq!(std::fs::read(retained).unwrap(), b"download");
            assert_eq!(db.get_config(&key).await.unwrap().is_none(), committed);
        }
    }

    /// 新位置已生效、目标盘未挂载：旧文件与日志都留着，盘回来后再清理。
    #[tokio::test]
    async fn move_recovery_waits_for_a_missing_target_directory() {
        let root = tempfile::tempdir().unwrap();
        let mut plan = move_fixture(root.path(), "data.bin").unwrap();
        let (source, target) = plan.pairs[0].clone();
        std::fs::write(&source, b"download").unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        db.insert_task(
            &plan.task_id,
            "https://example.com/data.bin",
            &plan.old_name,
            &plan.new_dir,
            1,
            8,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            3,
        )
        .await
        .unwrap();
        plan.publish(&db, &CancellationToken::new()).await.unwrap();
        let key = plan.key();
        let mounted = std::path::PathBuf::from(&plan.new_dir);
        let unmounted = root.path().join("unmounted");
        drop(plan);

        std::fs::rename(&mounted, &unmounted).unwrap();
        assert!(recover(&db).await.is_err());
        assert_eq!(std::fs::read(&source).unwrap(), b"download");
        assert!(db.get_config(&key).await.unwrap().is_some());

        std::fs::rename(&unmounted, &mounted).unwrap();
        recover(&db).await.unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read(target).unwrap(), b"download");
        assert!(db.get_config(&key).await.unwrap().is_none());
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// 任务仍在旧位置、日志已写但没有任何归属：进程在复制途中被杀后的样子。
    async fn killed_during_copy(plan: &MovePlan) -> Result<Db, Box<dyn std::error::Error>> {
        let db = Db::connect("sqlite::memory:").await?;
        db.seed_builtin_queues().await?;
        db.insert_task(
            &plan.task_id,
            "https://example.com/data.bin",
            &plan.old_name,
            &plan.old_dir,
            1,
            8,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            2,
        )
        .await?;
        std::fs::create_dir(&plan.new_dir)?;
        plan.save(&db).await?;
        Ok(db)
    }

    /// 复制途中被杀：半成品可以清掉，任务恢复可用；不是副本的文件原样保留。
    #[tokio::test]
    async fn an_interrupted_copy_is_discarded_only_when_it_matches_its_source() -> TestResult {
        let cases: [(&[u8], bool); 6] = [
            (b"", true),
            (b"down", true),
            (b"download", true),
            (b"foreign", false),
            (b"downtown", false),
            (b"download and more", false),
        ];
        for (left_behind, discarded) in cases {
            let root = tempfile::tempdir()?;
            let plan = move_fixture(root.path(), "data.bin")?;
            let (source, target) = plan.pairs[0].clone();
            std::fs::write(&source, b"download")?;
            let db = killed_during_copy(&plan).await?;
            std::fs::write(&target, left_behind)?;
            recover(&db).await?;
            assert_eq!(std::fs::read(&source)?, b"download");
            assert_eq!(target.exists(), !discarded, "{left_behind:?}");
            if !discarded {
                assert_eq!(std::fs::read(&target)?, left_behind);
            }
            assert!(db.get_config(&plan.key()).await?.is_none());
        }
        Ok(())
    }

    /// 日志记下的归属已对不上（exFAT / FAT32 首次写入换 inode）：按内容认领，不能一直卡住。
    #[tokio::test]
    async fn an_interrupted_copy_with_a_stale_proof_is_settled_by_content() -> TestResult {
        for (left_behind, discarded) in [(b"down", true), (b"mine", false)] {
            let root = tempfile::tempdir()?;
            let mut plan = move_fixture(root.path(), "data.bin")?;
            let (source, target) = plan.pairs[0].clone();
            std::fs::write(&source, b"download")?;
            let db = killed_during_copy(&plan).await?;
            std::fs::write(&target, b"")?;
            let stamp = |path: &Path| super::EntryStamp::from_file(&std::fs::File::open(path)?);
            plan.regular.insert(
                target.clone(),
                super::RegularCopy {
                    source_path: source.clone(),
                    source: stamp(&source)?,
                    target: stamp(&target)?,
                    target_version: None,
                },
            );
            plan.created.push(target.clone());
            plan.save(&db).await?;
            // 旧文件留着，新文件才不会复用同一个 inode。
            std::fs::rename(&target, root.path().join("first-inode"))?;
            std::fs::write(&target, left_behind)?;
            recover(&db).await?;
            assert_eq!(std::fs::read(&source)?, b"download");
            assert_eq!(target.exists(), !discarded);
            assert!(db.get_config(&plan.key()).await?.is_none());
        }
        Ok(())
    }

    /// 归属仍有效，但副本已被上次中断的恢复删掉、源文件又换了标识；或同名路径已被别的任务登记：
    /// 都要解锁，后者的文件留给对方。没起跑过的同名任务不算占用。
    #[tokio::test]
    async fn a_recorded_copy_that_is_gone_or_claimed_does_not_block_the_task() -> TestResult {
        for claimed in [None, Some((3, "")), Some((3, "/")), Some((2, ""))] {
            let root = tempfile::tempdir()?;
            let mut plan = move_fixture(root.path(), "data.bin")?;
            let (source, target) = plan.pairs[0].clone();
            std::fs::write(&source, b"download")?;
            let db = killed_during_copy(&plan).await?;
            std::fs::write(&target, b"down")?;
            let stamp = |path: &Path| super::EntryStamp::from_file(&std::fs::File::open(path)?);
            plan.regular.insert(
                target.clone(),
                super::RegularCopy {
                    source_path: source.clone(),
                    source: stamp(&source)?,
                    target: stamp(&target)?,
                    target_version: None,
                },
            );
            plan.created.push(target.clone());
            plan.save(&db).await?;
            if let Some((status, slash)) = claimed {
                db.insert_task(
                    "other",
                    "https://example.com/other.bin",
                    "data.bin",
                    &format!("{}{slash}", plan.new_dir),
                    1,
                    8,
                    "",
                    crate::model::MAIN_QUEUE_ID,
                    "",
                    2,
                )
                .await?;
                db.update_task_status("other", status, "").await?;
                recover(&db).await?;
                let left = std::fs::read(&target).ok();
                assert_eq!(left.as_deref(), (status == 3).then_some(&b"down"[..]));
            } else {
                std::fs::remove_file(&target)?;
                std::fs::rename(&source, root.path().join("first-inode"))?;
                std::fs::write(&source, b"download")?;
                super::remove_regular_entries(&db, &plan.task_id, &plan.regular, false).await?;
                recover(&db).await?;
            }
            assert_eq!(std::fs::read(&source)?, b"download");
            assert!(db.get_config(&plan.key()).await?.is_none());
        }
        Ok(())
    }

    /// 源文件已不在时，残留可能是唯一的副本。
    #[tokio::test]
    async fn an_interrupted_copy_without_its_source_is_kept() -> TestResult {
        let root = tempfile::tempdir()?;
        let plan = move_fixture(root.path(), "data.bin")?;
        let target = plan.pairs[0].1.clone();
        let db = killed_during_copy(&plan).await?;
        std::fs::write(&target, b"down")?;
        assert!(recover(&db).await.is_err());
        assert_eq!(std::fs::read(&target)?, b"down");
        assert!(db.get_config(&plan.key()).await?.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn an_interrupted_hard_link_is_discarded() -> TestResult {
        let root = tempfile::tempdir()?;
        let plan = move_fixture(root.path(), "data.bin")?;
        let (source, target) = plan.pairs[0].clone();
        std::fs::write(&source, b"download")?;
        let db = killed_during_copy(&plan).await?;
        std::fs::hard_link(&source, &target)?;
        recover(&db).await?;
        assert_eq!(std::fs::read(&source)?, b"download");
        assert!(!target.exists());
        Ok(())
    }

    /// 目录只复制了一部分：副本逐层清掉；混进了别的文件则保留它。
    #[tokio::test]
    async fn an_interrupted_tree_copy_is_discarded_around_foreign_files() -> TestResult {
        for foreign in [false, true] {
            let root = tempfile::tempdir()?;
            let plan = move_fixture(root.path(), "torrent")?;
            let (source, target) = plan.pairs[0].clone();
            std::fs::create_dir_all(source.join("sub"))?;
            std::fs::write(source.join("a.bin"), b"first")?;
            std::fs::write(source.join("sub/b.bin"), b"second")?;
            let db = killed_during_copy(&plan).await?;
            std::fs::create_dir_all(target.join("sub"))?;
            std::fs::write(target.join("a.bin"), b"first")?;
            std::fs::write(target.join("sub/b.bin"), b"sec")?;
            if foreign {
                std::fs::write(target.join("sub/mine.txt"), b"mine")?;
            }
            recover(&db).await?;
            assert!(db.get_config(&plan.key()).await?.is_none());
            assert_eq!(std::fs::read(source.join("sub/b.bin"))?, b"second");
            assert_eq!(target.exists(), foreign);
            if foreign {
                assert_eq!(std::fs::read(target.join("sub/mine.txt"))?, b"mine");
                assert!(!target.join("a.bin").exists());
                assert!(!target.join("sub/b.bin").exists());
            }
        }
        Ok(())
    }

    /// 仅删记录后迟到的清理把日志写了回来：下次启动删掉日志，文件不动。
    #[tokio::test]
    async fn a_journal_without_its_task_is_dropped() -> TestResult {
        let root = tempfile::tempdir()?;
        let plan = move_fixture(root.path(), "data.bin")?;
        let (source, target) = plan.pairs[0].clone();
        std::fs::write(&source, b"download")?;
        let db = killed_during_copy(&plan).await?;
        std::fs::write(&target, b"down")?;
        db.delete_task(&plan.task_id).await?;
        db.set_config(&plan.key(), &serde_json::to_string(&plan)?)
            .await?;

        assert_eq!(super::recover_at_startup(&db).await, (vec![], vec![]));
        assert_eq!(db.get_config(&plan.key()).await?, None);
        assert_eq!(std::fs::read(&source)?, b"download");
        assert_eq!(std::fs::read(&target)?, b"down");
        Ok(())
    }

    /// 大残留不在启动时比对；后台取消后日志仍在，下次照常清理。
    #[tokio::test]
    async fn a_large_leftover_is_deferred_and_survives_cancellation() -> TestResult {
        let root = tempfile::tempdir()?;
        let plan = move_fixture(root.path(), "data.bin")?;
        let (source, target) = plan.pairs[0].clone();
        std::fs::write(&source, b"download")?;
        let db = killed_during_copy(&plan).await?;
        std::fs::write(&target, b"down")?;
        let (deferred, _, error) = super::recover_journals(
            &db,
            Some(3),
            #[cfg(feature = "bt")]
            super::sync_dir,
        )
        .await;
        assert_eq!(error, None);
        assert_eq!(deferred, std::slice::from_ref(&plan.task_id));
        assert!(target.exists());

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(
            super::recover_task(&db, &plan.task_id, &cancelled)
                .await
                .is_err()
        );
        assert!(target.exists());
        assert!(db.get_config(&plan.key()).await?.is_some());

        super::recover_task(&db, &plan.task_id, &CancellationToken::new()).await?;
        assert!(!target.exists());
        assert!(db.get_config(&plan.key()).await?.is_none());
        Ok(())
    }

    #[cfg(feature = "bt")]
    #[tokio::test]
    async fn torrent_tree_cleanup_keeps_files_added_after_publication() {
        let root = tempfile::tempdir().unwrap();
        let mut plan = move_fixture(root.path(), "torrent").unwrap();
        let (source, target) = plan.pairs[0].clone();
        std::fs::create_dir(&source).unwrap();
        std::fs::write(source.join("payload.bin"), b"torrent").unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        plan.publish(&db, &CancellationToken::new()).await.unwrap();
        let unrelated = source.join("other.bin");
        std::fs::write(&unrelated, b"other download").unwrap();
        let key = plan.key();
        plan.clean_sources(&db).await.unwrap();
        assert!(db.get_config(&key).await.unwrap().is_none());
        assert!(!source.join("payload.bin").exists());
        assert_eq!(std::fs::read(unrelated).unwrap(), b"other download");
        assert_eq!(
            std::fs::read(target.join("payload.bin")).unwrap(),
            b"torrent"
        );
    }
}

#[cfg(all(test, feature = "bt", any(unix, windows)))]
mod tests {
    #[cfg(windows)]
    use super::recover;
    use super::{FlatEditCopies, FlatFileStamp, MovePlan, sync_dir};
    #[cfg(unix)]
    use super::{flat_move_digest, flat_target_changed};
    use crate::db::Db;
    use std::{collections::HashSet, path::Path};
    use tokio_util::sync::CancellationToken;

    const CONTENTS: &[u8] = b"original";
    const CHANGED: &[u8] = b"modified";

    async fn publish_flat_copy(root: &Path) -> Result<(Db, MovePlan), Box<dyn std::error::Error>> {
        let from = root.join("from");
        let to = root.join("to");
        std::fs::create_dir(&from)?;
        let name = "file.bin";
        let source = from.join(name);
        std::fs::write(&source, CONTENTS)?;
        let mut plan = MovePlan {
            task_id: "flat-copy-proof".into(),
            old_dir: from.to_str().ok_or("non-UTF-8 source")?.into(),
            old_name: name.into(),
            new_dir: to.to_str().ok_or("non-UTF-8 destination")?.into(),
            new_name: name.into(),
            pairs: vec![(source, to.join(name))],
            flat: FlatEditCopies::new(HashSet::from([name.into()])),
            ..Default::default()
        };
        let db = Db::connect("sqlite::memory:").await?;
        plan.publish_with(&db, &CancellationToken::new(), true, sync_dir)
            .await?;
        Ok((db, plan))
    }

    /// 旧文件清完之前用户删掉、换掉或改过任一份：旧文件留下，任务解锁。
    #[tokio::test]
    #[cfg(not(windows))]
    async fn flat_cleanup_unlocks_after_a_copy_is_changed() -> Result<(), Box<dyn std::error::Error>>
    {
        type Change = fn(&Path, &Path) -> std::io::Result<()>;
        let cases: [(&str, Change, bool); 6] = [
            ("untouched", |_, _| Ok(()), false),
            ("deleted", |_, target| std::fs::remove_file(target), true),
            (
                "replaced",
                |_, target| {
                    std::fs::remove_file(target)?;
                    std::fs::write(target, CHANGED)
                },
                true,
            ),
            (
                "edited",
                |_, target| std::fs::write(target, b"longer edit"),
                true,
            ),
            (
                "source",
                |source, _| std::fs::write(source, b"longer edit"),
                true,
            ),
            (
                "old folder gone",
                |source, _| std::fs::remove_dir_all(source.parent().unwrap_or(source)),
                false,
            ),
        ];
        for (case, change, kept) in cases {
            let root = tempfile::tempdir()?;
            let (db, plan) = publish_flat_copy(root.path()).await?;
            let (source, target) = plan.pairs[0].clone();
            db.insert_task(
                &plan.task_id,
                "torrent-file://fixture.torrent",
                "file.bin",
                &plan.new_dir,
                1,
                1,
                "",
                "",
                "",
                3,
            )
            .await?;
            let key = plan.key();
            let raw = serde_json::to_string(&plan)?;
            db.set_config(&key, &raw).await?;
            change(&source, &target)?;
            let after = std::fs::read(&target).ok();
            let cancel = CancellationToken::new();
            let recovered =
                super::recover_journal(&db, &key, &raw, &mut None, &cancel, sync_dir).await;
            assert_eq!(recovered, Ok(true), "{case}");
            assert!(db.get_config(&key).await?.is_none(), "{case}");
            assert_eq!(source.exists(), kept, "{case}");
            assert_eq!(std::fs::read(&target).ok(), after, "{case}");
        }
        Ok(())
    }

    /// 旧文件清完之前已归别的任务：留给对方，本任务解锁。
    #[tokio::test]
    async fn flat_cleanup_leaves_a_source_claimed_by_another_task()
    -> Result<(), Box<dyn std::error::Error>> {
        for slash in ["", "/"] {
            let root = tempfile::tempdir()?;
            let (db, plan) = publish_flat_copy(root.path()).await?;
            let (source, target) = plan.pairs[0].clone();
            for (id, dir) in [
                (plan.task_id.as_str(), plan.new_dir.clone()),
                ("other", format!("{}{slash}", plan.old_dir)),
            ] {
                db.insert_task(
                    id,
                    "torrent-file://fixture.torrent",
                    "file.bin",
                    &dir,
                    1,
                    1,
                    "",
                    "",
                    "",
                    3,
                )
                .await?;
                db.update_task_status(id, 3, "").await?;
            }
            let key = plan.key();
            let raw = serde_json::to_string(&plan)?;
            db.set_config(&key, &raw).await?;
            let cancel = CancellationToken::new();
            let recovered =
                super::recover_journal(&db, &key, &raw, &mut None, &cancel, sync_dir).await;
            assert_eq!(recovered, Ok(true));
            assert!(db.get_config(&key).await?.is_none());
            assert_eq!(std::fs::read(&source)?, CONTENTS);
            assert_eq!(std::fs::read(&target)?, CONTENTS);
        }
        Ok(())
    }

    /// 重新挂载会换设备号：日志里源文件、目标与目录的身份全部对不上，任务仍须解锁。
    #[tokio::test]
    #[cfg(not(windows))]
    async fn flat_copy_unlocks_after_its_volumes_are_remounted()
    -> Result<(), Box<dyn std::error::Error>> {
        fn remount(value: &mut serde_json::Value) {
            match value {
                serde_json::Value::Object(map) => {
                    for (key, value) in map {
                        if key == "identity" {
                            value[0] = 1.into();
                        } else {
                            remount(value);
                        }
                    }
                }
                serde_json::Value::Array(values) => values.iter_mut().for_each(remount),
                _ => {}
            }
        }
        for (committed, source_exists) in [(false, true), (false, false), (true, true)] {
            let root = tempfile::tempdir()?;
            let (db, plan) = publish_flat_copy(root.path()).await?;
            let (source, target) = plan.pairs[0].clone();
            let dir = if committed {
                &plan.new_dir
            } else {
                &plan.old_dir
            };
            db.insert_task(
                &plan.task_id,
                "torrent-file://fixture.torrent",
                "file.bin",
                dir,
                1,
                1,
                "",
                "",
                "",
                3,
            )
            .await?;
            if !source_exists {
                std::fs::remove_file(&source)?;
            }
            let key = plan.key();
            let mut journal = serde_json::to_value(&plan)?;
            remount(&mut journal);
            let raw = journal.to_string();
            db.set_config(&key, &raw).await?;
            let cancel = CancellationToken::new();
            let recovered =
                super::recover_journal(&db, &key, &raw, &mut None, &cancel, sync_dir).await;
            assert_eq!(recovered.is_ok(), source_exists);
            assert_eq!(db.get_config(&key).await?.is_none(), source_exists);
            assert_eq!(source.exists(), source_exists);
            // 源文件还在才删副本；已提交的新位置与唯一的副本都留下。
            assert_eq!(target.exists(), committed || !source_exists);
        }
        Ok(())
    }

    #[tokio::test]
    #[cfg(not(windows))]
    async fn flat_copy_killed_midway_is_discarded_by_content()
    -> Result<(), Box<dyn std::error::Error>> {
        for (left, kept) in [(&CONTENTS[..3], false), (b"user file".as_slice(), true)] {
            let root = tempfile::tempdir()?;
            let (db, mut plan) = publish_flat_copy(root.path()).await?;
            let (source, target) = plan.pairs[0].clone();
            std::fs::write(&target, left)?;
            // exFAT 换过 inode：日志里的归属指向另一个文件。
            let stale = FlatFileStamp::read(&source)?.ok_or("source stamp")?;
            plan.flat.files.get_mut(&target).ok_or("proof")?.target = stale;
            let cancel = CancellationToken::new();
            assert!(!super::discard_unproved_copies(&db, &mut plan, &mut Some(1), &cancel).await?);
            assert!(super::discard_unproved_copies(&db, &mut plan, &mut None, &cancel).await?);
            plan.rollback(&db).await?;
            assert_eq!(target.exists(), kept);
            assert_eq!(std::fs::read(source)?, CONTENTS);
        }
        Ok(())
    }

    #[tokio::test]
    async fn flat_copy_rollback_keeps_target_when_source_disappears() {
        let root = tempfile::tempdir().unwrap();
        let (db, plan) = publish_flat_copy(root.path()).await.unwrap();
        let (source, target) = plan.pairs[0].clone();
        let key = plan.key();
        std::fs::remove_file(source).unwrap();

        assert!(plan.rollback(&db).await.is_err());
        assert_eq!(std::fs::read(target).unwrap(), CONTENTS);
        assert!(db.get_config(&key).await.unwrap().is_some());
    }

    fn change_contents_preserving_stamp(path: &Path, contents: &[u8]) -> std::io::Result<()> {
        let before = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::NotFound)?;
        let modified = path.metadata()?.modified()?;
        std::fs::write(path, contents)?;
        std::fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(modified)?;
        assert!(FlatFileStamp::read(path)?.as_ref() == Some(&before));
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn flat_copy_cleanup_rejects_target_write_during_source_hash() {
        let root = tempfile::tempdir().unwrap();
        let (_, plan) = publish_flat_copy(root.path()).await.unwrap();
        let (source, target) = &plan.pairs[0];
        let error = plan
            .clean_flat_sources(sync_dir, |path, stamp| {
                if path == source {
                    change_contents_preserving_stamp(target, CHANGED)?;
                }
                flat_move_digest(path, stamp)
            })
            .unwrap_err();
        assert_eq!(error.to_string(), flat_target_changed().to_string());
        assert_eq!(std::fs::read(source).unwrap(), CONTENTS);
        assert_eq!(std::fs::read(target).unwrap(), CHANGED);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn flat_copy_cleanup_rejects_rebound_target_after_hash() {
        let root = tempfile::tempdir().unwrap();
        let (_, plan) = publish_flat_copy(root.path()).await.unwrap();
        let (source, target) = &plan.pairs[0];
        let error = plan
            .clean_flat_sources(sync_dir, |path, stamp| {
                let digest = flat_move_digest(path, stamp)?;
                if path == target {
                    std::fs::rename(target, target.with_extension("parked"))?;
                    std::fs::write(target, CONTENTS)?;
                }
                Ok(digest)
            })
            .unwrap_err();
        assert_eq!(error.to_string(), flat_target_changed().to_string());
        assert_eq!(std::fs::read(source).unwrap(), CONTENTS);
        assert_eq!(std::fs::read(target).unwrap(), CONTENTS);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn flat_copy_cleanup_preserves_new_source_version_after_hash() {
        let root = tempfile::tempdir().unwrap();
        let (_, plan) = publish_flat_copy(root.path()).await.unwrap();
        let (source, target) = &plan.pairs[0];
        let new_source = b"updated original";
        let error = plan
            .clean_flat_sources(sync_dir, |path, stamp| {
                let digest = flat_move_digest(path, stamp)?;
                if path == target {
                    std::fs::write(source, new_source)?;
                }
                Ok(digest)
            })
            .unwrap_err();
        assert_eq!(error.to_string(), flat_target_changed().to_string());
        assert_eq!(std::fs::read(source).unwrap(), new_source);
        assert_eq!(std::fs::read(target).unwrap(), CONTENTS);
    }

    /// 旧文件被占用没删成，用户随后自己删掉：普通用户打不开卷句柄，任务也须解锁。
    #[cfg(windows)]
    #[tokio::test]
    async fn flat_cleanup_unlocks_when_the_old_file_is_already_gone()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let (db, plan) = publish_flat_copy(root.path()).await?;
        db.insert_task(
            &plan.task_id,
            "torrent-file://fixture.torrent",
            &plan.new_name,
            &plan.new_dir,
            1,
            1,
            "",
            "",
            "",
            3,
        )
        .await?;
        let (source, target) = &plan.pairs[0];
        std::fs::remove_file(source)?;
        super::recover_with(&db, |_| Err(std::io::ErrorKind::PermissionDenied.into())).await?;
        assert!(db.get_config(&plan.key()).await?.is_none());
        assert_eq!(std::fs::read(target)?, CONTENTS);
        Ok(())
    }

    /// 旧文件已改名待删、尚未删除时退出。
    #[cfg(windows)]
    async fn retire_flat_copy(root: &Path) -> Result<(Db, MovePlan), Box<dyn std::error::Error>> {
        let (db, mut plan) = publish_flat_copy(root).await?;
        db.seed_builtin_queues().await?;
        db.insert_task(
            &plan.task_id,
            "torrent-file://fixture.torrent",
            &plan.new_name,
            &plan.new_dir,
            1,
            CONTENTS.len() as i64,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            0,
        )
        .await?;
        plan.flat.cleanup_armed = true;
        plan.retire_windows_flat_source(0, sync_dir)?;
        plan.save_flat_proof(&db).await?;
        Ok((db, plan))
    }

    /// 改成待删名后、记录之前被杀，原名又被别的文件占用：没有管理员权限也要解锁，对方的文件留下。
    #[cfg(windows)]
    #[tokio::test]
    async fn a_retired_source_with_its_name_taken_does_not_block_the_task()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let (db, mut plan) = retire_flat_copy(root.path()).await?;
        let (source, target) = plan.pairs[0].clone();
        let windows = plan
            .flat
            .files
            .get_mut(&target)
            .and_then(|file| file.windows.as_mut())
            .ok_or("missing retirement proof")?;
        windows.retired = false;
        windows.tombstone = None;
        let tombstone = windows.sibling(&source, "retired");
        plan.save_flat_proof(&db).await?;
        std::fs::write(&source, b"another download")?;

        super::recover_with(&db, |_| Err(std::io::ErrorKind::PermissionDenied.into())).await?;
        assert!(db.get_config(&plan.key()).await?.is_none());
        assert_eq!(std::fs::read(&source)?, b"another download");
        assert_eq!(std::fs::read(&target)?, CONTENTS);
        assert!(!tombstone.exists());
        Ok(())
    }

    /// 待删的旧文件在用户改过或删掉新副本后改回原名，任务解锁。
    #[cfg(windows)]
    #[tokio::test]
    async fn a_retired_source_returns_when_the_new_copy_changed()
    -> Result<(), Box<dyn std::error::Error>> {
        for (edit, occupied) in [
            (Some(&b"a longer user edit"[..]), false),
            (None, false),
            (None, true),
        ] {
            let root = tempfile::tempdir()?;
            let (db, plan) = retire_flat_copy(root.path()).await?;
            let (source, target) = &plan.pairs[0];
            let tombstone = plan.flat.files[target]
                .windows
                .as_ref()
                .ok_or("missing retirement proof")?
                .sibling(source, "retired");
            assert!(tombstone.exists() && !source.exists());
            match edit {
                Some(bytes) => std::fs::write(target, bytes)?,
                None => std::fs::remove_file(target)?,
            }
            if occupied {
                std::fs::create_dir(source)?;
            }
            recover(&db).await?;
            if occupied {
                assert!(source.is_dir());
                assert_eq!(std::fs::read(&tombstone)?, CONTENTS);
            } else {
                assert_eq!(std::fs::read(source)?, CONTENTS);
                assert!(!tombstone.exists());
            }
            assert_eq!(std::fs::read(target).ok().as_deref(), edit);
            assert!(db.get_config(&plan.key()).await?.is_none());
        }
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_retired_source_is_removed_only_when_the_new_copy_is_intact()
    -> Result<(), Box<dyn std::error::Error>> {
        for contents in [CHANGED, CONTENTS] {
            let root = tempfile::tempdir()?;
            let (db, plan) = retire_flat_copy(root.path()).await?;
            let (source, target) = &plan.pairs[0];
            let tombstone = plan.flat.files[target]
                .windows
                .as_ref()
                .ok_or("missing retirement proof")?
                .sibling(source, "retired");
            assert_eq!(std::fs::read(&tombstone)?, CONTENTS);
            change_contents_preserving_stamp(target, contents)?;

            let recovered = recover(&db).await;
            let pending = db.get_config(&plan.key()).await?.is_some();
            assert_eq!(pending, recovered.is_err());
            assert_eq!(std::fs::read(target)?, contents);
            if contents == CONTENTS {
                recovered?;
                assert!(!tombstone.exists() && !source.exists());
            } else {
                // 认出改动时旧文件改回原名，认不出时留在待删名下。
                let kept = if pending { &tombstone } else { source };
                assert_eq!(std::fs::read(kept)?, CONTENTS);
            }
        }
        Ok(())
    }
}
