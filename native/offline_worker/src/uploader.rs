//! 分片上传：向 `parts/sign` 换预签名 URL，PUT 到对象存储，回收 ETag。
//!
//! - 每个分片独立重试；URL 过期（HTTP 400 / 403）或被拒就重新签名，其它失败沿用同一 URL。
//! - 全节点共用一个信号量限制并发 PUT（内存上限 = 并发数 × 16 MiB）。
//! - 上传流量属于 worker 自身流量：连接期校验用 `allowPlatform` 例外（同区对象存储内网 VIP），
//!   与用户来源的校验是两套判定（见 [`crate::ssrf`]）。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio_util::bytes::Bytes;
use tokio_util::sync::CancellationToken;

use crate::api::{ApiError, NodeClient};
use crate::fileio::read_range;
use crate::ssrf::Policy;
use crate::wire::{SignPartsRequest, SignPartsResponse};

/// 全节点并发 PUT 数。
pub const MAX_CONCURRENT_PUTS: usize = 8;
/// 单个分片最多尝试次数。
pub const MAX_PART_ATTEMPTS: u32 = 5;
const PUT_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    /// 租约已丢失 / 节点无效：放弃整个任务。
    #[error("任务已不属于本节点")]
    Gone,
    #[error("任务已被取消")]
    Canceled,
    /// 本地文件暂时读不到（引擎正在搬动文件 / 数据还没落盘）：调用方重新定位后再试，不算任务失败。
    #[error("{0}")]
    Read(String),
    #[error("{0}")]
    Failed(String),
}

#[derive(Debug, thiserror::Error)]
enum PutError {
    /// URL 过期或签名被拒：重新签名后重试。
    #[error("预签名 URL 被拒绝 HTTP {0}")]
    Resign(u16),
    #[error("对象存储返回 HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("网络错误: {0}")]
    Transport(String),
    #[error("响应缺少 ETag")]
    NoEtag,
    #[error("{0}")]
    Blocked(String),
}

/// 构造上传用 HTTP 客户端（控制流量校验，不走代理）。
///
/// # Errors
/// 客户端构造失败。
pub fn put_client(policy: &Arc<Policy>) -> Result<reqwest::Client, reqwest::Error> {
    crate::api::control_client(policy, PUT_TIMEOUT)
}

/// 一个待上传的分片。
#[derive(Clone, Debug)]
pub struct PartJob {
    pub task_id: String,
    pub lease_epoch: i64,
    pub idx: u32,
    pub number: u32,
    pub path: PathBuf,
    pub start: u64,
    pub end: u64,
}

/// 上传所需的共享句柄。
#[derive(Clone)]
pub struct Uploader {
    pub client: Arc<NodeClient>,
    pub http: reqwest::Client,
    pub policy: Arc<Policy>,
    pub permits: Arc<Semaphore>,
    pub cancel: CancellationToken,
}

impl Uploader {
    /// 读取分片字节、签名、PUT，返回 ETag。
    ///
    /// # Errors
    /// 见 [`UploadError`]。
    pub async fn upload(&self, job: &PartJob) -> Result<String, UploadError> {
        let _permit = tokio::select! {
            permit = self.permits.acquire() => permit
                .map_err(|_| UploadError::Failed("上传信号量已关闭".to_owned()))?,
            () = self.cancel.cancelled() => return Err(UploadError::Canceled),
        };
        let len = usize::try_from(job.end - job.start)
            .map_err(|_| UploadError::Failed("分片超出地址空间".to_owned()))?;
        let data =
            if len == 0 {
                Bytes::new()
            } else {
                Bytes::from(read_range(job.path.clone(), job.start, len).await.map_err(
                    |error| UploadError::Read(format!("读取 {} 失败: {error}", job.path.display())),
                )?)
            };

        let mut url: Option<String> = None;
        let mut delay = Duration::from_millis(500);
        let mut last_error = String::new();
        for attempt in 1..=MAX_PART_ATTEMPTS {
            if self.cancel.is_cancelled() {
                return Err(UploadError::Canceled);
            }
            let target = match url.take() {
                Some(existing) => existing,
                None => self.sign(job).await?,
            };
            match self.put(&target, data.clone()).await {
                Ok(etag) => return Ok(etag),
                Err(error) => {
                    tracing::warn!(
                        task = %job.task_id, idx = job.idx, part = job.number, attempt, %error,
                        "part upload failed"
                    );
                    last_error = error.to_string();
                    if matches!(error, PutError::Blocked(_)) {
                        break;
                    }
                    // 过期 / 被拒就丢掉 URL（下一轮重新签名）；其它失败沿用同一个。
                    if !matches!(error, PutError::Resign(_)) {
                        url = Some(target);
                    }
                    if attempt < MAX_PART_ATTEMPTS {
                        tokio::select! {
                            () = tokio::time::sleep(delay) => {}
                            () = self.cancel.cancelled() => return Err(UploadError::Canceled),
                        }
                        delay = (delay * 2).min(Duration::from_secs(10));
                    }
                }
            }
        }
        Err(UploadError::Failed(format!(
            "分片 {} 上传失败: {last_error}",
            job.number
        )))
    }

    async fn sign(&self, job: &PartJob) -> Result<String, UploadError> {
        let parts = [job.number];
        let request = SignPartsRequest {
            task_id: &job.task_id,
            lease_epoch: job.lease_epoch,
            idx: job.idx,
            parts: &parts,
        };
        let response: SignPartsResponse = self
            .client
            .post_retry("parts/sign", &request, 4)
            .await
            .map_err(|error| match error {
            ApiError::LeaseLost | ApiError::Unauthorized => UploadError::Gone,
            other => UploadError::Failed(format!("分片签名失败: {other}")),
        })?;
        response
            .urls
            .into_iter()
            .find(|signed| signed.number == job.number)
            .map(|signed| signed.url)
            .ok_or_else(|| UploadError::Failed(format!("parts/sign 没有返回分片 {}", job.number)))
    }

    async fn put(&self, url: &str, data: Bytes) -> Result<String, PutError> {
        let parsed = url::Url::parse(url).map_err(|error| PutError::Blocked(error.to_string()))?;
        self.policy
            .check_control_url(&parsed)
            .map_err(|error| PutError::Blocked(error.to_string()))?;
        let response = self
            .http
            .put(parsed)
            .header(reqwest::header::CONTENT_LENGTH, data.len())
            .body(data)
            .send()
            .await
            .map_err(|error| PutError::Transport(error.to_string()))?;
        let status = response.status();
        if status.is_success() {
            return response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|value| value.to_str().ok())
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .ok_or(PutError::NoEtag);
        }
        if matches!(status.as_u16(), 400 | 403) {
            return Err(PutError::Resign(status.as_u16()));
        }
        let body: String = response
            .text()
            .await
            .unwrap_or_else(|error| error.to_string())
            .chars()
            .take(300)
            .collect();
        Err(PutError::Status {
            status: status.as_u16(),
            body,
        })
    }
}
