//! 分片传输：请求、重试、解密与初始化段。

use super::playlist::FetchedPlaylist;
use super::playlist::HlsKeyMethod;
use super::playlist::HlsSegment;
use super::playlist::compute_default_iv;
use super::playlist::parse_iv_hex;
use super::playlist::parse_m3u8_bytes;
use super::playlist::trim_playlist_prefix;
use super::size_estimate::TrackProgress;
use super::transfer::ReorderWindow;
use super::{duration_f64, live_resume};
use crate::error::DownloadError;
use crate::events::EventSink;
use crate::http_client::SEGMENT_HEADER_TIMEOUT;
use crate::http_client::SEGMENT_IDLE_TIMEOUT;
use crate::http_client::SMALL_REQUEST_TIMEOUT;
use crate::http_exchange::DownloadSpec;
use crate::intercept::ctx::ByteRangeCtx;
use crate::intercept::ctx::DateRangeCtx;
use crate::intercept::ctx::KeyCtx;
use crate::intercept::ctx::MapCtx;
use crate::intercept::ctx::SegmentItem;
use crate::intercept::drive::SegmentDecision;
use crate::logger::log_info;
use crate::request_spec::RequestSpec;
use crate::transfer_activity::TransferTracker;
use aes::Aes128;
use aes::cipher::BlockDecryptMut;
use aes::cipher::KeyIvInit;
use cbc::cipher::block_padding::NoPadding;
use cbc::cipher::block_padding::Pkcs7;
use futures_util::StreamExt;
use reqwest::Client;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::sync::OnceCell;
use tokio::sync::Semaphore;
use tokio::sync::mpsc;

/// 一次运行内所有分片请求共享的传输计量与限速(视频、音轨、init 段共用一份)。
///
/// `received` 在 body 读到时即累加(含随后被重试丢弃的字节),是测速与宿主流量
/// 统计的来源;落盘字节只表示进度。限速同样作用在读取侧:写盘侧限速会让乱序
/// 窗口先以全速灌满,网络实际速率超出设定值。
#[derive(Clone)]
pub(super) struct SegmentMeter {
    pub(super) tracker: TransferTracker,
    received: Arc<AtomicI64>,
    limiter: crate::speed_limiter::SpeedLimiter,
}

pub(super) struct SmallResponse {
    pub(super) final_url: String,
    pub(super) headers: reqwest::header::HeaderMap,
    body: bytes::Bytes,
}

pub(super) const MAX_SMALL_RESPONSE: usize = 16 * 1024 * 1024;

pub(super) fn oversized_small_response() -> DownloadError {
    DownloadError::Other("HLS playlist or key exceeds 16 MiB".into())
}

pub(super) fn append_small_chunk(
    body: &mut bytes::BytesMut,
    chunk: &[u8],
) -> Result<(), DownloadError> {
    if chunk.len() > MAX_SMALL_RESPONSE - body.len() {
        return Err(oversized_small_response());
    }
    body.extend_from_slice(chunk);
    Ok(())
}

pub(super) async fn read_small(
    mut resp: reqwest::Response,
) -> Result<SmallResponse, DownloadError> {
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_SMALL_RESPONSE as u64)
    {
        return Err(oversized_small_response());
    }
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = resp.chunk().await? {
        append_small_chunk(&mut body, &chunk)?;
    }
    Ok(SmallResponse::new(&mut resp, body.freeze()))
}

// 仅对播放列表和密钥设超时，不影响共享 client 上的长下载。
pub(super) async fn fetch_small<T, F>(
    req: crate::http_request::HttpRequest<'_>,
    cancel: &tokio_util::sync::CancellationToken,
    read: fn(reqwest::Response) -> F,
) -> Result<T, DownloadError>
where
    F: Future<Output = Result<T, DownloadError>>,
{
    let work = async { read(req.send().await?.error_for_status()?).await };
    tokio::select! {
        _ = cancel.cancelled() => Err(DownloadError::Cancelled),
        r = tokio::time::timeout(SMALL_REQUEST_TIMEOUT, work) => match r {
            Ok(r) => r,
            Err(_) => Err(DownloadError::Other(format!(
                "request timed out after {}s",
                SMALL_REQUEST_TIMEOUT.as_secs()
            ))),
        },
    }
}

/// 一次 HLS 请求的公共上下文。请求身份(Cookie / Referer / 请求头 / 按站点请求头)
/// 一律取自运行级共享的 [`DownloadSpec`]:每次发请求前读 `current()`,凭据被插件
/// 刷新后后续请求立即换用新身份。播放列表 / 密钥 / 分片的每个请求(含其重定向的
/// 每一跳)都以用户提交的清单 URL 为凭据锚点按 [`crate::credential_scope`] 判定:
/// Cookie 只发往同站主机,Authorization 只发往同源,Referer 对所有请求附加
/// (防盗链 CDN 缺失即 403;仅 https 来源发往 http 目标时不发)。
#[derive(Clone, Copy)]
pub(super) struct HlsRequestCtx<'a> {
    pub(super) spec: &'a DownloadSpec,
    /// 凭据锚点:用户提交的原始清单 URL。
    pub(super) header_origin_url: &'a str,
}

/// 单次请求尝试失败的性质。
pub(super) enum RequestFailure {
    /// 走常规重试 / 跳过逻辑的失败(含用户取消)。
    Retryable(DownloadError),
    /// 凭据刷新阶段被插件判为任务失败(`onFailure: "fail"`):重试与"跳过坏分片"都
    /// 无意义,调用方必须直接终止。
    Fatal(DownloadError),
}

/// `outcome` 是用 `used` 发出的请求的结果。成功时记录该身份可用;是 401 / 403 / 410
/// 拒绝且插件换发了新凭据时,返回应重发所用的新身份;其余情况(含未声明 `refresh`)
/// 返回 `None`,调用方照常处理原结果。每个请求至多因刷新重发一次。
pub(super) async fn refreshed_identity<T>(
    spec: &DownloadSpec,
    used: &Arc<RequestSpec>,
    outcome: &Result<T, DownloadError>,
) -> Result<Option<Arc<RequestSpec>>, RequestFailure> {
    let error = match outcome {
        Ok(_) => {
            spec.confirm(used);
            return Ok(None);
        }
        Err(DownloadError::Request(error)) => error,
        Err(_) => return Ok(None),
    };
    let Some(status) = error.status() else {
        return Ok(None);
    };
    spec.refresh_after_rejection(used, status, error.url())
        .await
        .map_err(RequestFailure::from_refresh)
}

/// 刷新后重发的结果:成功时同样记录新身份可用。
pub(super) fn confirm_resend<T>(
    spec: &DownloadSpec,
    fresh: &Arc<RequestSpec>,
    outcome: Result<T, DownloadError>,
) -> Result<T, DownloadError> {
    if outcome.is_ok() {
        spec.confirm(fresh);
    }
    outcome
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

pub(super) const MAX_RETRIES: u32 = 3;

pub(super) const RETRY_BASE_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

/// 初始化段去重键 `(uri, byte_range)`:同一 key 的 init 段只下载 / 写入一次。
pub(super) type MapKey = (String, Option<(u64, u64)>);

pub(super) type Aes128CbcDec = cbc::Decryptor<Aes128>;

/// AES block size in bytes (AES-128-CBC operates on 16-byte blocks).
pub(super) const AES_BLOCK_SIZE: usize = 16;

/// Shared AES-128 key cache: key URI → single-flight cell.
///
/// 外层 `Mutex` 只保护内存 HashMap 的查找/插入,绝不跨网络 I/O 持有;并发段
/// 拿到同一个 `OnceCell` 后由它保证同一 URI 只发一次请求(首批 8~16 个段同时
/// 未命中缓存时不会对限流的密钥服务重复请求)。失败不会写入 cell,下次调用重试。
pub(super) type KeyCache = Arc<Mutex<HashMap<String, Arc<OnceCell<Vec<u8>>>>>>;

/// Fetch an AES-128 key from the given URI, with caching, single-flight and retry.
pub(super) async fn fetch_key(
    client: &Client,
    key_uri: &str,
    ctx: &HlsRequestCtx<'_>,
    key_cache: &KeyCache,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Vec<u8>, RequestFailure> {
    let cell = key_cache
        .lock()
        .await
        .entry(key_uri.to_string())
        .or_default()
        .clone();
    cell.get_or_try_init(|| fetch_key_with_retry(client, key_uri, ctx, cancel))
        .await
        .cloned()
}

pub(super) async fn fetch_key_with_retry(
    client: &Client,
    key_uri: &str,
    ctx: &HlsRequestCtx<'_>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Vec<u8>, RequestFailure> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        // A 200 with a transient empty/truncated body still has the same retry
        // budget. An exhausted malformed key is not a recoverable network gap.
        let (error, malformed) = match ctx.fetch_small(client, key_uri, cancel).await {
            Ok(response) if response.body.len() == AES_BLOCK_SIZE => {
                return Ok(response.body.to_vec());
            }
            Ok(response) => (
                DownloadError::Other(format!(
                    "AES-128 key must be 16 bytes, got {} bytes",
                    response.body.len()
                )),
                true,
            ),
            Err(RequestFailure::Retryable(error)) if !matches!(error, DownloadError::Cancelled) => {
                (error, false)
            }
            Err(error) => return Err(error),
        };
        if attempt >= MAX_RETRIES {
            let failure = DownloadError::Other(crate::net_failure::append_tag(
                format!("HLS key fetch failed after {attempt} attempts: {error}"),
                crate::net_failure::classify_download_error(&error),
            ));
            return Err(if malformed {
                RequestFailure::Fatal(failure)
            } else {
                RequestFailure::Retryable(failure)
            });
        }
        log_info!("[hls-download] key attempt {attempt}/{MAX_RETRIES} failed: {error}");
        let delay = RETRY_BASE_DELAY * 2u32.saturating_pow(attempt - 1);
        tokio::select! {
            _ = cancel.cancelled() => return Err(DownloadError::Cancelled.into()),
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

/// Decrypt AES-128-CBC encrypted segment data in-place.
///
/// Returns the decrypted data (may be shorter than input due to PKCS7 padding removal).
///
/// RFC 8216 要求 AES-128-CBC 段使用 PKCS7 填充,故首选 Pkcs7 解密。但现实中
/// 存在两类合规变体:某些 CDN/编码器(尤其转封装管线)产出"无填充"的密文,
/// 其总长度可能不是 16 的倍数 —— 此时 Pkcs7 解密必然失败,但数据本身有效。
/// 因此:
/// - 当 `data.len() % 16 != 0`(段本身非块对齐,说明源省略了填充):用
///   NoPadding 解密前 `(len/16)*16` 字节,尾部不足一块的字节丢弃。
/// - 当 `data.len() % 16 == 0` 但 Pkcs7 失败:**不** fallback,保留报错。
///   对齐却解不开通常意味着密钥/IV 错误,fallback 会掩盖真实解密失败、
///   产出垃圾数据。
///
/// `seg_idx` 仅用于在出错时给出可诊断的段索引。
pub(super) fn decrypt_segment(
    data: &mut [u8],
    key: &[u8],
    iv: &[u8; 16],
    seg_idx: usize,
) -> Result<Vec<u8>, DownloadError> {
    // 空输入短路:加密段下载到 0 字节时,走对齐分支调
    // `decrypt_padded_mut::<Pkcs7>(&mut [])` 会返回 UnpadError,导致整个下载被
    // 当作永久失败中止。空密文解密只能是空明文,直接返回 `Vec::new()`,放在
    // 取模 / PKCS7 逻辑之前。
    if data.is_empty() {
        return Ok(Vec::new());
    }

    let key_array: [u8; 16] = key
        .try_into()
        .map_err(|_| DownloadError::Other("AES key must be 16 bytes".to_string()))?;

    // 非块对齐:源省略了 PKCS7 填充。用 NoPadding 解密对齐前缀,丢弃尾部
    // 不足一块的残余字节(它们无法构成完整密文块)。
    if !data.len().is_multiple_of(AES_BLOCK_SIZE) {
        let aligned = (data.len() / AES_BLOCK_SIZE) * AES_BLOCK_SIZE;
        if aligned == 0 {
            return Err(DownloadError::Other(format!(
                "decrypt_segment: segment {} too short to decrypt ({} bytes, < one AES block)",
                seg_idx,
                data.len()
            )));
        }
        let decryptor = Aes128CbcDec::new_from_slices(&key_array, iv)
            .map_err(|e| DownloadError::Other(format!("AES init error: {}", e)))?;
        let decrypted = decryptor
            .decrypt_padded_mut::<NoPadding>(&mut data[..aligned])
            .map_err(|e| {
                DownloadError::Other(format!(
                    "decrypt_segment: segment {} NoPadding decrypt error: {}",
                    seg_idx, e
                ))
            })?;
        return Ok(decrypted.to_vec());
    }

    // 块对齐:按 RFC 8216 用 PKCS7 解密。失败不 fallback,直接报错(疑似
    // 密钥/IV 错误),避免掩盖真实解密失败。
    let decryptor = Aes128CbcDec::new_from_slices(&key_array, iv)
        .map_err(|e| DownloadError::Other(format!("AES init error: {}", e)))?;

    let decrypted = decryptor.decrypt_padded_mut::<Pkcs7>(data).map_err(|e| {
        DownloadError::Other(format!(
            "decrypt_segment: segment {} PKCS7 decrypt error (likely wrong key/IV): {}",
            seg_idx, e
        ))
    })?;

    Ok(decrypted.to_vec())
}

// ---------------------------------------------------------------------------
// Core logic
// ---------------------------------------------------------------------------

/// 判断写入 `seg_idx` 段字节前是否需要先(重新)写入其 EXT-X-MAP 初始化段
/// (#682)。
///
/// - 当前段没有 map(非 fMP4 段)→ 不需要。
/// - 有 map 且与磁盘上最后写入的不同(该 map 首次出现,或播放列表中途切换
///   了 init 段)→ 需要。
/// - 有 map 且与磁盘上最后写入的相同 → 已经在磁盘上,跳过(避免重复拼接
///   同一个 init 段)。
pub(super) fn should_write_init(last_written: Option<&MapKey>, current: Option<&MapKey>) -> bool {
    match current {
        None => false,
        Some(c) => last_written != Some(c),
    }
}

/// 音轨续传检查点的任务级 config 键。格式同视频检查点
/// (`idx:bytes:media_sequence:<音轨标识>`)。
pub(super) fn audio_resume_key(task_id: &str) -> String {
    format!("hls_audio_resume_{task_id}")
}

/// 从 `first_idx` 起为每个尚未落盘的段生成下载任务。各段的绝对序号取自
/// `HlsSegment::sequence`(AES-128 无显式 IV 时用作 IV;插件过滤分片后仍保持原值)。
pub(super) fn segment_jobs(segments: &[HlsSegment], first_idx: usize) -> Vec<SegmentJob> {
    segments
        .iter()
        .enumerate()
        .skip(first_idx)
        .map(|(idx, segment)| segment_job(idx, segment, None))
        .collect()
}

pub(super) fn selected_segment_jobs(
    segments: &[HlsSegment],
    first_idx: usize,
    mut decision: SegmentDecision,
) -> Vec<SegmentJob> {
    segments
        .iter()
        .enumerate()
        .skip(first_idx)
        .filter(|(_, segment)| {
            live_resume::request_segment(segment.gap, decision.dropped.contains(&segment.sequence))
        })
        .map(|(idx, segment)| {
            segment_job(idx, segment, decision.rewrites.remove(&segment.sequence))
        })
        .collect()
}

fn segment_job(idx: usize, segment: &HlsSegment, rewrite: Option<String>) -> SegmentJob {
    SegmentJob {
        idx,
        sequence: segment.sequence,
        uri: rewrite.unwrap_or_else(|| segment.uri.clone()),
        byte_range: segment.byte_range,
        key_info: segment.key.as_ref().and_then(|k| {
            if k.method == HlsKeyMethod::Aes128 && !k.uri.is_empty() {
                Some((k.uri.clone(), k.iv.clone()))
            } else {
                None
            }
        }),
    }
}

/// 把毫秒级精度的 f32 时长转成 f64(避免 `6.006f32 as f64` 的尾数噪声)。
/// 构造交给插件的分片列表(`range` 为 `segments` 下标区间)。
///
/// 其余字段直接取自 `HlsSegment`;标题 / 绝对时间 / DATERANGE / 未识别标签需要对原文再
/// 解析一次,仅当再解析的分片数与 `segments` 一致时按位置补全,否则保持空值。只有
/// `wants(..)` 为真的阶段才应调用本函数。
pub(super) fn segment_items(
    raw: &[u8],
    segments: &[HlsSegment],
    range: std::ops::Range<usize>,
) -> Vec<SegmentItem> {
    let reparsed = match m3u8_rs::parse_playlist(trim_playlist_prefix(raw)) {
        Ok((_, m3u8_rs::Playlist::MediaPlaylist(media)))
            if media.segments.len() == segments.len() =>
        {
            Some(media)
        }
        _ => None,
    };
    fn attrs(
        m: &Option<std::collections::HashMap<String, m3u8_rs::QuotedOrUnquoted>>,
    ) -> impl Iterator<Item = (String, String)> + '_ {
        m.iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().to_string()))
    }
    range
        .filter_map(|i| segments.get(i).map(|seg| (i, seg)))
        .map(|(i, seg)| {
            let mut item = SegmentItem {
                id: seg.sequence,
                uri: seg.uri.clone(),
                duration: Some(duration_f64(seg.duration)),
                byte_range: seg
                    .byte_range
                    .map(|(offset, length)| ByteRangeCtx { offset, length }),
                discontinuity: seg.discontinuity,
                key: seg
                    .key
                    .as_ref()
                    .filter(|k| k.method == HlsKeyMethod::Aes128)
                    .map(|k| KeyCtx {
                        method: "AES-128",
                        uri: k.uri.clone(),
                        iv: k.iv.clone(),
                    }),
                map: seg.map.as_ref().map(|m| MapCtx {
                    uri: m.uri.clone(),
                    byte_range: m
                        .byte_range
                        .map(|(offset, length)| ByteRangeCtx { offset, length }),
                }),
                ..SegmentItem::default()
            };
            if let Some(src) = reparsed.as_ref().and_then(|m| m.segments.get(i)) {
                item.title = src.title.clone().filter(|t| !t.is_empty());
                item.program_date_time = src.program_date_time.map(|d| d.to_rfc3339());
                item.date_range = src.daterange.as_ref().map(|d| DateRangeCtx {
                    id: d.id.clone(),
                    class: d.class.clone(),
                    start_date: d.start_date.to_rfc3339(),
                    end_date: d.end_date.map(|e| e.to_rfc3339()),
                    duration: d.duration,
                    planned_duration: d.planned_duration,
                    end_on_next: d.end_on_next,
                    attributes: attrs(&d.x_prefixed)
                        .chain(attrs(&d.other_attributes))
                        .collect(),
                });
                item.tags = src.unknown_tags.iter().map(ToString::to_string).collect();
            }
            item
        })
        .collect()
}

/// 顺序预取切片用到的初始化段。验证与下载共用缓存，同一初始化段最多拉取一次。
pub(super) async fn prefetch_init_segments(
    shared: &SegmentShared,
    segments: &[HlsSegment],
    map_bytes: &mut HashMap<MapKey, Vec<u8>>,
) -> Result<(), DownloadError> {
    let ctx = shared.ctx();
    for seg in segments {
        let Some(m) = &seg.map else { continue };
        let map_key = (m.uri.clone(), m.byte_range);
        if map_bytes.contains_key(&map_key) {
            continue;
        }
        let init_data = download_segment_with_retry(
            &shared.client,
            &m.uri,
            m.byte_range,
            &ctx,
            &shared.cancel,
            &shared.task_id,
            usize::MAX,
            &shared.meter,
            &shared.db,
            shared.sink.as_ref(),
            // init 段不是媒体段,大小随写盘计入所属分段。
            None,
        )
        .await
        .map_err(RequestFailure::into_error)?;
        tracing::debug!(task_id = %shared.task_id, bytes = init_data.len(), "HLS init segment fetched");
        map_bytes.insert(map_key, init_data);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Per-segment download + decrypt (concurrency unit)
// ---------------------------------------------------------------------------

/// (seg_idx, 下载+解密结果)。连接许可在下载结束时已归还,数据留在乱序窗口里直到写盘。
pub(super) type SegmentOutcome = (usize, Result<Vec<u8>, DownloadError>);

pub(super) struct SegmentJob {
    pub(super) idx: usize,
    /// 绝对 media sequence:无显式 IV 的 AES-128 段据此推导 IV(直播里下标与序号不再等差)。
    pub(super) sequence: u64,
    pub(super) uri: String,
    byte_range: Option<(u64, u64)>,
    /// `Some((key_uri, iv))` 仅用于带非空密钥 URI 的 AES-128 段。
    key_info: Option<(String, Option<String>)>,
}

/// 所有段任务共享的只读上下文与句柄。
pub(super) struct SegmentShared {
    pub(super) client: Client,
    pub(super) spec: Arc<DownloadSpec>,
    pub(super) playlist_url: String,
    pub(super) header_origin_url: String,
    pub(super) cancel: tokio_util::sync::CancellationToken,
    pub(super) task_id: String,
    pub(super) key_cache: KeyCache,
    pub(super) meter: SegmentMeter,
    pub(super) db: crate::db::Db,
    pub(super) sink: Arc<dyn EventSink>,
    /// 点播轨的大小证据:段任务上报在途响应头与下载完成的字节;直播为 `None`。
    pub(super) progress: Option<Arc<TrackProgress>>,
}

/// 按 seg_idx 顺序派发段任务:先等乱序窗口放行,再取连接许可。
///
/// 必须由单一任务顺序派发:若各段任务自行抢许可,首次 poll 顺序不保证等于 idx
/// 顺序,许可可能全被后续段占住而队首段拿不到,writer 永远等不到它。等窗口时不占
/// 连接,同时回收结束的段任务:崩溃的段任务送不回结果,writer 与窗口都会一直等它,
/// 只能在这里发现并取消整轮下载。
pub(super) async fn dispatch_segments(
    jobs: Vec<SegmentJob>,
    shared: Arc<SegmentShared>,
    semaphore: Arc<Semaphore>,
    window: Arc<ReorderWindow>,
    tx: mpsc::Sender<SegmentOutcome>,
) -> Result<(), DownloadError> {
    let mut failure = None;
    let mut children = tokio::task::JoinSet::new();
    'dispatch: for job in jobs {
        loop {
            tokio::select! {
                _ = shared.cancel.cancelled() => break 'dispatch,
                admitted = window.admit(job.idx) => {
                    if admitted {
                        break;
                    }
                    break 'dispatch;
                }
                Some(joined) = children.join_next() => {
                    if let Some(error) = reap_segment_worker(joined, &shared.cancel) {
                        failure.get_or_insert(error);
                        break 'dispatch;
                    }
                }
            }
        }
        let permit = tokio::select! {
            _ = shared.cancel.cancelled() => break,
            acquired = Arc::clone(&semaphore).acquire_owned() => match acquired {
                Ok(permit) => permit,
                // Semaphore closed — runtime shutting down; nothing to send.
                Err(_) => break,
            },
        };
        // 及时回收已结束的子任务,避免长播放列表下 JoinSet 累积。
        while let Some(joined) = children.try_join_next() {
            if let Some(error) = reap_segment_worker(joined, &shared.cancel) {
                failure.get_or_insert(error);
            }
        }
        if failure.is_some() {
            break;
        }
        let child_shared = Arc::clone(&shared);
        let child_window = Arc::clone(&window);
        let child_tx = tx.clone();
        children.spawn(async move {
            let outcome = if child_shared.cancel.is_cancelled() {
                Err(DownloadError::Cancelled)
            } else {
                download_and_decrypt_segment(&child_shared, &job)
                    .await
                    .map_err(RequestFailure::into_error)
            };
            // 下载(含解密)结束即归还连接;数据进入乱序缓冲,写盘后才出窗口。
            drop(permit);
            if let Ok(data) = &outcome {
                child_window.buffered(data.len());
                if let Some(track) = &child_shared.progress {
                    track.downloaded(job.idx, data.len());
                }
            }
            // Always emit a result for this index so the in-order writer never
            // blocks forever waiting on a task that failed.
            if child_tx.send((job.idx, outcome)).await.is_err() {
                // writer 出错/取消后关闭通道,让生产者退出。
                tracing::debug!("HLS segment writer closed");
            }
        });
    }
    drop(tx);
    while let Some(joined) = children.join_next().await {
        if let Some(error) = reap_segment_worker(joined, &shared.cancel) {
            failure.get_or_insert(error);
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// 回收一个结束的段任务:崩溃(不是取消引起的中止)时上报、取消整轮下载并返回失败。
pub(super) fn reap_segment_worker(
    joined: Result<(), tokio::task::JoinError>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Option<DownloadError> {
    let error = joined.err()?;
    if error.is_cancelled() && cancel.is_cancelled() {
        tracing::debug!("HLS segment worker cancelled");
        return None;
    }
    crate::logger::report_error("hls-download", "join_segment_worker", &error);
    cancel.cancel();
    Some(DownloadError::Other(format!(
        "HLS segment worker failed: {error}"
    )))
}

/// Download a single segment (with retry) and, if encrypted, decrypt it.
///
/// This is the unit of work each concurrent task runs. It is purely
/// download + decrypt: it performs no disk writes, progress reporting, or
/// checkpointing — those stay on the single ordered writer so byte counts and
/// on-disk order remain correct under concurrency.
///
/// The IV is computed from this segment's own `idx` (`compute_default_iv`)
/// when not explicitly provided, so AES-128-CBC stays correct regardless of
/// the order tasks complete in.
pub(super) async fn download_and_decrypt_segment(
    shared: &SegmentShared,
    job: &SegmentJob,
) -> Result<Vec<u8>, RequestFailure> {
    let ctx = shared.ctx();
    let seg_data = download_segment_with_retry(
        &shared.client,
        &job.uri,
        job.byte_range,
        &ctx,
        &shared.cancel,
        &shared.task_id,
        job.idx,
        &shared.meter,
        &shared.db,
        shared.sink.as_ref(),
        shared.progress.as_deref(),
    )
    .await?;

    let Some((key_uri, iv_str)) = job.key_info.as_ref() else {
        return Ok(seg_data);
    };

    // Fetch key (shared single-flight cache across all concurrent tasks).
    let key_bytes = fetch_key(
        &shared.client,
        key_uri,
        &ctx,
        &shared.key_cache,
        &shared.cancel,
    )
    .await?;

    // Determine IV — explicit IV from the playlist, else derived from this
    // segment's own index so concurrency never changes the IV.
    let iv = match iv_str {
        Some(iv_hex) => parse_iv_hex(iv_hex).map_err(RequestFailure::Fatal)?,
        None => compute_default_iv(job.sequence, 0),
    };

    let mut data_buf = seg_data;
    Ok(decrypt_segment(&mut data_buf, &key_bytes, &iv, job.idx)?)
}

// ---------------------------------------------------------------------------
// Per-segment download with retry
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(super) async fn download_segment_with_retry(
    client: &Client,
    url: &str,
    byte_range: Option<(u64, u64)>,
    ctx: &HlsRequestCtx<'_>,
    cancel_token: &tokio_util::sync::CancellationToken,
    task_id: &str,
    seg_idx: usize,
    meter: &SegmentMeter,
    db: &crate::db::Db,
    sink: &dyn EventSink,
    progress: Option<&TrackProgress>,
) -> Result<Vec<u8>, RequestFailure> {
    let transport = SegmentTransport {
        client,
        ctx,
        cancel_token,
        meter,
        progress,
        header_timeout: SEGMENT_HEADER_TIMEOUT,
        idle_timeout: SEGMENT_IDLE_TIMEOUT,
    };
    let mut attempts = 0u32;

    loop {
        match download_segment_once(&transport, url, byte_range, seg_idx).await {
            Ok(data) => return Ok(data),
            Err(fatal @ RequestFailure::Fatal(_)) => return Err(fatal),
            Err(RequestFailure::Retryable(DownloadError::Cancelled)) => {
                return Err(DownloadError::Cancelled.into());
            }
            Err(RequestFailure::Retryable(e)) => {
                attempts += 1;
                if attempts >= MAX_RETRIES {
                    return Err(DownloadError::Other(crate::net_failure::append_tag(
                        format!(
                            "HLS segment {} failed after {} retries: {}",
                            seg_idx,
                            MAX_RETRIES,
                            crate::error::download_error_chain_text(&e)
                        ),
                        crate::net_failure::classify_download_error(&e),
                    ))
                    .into());
                }
                log_info!(
                    "[hls-download] task {} segment {} attempt {}/{} failed: {}",
                    task_id,
                    seg_idx,
                    attempts,
                    MAX_RETRIES,
                    e
                );
                if let Err(journal_error) = crate::task_activity::record(
                    db,
                    sink,
                    task_id,
                    "retry",
                    format!(
                        "HLS 段 {seg_idx} 第 {attempts}/{MAX_RETRIES} 次尝试失败，即将重试：{e}"
                    ),
                    None,
                )
                .await
                {
                    crate::log_error!("[task-activity] failed to persist retry: {}", journal_error);
                }
                let delay = RETRY_BASE_DELAY * 2u32.saturating_pow(attempts - 1);
                tokio::select! {
                    _ = cancel_token.cancelled() => return Err(DownloadError::Cancelled.into()),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}

pub(super) struct SegmentTransport<'a> {
    pub(super) client: &'a Client,
    pub(super) ctx: &'a HlsRequestCtx<'a>,
    pub(super) cancel_token: &'a tokio_util::sync::CancellationToken,
    /// 活跃读取计数、接收字节与限速。
    pub(super) meter: &'a SegmentMeter,
    /// 点播轨的大小证据:响应头到达即上报本段声明的 body 长度。
    pub(super) progress: Option<&'a TrackProgress>,
    /// 等待响应头的上限;超时按 stalled 报错,复用段重试与自动重试白名单。
    pub(super) header_timeout: Duration,
    /// body 逐 chunk 空闲上限(不是整段超时:单段可达 256MB)。
    pub(super) idle_timeout: Duration,
}

/// 发一次段请求;被拒(401 / 403 / 410)且插件换发了凭据时,用新身份重发一次
/// (每个请求至多一次)。未声明 `refresh` 时与直接发送完全一致。
pub(super) async fn download_segment_once(
    transport: &SegmentTransport<'_>,
    url: &str,
    byte_range: Option<(u64, u64)>,
    seg_idx: usize,
) -> Result<Vec<u8>, RequestFailure> {
    let used = transport.ctx.spec.current();
    let first = download_segment_as(transport, &used, url, byte_range, seg_idx).await;
    match refreshed_identity(transport.ctx.spec, &used, &first).await? {
        Some(fresh) => Ok(confirm_resend(
            transport.ctx.spec,
            &fresh,
            download_segment_as(transport, &fresh, url, byte_range, seg_idx).await,
        )?),
        None => Ok(first?),
    }
}

/// 以请求身份 `identity` 下载一个分片(无刷新逻辑)。
pub(super) async fn download_segment_as(
    transport: &SegmentTransport<'_>,
    identity: &RequestSpec,
    url: &str,
    byte_range: Option<(u64, u64)>,
    seg_idx: usize,
) -> Result<Vec<u8>, DownloadError> {
    let mut req = transport.ctx.get(transport.client, url, identity);

    // EXT-X-BYTERANGE:同一 uri 的多段是底层大文件的不同子区间,必须发
    // `Range: bytes=offset-(offset+length-1)` 头只取本段区间。否则每段都拉整
    // 文件,N 段拼成 N 份完整副本(巨量损坏 + 撑爆磁盘)。range_end 用
    // checked 运算防溢出(offset 已在解析期与 length 一起校验过,这里再保一道)。
    if let Some((offset, length)) = byte_range {
        if length == 0 {
            return Err(DownloadError::Other(
                "EXT-X-BYTERANGE length must be > 0".to_string(),
            ));
        }
        let range_end = match offset.checked_add(length).and_then(|e| e.checked_sub(1)) {
            Some(end) => end,
            None => {
                return Err(DownloadError::Other(format!(
                    "EXT-X-BYTERANGE range overflow (offset={}, length={})",
                    offset, length
                )));
            }
        };
        req = req.header("Range", format!("bytes={}-{}", offset, range_end));
    }

    let resp = tokio::select! {
        _ = transport.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
        r = tokio::time::timeout(transport.header_timeout, req.send()) => match r {
            Ok(r) => r?.error_for_status()?,
            Err(_) => {
                return Err(DownloadError::Other(format!(
                    "HLS segment {} stalled: no response headers within {:?}",
                    seg_idx, transport.header_timeout
                )));
            }
        },
    };

    // ranged 请求(EXT-X-BYTERANGE)必须得到 206 Partial Content。若服务器忽略
    // Range 头返回 200 全量,则收到的是整个底层文件而非本段子区间;放行会把
    // 整文件当成本段拼进输出造成损坏。故对 ranged 请求强制要求 206,否则报错
    // (触发上层重试,仍失败则整任务失败,绝不静默产出损坏文件)。
    if byte_range.is_some() && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(DownloadError::Other(format!(
            "EXT-X-BYTERANGE 请求未返回 206 Partial Content (got {}); \
             服务器不支持 Range,无法正确切分子区间",
            resp.status()
        )));
    }

    // Transparently decompress if the server returned compressed content.
    let encoding = crate::http_resume::detect_content_encoding(resp.headers());
    let declares_html = crate::downloader::declares_html(resp.headers());
    // 声明的 body 字节数(EOF 后据此做截断校验)。
    // - 对 ranged 请求:先核对 Content-Range 就是请求的区间,期望长度取请求长度;
    //   只有服务器明确表示已到资源末尾时才接受更短的实际长度。
    // - 对普通请求:仅当响应"无 Content-Encoding"时 content_length 才等于实际
    //   写入字节数;压缩响应解压后 buf 长度必然 != content_length(压缩后的值),
    //   故只对未压缩响应启用,避免误伤合法压缩分段。
    let declared_len = match byte_range {
        // byte_range 长度只在【未压缩】时等于落盘字节数；若服务器对 206 仍压缩
        // （正常不会，因强制 Accept-Encoding: identity），解压后长度 != 请求长度，
        // 会误报截断。与下方 None 分支一致地在有 encoding 时跳过大小校验。
        Some((offset, length)) => {
            let length = crate::downloader::checked_range_len(resp.headers(), offset, length)?;
            encoding.is_none().then_some(length)
        }
        None => {
            if encoding.is_none() {
                resp.content_length()
            } else {
                None
            }
        }
    };
    if let (Some(track), Some(length)) = (transport.progress, declared_len) {
        track.announce(seg_idx, length);
    }
    let raw_stream = resp.bytes_stream();
    let mut stream = crate::downloader::maybe_decompress_stream(raw_stream, encoding);

    /// Maximum allowed size for a single HLS segment (256 MB).
    /// Prevents OOM if a malicious or misconfigured server sends an oversized segment.
    const MAX_SEGMENT_BYTES: usize = 256 * 1024 * 1024;

    let mut buf = Vec::new();
    loop {
        let chunk = {
            let _transfer = transport.meter.tracker.start(seg_idx as i32);
            tokio::select! {
                _ = transport.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                c = tokio::time::timeout(transport.idle_timeout, stream.next()) => match c {
                    Ok(c) => c,
                    Err(_) => {
                        return Err(DownloadError::Other(format!(
                            "HLS segment {} stalled: no data for {:?}",
                            seg_idx, transport.idle_timeout
                        )));
                    }
                },
            }
        };
        let Some(chunk_result) = chunk else {
            break;
        };
        let chunk_data = chunk_result.map_err(DownloadError::Io)?;
        if buf.len() + chunk_data.len() > MAX_SEGMENT_BYTES {
            return Err(DownloadError::Other(format!(
                "HLS segment too large: exceeds {} MB limit",
                MAX_SEGMENT_BYTES / (1024 * 1024)
            )));
        }
        transport
            .meter
            .admit_body(chunk_data.len(), transport.cancel_token)
            .await?;
        buf.extend_from_slice(&chunk_data);
    }

    // 签名过期的 CDN 会用 200 返回网页，不能拼进成品。
    if declares_html
        && crate::downloader::has_html_signature(
            &buf[..buf.len().min(crate::downloader::SNIFF_HEAD_BYTES as usize)],
        )
    {
        return Err(DownloadError::Other(format!(
            "HLS segment {seg_idx}: server returned an HTML page instead of media data"
        )));
    }

    // 完整性校验：当有期望长度(普通请求的 Content-Length / ranged 请求的
    // EXT-X-BYTERANGE length)时,EOF 后实际字节必须恰好等于该值。服务器在分段
    // 中途关闭连接(TCP RST / chunked 提前 EOF)会让 stream 返回 None 被当作正常
    // 结束,只写入部分字节;不校验会把截断分段静默 append 进输出造成缺帧/花屏,
    // 而任务被标记完成。对 ranged 请求,收到字节数也据此对齐到本子区间长度
    // (而非整文件)。返回 Err 触发上层 download_segment_with_retry 重试。
    if let Some(expected) = declared_len
        && buf.len() as u64 != expected
    {
        return Err(DownloadError::Other(format!(
            "HLS segment truncated: got {} bytes, expected {}",
            buf.len(),
            expected
        )));
    }

    Ok(buf)
}

impl SegmentMeter {
    pub(super) fn new(limiter: crate::speed_limiter::SpeedLimiter) -> Self {
        Self {
            tracker: TransferTracker::new(),
            received: Arc::new(AtomicI64::new(0)),
            limiter,
        }
    }

    pub(super) fn received(&self) -> i64 {
        self.received.load(Ordering::Relaxed)
    }

    /// 记下刚读到的一块 body,再按全局限速放行;取消时立即返回。
    async fn admit_body(
        &self,
        bytes: usize,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), DownloadError> {
        self.received
            .fetch_add(i64::try_from(bytes).unwrap_or(i64::MAX), Ordering::Relaxed);
        let mut left = bytes as u64;
        while left > 0 {
            let granted = tokio::select! {
                _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                granted = self.limiter.consume(left) => granted.min(left),
            };
            if granted == 0 {
                tokio::task::yield_now().await;
            }
            left -= granted;
        }
        Ok(())
    }
}

impl SmallResponse {
    pub(super) fn new(resp: &mut reqwest::Response, body: bytes::Bytes) -> Self {
        Self {
            final_url: resp.url().to_string(),
            headers: std::mem::take(resp.headers_mut()),
            body,
        }
    }

    pub(super) fn playlist(&self) -> Result<FetchedPlaylist, DownloadError> {
        // 相对 URI 必须以重定向后的实际清单 URL 为基准。
        Ok(FetchedPlaylist {
            content: parse_m3u8_bytes(&self.final_url, &self.body)?,
            raw: self.body.clone(),
        })
    }
}

impl From<DownloadError> for RequestFailure {
    fn from(error: DownloadError) -> Self {
        Self::Retryable(error)
    }
}

impl RequestFailure {
    /// `refresh_after_rejection` 的错误:用户取消仍按取消处理,其余为致命。
    fn from_refresh(error: DownloadError) -> Self {
        match error {
            DownloadError::Cancelled => Self::Retryable(DownloadError::Cancelled),
            other => Self::Fatal(other),
        }
    }

    pub(super) fn into_error(self) -> DownloadError {
        match self {
            Self::Retryable(error) | Self::Fatal(error) => error,
        }
    }
}

impl HlsRequestCtx<'_> {
    /// 以请求身份 `identity` 构造 GET。
    pub(super) fn get<'s>(
        &self,
        client: &Client,
        url: &str,
        identity: &'s RequestSpec,
    ) -> crate::http_request::HttpRequest<'s> {
        crate::http_exchange::build_request(client, url, reqwest::Method::GET, identity)
            .anchor(self.header_origin_url)
    }

    /// 拉取小体积资源(播放列表 / 密钥);被拒且凭据已刷新时用新身份重发一次。
    pub(super) async fn fetch_small(
        &self,
        client: &Client,
        url: &str,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<SmallResponse, RequestFailure> {
        self.fetch(client, url, cancel, read_small).await
    }

    pub(super) async fn fetch<T, F>(
        &self,
        client: &Client,
        url: &str,
        cancel: &tokio_util::sync::CancellationToken,
        read: fn(reqwest::Response) -> F,
    ) -> Result<T, RequestFailure>
    where
        F: Future<Output = Result<T, DownloadError>>,
    {
        let used = self.spec.current();
        let first = fetch_small(self.get(client, url, &used), cancel, read).await;
        match refreshed_identity(self.spec, &used, &first).await? {
            Some(fresh) => Ok(confirm_resend(
                self.spec,
                &fresh,
                fetch_small(self.get(client, url, &fresh), cancel, read).await,
            )?),
            None => Ok(first?),
        }
    }
}

impl SegmentShared {
    pub(super) fn ctx(&self) -> HlsRequestCtx<'_> {
        HlsRequestCtx {
            spec: &self.spec,
            header_origin_url: &self.header_origin_url,
        }
    }
}
