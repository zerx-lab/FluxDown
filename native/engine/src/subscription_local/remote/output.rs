//! Single-stream output for directory tasks. The protocol owns the remote checks;
//! only a verified, complete transfer may enter the ordinary FTP publication path.
use super::{Entry, resolve, transfer};
use crate::downloader::{BUF_WRITER_CAPACITY, DB_SAVE_INTERVAL_SECS};
use crate::error::DownloadError;
use crate::file_exists::OverwritePolicy;
use crate::ftp_downloader::{
    begin_ftp_run, finish_ftp_run, persist_ftp_single_checkpoint, publish_output, single_progress,
};
use crate::job::{DownloadParams, ProgressUpdate};
use crate::output::dedup_output_name;
use crate::path_guard::TEMP_EXT;
use crate::temp_file_guard::TempFileGuard;
use crate::transfer_activity::{LocalWorkGuard, TransferTracker};
use bytes::Bytes;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::mpsc;

/// 一轮目录来源下载：状态与收尾同 FTP。
pub(crate) async fn run(params: DownloadParams) -> crate::downloader::outcome::WorkerOutcome {
    let result = match begin_ftp_run(&params).await {
        Ok(()) => download(&params).await,
        Err(error) => Err(error),
    };
    finish_ftp_run(&params, result).await
}

async fn download(p: &DownloadParams) -> Result<(i64, String, Arc<Path>), DownloadError> {
    let (request, entry) = tokio::select! {
        biased;
        _ = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
        result = resolve(p) => result.map_err(DownloadError::Other)?,
    };
    receive(p, &entry, |offset, tx| {
        transfer(&request, &entry, offset, tx)
    })
    .await
}

// A task's remote validator alone does not identify a local partial. Bind the
// checkpoint to the inode created by this task. Length and times keep changing
// between checkpoints and device numbers change across mounts, so a crash must
// not turn the task's own file into a stranger's. Without a creation time the
// inode number may have been reused, so only an unchanged file is recognized.
fn stamp(path: &Path, meta: &Metadata) -> String {
    let birth = crate::file_hash::file_birth(path, meta)
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    let identity = match birth {
        Some(elapsed) => elapsed.as_nanos().to_string(),
        None => format!("c{}.{}", meta.ctime(), meta.ctime_nsec()),
    };
    format!("remote2:{}:{identity}:{}", meta.ino(), meta.len())
}

/// 存过断点的那个文件里已经落盘确认的长度；不是同一个文件时返回 `None`。
/// 确认之后写入的部分可能没有完整落盘，由调用方截掉。
fn confirmed_len(path: &Path, meta: &Metadata, saved: &str) -> Option<u64> {
    if !meta.is_file() || meta.nlink() != 1 {
        return None;
    }
    let (owner, len) = saved.rsplit_once(':')?;
    let current = stamp(path, meta);
    let (inode, _) = current.rsplit_once(':')?;
    let len = len.parse::<u64>().ok()?;
    // Shorter than the checkpoint: its contents were lost, start over in place.
    (inode == owner).then_some(if meta.len() < len { 0 } else { len })
}

struct Partial {
    _lease: TempFileGuard,
    path: PathBuf,
    name: String,
    writer: BufWriter<File>,
    written: i64,
}

impl Partial {
    async fn open(p: &DownloadParams, entry: &Entry) -> Result<Self, DownloadError> {
        let dir = Path::new(&p.save_dir);
        crate::path_guard::ensure_dir(dir).await?;
        let name = crate::naming::sanitize_filename(if p.file_name.is_empty() {
            &entry.name
        } else {
            &p.file_name
        });
        let path = dir.join(format!("{name}{TEMP_EXT}"));
        if p.is_resume {
            let (revision, saved) = p.db.get_task_validator(&p.task_id).await?;
            if !saved.is_empty() {
                let existing = match fs::symlink_metadata(&path).await {
                    Ok(meta) => Some(meta),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e.into()),
                };
                if let Some(meta) = existing
                    && let Some(confirmed) = confirmed_len(&path, &meta, &saved)
                {
                    let lease = TempFileGuard::acquire(&path, &p.task_id).await?;
                    let file = OpenOptions::new()
                        .append(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(&path)
                        .await?;
                    if !crate::file_hash::same_file_version(&meta, &file.metadata().await?) {
                        return Err(DownloadError::UnverifiedSource);
                    }
                    // A complete partial can also mean that the protocol failed
                    // its final check. Never publish it without a fresh transfer.
                    let written = if revision.starts_with("strong:")
                        && revision == entry.revision
                        && confirmed < entry.size as u64
                    {
                        confirmed
                    } else {
                        0
                    };
                    if meta.len() != written {
                        file.set_len(written).await?;
                    }
                    return Ok(Self {
                        _lease: lease,
                        path,
                        name,
                        writer: BufWriter::with_capacity(BUF_WRITER_CAPACITY, file),
                        written: written as i64,
                    });
                }
            }
        }
        // Foreign, replaced and legacy partials are collisions, not checkpoints.
        let avoid =
            p.db.list_active_sibling_file_names(&p.save_dir, &p.task_id)
                .await?
                .into_iter()
                .map(|name| name.to_lowercase())
                .collect();
        let name =
            dedup_output_name(dir, &name, None, &avoid, &OverwritePolicy::Never, false).await;
        let path = dir.join(format!("{name}{TEMP_EXT}"));
        let lease = TempFileGuard::acquire(&path, &p.task_id).await?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await?;
        Ok(Self {
            _lease: lease,
            path,
            name,
            writer: BufWriter::with_capacity(BUF_WRITER_CAPACITY, file),
            written: 0,
        })
    }

    async fn checkpoint(
        &mut self,
        p: &DownloadParams,
        revision: &str,
    ) -> Result<Metadata, DownloadError> {
        persist_ftp_single_checkpoint(Some(&mut self.writer), &p.db, &p.task_id, self.written)
            .await?;
        let meta = self.writer.get_ref().metadata().await?;
        if meta.len() != self.written as u64
            || meta.nlink() != 1
            || !crate::file_hash::same_file_version(&meta, &fs::symlink_metadata(&self.path).await?)
        {
            return Err(DownloadError::UnverifiedSource);
        }
        p.db.set_task_validator(&p.task_id, revision, &stamp(&self.path, &meta))
            .await?;
        Ok(meta)
    }

    async fn write_stream(
        &mut self,
        p: &DownloadParams,
        entry: &Entry,
        mut rx: mpsc::Receiver<Bytes>,
    ) -> Result<(), DownloadError> {
        let tracker = TransferTracker::new();
        let _active = tracker.start(0);
        let mut reported = Instant::now();
        let mut saved = reported;
        loop {
            let chunk = tokio::select! {
                _ = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                data = tokio::time::timeout(Duration::from_secs(90), rx.recv()) =>
                    data.map_err(|_| DownloadError::Other("remoteTimeout".into()))?,
            };
            let Some(chunk) = chunk else { return Ok(()) };
            if chunk.len() as u64 > (entry.size - self.written) as u64 {
                return Err(DownloadError::Other("remoteChanged".into()));
            }
            let mut remaining = chunk.as_ref();
            while !remaining.is_empty() {
                let allowed = tokio::select! {
                    _ = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                    n = p.speed_limiter.consume(remaining.len() as u64) => n as usize,
                };
                self.writer.write_all(&remaining[..allowed]).await?;
                self.written += allowed as i64;
                remaining = &remaining[allowed..];
                if reported.elapsed() >= Duration::from_millis(200) {
                    let frame = single_progress(&p.task_id, entry.size, self.written, &tracker);
                    send(p, frame).await?;
                    reported = Instant::now();
                }
                if saved.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS {
                    self.checkpoint(p, &entry.revision).await?;
                    saved = Instant::now();
                }
            }
        }
    }
}

async fn send(p: &DownloadParams, frame: ProgressUpdate) -> Result<(), DownloadError> {
    tokio::select! {
        _ = p.cancel_token.cancelled() => Err(DownloadError::Cancelled),
        result = p.progress_tx.send(frame) => result.map_err(|_| DownloadError::Cancelled),
    }
}

async fn receive<F>(
    p: &DownloadParams,
    entry: &Entry,
    start: impl FnOnce(u64, mpsc::Sender<Bytes>) -> F,
) -> Result<(i64, String, Arc<Path>), DownloadError>
where
    F: Future<Output = Result<(), String>>,
{
    if entry.size < 0 {
        return Err(DownloadError::Other("remoteUnsafe".into()));
    }
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let mut partial = Partial::open(p, entry).await?;
    p.db.update_task_file_info(&p.task_id, &partial.name, entry.size)
        .await?;
    p.db.delete_segments(&p.task_id).await?;
    partial.checkpoint(p, &entry.revision).await?;
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    p.db.update_task_status(&p.task_id, 1, "").await?;
    send(
        p,
        ProgressUpdate {
            task_id: p.task_id.clone(),
            file_name: partial.name.clone(),
            status: 1,
            downloaded_bytes: partial.written,
            download_baseline: Some(partial.written),
            total_bytes: entry.size,
            ..Default::default()
        },
    )
    .await?;

    let (tx, rx) = mpsc::channel(4);
    let transfer = start(partial.written as u64, tx.clone());
    // Drain already-received bytes even on a transport error. A writer error
    // drops the producer immediately; channel EOF alone is never success.
    let reader = async move {
        // Keep EOF behind the final protocol check, so cancellation and idle
        // timeouts stay with the writer and cannot interrupt a disk write.
        let result = transfer.await;
        drop(tx);
        Ok::<_, DownloadError>(result)
    };
    let result = tokio::try_join!(reader, partial.write_stream(p, entry, rx))
        .and_then(|(result, ())| result.map_err(DownloadError::Other));
    let revision = match &result {
        Err(DownloadError::Other(code))
            if matches!(code.as_str(), "remoteRestartRequired" | "remoteChanged") =>
        {
            ""
        }
        _ => &entry.revision,
    };
    let verified = partial.checkpoint(p, revision).await?;
    result?;
    if partial.written != entry.size {
        return Err(DownloadError::Other("remoteChanged".into()));
    }
    let _work = LocalWorkGuard::new(p.sink.clone());
    let (name, landed) = publish_output(
        p,
        &partial.path,
        &partial.name,
        &OverwritePolicy::Never,
        Some(&verified),
    )
    .await?;
    Ok((entry.size, name, landed))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Directory(PathBuf);

    impl Drop for Directory {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("remote output test cleanup failed: {error}");
            }
        }
    }

    async fn fixture() -> (Directory, DownloadParams, Entry) {
        let url = "davs://example.test/public/f.bin";
        let mut p =
            crate::downloader::test_support::params_with_interceptor(url, crate::intercept::noop())
                .await
                .unwrap();
        let path = std::env::temp_dir().join(format!("remote-output-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).await.unwrap();
        p.save_dir = path.to_str().unwrap().to_owned();
        let entry = Entry {
            name: "f.bin".into(),
            size: 4,
            revision: "strong:1".into(),
            url: url.into(),
            identity: "path:/public/f.bin".into(),
            nested: false,
        };
        (Directory(path), p, entry)
    }

    async fn interrupted(p: &DownloadParams, entry: &Entry) {
        let result = receive(p, entry, |offset, tx| async move {
            assert_eq!(offset, 0);
            tx.send(Bytes::from_static(b"ab")).await.unwrap();
            Err("remoteConnection".into())
        })
        .await;
        assert!(matches!(result, Err(DownloadError::Other(code)) if code == "remoteConnection"));
    }

    #[tokio::test]
    async fn only_matching_strong_versions_can_append() {
        for (before, after, expected) in [
            ("strong:1", "strong:1", 2),
            ("strong:1", "strong:2", 0),
            ("weak:1", "weak:1", 0),
        ] {
            let (dir, mut p, mut entry) = fixture().await;
            entry.revision = before.into();
            interrupted(&p, &entry).await;
            assert!(!dir.0.join("f.bin").exists());
            p.is_resume = true;
            entry.revision = after.into();
            let (_, _, path) = receive(&p, &entry, |offset, tx| async move {
                assert_eq!(offset, expected);
                tx.send(Bytes::from_static(if offset == 2 {
                    b"cd"
                } else {
                    b"abcd"
                }))
                .await
                .unwrap();
                Ok(())
            })
            .await
            .unwrap();
            assert_eq!(fs::read(&path).await.unwrap(), b"abcd");
        }
    }

    #[tokio::test]
    async fn bytes_written_after_the_last_checkpoint_do_not_orphan_the_partial() {
        // (bytes on disk after the crash, offset the resumed transfer starts at)
        for (crashed, expected) in [(&b"abXY"[..], 2), (b"a", 0)] {
            let (dir, mut p, entry) = fixture().await;
            interrupted(&p, &entry).await;
            let partial = dir.0.join(format!("f.bin{TEMP_EXT}"));
            // Same inode, new length and times: what a crash between saves leaves.
            std::fs::write(&partial, crashed).unwrap();
            p.is_resume = true;
            let (_, name, path) = receive(&p, &entry, |offset, tx| async move {
                assert_eq!(offset, expected);
                let rest = &b"abcd"[offset as usize..];
                tx.send(Bytes::from_static(rest)).await.unwrap();
                Ok(())
            })
            .await
            .unwrap();
            assert_eq!(name, "f.bin");
            assert_eq!(fs::read(&path).await.unwrap(), b"abcd");
            assert!(!partial.exists(), "no leftover partial");
        }
    }

    #[tokio::test]
    async fn replaced_partial_and_existing_output_remain_untouched() {
        let (dir, mut p, entry) = fixture().await;
        interrupted(&p, &entry).await;
        p.is_resume = true;
        let partial = dir.0.join(format!("f.bin{TEMP_EXT}"));
        let target = dir.0.join("f.bin");
        fs::write(&target, b"original").await.unwrap();
        fs::remove_file(&partial).await.unwrap();
        std::os::unix::fs::symlink(&target, &partial).unwrap();
        let (_, _, path) = receive(&p, &entry, |offset, tx| async move {
            assert_eq!(offset, 0);
            tx.send(Bytes::from_static(b"data")).await.unwrap();
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(fs::read(&path).await.unwrap(), b"data");
        assert_eq!(fs::read(&target).await.unwrap(), b"original");
        assert!(partial.is_symlink());
    }

    #[tokio::test]
    async fn size_mismatch_or_late_verification_error_never_publishes() {
        for bytes in [&b"abc"[..], b"abcd", b"abcde"] {
            let (dir, p, entry) = fixture().await;
            let result = receive(&p, &entry, |_, tx| async move {
                tx.send(Bytes::from_static(bytes)).await.unwrap();
                if bytes.len() == 4 {
                    Err("remoteChanged".into())
                } else {
                    Ok(())
                }
            })
            .await;
            assert!(matches!(result, Err(DownloadError::Other(code)) if code == "remoteChanged"));
            assert!(!dir.0.join("f.bin").exists());
        }
    }

    #[tokio::test]
    async fn cancellation_during_final_check_does_not_publish() {
        let (dir, p, entry) = fixture().await;
        let result = receive(&p, &entry, |_, tx| async {
            tx.send(Bytes::from_static(b"data")).await.unwrap();
            drop(tx);
            p.cancel_token.cancel();
            std::future::pending().await
        })
        .await;
        assert!(matches!(result, Err(DownloadError::Cancelled)));
        assert!(!dir.0.join("f.bin").exists());
    }

    #[tokio::test]
    async fn empty_file_with_untrusted_name_stays_in_output_directory() {
        let (dir, mut p, mut entry) = fixture().await;
        p.file_name.clear();
        entry.name = "../escape".into();
        entry.size = 0;
        let (size, _, path) = receive(&p, &entry, |_, _| async { Ok(()) }).await.unwrap();
        assert_eq!(size, 0);
        assert_eq!(path.parent(), Some(dir.0.as_path()));
        assert_eq!(fs::metadata(&path).await.unwrap().len(), 0);
    }
}
