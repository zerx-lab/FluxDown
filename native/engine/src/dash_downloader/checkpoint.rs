//! 单流轨道的落盘与续传检查点。

use std::path::Path;
use std::time::{Duration, Instant};

use tokio::fs::File;
use tokio::io::AsyncWriteExt;

use super::{DashCheckpoint, DashTrack, TrackProgress, save_dash_checkpoint};
use crate::downloader::DB_SAVE_INTERVAL_SECS;
use crate::error::DownloadError;
use crate::job::DownloadParams;
use crate::output;

/// 每次同步都刷写整个文件（macOS 上 256 MB 脏页约 242 ms），不得逐分片进行。
const SYNC_INTERVAL: Duration = Duration::from_secs(DB_SAVE_INTERVAL_SECS);

/// 临时文件中已完整写入的分片前缀。
///
/// 续传会信任检查点并跳过它声明的字节，所以检查点只在数据同步后保存。
pub(super) struct TrackPrefix<'a> {
    p: &'a DownloadParams,
    temp_path: &'a Path,
    /// `None`（轨对单流回退）不保存检查点，只在整轨写完时同步。
    track: Option<DashTrack>,
    fingerprint: u64,
    checkpoint: DashCheckpoint,
    segments: usize,
    bytes: i64,
    /// 本次运行已同步并保存的分片数。旧版本保存检查点前不同步，续传的前缀不算在内。
    saved: Option<usize>,
    last_save: Instant,
    /// 同步失败后内核可能已丢弃脏页，之后的同步即使成功也不能证明数据落盘。
    sync_failed: bool,
}

impl<'a> TrackPrefix<'a> {
    pub(super) fn new(
        p: &'a DownloadParams,
        temp_path: &'a Path,
        track: Option<DashTrack>,
        fingerprint: u64,
        checkpoint: DashCheckpoint,
        (segments, bytes): (usize, i64),
    ) -> Self {
        Self {
            p,
            temp_path,
            track,
            fingerprint,
            checkpoint,
            segments,
            bytes,
            saved: None,
            last_save: Instant::now(),
            sync_failed: false,
        }
    }

    pub(super) fn segments(&self) -> usize {
        self.segments
    }

    /// 计入一个刚写完的分片，到达间隔时保存检查点。
    pub(super) async fn push(&mut self, file: &mut File, bytes: i64) -> Result<(), DownloadError> {
        // tokio 在后台写入，失败要到下一次操作才返回；flush 成功后才能计入该分片。
        file.flush().await?;
        self.segments += 1;
        self.bytes += bytes;
        match self.track {
            Some(track) if self.last_save.elapsed() >= SYNC_INTERVAL => {
                self.save(track, file).await
            }
            _ => Ok(()),
        }
    }

    /// 整轨写完：同步数据，返回轨道字节数和改名后应保存的检查点。
    pub(super) async fn finish(
        mut self,
        file: &mut File,
    ) -> Result<(i64, DashCheckpoint), DownloadError> {
        let Some(track) = self.track else {
            output::sync_written(file, self.temp_path).await?;
            return Ok((self.bytes, self.checkpoint));
        };
        // 改名失败时仍可从完整前缀续传，所以先保存分片进度。
        if self.saved != Some(self.segments) {
            self.save(track, file).await?;
        }
        self.checkpoint.set(
            track,
            TrackProgress::Done {
                bytes: self.bytes,
                fingerprint: self.fingerprint,
            },
        );
        Ok((self.bytes, self.checkpoint))
    }

    /// 取消或出错退出：补存最后一个完整分片的位置，返回应上报的错误。
    pub(super) async fn interrupted(
        &mut self,
        file: &mut File,
        error: DownloadError,
    ) -> DownloadError {
        let unsaved = self.segments > 0 && self.saved != Some(self.segments) && !self.sync_failed;
        let saved = match self.track {
            Some(track) if unsaved => self.save(track, file).await,
            _ => file.flush().await.map_err(DownloadError::Io),
        };
        match saved {
            Ok(()) => error,
            Err(failure @ DownloadError::Io(_)) if matches!(error, DownloadError::Cancelled) => {
                failure
            }
            Err(failure) => {
                crate::logger::report_warning("dash-download", "save_interrupted_track", &failure);
                error
            }
        }
    }

    async fn save(&mut self, track: DashTrack, file: &mut File) -> Result<(), DownloadError> {
        if let Err(error) = output::sync_written(file, self.temp_path).await {
            self.sync_failed = true;
            return Err(error.into());
        }
        self.checkpoint.set(
            track,
            TrackProgress::Partial {
                idx: self.segments,
                bytes: self.bytes,
                fingerprint: self.fingerprint,
            },
        );
        save_dash_checkpoint(self.p, &self.checkpoint).await?;
        self.saved = Some(self.segments);
        self.last_save = Instant::now();
        Ok(())
    }
}
