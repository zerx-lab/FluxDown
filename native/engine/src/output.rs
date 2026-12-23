use crate::path_guard::TEMP_EXT;
use crate::path_guard::ensure_parent;
use crate::path_guard::file_name;
use crate::path_guard::with_output_context;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;

use crate::db::Db;
use crate::error::DownloadError;
use crate::publication::ReusePublication;
use crate::temp_file_guard::TempFileGuard;

/// Persist a finished file whose writers are closed, before a rename publishes it.
///
/// Every call flushes the whole file to disk: sync once per output, never per segment.
/// The handle must be writable because Windows rejects `FlushFileBuffers` on read-only ones.
pub(crate) async fn sync_output(path: &Path) -> io::Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .await
        .map_err(|source| with_output_context("open for sync", path, source))?;
    persist(path, flush_all(&file)).await
}

/// Persist everything written so far through `file`, the open handle of `path`.
pub(crate) async fn sync_written(file: &mut File, path: &Path) -> io::Result<()> {
    file.flush().await?;
    persist(path, flush_data(file)).await
}

async fn persist(path: &Path, sync: impl Future<Output = io::Result<()>>) -> io::Result<()> {
    #[cfg(test)]
    sync_probe::check(path)?;
    sync.await
        .map_err(|source| with_output_context("sync", path, source))?;
    #[cfg(test)]
    sync_probe::record(path);
    Ok(())
}

/// Blocking counterpart of [`sync_output`] for a copy whose source is about to be removed.
#[cfg(feature = "bt")]
pub(crate) fn sync_copied_file(path: &Path) -> io::Result<()> {
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(file) => {
            flush_all_blocking(&file).map_err(|source| with_output_context("sync", path, source))
        }
        // The copy inherits a read-only source's permissions.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            tracing::debug!(path = %path.display(), %error, "read-only copy was not flushed");
            Ok(())
        }
        // A virus scanner can briefly deny write access to a new file.
        #[cfg(windows)]
        Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => {
            tracing::debug!(path = %path.display(), %error, "locked copy was not flushed");
            Ok(())
        }
        Err(error) => Err(with_output_context("open for sync", path, error)),
    }
}

/// 下载目录里的文件刷盘都用这一组函数，不直接用 `sync_all` / `sync_data`：卷不支持
/// `F_FULLFSYNC` 时退回普通 `fsync`，两者都不支持才放行，不能让下载、搬移或改目录永远
/// 无法完成。空间不足与 I/O 错误照常上报。
pub(crate) fn flush_all_blocking(file: &std::fs::File) -> io::Result<()> {
    settle_flush(file, file.sync_all())
}

/// 同 [`flush_all_blocking`]，不保证文件时间等元数据。
pub(crate) fn flush_data_blocking(file: &std::fs::File) -> io::Result<()> {
    settle_flush(file, file.sync_data())
}

/// [`flush_all_blocking`] 的异步版本。
pub(crate) async fn flush_all(file: &File) -> io::Result<()> {
    settle_flush_async(file, file.sync_all().await).await
}

/// 文件长度，不存在为 `None`。其他错误照常返回：权限或网络盘故障当成「文件没了」会清空进度。
pub(crate) async fn existing_len(path: &Path) -> io::Result<Option<u64>> {
    match tokio::fs::metadata(path).await {
        Ok(meta) => Ok(Some(meta.len())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// [`flush_data_blocking`] 的异步版本。
pub(crate) async fn flush_data(file: &File) -> io::Result<()> {
    settle_flush_async(file, file.sync_data().await).await
}

async fn settle_flush_async(file: &File, synced: io::Result<()>) -> io::Result<()> {
    match synced {
        Err(error) if flush_unsupported(&error) => {
            let file = file.try_clone().await?.into_std().await;
            tokio::task::spawn_blocking(move || settle_flush(&file, Err(error)))
                .await
                .map_err(io::Error::other)?
        }
        synced => synced,
    }
}

fn settle_flush(file: &std::fs::File, synced: io::Result<()>) -> io::Result<()> {
    match synced {
        Err(error) if flush_unsupported(&error) => match crate::disk_space::plain_fsync(file) {
            Err(error) if flush_unsupported(&error) => {
                tracing::debug!(%error, "volume does not support flushing");
                Ok(())
            }
            synced => synced,
        },
        synced => synced,
    }
}

/// SMB 等网络卷与部分虚拟文件系统不支持 `F_FULLFSYNC`。
#[cfg(target_vendor = "apple")]
fn flush_unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL)
    )
}

#[cfg(not(target_vendor = "apple"))]
const fn flush_unsupported(_error: &io::Error) -> bool {
    false
}

#[cfg(all(test, target_vendor = "apple"))]
mod flush_tests {
    use super::{settle_flush, settle_flush_async};
    use std::io;

    /// 只有「不支持」才退回普通 `fsync`；后者成功即算刷盘，其余错误照常上报。
    #[tokio::test]
    async fn only_an_unsupported_flush_falls_back() -> io::Result<()> {
        let file = tempfile::tempfile()?;
        let failed = |code| Err(io::Error::from_raw_os_error(code));
        assert!(settle_flush(&file, failed(libc::ENOTSUP)).is_ok());
        assert!(settle_flush(&file, failed(libc::ENOSPC)).is_err());
        assert!(settle_flush(&file, failed(libc::EIO)).is_err());
        let file = tokio::fs::File::from_std(file);
        assert!(
            settle_flush_async(&file, failed(libc::ENOTSUP))
                .await
                .is_ok()
        );
        assert!(settle_flush_async(&file, failed(libc::EIO)).await.is_err());
        Ok(())
    }
}

/// Records completed syncs per path, and injects sync failures.
/// Tests share the process, so callers must use unique paths.
#[cfg(test)]
pub(crate) mod sync_probe {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    type Synced = (PathBuf, Option<u64>);

    static SYNCED: Mutex<Vec<Synced>> = Mutex::new(Vec::new());
    static FAILING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
        state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn check(path: &Path) -> io::Result<()> {
        if lock(&FAILING).iter().any(|failing| failing == path) {
            return Err(io::Error::other("injected sync failure"));
        }
        Ok(())
    }

    pub(super) fn record(path: &Path) {
        let len = std::fs::metadata(path).ok().map(|meta| meta.len());
        lock(&SYNCED).push((path.to_path_buf(), len));
    }

    /// File length at each sync of `path`; `None` means the file was already renamed away.
    pub(crate) fn lengths(path: &Path) -> Vec<Option<u64>> {
        lock(&SYNCED)
            .iter()
            .filter(|(synced, _)| synced == path)
            .map(|(_, len)| *len)
            .collect()
    }

    pub(crate) fn fail(path: &Path) {
        lock(&FAILING).push(path.to_path_buf());
    }

    pub(crate) fn heal(path: &Path) {
        lock(&FAILING).retain(|failing| failing != path);
    }
}

/// Track actual audio output, not the existence of a manifest or audio URL.
pub(crate) async fn reserve_audio_partial(
    db: &Db,
    task: &str,
    path: &Path,
    legacy_checkpoint: bool,
) -> Result<TempFileGuard, DownloadError> {
    ensure_parent(path).await?;
    let lease = TempFileGuard::acquire(path, task).await?;
    let name = file_name(path)?;
    if db.audio_partial_name(task).await? != name {
        if !legacy_checkpoint && tokio::fs::try_exists(path).await? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("unowned audio partial: {}", path.display()),
            )
            .into());
        }
        db.record_audio_partial(task, name).await?;
    }
    Ok(lease)
}

pub(crate) async fn publish_audio(
    db: &Db,
    task: &str,
    temp: &Path,
    dest: &Path,
) -> Result<(), DownloadError> {
    file_name(dest)?;
    claim_rename(temp, dest).await?;
    register_audio_publication(db, task, temp, dest).await
}

/// Publish a deduplicated sidecar without exposing its tentative name to
/// reuse before registration succeeds or the rename has been rolled back.
pub(crate) async fn publish_numbered_audio(
    db: &Db,
    task: &str,
    temp: &Path,
    dir: &Path,
    name: &str,
    avoid: &HashSet<String>,
) -> Result<PathBuf, DownloadError> {
    let publication = ReusePublication::lock(db).await;
    let chosen = claim_output_name_locked(
        &publication,
        temp,
        dir,
        name,
        &crate::file_exists::OverwritePolicy::Never,
        avoid,
        false,
    )
    .await?;
    let dest = dir.join(chosen);
    register_audio_publication(db, task, temp, &dest).await?;
    Ok(dest)
}

async fn register_audio_publication(
    db: &Db,
    task: &str,
    temp: &Path,
    dest: &Path,
) -> Result<(), DownloadError> {
    let name = file_name(dest)?;
    if let Err(error) = db.record_audio_output(task, name).await {
        if let Err(rollback) = claim_rename(dest, temp).await {
            crate::logger::report_error("audio-output", "roll back audio publication", &rollback);
        }
        return Err(error.into());
    }
    Ok(())
}

pub(crate) async fn remove_muxed_audio(
    db: &Db,
    task: &str,
    path: &Path,
    temporary: bool,
) -> Result<(), DownloadError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if temporary {
        db.record_audio_partial(task, "").await?;
    } else {
        db.record_audio_output(task, "").await?;
    }
    Ok(())
}

pub(crate) fn build_audio_path(video_path: &Path) -> PathBuf {
    let stem = video_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let file_name = format!("{}.audio.m4a", stem);
    match video_path.parent() {
        Some(parent) => parent.join(file_name),
        None => PathBuf::from(file_name),
    }
}

pub(crate) async fn dedup_output_name(
    dir: &Path,
    name: &str,
    reserved: Option<&std::collections::HashSet<PathBuf>>,
    avoid: &std::collections::HashSet<String>,
    overwrite: &crate::file_exists::OverwritePolicy,
    companion_audio: bool,
) -> String {
    let reserved = reserved.cloned();
    let dir_owned = dir.to_path_buf();
    let name_owned = name.to_string();
    let avoid = avoid.clone();
    let allow_overwrite = overwrite.permits(name);
    // 磁盘探测是同步 stat(重度冲突时退化为一次目录扫描),放进阻塞池,
    // 不占用 async 工作线程。
    let joined = tokio::task::spawn_blocking(move || {
        dedup_name_by_probe(
            &dir_owned,
            &name_owned,
            &DedupRules {
                reserved: reserved.as_ref(),
                avoid: Some(&avoid),
                allow_overwrite,
                companion_mp4: false,
                companion_audio,
            },
        )
    })
    .await;
    match joined {
        Ok(Ok(chosen)) => chosen,
        Ok(Err(error)) => {
            crate::logger::report_warning("downloader", "probe filename collisions", &error);
            uuid_suffixed_name(name)
        }
        Err(error) => {
            crate::logger::report_warning("downloader", "join filename dedup probe", &error);
            uuid_suffixed_name(name)
        }
    }
}

/// 编号探测阶段逐个 `stat` 的候选数上限。超过后改为整目录扫描一次再在内存里
/// 找空位:同名文件成千上万时,逐个 stat 的总开销(≈ 2k 次系统调用)会超过一次
/// `read_dir`。扫描发生在调用方的锁之外,不会阻塞 actor。
pub(crate) const DEDUP_PROBE_LIMIT: u32 = 32;

/// 编号上限(`name (1)` … `name (9999)`),之后用 UUID 兜底。
pub(crate) const DEDUP_MAX_NUMBER: u32 = 9999;

/// [`dedup_name_by_probe`] 的冲突规则。
#[derive(Clone, Copy)]
pub(crate) struct DedupRules<'a> {
    /// 在途任务已预订的 `.fdownloading` 路径(精确路径比较)。
    pub reserved: Option<&'a std::collections::HashSet<std::path::PathBuf>>,
    /// **小写折叠**的额外占用名(如其他任务已声明但尚未落盘的名字)。
    pub avoid: Option<&'a std::collections::HashSet<String>>,
    /// 原名对应的同名**普通最终文件**可被覆盖(`file_exists_behavior ==
    /// overwrite`):仅目录、`.fdownloading` 临时文件、`reserved`/`avoid` 命中算
    /// 冲突。编号变体恒按保守语义,绝不覆盖真实文件。
    pub allow_overwrite: bool,
    /// HLS:成品是 `<stem>.mp4`,同 stem 的 `.mp4` 已存在同样算冲突。
    pub companion_mp4: bool,
    /// A separate audio track and its temporary file must both be unoccupied.
    pub companion_audio: bool,
}

/// `name` 的 `.mp4` 伴生名(同 stem)。
pub(crate) fn companion_mp4_name(name: &str) -> String {
    let stem = Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    format!("{stem}.mp4")
}

/// 条目是否存在(不跟随符号链接:悬空链接也占名,rename 会覆盖它)。
/// 名字过长等「不可能存在」的错误视为不存在,真正的创建错误由后续写入报告。
pub(crate) fn entry_exists(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidFilename
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// 路径(跟随符号链接)是否为目录;不存在视为否。
pub(crate) fn path_is_dir(path: &Path) -> std::io::Result<bool> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidFilename
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// 单个候选名是否已被占用(逐项 stat)。`overwrite_final` 为真时仅目录算最终名
/// 冲突。**先探临时文件再探最终文件**:兄弟任务恰在两次探测之间把 temp
/// rename 成最终名时,必有一次命中,不会漏判。
pub(crate) fn candidate_taken_by_probe(
    dir: &Path,
    candidate: &str,
    rules: &DedupRules<'_>,
    overwrite_final: bool,
) -> std::io::Result<bool> {
    let temp_name = format!("{candidate}{TEMP_EXT}");
    let temp_path = dir.join(&temp_name);
    if rules
        .reserved
        .is_some_and(|reserved| reserved.contains(&temp_path))
        || rules
            .avoid
            .is_some_and(|avoid| avoid.contains(&candidate.to_lowercase()))
    {
        return Ok(true);
    }
    if entry_exists(&temp_path)? {
        return Ok(true);
    }
    let final_path = dir.join(candidate);
    if rules.companion_audio {
        let audio = build_audio_path(&final_path);
        let mut audio_temp = audio.as_os_str().to_os_string();
        audio_temp.push(TEMP_EXT);
        if entry_exists(Path::new(&audio_temp))? || entry_exists(&audio)? {
            return Ok(true);
        }
    }
    let companion = rules
        .companion_mp4
        .then(|| dir.join(companion_mp4_name(candidate)));
    if overwrite_final {
        if path_is_dir(&final_path)? {
            return Ok(true);
        }
        if let Some(companion) = &companion
            && path_is_dir(companion)?
        {
            return Ok(true);
        }
        return Ok(false);
    }
    if entry_exists(&final_path)? {
        return Ok(true);
    }
    match &companion {
        Some(companion) => entry_exists(companion),
        None => Ok(false),
    }
}

/// 整目录扫描结果(条目名小写折叠)下判定候选名是否被占用。
pub(crate) fn candidate_taken_in_scan(
    dir: &Path,
    candidate: &str,
    rules: &DedupRules<'_>,
    existing: &std::collections::HashSet<String>,
) -> bool {
    let folded = candidate.to_lowercase();
    let temp_name = format!("{candidate}{TEMP_EXT}");
    rules
        .reserved
        .is_some_and(|reserved| reserved.contains(&dir.join(&temp_name)))
        || rules.avoid.is_some_and(|avoid| avoid.contains(&folded))
        || existing.contains(&folded)
        || existing.contains(&temp_name.to_lowercase())
        || (rules.companion_mp4 && existing.contains(&companion_mp4_name(candidate).to_lowercase()))
        || (rules.companion_audio && {
            let audio = build_audio_path(Path::new(&folded));
            let audio = audio.to_string_lossy();
            existing.contains(audio.as_ref()) || existing.contains(&format!("{audio}{TEMP_EXT}"))
        })
}

/// 目录条目名集合(小写折叠)。目录不存在 = 空集。
pub(crate) fn scan_dir_folded(dir: &Path) -> std::io::Result<std::collections::HashSet<String>> {
    let mut existing = std::collections::HashSet::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(existing),
        Err(error) => return Err(error),
    };
    for entry in entries {
        existing.insert(entry?.file_name().to_string_lossy().to_lowercase());
    }
    Ok(existing)
}

// 在探测之前给编号留足字节，保证下载器和续传再次清洗时不会把编号截掉。
pub(crate) fn suffixed_name(original: &str, stem: &str, suffix: impl std::fmt::Display) -> String {
    let mut name = format!("{stem} ({suffix})");
    let budget = crate::naming::MAX_FILENAME_BYTES - (name.len() - stem.len());
    let ext = original.get(stem.len()..).unwrap_or_default();
    let cut = stem.floor_char_boundary(budget.saturating_sub(ext.len()));
    if cut > usize::from(stem.starts_with('.')) {
        if cut < stem.len() {
            name.replace_range(cut..stem.len(), "");
        }
        name.push_str(ext);
    } else {
        // 后段太长，按普通正文截断后再加编号，不能把整个后段丢掉。
        let (prefix, _) = original.split_at(original.floor_char_boundary(budget));
        name.replace_range(..stem.len(), prefix);
    }
    name
}

/// `name` 加 UUID 后缀的唯一名(编号变体全被占用时的兜底,杜绝覆盖)。
pub(crate) fn uuid_suffixed_name(name: &str) -> String {
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    suffixed_name(name, stem, uuid::Uuid::new_v4())
}

/// 按编号升序产出候选名的游标(`name`、`name (1)` … `name (9999)`),每次
/// [`DedupCursor::next_free`] 返回下一个不冲突的候选。
///
/// 不再为每次冲突 `read_dir` 整个目录(数万文件目录下每次数十毫秒):前
/// [`DEDUP_PROBE_LIMIT`] 个编号逐个 `symlink_metadata` 探测,由文件系统自己
/// 裁决大小写(APFS/NTFS 等大小写不敏感文件系统上,探测天然把仅大小写不同
/// 的条目视为同一条目;大小写敏感的文件系统上它们本就是不同文件,rename 不会
/// 互相覆盖);之后才退化为一次折叠扫描(游标内只扫一次,供后续候选复用)。
/// **游标不持任何锁**:「预订」类调用方在锁外推进游标、锁内 `insert`,插入冲突
/// 就继续取下一个候选,不必从头重探。
pub(crate) struct DedupCursor<'a> {
    dir: &'a Path,
    name: &'a str,
    rules: DedupRules<'a>,
    /// 下一个待检查的编号(0 = 原名)。
    next: u32,
    /// 重度冲突时一次性扫得的目录条目(小写折叠)。
    scan: Option<std::collections::HashSet<String>>,
}

impl<'a> DedupCursor<'a> {
    pub(crate) fn new(dir: &'a Path, name: &'a str, rules: DedupRules<'a>) -> Self {
        Self {
            dir,
            name,
            rules,
            next: 0,
            scan: None,
        }
    }

    /// 下一个不冲突的候选名;`1..=9999` 耗尽返回 `None`(调用方自行 UUID 兜底)。
    ///
    /// 目录不存在视为空目录;其余 I/O 错误(如父路径不是目录)返回 `Err`,
    /// 由调用方决定如何处置,绝不当作「空闲」。
    pub(crate) fn next_free(&mut self) -> std::io::Result<Option<String>> {
        let path = Path::new(self.name);
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(self.name);
        while self.next <= DEDUP_MAX_NUMBER {
            let index = self.next;
            self.next += 1;
            let candidate = if index == 0 {
                self.name.to_string()
            } else {
                suffixed_name(self.name, stem, index)
            };
            let taken = if index <= DEDUP_PROBE_LIMIT {
                // 原名按 `allow_overwrite` 放行普通文件;编号变体恒按保守语义。
                let overwrite_final = index == 0 && self.rules.allow_overwrite;
                candidate_taken_by_probe(self.dir, &candidate, &self.rules, overwrite_final)?
            } else {
                // 重度冲突:扫描一次,在内存里找空位。条目名小写折叠(非 UTF-8 经
                // lossy 转换,只可能多让一个编号,不会漏判)。
                if self.scan.is_none() {
                    self.scan = Some(scan_dir_folded(self.dir)?);
                }
                self.scan.as_ref().is_some_and(|existing| {
                    candidate_taken_in_scan(self.dir, &candidate, &self.rules, existing)
                })
            };
            if !taken {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }
}

/// 同步重名去重核心(HTTP 序幕、HTTP 完成期、BT 完成期共用):返回在 `dir` 里
/// 不与既有条目 / 在途预订 / `avoid` 冲突的最小可用名(`name`、`name (1)` …),
/// 编号耗尽时用 UUID 后缀兜底。**不持任何锁**,探测规则见 [`DedupCursor`]。
pub(crate) fn dedup_name_by_probe(
    dir: &Path,
    name: &str,
    rules: &DedupRules<'_>,
) -> std::io::Result<String> {
    Ok(DedupCursor::new(dir, name, *rules)
        .next_free()?
        // 极端兜底:编号变体全被占用时返回原名会导致落盘覆盖,用 UUID 后缀保证唯一。
        .unwrap_or_else(|| uuid_suffixed_name(name)))
}

/// 发布改名:两个写者竞争同名时后到者得 `ErrorKind::AlreadyExists`,决不覆盖
/// 对方(见 [`crate::exclusive_rename::rename_noreplace`])。
pub(crate) async fn claim_rename(src: &Path, dst: &Path) -> std::io::Result<()> {
    claim_rename_checked(src, dst, &mut None).await
}

pub(crate) async fn claim_rename_checked(
    src: &Path,
    dst: &Path,
    verified: &mut Option<crate::file_hash::VerifiedFile>,
) -> std::io::Result<()> {
    let version = verified.take();
    let (src, dst) = (src.to_path_buf(), dst.to_path_buf());
    let (result, version) = tokio::task::spawn_blocking(move || {
        let result = version
            .as_ref()
            .map_or(Ok(()), |version| version.recheck_stage(&src))
            .and_then(|()| crate::exclusive_rename::rename_noreplace(&src, &dst));
        (result, version)
    })
    .await
    .map_err(std::io::Error::other)?;
    *verified = version;
    result
}

/// Use an already-held publication guard when the caller also owns source
/// protection or rollback after the name is claimed.
pub(crate) async fn claim_output_name_locked(
    publication: &crate::publication::ReusePublication<'_>,
    src: &Path,
    save_dir: &Path,
    name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
    avoid: &std::collections::HashSet<String>,
    companion_audio: bool,
) -> Result<String, DownloadError> {
    let mut chosen = name.to_string();
    if companion_audio {
        let audio = build_audio_path(&save_dir.join(name));
        match tokio::fs::symlink_metadata(&audio).await {
            Ok(_) => {
                chosen = dedup_output_name(save_dir, name, None, avoid, overwrite, true).await;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    publication.ensure_not_moving(src).await?;
    let mut overwrite_attempted = false;
    let mut attempt = 0u32;
    loop {
        let dst = save_dir.join(&chosen);
        publication.ensure_not_moving(&dst).await?;
        match claim_rename(src, &dst).await {
            Ok(()) => return Ok(chosen),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                attempt += 1;
                if attempt > 5 {
                    return Err(DownloadError::Io(e));
                }
                if overwrite.permits(name)
                    && !overwrite_attempted
                    && chosen == name
                    && !avoid.contains(&chosen.to_lowercase())
                {
                    overwrite_attempted = true;
                    let is_dir = tokio::fs::metadata(&dst)
                        .await
                        .map(|m| m.is_dir())
                        .unwrap_or(false);
                    if !is_dir && publication.remove_unlinked_file(&dst).await.is_ok() {
                        continue;
                    }
                }
                chosen = dedup_output_name(
                    save_dir,
                    name,
                    None,
                    avoid,
                    &crate::file_exists::OverwritePolicy::Never,
                    companion_audio,
                )
                .await;
            }
            Err(e) => return Err(DownloadError::Io(e)),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::{Db, publish_audio};
    use crate::path_guard::{ensure_dir, ensure_dir_sync, ensure_parent};

    #[tokio::test]
    async fn publish_audio_restores_partial_if_task_no_longer_exists() {
        let root =
            std::env::temp_dir().join(format!("fluxdown-output-rollback-{}", uuid::Uuid::new_v4()));
        ensure_dir(&root).await.expect("create output directory");
        let partial = root.join("track.audio.m4a.fdownloading");
        let output = root.join("track.audio.m4a");
        let db = Db::connect("sqlite::memory:").await.expect("open database");
        tokio::fs::write(&partial, b"audio")
            .await
            .expect("write partial");

        let result = publish_audio(&db, "missing", &partial, &output).await;
        let partial_bytes = tokio::fs::read(&partial).await;
        let output_exists = output.exists();
        tokio::fs::remove_dir_all(root)
            .await
            .expect("clean test directory");

        assert!(result.is_err(), "missing task must reject registration");
        assert_eq!(partial_bytes.expect("restored partial"), b"audio");
        assert!(
            !output_exists,
            "failed publication must not leave a sidecar"
        );
    }

    #[tokio::test]
    async fn numbered_sidecar_registration_failure_restores_partial_without_clobbering_output() {
        let root =
            std::env::temp_dir().join(format!("fluxdown-numbered-audio-{}", uuid::Uuid::new_v4()));
        ensure_dir(&root).await.expect("create output directory");
        let partial = root.join("track.audio.m4a.fdownloading");
        let desired = "track.audio.m4a";
        let original = root.join(desired);
        let numbered = root.join("track.audio (1).m4a");
        let db = Db::connect("sqlite::memory:").await.expect("open database");
        std::fs::write(&partial, b"audio").expect("write partial");
        std::fs::write(&original, b"existing").expect("write occupied sidecar");

        let result = super::publish_numbered_audio(
            &db,
            "missing",
            &partial,
            &root,
            desired,
            &Default::default(),
        )
        .await;

        let partial_bytes = std::fs::read(&partial);
        let original_bytes = std::fs::read(&original);
        let numbered_exists = numbered.exists();
        std::fs::remove_dir_all(root).expect("clean test directory");

        assert!(matches!(result, Err(crate::error::DownloadError::Db(_))));
        assert_eq!(partial_bytes.expect("restored partial"), b"audio");
        assert_eq!(original_bytes.expect("original file"), b"existing");
        assert!(!numbered_exists, "the tentative name must be rolled back");
    }

    #[tokio::test]
    async fn creates_missing_nested_output_directory() {
        let root =
            std::env::temp_dir().join(format!("fluxdown-output-dir-{}", uuid::Uuid::new_v4()));
        let target = root.join("中文").join("nested");
        let file = target.join("payload.bin");

        ensure_parent(&file).await.expect("create parent");
        assert!(target.is_dir());

        if let Err(error) = tokio::fs::remove_dir_all(root).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }

    #[test]
    fn sync_creation_is_idempotent() {
        let root =
            std::env::temp_dir().join(format!("fluxdown-output-dir-sync-{}", uuid::Uuid::new_v4()));
        ensure_dir_sync(&root).expect("create directory");
        ensure_dir_sync(&root).expect("existing directory is fine");
        assert!(root.is_dir());

        if let Err(error) = std::fs::remove_dir_all(root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }

    #[tokio::test]
    async fn reports_the_directory_when_creation_fails() {
        let root =
            std::env::temp_dir().join(format!("fluxdown-output-file-{}", uuid::Uuid::new_v4()));
        std::fs::write(&root, b"occupied").expect("create blocking file");
        let child = root.join("child");

        let error = ensure_dir(&child).await.expect_err("must fail");
        let message = error.to_string();
        assert!(message.contains("create output directory"));
        assert!(message.contains(child.to_string_lossy().as_ref()));

        if let Err(error) = std::fs::remove_file(root) {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::NotFound,
                "clean test path: {error}"
            );
        }
    }
}
