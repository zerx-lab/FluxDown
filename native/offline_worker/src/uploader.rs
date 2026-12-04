//! 分片上传：向 `parts/sign` 换预签名 URL，PUT 到对象存储，回收 ETag。
//!
//! - 每个分片独立重试；URL 过期（HTTP 400 / 403）或被拒就重新签名，其它失败沿用同一 URL。
//! - 全节点共用一个信号量限制并发 PUT 的内存：一个许可 = 16 MiB，分片按大小占用许可
//!   （内存上限 = 并发数 × 16 MiB，与单文件分片大小无关）。
//! - 成功时同时回报那次 PUT 的实际耗时与此前失败的 PUT 次数，服务端据此算上传吞吐与加速判定。
//! - 上传流量属于 worker 自身流量：连接期校验用 `allowPlatform` 例外（同区对象存储内网 VIP），
//!   与用户来源的校验是两套判定（见 [`crate::ssrf`]）。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;
use tokio_util::bytes::Bytes;
use tokio_util::sync::CancellationToken;

use crate::api::{ApiError, NodeClient};
use crate::fileio::read_range;
use crate::ssrf::Policy;
use crate::wire::{SignPartsRequest, SignPartsResponse};

/// 全节点并发 PUT 的许可总数（一个许可 = [`PERMIT_BYTES`] 的内存）。
pub const MAX_CONCURRENT_PUTS: usize = 8;
/// 一个许可对应的分片字节数。
pub const PERMIT_BYTES: u64 = 16 * 1024 * 1024;
/// 单个分片最多尝试次数。
pub const MAX_PART_ATTEMPTS: u32 = 5;
/// 单次 PUT 的最短超时。
const PUT_TIMEOUT: Duration = Duration::from_secs(300);
/// 分片大于 `PUT_TIMEOUT × 此速率` 时，超时按这个最低速率放宽。
const MIN_PUT_BYTES_PER_SEC: u64 = 128 * 1024;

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
    /// 服务端明确拒绝（422 / 其它不可重试的 4xx）：换节点重试没有意义。
    #[error("{0}")]
    Rejected(String),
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

/// 分片占用的内存许可数：每 [`PERMIT_BYTES`] 一个，至少 1 个、至多总数（超大分片独占全部许可）。
#[must_use]
pub fn permit_units(len: u64) -> u32 {
    let units = len
        .div_ceil(PERMIT_BYTES)
        .clamp(1, MAX_CONCURRENT_PUTS as u64);
    u32::try_from(units).unwrap_or(1)
}

/// 单次 PUT 的超时：至少 [`PUT_TIMEOUT`]，大分片按最低速率放宽。
#[must_use]
pub fn put_timeout(len: u64) -> Duration {
    PUT_TIMEOUT.max(Duration::from_secs(len.div_ceil(MIN_PUT_BYTES_PER_SEC)))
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

/// 一个分片上传成功的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartUploaded {
    pub etag: String,
    /// 成功那次 PUT 的实际耗时（毫秒，不含读盘、签名与重试等待）。
    pub elapsed_ms: u64,
    /// 成功之前失败的 PUT 次数。
    pub failures: u32,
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
    /// 读取分片字节、签名、PUT，返回 ETag 与耗时。分片至少 1 字节：空文件不走上传。
    ///
    /// # Errors
    /// 见 [`UploadError`]。
    pub async fn upload(&self, job: &PartJob) -> Result<PartUploaded, UploadError> {
        let span = job.end.saturating_sub(job.start);
        if span == 0 {
            return Err(UploadError::Failed(format!("分片 {} 是空区间", job.number)));
        }
        let _permit = tokio::select! {
            permit = self.permits.acquire_many(permit_units(span)) => permit
                .map_err(|_| UploadError::Failed("上传信号量已关闭".to_owned()))?,
            () = self.cancel.cancelled() => return Err(UploadError::Canceled),
        };
        let len = usize::try_from(span)
            .map_err(|_| UploadError::Failed("分片超出地址空间".to_owned()))?;
        let data = Bytes::from(read_range(job.path.clone(), job.start, len).await.map_err(
            |error| UploadError::Read(format!("读取 {} 失败: {error}", job.path.display())),
        )?);

        let mut url: Option<String> = None;
        let mut delay = Duration::from_millis(500);
        let mut last_error = String::new();
        let mut failures = 0u32;
        for attempt in 1..=MAX_PART_ATTEMPTS {
            if self.cancel.is_cancelled() {
                return Err(UploadError::Canceled);
            }
            let target = match url.take() {
                Some(existing) => existing,
                None => self.sign(job).await?,
            };
            let started = Instant::now();
            match self.put(&target, data.clone(), put_timeout(span)).await {
                Ok(etag) => {
                    return Ok(PartUploaded {
                        etag,
                        elapsed_ms: u64::try_from(started.elapsed().as_millis())
                            .unwrap_or(u64::MAX),
                        failures,
                    });
                }
                Err(error) => {
                    tracing::warn!(
                        task = %job.task_id, idx = job.idx, part = job.number, attempt, %error,
                        "part upload failed"
                    );
                    failures = failures.saturating_add(1);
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
            ApiError::Validation(_) | ApiError::Rejected { .. } => {
                UploadError::Rejected(format!("分片签名被拒绝: {error}"))
            }
            other => UploadError::Failed(format!("分片签名失败: {other}")),
        })?;
        response
            .urls
            .into_iter()
            .find(|signed| signed.number == job.number)
            .map(|signed| signed.url)
            .ok_or_else(|| UploadError::Failed(format!("parts/sign 没有返回分片 {}", job.number)))
    }

    async fn put(&self, url: &str, data: Bytes, timeout: Duration) -> Result<String, PutError> {
        let parsed = url::Url::parse(url).map_err(|error| PutError::Blocked(error.to_string()))?;
        self.policy
            .check_control_url(&parsed)
            .map_err(|error| PutError::Blocked(error.to_string()))?;
        let response = self
            .http
            .put(parsed)
            .timeout(timeout)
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

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn oversized_parts_take_more_memory_permits_but_never_deadlock() {
        assert_eq!(permit_units(1), 1);
        assert_eq!(permit_units(16 * MIB), 1);
        assert_eq!(permit_units(16 * MIB + 1), 2);
        assert_eq!(permit_units(64 * MIB), 4);
        // 超大分片封顶在许可总数：否则永远拿不到许可。
        assert_eq!(permit_units(100 * 1024 * MIB), MAX_CONCURRENT_PUTS as u32);
    }

    #[test]
    fn put_timeout_grows_with_part_size() {
        assert_eq!(put_timeout(16 * MIB), PUT_TIMEOUT);
        // 1 GiB 在 128 KiB/s 下需要 8192 s。
        assert_eq!(put_timeout(1024 * MIB), Duration::from_secs(8192));
    }
}
