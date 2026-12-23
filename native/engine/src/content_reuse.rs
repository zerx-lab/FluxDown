//! HTTP 传输侧的内容复用会话：决定何时用摘要查重、查到后如何中止传输。
//! 查找本机文件与提交完成态由 manager 实现 [`ReuseBackend`]。

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::StatusCode;
use tokio_util::sync::CancellationToken;

use crate::db::Db;
use crate::error::{DbError, DownloadError};
use crate::file_hash::VerifiedFile;
use crate::http_resume::response_sha256;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReusedOutput {
    pub size: i64,
    pub save_dir: String,
    pub file_name: String,
}

pub(crate) type ReuseReply = Result<Option<ReusedOutput>, DbError>;
/// 复用结果；没有命中时交还已核对的暂存文件摘要与版本。
pub(crate) type StagedReuse = (Option<ReusedOutput>, Option<(String, VerifiedFile)>);
pub(crate) type ReuseFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 按摘要找到本机已有文件并提交为任务产物。
pub(crate) trait ReuseBackend: std::fmt::Debug + Send + Sync {
    fn expected<'a>(
        &'a self,
        db: &'a Db,
        task_id: &'a str,
        cancel: &'a CancellationToken,
        digest: &'a str,
        size: Option<u64>,
    ) -> ReuseFuture<'a, ReuseReply>;

    fn staged<'a>(
        &'a self,
        db: &'a Db,
        task_id: &'a str,
        cancel: &'a CancellationToken,
        path: &'a Path,
        size: u64,
        checksum: Option<(&'a str, &'a VerifiedFile)>,
    ) -> ReuseFuture<'a, Result<StagedReuse, DownloadError>>;
}

/// Only HTTP GET transfers managed by the download actor receive this context.
#[derive(Debug)]
pub(crate) struct ReuseSession {
    pub(crate) backend: Box<dyn ReuseBackend>,
    pub(crate) checked_header: AtomicBool,
    pub(crate) probe_checksum: Option<String>,
    pub(crate) record_sha256: bool,
}

impl ReuseSession {
    pub(crate) async fn try_reuse(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        digest: &str,
        size: Option<u64>,
    ) -> ReuseReply {
        self.backend
            .expected(db, task_id, cancel, digest, size)
            .await
    }

    pub(crate) async fn try_reuse_staged(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        path: &Path,
        size: u64,
        checksum: Option<(&str, &VerifiedFile)>,
    ) -> Result<StagedReuse, DownloadError> {
        self.backend
            .staged(db, task_id, cancel, path, size, checksum)
            .await
    }

    pub(crate) async fn check_probe(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        info: &crate::job::FileInfo,
    ) -> Result<(), crate::error::DownloadError> {
        let size = u64::try_from(info.total_bytes)
            .ok()
            .filter(|&size| size > 0);
        let digest = match &self.probe_checksum {
            Some(checksum) if size.is_some() => Some(checksum.as_str()),
            Some(_) => None,
            None => info.sha256.as_deref(),
        };
        self.check_early(db, task_id, cancel, digest, size).await
    }

    pub(crate) fn may_check_response(&self) -> bool {
        !self.checked_header.load(Ordering::Relaxed)
    }

    pub(crate) async fn check_response(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        response: &reqwest::Response,
    ) -> Result<(), crate::error::DownloadError> {
        if !self.may_check_response() {
            return Ok(());
        }
        let size = if response.status() == StatusCode::OK {
            response.content_length()
        } else {
            crate::http_resume::parse_content_range_total(response.headers())
                .and_then(|size| u64::try_from(size).ok())
        };
        if let Some(checksum) = &self.probe_checksum {
            // The digest-only history lookup was already tried before networking.
            if size.is_none() {
                return Ok(());
            }
            self.check_early(db, task_id, cancel, Some(checksum), size)
                .await
        } else {
            let digest = response_sha256(response.status(), response.headers(), false);
            self.check_early(db, task_id, cancel, digest.as_deref(), size)
                .await
        }
    }

    async fn check_early(
        &self,
        db: &Db,
        task_id: &str,
        cancel: &CancellationToken,
        digest: Option<&str>,
        size: Option<u64>,
    ) -> Result<(), crate::error::DownloadError> {
        if let Some(digest) = digest
            && !self.checked_header.swap(true, Ordering::Relaxed)
            && let Some(output) = self.try_reuse(db, task_id, cancel, digest, size).await?
        {
            return Err(crate::error::DownloadError::ReusedFile {
                size: output.size,
                name: output.file_name,
                save_dir: output.save_dir,
                after_transfer: false,
            });
        }
        Ok(())
    }
}
