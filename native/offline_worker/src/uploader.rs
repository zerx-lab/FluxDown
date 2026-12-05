//! 分片上传：向 `parts/sign` 换预签名 URL，从文件区间流式 PUT 到对象存储，回收 ETag。
//!
//! - 请求体是文件区间的流（带 `Content-Length`），内存里只有一个读缓冲；全节点同时在途的 PUT 按个数限制
//!   （[`MAX_CONCURRENT_PUTS`]），与分片大小无关。每次重试重新打开文件。
//! - 每个分片独立重试；URL 过期（HTTP 400 / 403）或被拒就重新签名，其它失败沿用同一 URL。
//! - 可选的期望哈希（`PartJob::expect_sha256`，HTTP 中转分片的接收哈希）：上传流边读边算 sha256，读到最后一块时
//!   与期望值比对，不符就不发出最后一块并让请求以错误中止——对象存储收不到完整分片，也就不会登记出一个
//!   坏 ETag；调用方据此丢弃暂存文件、从来源重取。
//! - 成功时同时回报那次 PUT 的实际耗时与此前失败的 PUT 次数，服务端据此算上传吞吐与加速判定。
//! - 上传流量属于 worker 自身流量：连接期校验用 `allowPlatform` 例外（同区对象存储内网 VIP），
//!   与用户来源的校验是两套判定（见 [`crate::ssrf`]）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::Stream;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Semaphore;
use tokio_util::bytes::Bytes;
use tokio_util::sync::CancellationToken;

use crate::api::{ApiError, NodeClient};
use crate::ssrf::Policy;
use crate::wire::{SignPartsRequest, SignPartsResponse};

/// 全节点并发 PUT 的个数上限。
pub const MAX_CONCURRENT_PUTS: usize = 16;
/// 单个分片最多尝试次数。
pub const MAX_PART_ATTEMPTS: u32 = 5;
/// 上传流每次读文件的块大小。
const READ_CHUNK: u64 = 1024 * 1024;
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
    /// 本地文件暂时读不到（引擎正在搬动文件 / 数据还没落盘 / 暂存文件被破坏）：不算 PUT 失败，由调用方处置。
    #[error("{0}")]
    Read(String),
    /// 服务端说这个文件已经落定（409 `file_done`，内容匹配命中）：调用方按该文件 `skip` 处理。
    #[error("文件已在服务端落定")]
    FileDone,
    /// 上传流的哈希与期望值（接收哈希）不符：本地暂存数据已被破坏，分片没有上传。
    #[error("上传流哈希与接收哈希不一致")]
    Mismatch,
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
    #[error("上传流哈希与接收哈希不一致")]
    Mismatch,
    #[error("{0}")]
    Read(String),
}

/// 构造上传用 HTTP 客户端（控制流量校验，不走代理）。
///
/// # Errors
/// 客户端构造失败。
pub fn put_client(policy: &Arc<Policy>) -> Result<reqwest::Client, reqwest::Error> {
    crate::api::control_client(policy, PUT_TIMEOUT)
}

/// 单次 PUT 的超时：至少 [`PUT_TIMEOUT`]，大分片按最低速率放宽。
#[must_use]
pub fn put_timeout(len: u64) -> Duration {
    PUT_TIMEOUT.max(Duration::from_secs(len.div_ceil(MIN_PUT_BYTES_PER_SEC)))
}

/// 一个待上传的分片：`path` 里 `[start, end)` 这一段就是分片字节。
#[derive(Clone, Debug)]
pub struct PartJob {
    pub task_id: String,
    pub lease_epoch: i64,
    pub idx: u32,
    pub number: u32,
    pub path: PathBuf,
    pub start: u64,
    pub end: u64,
    /// 区间字节的期望 sha256；`None` 不校验（BT 分片、长度未知来源的缓冲文件没有接收哈希）。
    pub expect_sha256: Option<[u8; 32]>,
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
    /// 并发 PUT 的个数许可（[`MAX_CONCURRENT_PUTS`] 个）。
    pub permits: Arc<Semaphore>,
    pub cancel: CancellationToken,
}

impl Uploader {
    /// 签名、流式 PUT 文件区间，返回 ETag 与耗时。分片至少 1 字节：空文件不走上传。
    ///
    /// # Errors
    /// 见 [`UploadError`]。
    pub async fn upload(&self, job: &PartJob) -> Result<PartUploaded, UploadError> {
        let span = job.end.saturating_sub(job.start);
        if span == 0 {
            return Err(UploadError::Failed(format!("分片 {} 是空区间", job.number)));
        }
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
            let started;
            let outcome = {
                // 个数许可只在 PUT 期间占用：签名与退避等待都不占名额。
                let _permit = tokio::select! {
                    permit = self.permits.acquire() => permit
                        .map_err(|_| UploadError::Failed("上传信号量已关闭".to_owned()))?,
                    () = self.cancel.cancelled() => return Err(UploadError::Canceled),
                };
                started = Instant::now();
                self.put(&target, job, put_timeout(span)).await
            };
            match outcome {
                Ok(etag) => {
                    return Ok(PartUploaded {
                        etag,
                        elapsed_ms: u64::try_from(started.elapsed().as_millis())
                            .unwrap_or(u64::MAX),
                        failures,
                    });
                }
                // 本地数据问题，换 URL / 重试都没用：交给调用方。
                Err(PutError::Mismatch) => return Err(UploadError::Mismatch),
                Err(PutError::Read(message)) => return Err(UploadError::Read(message)),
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
            // 409 `file_done`：这个文件已被内容匹配（跨来源秒传）落定，不必再传。
            ApiError::Rejected {
                status: 409,
                ref code,
                ..
            } if code == "file_done" => UploadError::FileDone,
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

    async fn put(&self, url: &str, job: &PartJob, timeout: Duration) -> Result<String, PutError> {
        let parsed = url::Url::parse(url).map_err(|error| PutError::Blocked(error.to_string()))?;
        self.policy
            .check_control_url(&parsed)
            .map_err(|error| PutError::Blocked(error.to_string()))?;
        let len = job.end.saturating_sub(job.start);
        let flags = Arc::new(BodyFlags::default());
        let body = reqwest::Body::wrap_stream(part_stream(
            &job.path,
            job.start,
            len,
            job.expect_sha256,
            Arc::clone(&flags),
        ));
        let response = match self
            .http
            .put(parsed)
            .timeout(timeout)
            .header(reqwest::header::CONTENT_LENGTH, len)
            .body(body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                // 请求体流自己中止的（哈希不符 / 读文件失败）要和网络错误区分开。
                if flags.mismatch.load(Ordering::SeqCst) {
                    return Err(PutError::Mismatch);
                }
                if let Some(message) = flags.take_read_error() {
                    return Err(PutError::Read(message));
                }
                return Err(PutError::Transport(error.to_string()));
            }
        };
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

/// 请求体流向 `put` 报告的失败原因（`send()` 只会给出笼统的 body error）。
#[derive(Default)]
struct BodyFlags {
    mismatch: AtomicBool,
    read_error: Mutex<Option<String>>,
}

impl BodyFlags {
    fn fail_read(&self, message: String) {
        *self
            .read_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(message);
    }

    fn take_read_error(&self) -> Option<String> {
        self.read_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

struct PartStream {
    path: PathBuf,
    start: u64,
    remaining: u64,
    file: Option<tokio::fs::File>,
    check: Option<(Sha256, [u8; 32])>,
    flags: Arc<BodyFlags>,
}

async fn open_at(path: &Path, start: u64) -> std::io::Result<tokio::fs::File> {
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(std::io::SeekFrom::Start(start)).await?;
    Ok(file)
}

async fn next_chunk(mut state: PartStream) -> std::io::Result<Option<(Bytes, PartStream)>> {
    if state.remaining == 0 {
        return Ok(None);
    }
    let mut file = match state.file.take() {
        Some(file) => file,
        None => match open_at(&state.path, state.start).await {
            Ok(file) => file,
            Err(error) => {
                state
                    .flags
                    .fail_read(format!("打开 {} 失败: {error}", state.path.display()));
                return Err(error);
            }
        },
    };
    let want = state.remaining.min(READ_CHUNK);
    let mut buffer = vec![0u8; usize::try_from(want).map_err(std::io::Error::other)?];
    if let Err(error) = file.read_exact(&mut buffer).await {
        state
            .flags
            .fail_read(format!("读取 {} 失败: {error}", state.path.display()));
        return Err(error);
    }
    state.remaining -= want;
    if let Some((hasher, expected)) = &mut state.check {
        hasher.update(&buffer);
        // 最后一块在比对通过之前不外发：不符就让请求在缺这一块的状态下中止。
        if state.remaining == 0 {
            let actual: [u8; 32] = hasher.finalize_reset().into();
            if actual != *expected {
                state.flags.mismatch.store(true, Ordering::SeqCst);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "part hash differs from the received hash",
                ));
            }
        }
    }
    state.file = Some(file);
    Ok(Some((Bytes::from(buffer), state)))
}

/// 文件 `[start, start + len)` 的请求体流；`expected` 给出时在最后一块之前校验整段的 sha256。
fn part_stream(
    path: &Path,
    start: u64,
    len: u64,
    expected: Option<[u8; 32]>,
    flags: Arc<BodyFlags>,
) -> impl Stream<Item = std::io::Result<Bytes>> + Send + 'static {
    futures_util::stream::try_unfold(
        PartStream {
            path: path.to_path_buf(),
            start,
            remaining: len,
            file: None,
            check: expected.map(|expected| (Sha256::new(), expected)),
            flags,
        },
        next_chunk,
    )
}

#[cfg(test)]
mod tests {
    use futures_util::TryStreamExt as _;

    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 253) as u8).collect()
    }

    #[test]
    fn put_timeout_grows_with_part_size() {
        assert_eq!(put_timeout(16 * MIB), PUT_TIMEOUT);
        // 1 GiB 在 128 KiB/s 下需要 8192 s。
        assert_eq!(put_timeout(1024 * MIB), Duration::from_secs(8192));
    }

    #[tokio::test]
    async fn stream_yields_exactly_the_requested_region_in_bounded_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let data = sample(3 * 1024 * 1024 + 123);
        std::fs::write(&path, &data).unwrap();

        let flags = Arc::new(BodyFlags::default());
        let (start, len) = (1000u64, 2 * MIB + 77);
        let chunks: Vec<Bytes> = part_stream(&path, start, len, None, flags)
            .try_collect()
            .await
            .unwrap();
        assert!(chunks.iter().all(|chunk| chunk.len() as u64 <= READ_CHUNK));
        let joined: Vec<u8> = chunks.iter().flat_map(|chunk| chunk.to_vec()).collect();
        let (from, to) = (start as usize, (start + len) as usize);
        assert_eq!(joined, data[from..to]);
    }

    #[tokio::test]
    async fn matching_hash_streams_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let data = sample(2 * 1024 * 1024 + 5);
        std::fs::write(&path, &data).unwrap();
        let expected: [u8; 32] = Sha256::digest(&data).into();

        let flags = Arc::new(BodyFlags::default());
        let chunks: Vec<Bytes> = part_stream(
            &path,
            0,
            data.len() as u64,
            Some(expected),
            Arc::clone(&flags),
        )
        .try_collect()
        .await
        .unwrap();
        assert_eq!(chunks.iter().map(Bytes::len).sum::<usize>(), data.len());
        assert!(!flags.mismatch.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn corrupted_part_aborts_before_its_last_chunk_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let mut data = sample(2 * 1024 * 1024 + 5);
        let expected: [u8; 32] = Sha256::digest(&data).into();
        // 接收之后、上传之前磁盘上某个字节坏了。
        data[MIB as usize + 9] ^= 0xff;
        std::fs::write(&path, &data).unwrap();

        let flags = Arc::new(BodyFlags::default());
        let mut stream = Box::pin(part_stream(
            &path,
            0,
            data.len() as u64,
            Some(expected),
            Arc::clone(&flags),
        ));
        let mut delivered = 0usize;
        let mut failed = false;
        loop {
            match stream.try_next().await {
                Ok(Some(chunk)) => delivered += chunk.len(),
                Ok(None) => break,
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        assert!(failed, "哈希不符必须让请求体流报错");
        assert!(flags.mismatch.load(Ordering::SeqCst));
        assert_eq!(
            delivered,
            data.len() - 5,
            "最后一块（5 字节）不能在比对通过前发出"
        );
    }

    #[tokio::test]
    async fn short_or_missing_files_are_reported_as_read_errors_not_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short");
        std::fs::write(&path, [1u8; 100]).unwrap();

        let flags = Arc::new(BodyFlags::default());
        let outcome: std::io::Result<Vec<Bytes>> =
            part_stream(&path, 0, 200, None, Arc::clone(&flags))
                .try_collect()
                .await;
        assert!(outcome.is_err());
        assert!(flags.take_read_error().is_some());
        assert!(!flags.mismatch.load(Ordering::SeqCst));

        let flags = Arc::new(BodyFlags::default());
        let outcome: std::io::Result<Vec<Bytes>> =
            part_stream(&dir.path().join("absent"), 0, 10, None, Arc::clone(&flags))
                .try_collect()
                .await;
        assert!(outcome.is_err());
        assert!(flags.take_read_error().is_some());
    }
}
