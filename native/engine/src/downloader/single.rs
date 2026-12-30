//! 单连接下载：续传、限速判断与重试。

use super::html::has_html_signature;
use super::maybe_decompress_stream;
use crate::db::Db;
use crate::error::DownloadError;
use crate::error::download_error_chain_text;
use crate::error::format_error_chain;
use crate::events::EventSink;
use crate::http_exchange::CHUNK_STALL_TIMEOUT;
use crate::http_exchange::DownloadSpec;
use crate::http_exchange::HTML_RESPONSE_CHANGED_MESSAGE;
use crate::http_exchange::InspectedPrefix;
use crate::http_exchange::build_request;
use crate::http_exchange::check_verified_range_chunk;
use crate::http_exchange::html_mime;
use crate::http_exchange::identity_request;
use crate::http_exchange::record_response_naming;
use crate::http_exchange::response_content_type;
use crate::http_exchange::response_stream;
use crate::http_exchange::send_single_request;
use crate::http_exchange::validator_mismatch_is_fatal;
use crate::http_request::RequestHop;
use crate::http_resume::detect_content_encoding;
use crate::http_resume::parse_content_range_start;
use crate::http_resume::parse_content_range_total;
use crate::http_resume::unsupported_content_encoding;
use crate::job::DownloadParams;
use crate::job::ProgressSender;
use crate::job::ProgressUpdate;
use crate::job::SegmentProgressInfo;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::model::TaskRuntime;
use crate::model::TaskSegment;
use crate::peer_source::OriginHop;
use crate::request_spec::RequestSpec;
use crate::speed_limiter::SpeedLimiter;
use crate::temp_file_guard::TempFileGuard;
use crate::transfer_activity::TransferTracker;
use futures_util::StreamExt;
use reqwest::Client;
use std::error::Error as StdError;
use std::path::Path;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::fs::File;
use tokio::fs::OpenOptions;
use tokio::io::AsyncSeekExt;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

/// 单流样本可信所需的最小传输量与时长：越过 TCP 慢启动（高 RTT 链路首秒
/// 只有稳态的一小部分），与多路径探索门槛（`EXPLORE_MIN_REMAINING`）同量级。
pub(super) const SINGLE_RATE_MIN_BYTES: u64 = 4 * 1024 * 1024;

pub(super) const SINGLE_RATE_MIN_SECS: f64 = 2.0;

/// `ProxyMode::Auto` 单流下载完成后把实测速率回写起飞路径的跨任务先验：
/// 单流 = 单连接，任务速率即单连接速率。多段下载由 coordinator 按窗口
/// 采样回写；单流（不支持 Range / 小文件 / 用户指定 1 线程）过去从不学习，
/// 导致同一 host 下次仍按旧先验起飞。样本须越过慢启动且不受限速器约束。
pub(super) fn record_single_stream_rate(p: &DownloadParams, bytes: u64, elapsed: Duration) {
    let Some(ctx) = p.auto_proxy.as_ref() else {
        return;
    };
    let secs = elapsed.as_secs_f64();
    if bytes < SINGLE_RATE_MIN_BYTES || secs < SINGLE_RATE_MIN_SECS || p.speed_limiter.limit() > 0 {
        return;
    }
    let mb = (bytes as f64) / (1024.0 * 1024.0);
    let weight = (0.55 + 0.18 * mb.ln_1p()).min(1.5);
    crate::route_health::record_path_rate_weighted(
        &ctx.host,
        ctx.start_route,
        bytes as f64 / secs,
        weight,
        &p.db,
    );
}

/// Buffer size for `BufWriter` wrapping file I/O during downloads.
/// 256 KB reduces the frequency of syscalls compared to the default 8 KB,
/// significantly improving throughput especially with many concurrent segments.
pub const BUF_WRITER_CAPACITY: usize = 256 * 1024;

/// Interval (in seconds) between DB persistence of download progress.
/// Balances crash-recovery granularity (max ~3 s of re-download) against
/// SQLite Mutex contention (reduces writes from ~80/s to ~5/s with 16 segments).
pub const DB_SAVE_INTERVAL_SECS: u64 = 3;

/// 单流续传的单次 Range 上限。部分签名下载端点会拒绝超过 20 MiB 的区间；
/// 取 16 MiB 为闭区间长度留出余量，并在同一任务内串行请求后续区间。
pub(super) const MAX_SINGLE_RESUME_RANGE_BYTES: i64 = 16 * 1024 * 1024;

/// 与 aria2 控制文件的 piece 语义一致：只把完整 1 MiB 检查点作为可恢复进度。
/// 任意连接中断留下的尾部不足一块，下一次 Range 从前一检查点覆盖重写。
pub(crate) const SINGLE_RESUME_ALIGNMENT_BYTES: i64 = 1024 * 1024;

// ---------------------------------------------------------------------------
// Single-thread download (with resume support)
// ---------------------------------------------------------------------------

/// Result of a single-thread download, carrying response metadata for the
/// caller's integrity check.
pub(super) struct SingleDownloadResult {
    /// The `Content-Length` header value from the server's actual response.
    /// -1 when the header was absent (e.g. chunked transfer).
    pub(super) response_content_length: i64,
    /// True when the response carried a Content-Encoding and the body was
    /// decompressed on-the-fly.  In this case the bytes on disk are the
    /// *decompressed* size, which has no relation to the probe's (compressed)
    /// `total_bytes` — the caller MUST skip the file-size integrity check.
    pub(super) decompressed: bool,
    /// 服务器【实际响应】的 `Last-Modified`。仅当响应体从 byte 0 全量服务时为
    /// `Some`（全新下载，或服务器忽略 Range 后从头覆盖）——此时磁盘内容以该
    /// 响应为准，probe/DB validator 可能描述的是旧版本。
    /// 真 206 续传为 `None`（磁盘内容与旧 validator 一致，沿用旧值）。
    pub(super) latched_last_modified: Option<String>,
    /// 真 206 本次请求的起点；声明了 `maxRangeBytes` 时，从 0 起的 206 窗口也算（起点 0）。
    /// 调用方用它确认本轮确实推进，并在已知总大小尚未写满时继续发出下一个有界 Range。
    resumed_range_start: Option<u64>,
    /// 整个文件由一个响应从 byte 0 给出时，它的来源；跳转链未知、带凭据或只是一段时为 `None`。
    pub(super) origin: Option<SingleOrigin>,
}

pub(super) struct SingleOrigin {
    pub(super) etag: String,
    pub(super) last_modified: String,
    pub(super) route: Vec<OriginHop>,
}

impl SingleOrigin {
    fn of(resp: &reqwest::Response, hops: Vec<RequestHop>) -> Option<Self> {
        let header = |name| {
            let value = resp
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok());
            value.unwrap_or_default().to_owned()
        };
        let route = hops.into_iter().map(|(url, address)| OriginHop {
            url: url.into(),
            address: address.map(|address| address.ip()),
        });
        (route.len() > 0).then(|| Self {
            etag: header(reqwest::header::ETAG),
            last_modified: header(reqwest::header::LAST_MODIFIED),
            route: route.collect(),
        })
    }
}

pub(super) fn single_runtime(
    task_id: &str,
    downloaded: i64,
    total: i64,
    active: bool,
) -> TaskRuntime {
    TaskRuntime {
        task_id: task_id.to_owned(),
        sampled_at_ms: chrono::Utc::now().timestamp_millis(),
        sample_sequence: crate::transfer_activity::next_sample_sequence(),
        active_transfers: Some(u32::from(active)),
        connected_peers: None,
        parallelism_limit: Some(1),
        total_bytes: total,
        segments: if total > 0 {
            vec![TaskSegment {
                index: 0,
                start_byte: 0,
                end_byte: total - 1,
                downloaded_bytes: downloaded,
                active: Some(active),
            }]
        } else {
            Vec::new()
        },
        source_bytes: None,
        recording: None,
        hls_fragments: None,
        ..Default::default()
    }
}

pub(super) fn single_segment_progress(
    downloaded: i64,
    total: i64,
    active: bool,
) -> Option<Vec<SegmentProgressInfo>> {
    (total > 0).then(|| {
        vec![SegmentProgressInfo {
            index: 0,
            start_byte: 0,
            end_byte: total - 1,
            downloaded_bytes: downloaded,
            active: Some(active),
        }]
    })
}

/// 单流每次 Range 请求的跨度：默认沿用 [`MAX_SINGLE_RESUME_RANGE_BYTES`]，插件声明
/// `maxRangeBytes` 时取二者较小值。
pub(super) fn single_range_window(spec: &DownloadSpec) -> i64 {
    spec.current()
        .range_window_cap()
        .map_or(MAX_SINGLE_RESUME_RANGE_BYTES, |cap| {
            cap.min(MAX_SINGLE_RESUME_RANGE_BYTES)
        })
}

/// 单流是否必须全程使用有界 Range（插件 `maxRangeBytes`）：需要服务器支持 Range 且总大小
/// 已知才能分窗；否则只能沿用既有的无 Range / 开放式 Range 行为。
pub(super) fn single_stream_capped(
    spec: &DownloadSpec,
    total_bytes: i64,
    supports_range: bool,
) -> bool {
    supports_range && total_bytes > 0 && spec.current().range_window_cap().is_some()
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn download_single(
    task_id: &str,
    url: &str,
    dest: &Path,
    total_bytes: i64,
    supports_range: bool,
    client: &Client,
    db: &Db,
    sink: &dyn EventSink,
    progress_tx: &ProgressSender,
    cancel_token: &CancellationToken,
    speed_limiter: &SpeedLimiter,
    spec: &DownloadSpec,
    expected_etag: &str,
    expected_last_modified: &str,
    is_resume: bool,
) -> Result<SingleDownloadResult, DownloadError> {
    crate::path_guard::ensure_parent(dest).await?;
    let _temp_file_guard = TempFileGuard::acquire(dest, task_id).await?;
    let mut clean_boundary = false;
    let mut rounds: u64 = 0;
    let window = single_range_window(spec);
    let capped = single_stream_capped(spec, total_bytes, supports_range);
    // 有界窗口各轮之间的版本基线：某一轮从 0 重新服务（首轮或文件被替换后重下）时，
    // 以该响应落库的 validator 为准；不再沿用 probe 的旧基线，否则替换后的文件会在
    // 每一轮续传里反复判为「版本变化」。无 `maxRangeBytes` 时永不进入这条路径。
    let mut etag_baseline = expected_etag.to_string();
    let mut last_modified_baseline = expected_last_modified.to_string();
    // 最近一次从 0 服务的响应所锁存的 Last-Modified，随最终结果带回调用方。
    let mut latched_last_modified: Option<String> = None;
    loop {
        let mut result = download_single_once(
            task_id,
            url,
            dest,
            total_bytes,
            supports_range,
            client,
            db,
            progress_tx,
            cancel_token,
            speed_limiter,
            spec,
            &etag_baseline,
            &last_modified_baseline,
            is_resume,
            clean_boundary,
            true,
        )
        .await?;
        if result.latched_last_modified.is_some() {
            latched_last_modified = result.latched_last_modified.take();
            if capped {
                (etag_baseline, last_modified_baseline) = db.get_task_validator(task_id).await?;
            }
        }

        let Some(range_start) = result.resumed_range_start else {
            result.latched_last_modified = latched_last_modified;
            return Ok(result);
        };
        if total_bytes <= 0 {
            result.latched_last_modified = latched_last_modified;
            return Ok(result);
        }

        let current_len = tokio::fs::metadata(dest).await?.len();
        let expected_len = u64::try_from(total_bytes).map_err(|_| {
            DownloadError::Other(format!("invalid negative total size: {total_bytes}"))
        })?;
        if current_len >= expected_len {
            result.latched_last_modified = latched_last_modified;
            return Ok(result);
        }
        // 无进展或轮数异常：交给外层带退避的重试，而不是无退避地空转请求。
        rounds += 1;
        let max_rounds = expected_len.div_ceil(window as u64) + 256;
        if current_len <= range_start || rounds > max_rounds {
            return Err(DownloadError::Other(format!(
                "download stalled: resumed Range made no progress before expected total: \
                 {current_len}/{expected_len}"
            )));
        }
        // 正常衔接（窗口恰好写满）不是重试，不写活动记录；只有服务器提前结束
        // 窗口才值得用户看到。
        let window_end = range_start.saturating_add(window as u64).min(expected_len);
        if current_len < window_end
            && let Err(e) = crate::task_activity::record(
                db,
                sink,
                task_id,
                "retry",
                format!(
                    "HTTP 单流续传短响应：{current_len}/{expected_len}，从偏移 {current_len} 继续"
                ),
                Some(1),
            )
            .await
        {
            tracing::error!(task_id, error = %e, "failed to persist HTTP single-stream retry");
        }
        // 本轮干净 EOF，下一轮从实际末尾衔接，不再向下对齐到 1 MiB 检查点。
        clean_boundary = true;
    }
}

/// 单流响应在已知声明长度下未兑现时的停滞错误。只陈述观察到的事实（已收 / 声明 /
/// 差额），不推断服务端为何少发；文案保留 `download stalled: no data received for Ns`
/// 前缀，`net_failure` 的停滞判定与自动重试白名单照旧命中。
///
/// `declared_end` 是响应自身声明的终点（文件偏移，续传时含已有部分）；压缩响应
/// 与无 Content-Length 的响应为 `None`。
pub(super) fn single_stall_error(
    stall_secs: u64,
    body_start: i64,
    downloaded: i64,
    declared_end: Option<i64>,
) -> DownloadError {
    let received = downloaded.saturating_sub(body_start);
    let message = match declared_end {
        Some(end) if downloaded < end => format!(
            "download stalled: no data received for {stall_secs}s with the response incomplete: \
             {downloaded} of {end} bytes declared by the response received \
             ({} bytes short)",
            end - downloaded
        ),
        _ if received == 0 => format!(
            "download stalled: no data received for {stall_secs}s after the response headers \
             (no body bytes yet)"
        ),
        _ => format!(
            "download stalled: no data received for {stall_secs}s after {received} body bytes"
        ),
    };
    DownloadError::Other(message)
}

/// 单流响应体读取失败（连接提前结束 / 被重置）。已知声明长度且尚未收齐时，
/// 在原错误前明确标出「响应不完整」及已收 / 声明字节数；`incomplete download`
/// 同时是自动重试白名单词。保留原 `ErrorKind`，其余情况原样透传。
pub(super) fn single_body_error(
    e: std::io::Error,
    downloaded: i64,
    declared_end: Option<i64>,
) -> DownloadError {
    match declared_end {
        Some(end) if downloaded < end => DownloadError::Io(std::io::Error::new(
            e.kind(),
            format!(
                "incomplete download: response body ended after {downloaded} of {end} bytes \
                 declared by the response ({} bytes short): {e}{}",
                end - downloaded,
                // 新 io::Error 的 payload 是 String、没有 source；根因链在这里就拼进文案，
                // 外层 `format_error_chain(src.source())` 不会重复打印。
                format_error_chain(StdError::source(&e))
            ),
        )),
        _ => DownloadError::Io(e),
    }
}

pub(super) async fn persist_single_progress(
    file: Option<&mut tokio::io::BufWriter<File>>,
    checkpoint: Option<&Db>,
    task_id: &str,
    downloaded: i64,
    can_checkpoint: bool,
) -> Result<(), DownloadError> {
    let Some(file) = file else { return Ok(()) };
    file.flush().await?;
    crate::output::flush_data(file.get_ref()).await?;
    if let Some(db) = checkpoint {
        if can_checkpoint {
            db.commit_http_single_progress(task_id, downloaded).await?;
        } else {
            db.update_task_progress(task_id, downloaded).await?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn download_single_once(
    task_id: &str,
    url: &str,
    dest: &Path,
    total_bytes: i64,
    supports_range: bool,
    client: &Client,
    db: &Db,
    progress_tx: &ProgressSender,
    cancel_token: &CancellationToken,
    speed_limiter: &SpeedLimiter,
    spec: &DownloadSpec,
    // 续传一致性校验：probe 阶段看到的文件版本标识。Range 206 返回后与响应
    // validator 做后验比对，避免发送可能作废一次性签名 URL 的 If-Range。
    expected_etag: &str,
    expected_last_modified: &str,
    // 任务是否为续传（决定「临时文件已满」可否跳过下载）。
    is_resume: bool,
    // 上一轮有界窗口干净 EOF 后的衔接请求：起点取实际文件末尾，不向下对齐。
    clean_boundary: bool,
    // A staged full GET must not alter the validator or progress of the original file.
    persist_checkpoint: bool,
) -> Result<SingleDownloadResult, DownloadError> {
    let checkpoint = persist_checkpoint.then_some(db);
    let metadata = if spec.verifies_replacement() {
        tokio::fs::symlink_metadata(dest).await
    } else {
        tokio::fs::metadata(dest).await
    };
    let existing_size = match metadata {
        Ok(metadata) if spec.verifies_replacement() && !metadata.is_file() => {
            return Err(DownloadError::UnverifiedSource);
        }
        Ok(metadata) => Some(i64::try_from(metadata.len()).map_err(|_| {
            DownloadError::Other(format!(
                "partial file is too large to resume: {} bytes",
                metadata.len()
            ))
        })?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let physical_existing_len = existing_size.unwrap_or(0);

    let synced_len = if persist_checkpoint && physical_existing_len > 0 {
        db.http_single_resume_bytes(task_id).await?
    } else {
        0
    };
    if spec.verifies_replacement()
        && (synced_len <= 0
            || synced_len > physical_existing_len
            || physical_existing_len > total_bytes)
    {
        return Err(DownloadError::UnverifiedSource);
    }
    let resumable_len = match synced_len {
        0 => physical_existing_len, // Legacy same-URL resumes do not establish a new proof.
        n if n <= physical_existing_len => n,
        _ => 0, // The proven prefix itself was lost; no tail can be safely appended.
    };
    if !spec.html_only
        && is_resume
        && !clean_boundary
        && total_bytes > 0
        && physical_existing_len == total_bytes
        && resumable_len == total_bytes
    {
        if spec.verifies_replacement() {
            spec.verify_completed_checkpoint(client, db, task_id, url, total_bytes, cancel_token)
                .await?;
        }
        log_info!(
            "[download-single] task {} temp file already holds all {} bytes; skipping download",
            task_id,
            total_bytes
        );
        // Preserve the existing same-URL retry for full-length legacy files,
        // but don't promote their length to a replacement checkpoint.
        if synced_len != total_bytes {
            let file = OpenOptions::new().write(true).open(dest).await?;
            crate::output::flush_data(&file).await?;
        }
        db.update_task_progress(task_id, total_bytes).await?;
        return Ok(SingleDownloadResult {
            response_content_length: total_bytes,
            decompressed: false,
            latched_last_modified: None,
            resumed_range_start: None,
            origin: None,
        });
    }

    // Resume only when the original method is GET-like. POST + Range is not a
    // portable contract and most servers ignore it, which would corrupt an append.
    // 单请求探测保留了首响应：直接从 0 消费该响应，不发 Range（一次性 URL / 表单只提交一次）。
    // 保留响应只出现在 fresh 运行（GET 类）或非 GET 请求上；后者从不按 Range 续传，即使
    // 任务以续传身份进入也必须消费它，否则同一表单会被再提交一次。
    let use_held = spec.has_held_response();
    let want_resume = !spec.html_only
        && spec.current().is_get_like()
        && supports_range
        && !use_held
        && resumable_len > 0
        && (total_bytes == 0 || resumable_len < total_bytes);
    // 紧接着上一个有界窗口干净 EOF 的续传点无需回退到检查点：数据已完整落盘。
    // 只有连接中断留下的不确定尾部才向下对齐。
    let existing_len = if want_resume && synced_len == 0 && !clean_boundary {
        resumable_len - resumable_len.rem_euclid(SINGLE_RESUME_ALIGNMENT_BYTES)
    } else {
        resumable_len
    };
    if want_resume && existing_len != physical_existing_len {
        log_info!(
            "[download-single] task {} resume checkpoint aligned: {} -> {}",
            task_id,
            physical_existing_len,
            existing_len
        );
    }

    // 插件 `maxRangeBytes`：每个请求（含首个、含重下）都必须是 ≤ cap 的有界 Range。
    // 全新下载也发 Range 窗口（起点 0），窗口之间由 `download_single` 的外层循环衔接。
    let capped = single_stream_capped(spec, total_bytes, supports_range);
    let window = single_range_window(spec);
    let ranged = want_resume || capped;
    let request_start = if want_resume { existing_len } else { 0 };
    let request_end = request_start
        .saturating_add(window - 1)
        .min(total_bytes - 1);
    let range = if ranged && total_bytes > 0 {
        format!("bytes={request_start}-{request_end}")
    } else {
        format!("bytes={existing_len}-")
    };
    let build = identity_request(|target: &str, used: &RequestSpec| {
        let req = build_request(client, target, used.method.clone(), used);
        if ranged {
            // 与 aria2 一致，续传首枪只发送 Range。部分一次性签名端点会把
            // If-Range 视为签名外请求头并立即作废 URL；收到 403 后再降级已经太晚。
            // 版本安全由下方对 206 响应的 ETag/Last-Modified 后验校验保证。
            req.header("Range", &range)
        } else {
            req
        }
    });
    // 放弃续传偏移后的重发：默认不带 Range 取完整文件；声明了 `maxRangeBytes` 时改为
    // 从 0 起的首个有界窗口（无 Range 的请求会被这类端点拒绝）。
    let full_range = format!("bytes=0-{}", (window - 1).min(total_bytes.max(1) - 1));
    let build_full = identity_request(|target: &str, used: &RequestSpec| {
        let req = build_request(client, target, used.method.clone(), used);
        if capped {
            req.header("Range", &full_range)
        } else {
            req
        }
    });
    let mut refetched_full = false;
    let held = use_held.then(|| spec.take_held_response()).flatten();
    let (mut resp, mut used, mut hops) =
        send_single_request(spec, url, held, &build, db, task_id, cancel_token).await?;
    spec.confirm_replacement_range(
        &resp,
        ranged.then_some((request_start, request_end)),
        total_bytes,
    )?;
    // BUG-HTTP-416-RETRY-EXHAUST：续传 Range 偏移越界时服务器回 416（临时文件
    // 被外部截断、或服务器文件在两次探测间缩小）。error_for_status() 会把它
    // 变成不可恢复的错误直接终止任务；416 语义明确——重试同一 Range 必然拿到
    // 同样的响应，唯一出路是放弃续传偏移，不带 Range 重新请求从头下载整个
    // 文件（与下方"Range-on-206 压缩"回退同一手法：丢弃当前响应重新发送）。
    if want_resume && resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        log_info!(
            "[download-single] task {} 续传 Range 请求收到 416 Range Not Satisfiable，\
             放弃续传偏移 {} 重新从头请求完整文件",
            task_id,
            existing_len
        );
        drop(resp);
        (resp, used, hops) =
            send_single_request(spec, url, None, &build_full, db, task_id, cancel_token).await?;
        refetched_full = true;
    }
    let mut resp = resp.error_for_status()?;
    if !persist_checkpoint
        && (resp.status() != reqwest::StatusCode::OK
            || resp.headers().contains_key(reqwest::header::CONTENT_RANGE))
    {
        return Err(DownloadError::Other(format!(
            "full GET after ignored Range returned an unexpected response ({}); partial download kept",
            resp.status()
        )));
    }

    // Replacement proof has already checked the resource and exact range against
    // the durable checkpoint. Only same-source resumes can restart on this baseline.
    if !spec.verifies_replacement()
        && want_resume
        && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
    {
        let resp_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let resp_lm = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let etag_mismatch =
            !expected_etag.is_empty() && !resp_etag.is_empty() && resp_etag != expected_etag;
        let last_modified_mismatch = !expected_last_modified.is_empty()
            && !resp_lm.is_empty()
            && resp_lm != expected_last_modified;
        if etag_mismatch || last_modified_mismatch {
            let content_range_total = parse_content_range_total(resp.headers());
            if validator_mismatch_is_fatal(
                etag_mismatch,
                last_modified_mismatch,
                content_range_total,
                total_bytes,
                None,
                None,
            ) {
                // 文件在暂停期间被替换：本地前缀是旧版本，不可拼接，也不能当作终态
                // 错误退出——DB 里的旧 validator 会让之后每次续传都撞同一错误，任务
                // 永远卡死。与 416 / 不可信 206 同一出路：丢弃续传偏移，不带 Range
                // 重新请求完整文件；下方 `!actual_resume` 分支会截断旧前缀并把新响应
                // 的 validator 回写 DB。
                log_info!(
                    "[download-single] task {} 续传响应 validator 与已存基线不符\
                     （etag 基线=\"{}\" 本次=\"{}\"；Last-Modified 基线=\"{}\" 本次=\"{}\"），\
                     文件已在服务器上变更；丢弃旧前缀（existing_len={}），从头重下新版本",
                    task_id,
                    expected_etag,
                    resp_etag,
                    expected_last_modified,
                    resp_lm,
                    existing_len
                );
                drop(resp);
                (resp, used, hops) =
                    send_single_request(spec, url, None, &build_full, db, task_id, cancel_token)
                        .await?;
                resp = resp.error_for_status()?;
                refetched_full = true;
            } else {
                log_warn!(
                    "[download-single] task {} 续传响应 Last-Modified 不同（probe=\"{}\" 本次=\"{}\"）\
                     但 Content-Range 总大小（{:?}）与已知总大小（{}）一致，判定为跨 CDN edge 的\
                     时钟/格式差异，继续续传",
                    task_id,
                    expected_last_modified,
                    resp_lm,
                    content_range_total,
                    total_bytes
                );
            }
        }
    }

    // 声明了 `maxRangeBytes` 时不能退回无 Range 全量重发（端点会拒绝）。窗口响应必须
    // 是未压缩、带 Content-Range 且起点与请求一致、总大小与已知一致的 206（缺
    // Content-Range 无法区分「只给窗口」与「从 0 全量流」，写下去会静默截断），否则
    // 直接报错，由用户 / 任务级重试决定。
    if capped && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
        let encoded = detect_content_encoding(resp.headers()).is_some();
        let cr_start = parse_content_range_start(resp.headers());
        let cr_total = parse_content_range_total(resp.headers());
        let expected_start = if want_resume && !refetched_full {
            existing_len
        } else {
            0
        };
        if encoded || cr_start != Some(expected_start) || cr_total.is_some_and(|t| t != total_bytes)
        {
            return Err(DownloadError::Other(format!(
                "server returned an unusable 206 for a windowed Range request \
                 (compressed={encoded}, range start={cr_start:?}, total={cr_total:?}); \
                 expected start {expected_start}, total {total_bytes}; \
                 refusing to write misaligned data under maxRangeBytes"
            )));
        }
    }
    // 206 响应不可信时丢弃，不带 Range 重新请求完整文件：
    //   • F019：带 Content-Encoding 的 206 是压缩流任意中间字节起的一段，无法从
    //     existing_len（解压后偏移）续传，也无法当全量解压；
    //   • 缺 Content-Range：无法判断响应体的起点。按 Range 返回尾段的服务器和
    //     「发从 0 全量流」的服务器（123 盘类）在外观上无法区分，当全量流写会
    //     产出缺头文件；
    //   • Content-Range 分母与已知总大小不一致：文件已变（可能变大被截断，也可能
    //     变小导致反复拿到不足 1 MiB 的尾巴），零容差，重下后由大小漂移规则校准。
    if !capped
        && want_resume
        && !refetched_full
        && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
    {
        let encoded = detect_content_encoding(resp.headers()).is_some();
        let missing_range_start = parse_content_range_start(resp.headers()).is_none();
        let size_changed = total_bytes > 0
            && parse_content_range_total(resp.headers()).is_some_and(|t| t != total_bytes);
        if encoded || missing_range_start || size_changed {
            log_info!(
                "[download-single] task {} untrustworthy 206 (encoded={}, missing_content_range={}, \
                 size_changed={}); re-requesting full file without Range (existing_len={} discarded)",
                task_id,
                encoded,
                missing_range_start,
                size_changed,
                existing_len
            );
            drop(resp);
            (resp, used, hops) =
                send_single_request(spec, url, None, &build_full, db, task_id, cancel_token)
                    .await?;
            resp = resp.error_for_status()?;
            refetched_full = true;
        }
    }

    spec.check_html_response(&resp, &spec.request_for(url).0, &used.method)?;

    // 第一道闸：拒绝任何【无法完整还原】的响应压缩——必须在 detect_content_encoding
    // 解压分支之前判定。原因（BUG-HTTP-LAYERED-ENCODING-UNREACHABLE）：
    // maybe_decompress_stream 只反转【单层】，而 detect_content_encoding 命中首个
    // 受支持 token 即返回 Some。若把 unsupported 检查放在 `else if`，则 `gzip, gzip`
    // / `gzip, compress`（首 token 受支持）会走解压分支只解一层、内层压缩字节原样
    // 落盘，且 decompressed=true 会跳过完整性检查 → 静默损坏。故提前为独立闸。
    //
    // 措辞刻意【不含】子串 "content-encoding"：这是服务器配置导致的永久性条件，
    // 重试只会再次命中同样编码、同样失败；is_retriable_error 用 contains("content-encoding")
    // 把"Range-on-206 压缩"判为可重试，若本错误含该子串会被卷入无限重试。
    if let Some(unsupported) = unsupported_content_encoding(resp.headers()) {
        return Err(DownloadError::Other(format!(
            "server applied an unsupported or multi-layered response compression scheme \
             '{unsupported}'; cannot decode the body — refusing to write raw bytes to disk"
        )));
    }

    // Detect compressed responses — we now decompress on-the-fly instead of
    // rejecting.  When decompression is active, total_bytes from the probe is
    // the *compressed* size, not the decompressed size, so we must treat it
    // as unknown for progress reporting and skip the final size integrity check.
    // 至此只可能是【单层】受支持编码（多层/未知已被上方闸拦下）。
    let encoding = detect_content_encoding(resp.headers());
    if !persist_checkpoint && encoding.is_some() {
        return Err(DownloadError::Other(
            "full GET returned a compressed response despite requesting identity encoding".into(),
        ));
    }
    if encoding.is_some() {
        log_info!(
            "[download-single] task {} server returned Content-Encoding: {:?} — \
             decompressing on-the-fly",
            task_id,
            encoding
        );
    }

    // 服务器忽略 Range 回 200 时，响应体要么是整个文件，要么是错误/替换内容。
    // 总大小已知且 Content-Length 对不上时，下面的 File::create 会先截断数 GB
    // 的旧数据，随后大小漂移规则又会把任何带长度的响应体判为完成——必须在截断
    // 前拒绝并保留旧数据。重发的无 Range 全量请求（416 / 压缩 / 大小变化）与带
    // 编码的 200 不适用：前者本就是为「文件已变」设计的恢复路径，后者的长度是
    // 压缩后大小。
    if want_resume
        && !refetched_full
        && total_bytes > 0
        && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT
        && encoding.is_none()
        && let Some(cl) = resp.content_length()
        && i64::try_from(cl).is_ok_and(|cl| cl != total_bytes)
    {
        return Err(DownloadError::Other(format!(
            "resume request was answered with a full body of {cl} bytes instead of the expected \
             {total_bytes}; keeping the partial file. The link may have expired or the file \
             changed on the server"
        )));
    }

    // Verify the server actually honoured the Range request.
    // Some servers (or CDN edge nodes) silently ignore Range and return 200 OK
    // with the full file.  If we appended to the partial file in that case we
    // would produce a corrupt result.  Detect this and fall back to a clean
    // full download.
    //
    // HTTP 206 Partial Content  → server honoured Range → safe to append
    // HTTP 200 OK               → server ignored Range  → must restart from 0
    // Any other 2xx             → treat as non-resumable for safety
    //
    // `encoding.is_none()` 与 Content-Range 起点必须 == existing_len 是续传安全
    // 的必要条件：压缩 206 已在上方重发处理，这里兜底；BUG-CDN-206-BYTE0-FULLSTREAM
    // 场景（劣质 CDN 对 `bytes=N-` 回 206 却发从 0 的全量流，Content-Range 起点
    // 为 0）可截断并从 0 写入。其它非对齐的 206 不能作为新的前缀写入。
    let get_like = used.is_get_like();
    let partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    let range_start = partial
        .then(|| parse_content_range_start(resp.headers()))
        .flatten();
    let actual_resume = want_resume
        && !refetched_full
        && get_like
        && partial
        && encoding.is_none()
        && range_start == Some(existing_len);
    if spec.verifies_replacement() && !actual_resume {
        return Err(DownloadError::UnverifiedSource);
    }
    if partial && !actual_resume && range_start != Some(0) {
        return Err(DownloadError::RangeMisaligned(format!(
            "expected byte 0 for a fresh write, response starts at {range_start:?}"
        )));
    }
    // A synced legacy append still cannot establish proof for its old prefix.
    // Encoded bodies also can't supply offsets in the wire representation.
    let keeps_prefix = actual_resume && existing_len > 0;
    let whole = get_like && !partial && encoding.is_none() && !used.carries_credentials();
    let origin = whole.then(|| SingleOrigin::of(&resp, hops)).flatten();
    let can_checkpoint =
        get_like && encoding.is_none() && (!keeps_prefix || synced_len >= existing_len);
    // 有界窗口模式下，从 0 起的 206 窗口（全新下载首窗，或文件被替换 / 416 后重下的首窗）
    // 同样要让外层循环接着发下一个窗口。上方 capped 校验已保证此类 206 带 Content-Range
    // 且起点为 0、未压缩。
    let window_from_zero = capped
        && !actual_resume
        && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
        && encoding.is_none();
    if want_resume && !actual_resume {
        log_info!(
            "[download-single] task {} server returned {} (encoding={:?}) instead of a plain \
             206; falling back to full download (existing_len={} discarded)",
            task_id,
            resp.status(),
            encoding,
            existing_len
        );
    }
    // 从 0 服务的全量体：锁存实际响应的 Last-Modified（见字段 doc），并把响应
    // 自带的 validator 回写 DB。磁盘内容已是这个响应的版本，DB 里旧的 ETag/LM
    // 描述的是被替换前的文件，留着会让下次续传永远 VersionChanged；响应没有
    // validator 时写空串把旧值清掉。
    let latched_last_modified = (!keeps_prefix).then(|| {
        resp.headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    });
    // 实际 GET 响应的命名证据（hint 模式唯一能看到 Content-Disposition 的地方）；
    // 先写者胜，续传轮次重复调用无害。
    if persist_checkpoint {
        record_response_naming(db, task_id, &resp).await;
    }

    // Capture the response's own Content-Length before consuming the body.
    // For resumed downloads (206), this is the *remaining* length, not total.
    // For full downloads (200), this is the complete file size.
    let response_content_length: i64 = if spec.verifies_replacement() {
        request_end + 1
    } else if actual_resume {
        // For 206 responses, the full size is existing_len + Content-Length.
        resp.content_length()
            .map(|cl| existing_len + cl as i64)
            .unwrap_or(-1)
    } else {
        // reqwest 的 size_hint 只算尚未读取的部分，回放的文件头也属于完整响应。
        let prefix = resp
            .extensions()
            .get::<InspectedPrefix>()
            .map_or(0, |p| p.0.len());
        resp.content_length()
            .and_then(|n| n.checked_add(u64::try_from(prefix).ok()?))
            .and_then(|n| i64::try_from(n).ok())
            .unwrap_or(-1)
    };

    let open_from_zero = async || -> Result<_, DownloadError> {
        let name = crate::path_guard::file_name(dest)?;
        // Claim an existing partial before truncating it. A fresh task may only
        // create a new path, even if another file appears while awaiting data.
        let raw = OpenOptions::new()
            .write(true)
            .create_new(existing_size.is_none())
            .open(dest)
            .await?;
        if let Some(db) = checkpoint
            && let Err(error) = db.record_http_partial(task_id, name).await
        {
            if existing_size.is_none() {
                drop(raw);
                if let Err(cleanup) = tokio::fs::remove_file(dest).await {
                    crate::logger::report_warning(
                        "http-download",
                        "remove unclaimed partial",
                        &cleanup,
                    );
                }
            }
            return Err(error.into());
        }
        if existing_size.is_some() {
            raw.set_len(0).await?;
        }
        Ok(tokio::io::BufWriter::with_capacity(
            BUF_WRITER_CAPACITY,
            raw,
        ))
    };
    let mut downloaded = if actual_resume { existing_len } else { 0 };
    let mut file = if keeps_prefix {
        let mut raw_file = OpenOptions::new().write(true).open(dest).await?;
        let resume_offset = u64::try_from(existing_len).map_err(|_| {
            DownloadError::Other(format!("invalid negative resume offset: {existing_len}"))
        })?;
        raw_file.set_len(resume_offset).await?;
        raw_file.seek(std::io::SeekFrom::End(0)).await?;
        Some(tokio::io::BufWriter::with_capacity(
            BUF_WRITER_CAPACITY,
            raw_file,
        ))
    } else if existing_size.is_some() {
        Some(open_from_zero().await?)
    } else {
        None
    };
    // 旧前缀作废之后才能换校验值：否则作废失败时，旧字节会被当成新版本的断点续传。
    if persist_checkpoint && let Some(lm) = &latched_last_modified {
        let etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if let Err(e) = db.set_task_validator(task_id, etag, lm).await {
            log_warn!(
                "[download-single] task {} failed to refresh stored validator: {}",
                task_id,
                e
            );
        }
    }

    // 注：旧版本会从实际下载响应的 Content-Disposition 中提取"更好的文件名"，
    // 写入 DB 并通知宿主 UI。该机制已移除——新架构下文件名由 DownloadManager
    // 在 do_start_task 同步段统一决策（probe 阶段已读取 Content-Disposition），
    // downloader 内部不再变更文件名，避免与 manager 的 reserved_temp_paths
    // 协调断裂导致并发下载冲突（参见 PR #296 自我冲突回归 bug）。

    if persist_checkpoint {
        spec.record_data_response(db, task_id, &resp, get_like, !keeps_prefix)
            .await?;
    }
    // A filename can trigger the safety net, but cannot establish the replay's format.
    let mut html_prefix = if spec.html_only && html_mime(response_content_type(&resp)).is_none() {
        Some(([0u8; 512], 0usize))
    } else {
        None
    };
    // The stream yields Result<Bytes, io::Error> with or without decompression.
    let raw_stream = response_stream(resp);
    let received = AtomicI64::new(0);
    let staged = !persist_checkpoint;
    // A replacement range is also provisional until its exact body and EOF
    // are verified. Keep transferred bytes separate from retained progress.
    let provisional_range = spec.verifies_replacement();
    let staged_progress = staged || provisional_range;
    let mut stream = if staged_progress {
        // Measure response bytes before decoding so discarded bytes still count.
        maybe_decompress_stream(
            raw_stream.inspect(|chunk| {
                if let Ok(bytes) = chunk {
                    received.fetch_add(bytes.len() as i64, Ordering::Relaxed);
                }
            }),
            encoding,
        )
    } else {
        maybe_decompress_stream(raw_stream, encoding)
    };
    let staged_bytes = || staged_progress.then(|| received.load(Ordering::Relaxed));

    // When decompression is active, the probe's total_bytes is the *compressed*
    // size — the actual decompressed bytes written to disk will differ.
    // Treat size as unknown so progress reports don't show wrong percentages
    // and the final integrity check is skipped.
    let total_bytes = if encoding.is_some() { 0 } else { total_bytes };
    // 响应自身声明的终点：压缩响应的长度是压缩后大小，与落盘字节无可比性。
    let body_start = downloaded;
    let declared_end =
        (encoding.is_none() && response_content_length >= 0).then_some(response_content_length);
    // Neither writer nor reporter may persist an unverified range.
    let persist_partial_progress = persist_checkpoint && !provisional_range;
    let mut verified_remaining = provisional_range.then(|| request_end - request_start + 1);
    let reading = TransferTracker::new().start(0);
    // This is an authoritative baseline, not a lossy UI sample: the actual
    // response may have rejected Range and truncated the old partial file.
    // Queue it before reading the body so stale queued progress cannot follow
    // the reset, and the reporter cannot mistake restored bytes for traffic.
    if progress_tx
        .send(ProgressUpdate {
            task_id: task_id.to_owned(),
            downloaded_bytes: downloaded,
            download_baseline: Some(downloaded),
            transfer_bytes: staged_bytes(),
            staged_download: staged_progress,
            total_bytes,
            status: 1,
            segment_details: single_segment_progress(downloaded, total_bytes, true),
            runtime: Some(single_runtime(task_id, downloaded, total_bytes, true)),
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("HTTP progress receiver closed");
        return Err(DownloadError::Cancelled);
    }

    let mut last_report = std::time::Instant::now();
    let mut last_db_save = std::time::Instant::now();

    let body_result = 'body: loop {
        tokio::select! {
            _ = cancel_token.cancelled() => {
                if persist_partial_progress {
                    persist_single_progress(file.as_mut(), checkpoint, task_id, downloaded, can_checkpoint).await?;
                }
                break 'body Err(DownloadError::Cancelled);
            }
            result = tokio::time::timeout(CHUNK_STALL_TIMEOUT, stream.next()) => {
                // Unwrap the timeout layer first.  If no chunk arrived within
                // CHUNK_STALL_TIMEOUT the TCP connection is likely dead — flush
                // partial progress and bubble up an error.  For single-thread
                // downloads the task will enter error state; the user can resume
                // and a fresh Range request will pick up from saved progress.
                let chunk = match result {
                    Ok(c) => c,
                    Err(_) => {
                        if persist_partial_progress
                            && let Err(cleanup_error) = persist_single_progress(file.as_mut(), checkpoint, task_id, downloaded, can_checkpoint).await
                        {
                            crate::logger::report_warning("http-download", "persist progress after stall", &cleanup_error);
                        }
                        break 'body Err(single_stall_error(
                            CHUNK_STALL_TIMEOUT.as_secs(),
                            body_start,
                            downloaded,
                            declared_end,
                        ));
                    }
                };
                match chunk {
                    Some(Ok(bytes)) => {
                        if bytes.is_empty() {
                            continue;
                        }
                        if let Some(remaining) = &mut verified_remaining
                            && let Err(error) = check_verified_range_chunk(
                                remaining, bytes.len(), &mut stream, cancel_token, CHUNK_STALL_TIMEOUT,
                            ).await
                        {
                            break 'body Err(error);
                        }
                        if let Some((prefix, len)) = &mut html_prefix {
                            let count = bytes.len().min(prefix.len() - *len);
                            prefix[*len..*len + count].copy_from_slice(&bytes[..count]);
                            *len += count;
                            if *len == prefix.len() {
                                if !has_html_signature(prefix) {
                                    break 'body Err(DownloadError::Other(HTML_RESPONSE_CHANGED_MESSAGE.into()));
                                }
                                html_prefix = None;
                            }
                        }
                        // --- Speed limiter: write in sub-chunks as tokens allow ---
                        // 令牌等待必须与取消竞速：低限速下一个 chunk 要等数秒，
                        // 期间暂停/删除不能被挡在 select 分支体外。
                        let writer = match &mut file {
                            Some(writer) => writer,
                            None => file.insert(open_from_zero().await?),
                        };
                        let mut offset = 0usize;
                        let chunk_len = bytes.len();
                        while offset < chunk_len {
                            let remaining = (chunk_len - offset) as u64;
                            let allowed = tokio::select! {
                                _ = cancel_token.cancelled() => {
                                    downloaded += offset as i64;
                                    if persist_partial_progress {
                                        persist_single_progress(Some(writer), checkpoint, task_id, downloaded, can_checkpoint).await?;
                                    }
                                    break 'body Err(DownloadError::Cancelled);
                                }
                                allowed = speed_limiter.consume(remaining) => allowed,
                            };
                            let end = offset + allowed as usize;
                            if let Err(error) = writer.write_all(&bytes[offset..end]).await {
                                downloaded += offset as i64;
                                break 'body Err(error.into());
                            }
                            offset = end;
                        }
                        let len = chunk_len as i64;
                        downloaded += len;

                        // Progress report to the host — every 200ms for smooth UI.
                        if last_report.elapsed().as_millis() >= 200 && !progress_tx.is_closed() {
                            if progress_tx
                                .send(ProgressUpdate {
                                    task_id: task_id.to_string(),
                                    downloaded_bytes: downloaded,
                                    transfer_bytes: staged_bytes(),
                                    staged_download: staged_progress,
                                    total_bytes,
                                    status: 1,
                                    error_message: String::new(),
                                    file_name: String::new(),
                                    segment_details: single_segment_progress(downloaded, total_bytes, true),
                                    runtime: Some(single_runtime(task_id, downloaded, total_bytes, true)),
                                    ..Default::default()
                                })
                                .await.is_err() {
                                tracing::debug!("HTTP progress receiver closed");
                            }
                            last_report = std::time::Instant::now();
                        }

                        // DB persistence — periodic save for crash recovery.
                        if persist_partial_progress && last_db_save.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS {
                            persist_single_progress(Some(writer), checkpoint, task_id, downloaded, can_checkpoint).await?;
                            last_db_save = std::time::Instant::now();
                        }
                        if verified_remaining == Some(0) {
                            break 'body Ok(());
                        }
                    }
                    Some(Err(e)) => {
                        if persist_partial_progress
                            && let Err(cleanup_error) = persist_single_progress(file.as_mut(), checkpoint, task_id, downloaded, can_checkpoint).await
                        {
                            crate::logger::report_warning("http-download", "persist progress after read failure", &cleanup_error);
                        }
                        let failure = staged.then(|| crate::net_failure::classify(&e)).flatten();
                        let error = single_body_error(e, downloaded, declared_end);
                        break 'body Err(match failure {
                            Some(failure) => DownloadError::Other(crate::net_failure::append_tag(
                                download_error_chain_text(&error),
                                Some(failure),
                            )),
                            None => error,
                        });
                    }
                    None if verified_remaining.is_some_and(|remaining| remaining > 0) => {
                        break 'body Err(DownloadError::UnverifiedSource);
                    }
                    None => break 'body Ok(()),
                }
            }
        }
    };
    if provisional_range && body_result.is_err() {
        if let Some(file) = file.take() {
            // Drop buffered bytes before truncating any writes already on disk.
            // The unchanged DB checkpoint also protects retries after a crash.
            if let Err(error) = file.into_inner().set_len(body_start as u64).await {
                crate::logger::report_warning("http-download", "discard rejected range", &error);
            }
        }
        // Replace both cached geometries before the terminal frame is sent.
        downloaded = body_start;
        if let Some(db) = checkpoint {
            db.update_task_progress(task_id, body_start).await?;
        }
    }
    let staged_error = match body_result {
        Ok(()) => None,
        Err(error) if staged_progress => Some(error),
        Err(error) => return Err(error),
    };

    if spec.html_only
        && (downloaded == 0
            || html_prefix.is_some_and(|(prefix, len)| !has_html_signature(&prefix[..len])))
    {
        return Err(DownloadError::Other(HTML_RESPONSE_CHANGED_MESSAGE.into()));
    }
    drop(reading);
    // Send the final staged byte count even on failure or cancellation, before
    // the terminal frame restores durable progress and its accounting baseline.
    if progress_tx
        .send(ProgressUpdate {
            task_id: task_id.to_owned(),
            downloaded_bytes: downloaded,
            transfer_bytes: staged_bytes(),
            staged_download: staged_progress,
            total_bytes,
            status: 1,
            runtime: Some(single_runtime(task_id, downloaded, total_bytes, false)),
            segment_details: single_segment_progress(downloaded, total_bytes, false),
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("HTTP progress receiver closed");
    }
    if let Some(error) = staged_error {
        return Err(error);
    }
    if file.is_none() {
        // A clean EOF represents an empty file only if no payload was expected.
        if total_bytes > 0 || declared_end.is_some_and(|end| end > 0) {
            return Err(DownloadError::Other(format!(
                "incomplete download: expected {} bytes, got 0",
                declared_end.unwrap_or(total_bytes).max(total_bytes)
            )));
        }
        file = Some(open_from_zero().await?);
    }
    persist_single_progress(
        file.as_mut(),
        checkpoint,
        task_id,
        downloaded,
        can_checkpoint,
    )
    .await?;
    Ok(SingleDownloadResult {
        response_content_length,
        decompressed: encoding.is_some(),
        latched_last_modified,
        resumed_range_start: if actual_resume {
            Some(u64::try_from(existing_len).map_err(|_| {
                DownloadError::Other(format!("invalid negative resume offset: {existing_len}"))
            })?)
        } else if window_from_zero {
            Some(0)
        } else {
            None
        },
        origin,
    })
}
