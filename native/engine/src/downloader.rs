mod checksum;
mod html;
mod naming;
mod single;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

use checksum::RangeRestart;
pub(crate) use checksum::clean_http_restart_for_task;
use checksum::clean_http_restart_staging;
use checksum::discard_checksum_mismatch;
use checksum::inspect_checksum;
pub use checksum::normalize_checksum_spec;
use checksum::range_restart_failed;
pub(crate) use checksum::recover_http_checksum_discard;
pub(crate) use checksum::verify_checksum;
pub(crate) use checksum::verify_partial;
pub(crate) use html::SNIFF_HEAD_BYTES;
pub(crate) use html::can_save_html_failure;
pub(crate) use html::declares_html;
pub(crate) use html::has_html_signature;
pub(crate) use html::html_evidence;
pub(crate) use html::inspected_file;
pub(crate) use naming::apply_server_mtime;
#[cfg(test)]
pub(crate) use naming::claim_final_name;
pub use naming::dedup_filename;
#[cfg(test)]
pub(crate) use naming::dedup_reference_scan;
pub(crate) use naming::format_http_date;
pub(crate) use naming::name_free_on_disk;
use naming::refine_completed_name;
pub use single::BUF_WRITER_CAPACITY;
pub use single::DB_SAVE_INTERVAL_SECS;
#[cfg(test)]
pub(crate) use single::SINGLE_RESUME_ALIGNMENT_BYTES;
use single::SingleDownloadResult;
use single::download_single;
use single::download_single_once;
use single::record_single_stream_rate;
pub(crate) mod outcome;
pub mod progress;

use crate::category_route::finalize_output;
use crate::error::DownloadError;
use crate::error::format_error_chain;
use crate::http_exchange::ActiveRequestIdentity;
use crate::http_exchange::DownloadSpec;
use crate::http_exchange::InspectedPrefix;
use crate::http_exchange::UNEXPECTED_HTML_PREFIX;
use crate::http_exchange::adapt_probe_request;
use crate::http_exchange::filename_looks_like_html;
use crate::http_exchange::html_response_hint;
use crate::http_exchange::persist_adapted_spec;
use crate::http_exchange::record_naming_evidence;
use crate::http_resume::ContentEncoding;
use crate::http_resume::strip_bytes_unit_prefix;
use crate::job::DownloadParams;
use crate::job::FileInfo;
use crate::job::PreprobedInfo;
use crate::job::ProbeKind;
use crate::job::ProgressUpdate;
use crate::output::claim_rename_checked;
use crate::path_guard::TEMP_EXT;
use crate::peer_source::PeerQuery;
use crate::request_spec::RequestSpec;
use std::error::Error as StdError;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::StreamExt;
use reqwest::Client;
use tokio::fs::OpenOptions;
use tokio_util::sync::CancellationToken;

use self::outcome::WorkerOutcome;
use crate::db::Db;
use crate::events::EventSink;
use crate::job::ProgressSender;
use crate::logger::log_info;
use crate::naming::{name_from_url, sanitize_filename};
use crate::publication::ReusePublication;
use crate::speed_limiter::SpeedLimiter;
use crate::temp_file_guard::TempFileGuard;

// ---------------------------------------------------------------------------
// RequestSpec: 完整 HTTP 请求事务的内部表示
// ---------------------------------------------------------------------------
//
// 设计动机：FluxDown 早期把每个下载视为"URL → 内容"的简化模型，所有
// HTTP 请求都通过 `client.get(url)` 重发。这个假设在以下场景全部失败：
//   - form POST 触发的下载（uupdump.net）：服务器对 GET 返回 HTML 页面
//   - 一次性签名 URL：被 probe 消费后再请求拿到 403/HTML
//   - 内容协商响应：method/headers 不同 → body 不同
//
// 现在统一为「请求事务 = method + url + headers + cookies + body」，由扩展
// 在 `webRequest.onBeforeRequest` 抓取后透传至 Rust，downloader 用 `build_request`
// 一比一重建浏览器看到的请求。

/// 核对 206 响应返回的就是请求的 `length` 字节（自 `offset` 起），返回 body 应有的字节数。
///
/// 起点不符、终点不符都报错：把错位的字节拼进成品不会有任何提示。唯一例外是终点较短且
/// 服务器自报已到资源末尾，此时返回实际长度。`Content-Range` 缺失或不可解析时不拒绝
/// （有站点就是不带），由调用方按返回的请求长度核对写入字节数。
pub(crate) fn checked_range_len(
    headers: &reqwest::header::HeaderMap,
    offset: u64,
    length: u64,
) -> Result<u64, DownloadError> {
    let Some((start, end, total)) = parse_content_range(headers) else {
        return Ok(length);
    };
    let got = end.checked_sub(start).and_then(|n| n.checked_add(1));
    let at_resource_end = total.is_some() && total == end.checked_add(1);
    match got {
        Some(got) if start == offset && (got == length || (got < length && at_resource_end)) => {
            Ok(got)
        }
        _ => Err(DownloadError::Other(format!(
            "server returned the wrong byte range: requested {length} bytes at {offset}, got {start}-{end}"
        ))),
    }
}

/// `Content-Range: bytes <start>-<end>/<total>` 的三个字段；`total` 为 `*` 或缺失时为 `None`。
pub(crate) fn parse_content_range(headers: &reqwest::header::HeaderMap) -> Option<(u64, u64, Option<u64>)> {
    let raw = headers.get("content-range")?.to_str().ok()?;
    let rest = strip_bytes_unit_prefix(raw)?;
    let (range, total) = match rest.split_once('/') {
        Some((range, total)) => (range, total.trim().parse().ok()),
        None => (rest, None),
    };
    let (start, end) = range.split_once('-')?;
    Some((start.trim().parse().ok()?, end.trim().parse().ok()?, total))
}

/// Wrap a response byte stream with transparent decompression if the server
/// returned a compressed `Content-Encoding`.  For `identity` or missing
/// encoding, returns the original stream unchanged.
///
/// This is the core fix for file corruption: instead of writing raw gzip
/// bytes to disk, we decompress on-the-fly and write the original file
/// content.
///
/// The output stream uses `std::io::Error` because `reqwest::Error` is opaque
/// and cannot be constructed from an `io::Error`.  Callers should convert via
/// `DownloadError::Io` when consuming chunks.
pub fn maybe_decompress_stream<'a>(
    stream: impl futures_util::Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Unpin + Send + 'a,
    encoding: Option<ContentEncoding>,
) -> Box<dyn futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>> + Unpin + Send + 'a>
{
    // Map the incoming reqwest::Error stream to io::Error so every branch
    // has a uniform error type.
    let io_stream = stream.map(|result| result.map_err(std::io::Error::other));

    let Some(enc) = encoding else {
        return Box::new(io_stream);
    };

    let reader = tokio_util::io::StreamReader::new(io_stream);

    // Wrap with the appropriate decompressor and convert back to a stream.
    match enc {
        ContentEncoding::Gzip => {
            let decoder = async_compression::tokio::bufread::GzipDecoder::new(reader);
            Box::new(tokio_util::io::ReaderStream::new(decoder))
        }
        ContentEncoding::Brotli => {
            let decoder = async_compression::tokio::bufread::BrotliDecoder::new(reader);
            Box::new(tokio_util::io::ReaderStream::new(decoder))
        }
        ContentEncoding::Deflate => {
            let decoder = async_compression::tokio::bufread::DeflateDecoder::new(reader);
            Box::new(tokio_util::io::ReaderStream::new(decoder))
        }
        ContentEncoding::Zstd => {
            let decoder = async_compression::tokio::bufread::ZstdDecoder::new(reader);
            Box::new(tokio_util::io::ReaderStream::new(decoder))
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP client builder (shared config)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Resolve file info (HEAD probe → GET fallback)
// ---------------------------------------------------------------------------

/// 浏览器代管下载完成、FluxDown 归档搬移前源文件已不在磁盘上时的错误文案。
/// 扩展侧 `browser-handoff.ts` 与四端客户端镜像同一字符串，改动须同步各端。
pub const BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE: &str =
    "The downloaded file was moved or deleted before archiving";

/// Resolve file info with automatic retry on transient failures.
///
/// On Windows, the very first HTTPS request from a new process can fail due to
/// DNS resolver cold-start, rustls TLS session initialisation, or firewall
/// first-connection inspection.  Retrying transparently hides this from users.
pub async fn resolve_file_info(
    client: &Client,
    url: &str,
    spec: &RequestSpec,
) -> Result<FileInfo, DownloadError> {
    resolve_file_info_with_ua_fallback(client, url, spec)
        .await
        .map(|(info, _)| info)
}

/// 同 [`resolve_file_info`]，额外返回探测是否靠请求头自适应（去掉浏览器 UA /
/// 补充浏览器 UA / 补充防盗链 Referer）才成功。成功时返回 `Some(adapted_spec)`。
pub(crate) async fn resolve_file_info_with_ua_fallback(
    client: &Client,
    url: &str,
    spec: &RequestSpec,
) -> Result<(FileInfo, Option<RequestSpec>), DownloadError> {
    let (info, adapted, _) =
        adapt_probe_request(client, url, spec, ProbeKind::HeadAndRange, None).await?;
    Ok((info, adapted))
}

/// 一次性 URL / 表单端点友好的探测：只发【一个】与数据下载同规格的请求（GET 类为无 Range
/// 的 plain GET，非 GET 为原 method + body），响应头即文件元数据，响应本身原样保留作第一条
/// 数据连接——表单 POST 只向服务端提交一次。请求头自适应阶梯（UA / Referer / 质询）与
/// [`resolve_file_info_with_ua_fallback`] 相同——只有上一次被拒绝后才会重发，被拒的请求
/// 本就没消耗下载令牌。
pub(crate) async fn resolve_file_info_held(
    client: &Client,
    url: &str,
    spec: &RequestSpec,
) -> Result<(FileInfo, Option<RequestSpec>, reqwest::Response), DownloadError> {
    match adapt_probe_request(client, url, spec, ProbeKind::Held, None).await? {
        (info, adapted, Some(resp)) => Ok((info, adapted, resp)),
        (_, _, None) => Err(DownloadError::Other(
            "single probe request returned no response".to_string(),
        )),
    }
}

pub(crate) fn download_terminal_error_message(error: &DownloadError) -> String {
    // Display already includes the wrapped download error and its immediate
    // source (e.g. reqwest's message). Append only the underlying causes.
    let displayed_error = match error {
        DownloadError::RangeRestartFailed(inner) => inner.as_ref(),
        error => error,
    };
    let chain = format_error_chain(displayed_error.source().and_then(StdError::source));
    crate::net_failure::append_tag(
        format!("{error}{chain}"),
        crate::net_failure::classify_download_error(error),
    )
}

/// 文件当前长度；不存在 / 读不到按 0（只用于速率样本，不影响下载正确性）。
async fn file_len_or_zero(path: &Path) -> u64 {
    match tokio::fs::metadata(path).await {
        Ok(meta) => meta.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => {
            log_info!(
                "[download] 读取 {} 长度失败（单流速率样本作废）: {error}",
                path.display()
            );
            0
        }
    }
}

/// 下载器自己探测时能否走 Auto 探测竞速：会探测（非 hint）、普通 HTTP(S)
/// 单 URL（非音轨对 / HLS / DASH）且 [`crate::auto_probe::applies`]（GET 类、
/// 有备选路径）。
fn auto_race_probe_applies(p: &DownloadParams) -> bool {
    p.hint_file_size == 0
        && p.audio_url.is_none()
        && (p.url.starts_with("http://") || p.url.starts_with("https://"))
        && !crate::url_kind::is_hls_url(&p.url)
        && !crate::url_kind::is_dash_url(&p.url)
        && crate::auto_probe::applies(p)
}

/// 本次启动能否用单请求探测（[`ProbeKind::Held`]）代替 HEAD ∥ Range 探测：仅限 fresh、
/// 非 hint、无音轨对、不带有界 Range 窗口的 HTTP(S) 任务（HLS / DASH / FTP / 续传 / hint
/// 任务照旧）。非 GET 任务（表单 POST 等）同样适用：探测发出的就是那唯一一次提交，响应
/// 直接作为数据连接。启动序幕（`download_manager`）与 [`run_download`] 共用这一判据。
pub(crate) fn held_probe_applies(p: &DownloadParams) -> bool {
    !p.is_resume
        && p.hint_file_size == 0
        && p.audio_url.is_none()
        && p.spec.range_window_cap().is_none()
        && (p.url.starts_with("http://") || p.url.starts_with("https://"))
        && !crate::url_kind::is_hls_url(&p.url)
        && !crate::url_kind::is_dash_url(&p.url)
}

/// YouTube 播放器的 UMP 流分片（`googlevideo.com/videoplayback?…&rn=…`）只是播放协议的一帧，
/// 不是可下载的文件；照常保存会得到几十字节、却显示「已完成」的坏文件。
pub(crate) const YOUTUBE_STREAM_FRAGMENT_MESSAGE: &str = "server returned a YouTube streaming \
     fragment (Content-Type: application/vnd.yt-ump), not a downloadable file; add the YouTube \
     video page URL instead so a resolver plugin can parse it";

fn is_youtube_stream_fragment(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/vnd.yt-ump"))
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// 单独运行一次 HTTP 下载并落定终态（不经 manager）。
pub async fn run_download(params: DownloadParams) {
    let (db, progress_tx) = (params.db.clone(), params.progress_tx.clone());
    let task_id = params.task_id.clone();
    run_http_download(params, false, None)
        .await
        .commit_standalone(&db, &task_id, &progress_tx)
        .await;
}

pub(crate) async fn run_http_download(
    mut params: DownloadParams,
    html_only: bool,
    active_identity: Option<&std::sync::Arc<ActiveRequestIdentity>>,
) -> WorkerOutcome {
    let preprobed = params.preprobed.take();
    let mut range_restart = None;
    let download = run_download_inner(
        &mut params,
        preprobed,
        html_only,
        &mut range_restart,
        active_identity,
    )
    .await;
    let download = if let Some(staged) = range_restart.take() {
        if !staged.preserve_stage
            && let Err(error) = clean_http_restart_staging(&staged.dir).await
        {
            crate::logger::report_warning("http-download", "clean staging directory", &error);
        }
        download.map_err(range_restart_failed)
    } else {
        download
    };
    let result = match download {
        Ok(HttpOutput {
            total,
            renamed,
            lease,
        }) => {
            let replaced = if html_only {
                Ok(None)
            } else {
                finalize_output(&params, crate::url_kind::ProtocolKind::Http, lease).await
            };
            match replaced {
                Ok(replaced) => Ok(match replaced {
                    Some((name, size)) => (size, Some(name)),
                    None => (total, renamed),
                }),
                Err(e) => Err(e),
            }
        }
        Err(error) => Err(error),
    };

    match result {
        Ok((total, renamed)) => {
            log_info!(
                "[download] task {} published, total={} bytes",
                params.task_id,
                total
            );
            // 定稿时因占名改名才带新名；空串 = 保持原名。
            WorkerOutcome::completed(params.task_id, total, renamed.unwrap_or_default())
        }
        Err(error) => {
            if matches!(error, DownloadError::Cancelled) {
                log_info!("[download] task {} cancelled", params.task_id);
            } else {
                tracing::debug!(
                    task_id = %params.task_id,
                    transport_failure = ?crate::net_failure::classify_download_error(&error),
                    "HTTP transfer attempt failed"
                );
            }
            WorkerOutcome::from_transfer_error(&error)
        }
    }
}

/// Run the segment advisor to compute the task's connection cap (Auto mode).
///
/// 语义：advisor 输出是【最大连接数上限】而非启动并发——启动并发
/// 由 segment_coordinator 的渐进 ramp-up 控制。用户配置的 Auto 上限
/// （`auto_max_connections`）在此裁剪 advisor 推荐值。带宽预探测已移除：
/// ramp-up 本身就是实测探测（第 1→2→4 条连接的边际吞吐即带宽反馈），
/// 省去 128KB 额外请求与最多 4s 的启动延迟。
///
/// Updates `tasks.segments` in DB so that subsequent resumes skip the advisor.
async fn compute_segments_with_advisor(p: &DownloadParams, info: &FileInfo) -> i32 {
    use crate::segment_advisor::{AdvisorInput, advise_static};
    let advisor_input = AdvisorInput {
        total_bytes: info.total_bytes,
        supports_range: info.supports_range,
    };

    // Static recommendation (file size + CPU cores) = recommended cap.
    let static_advice = advise_static(&advisor_input);

    // Clamp with the user-configured Auto connection cap (<=0 = unlimited).
    let result = if p.auto_max_connections > 0 {
        static_advice.segments.min(p.auto_max_connections)
    } else {
        static_advice.segments
    };
    log_info!(
        "[download] task {} auto cap: advisor={}, user_cap={}, effective={}, reason={}",
        p.task_id,
        static_advice.segments,
        p.auto_max_connections,
        result,
        static_advice.reason
    );

    // Persist to DB so resume_task can skip the advisor.
    // If this write fails, the advisor will re-run on resume — acceptable.
    if let Err(e) = p.db.update_task_segments(&p.task_id, result).await {
        log_info!(
            "[download] task {} failed to persist segment count to DB: {}",
            p.task_id,
            e
        );
    }

    result
}

async fn discard_segment_data(db: &Db, task_id: &str, path: &Path) -> Result<(), DownloadError> {
    // Removing the DB rows first would make a failed file removal look like a
    // complete single-stream partial file on the next resume. Keep the layout
    // until the preallocated/stale file is gone; missing files are already clean.
    if let Err(error) = tokio::fs::remove_file(path).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    db.delete_segments(task_id).await?;
    Ok(())
}

#[cfg(test)]
mod checksum_stage_tests {
    use super::*;
    use crate::error::DownloadError;

    #[tokio::test]
    async fn checksum_mismatch_does_not_unlink_replacement_or_clear_segments() {
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let root = std::env::temp_dir().join(format!("checksum-stage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let stage = root.join("partial");
        std::fs::write(&stage, b"bad!").unwrap();
        db.insert_task("task", "http://localhost/f", "f", "", 2, 4, "", "", "", 1)
            .await
            .unwrap();
        db.insert_segments("task", &[(0, 0, 3)]).await.unwrap();
        db.update_segment_progress("task", 0, 4).await.unwrap();
        let checksum = format!("sha256={}", "0".repeat(64));
        let (result, version) = inspect_checksum(&stage, &checksum, &CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(result, Err(DownloadError::ChecksumMismatch(_))));
        std::fs::rename(&stage, root.join("previous")).unwrap();
        std::fs::write(&stage, b"good").unwrap();

        assert!(
            discard_checksum_mismatch(&db, "task", &stage, version, false)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&stage).unwrap(), b"good");
        let rows = db.load_segments("task").await.unwrap();
        assert_eq!(rows.first().map(|row| row.downloaded_bytes), Some(4));
        assert!(db.http_checksum_discard("task").await.unwrap().is_none());

        let (result, owned) = inspect_checksum(&stage, &checksum, &CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(result, Err(DownloadError::ChecksumMismatch(_))));
        discard_checksum_mismatch(&db, "task", &stage, owned, false)
            .await
            .unwrap();
        assert!(!stage.exists());
        assert!(db.load_segments("task").await.unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// worker 进入「准备中」(5) / 「下载中」(1)；任务已被暂停或删除时返回 `Cancelled`。
pub(crate) async fn enter_run_phase(
    db: &Db,
    task_id: &str,
    status: i32,
) -> Result<(), DownloadError> {
    if db.enter_run_phase(task_id, status).await? {
        Ok(())
    } else {
        Err(DownloadError::Cancelled)
    }
}

struct HttpOutput {
    total: i64,
    // Completion naming can refine or deduplicate the startup name.
    renamed: Option<String>,
    lease: Option<Arc<Path>>,
}

/// 暂停或删除时立刻不再等服务器应答：它可能几十秒没有动静，期间任务停不下来，还占着名额。
async fn until_cancelled<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = Result<T, DownloadError>>,
) -> Result<T, DownloadError> {
    let done = cancel.run_until_cancelled(work).await;
    done.unwrap_or(Err(DownloadError::Cancelled))
}

async fn run_download_inner(
    p: &mut DownloadParams,
    preprobed: Option<Result<PreprobedInfo, DownloadError>>,
    html_only: bool,
    range_restart: &mut Option<RangeRestart>,
    active_identity: Option<&std::sync::Arc<ActiveRequestIdentity>>,
) -> Result<HttpOutput, DownloadError> {
    log_info!("[download] task {} starting", p.task_id);
    // 恢复任务进入 preparing 时保留已落库进度，避免 UI 在真正发出续传
    // Range 前短暂显示为 0。后续 status=1 继续复用同一基线，不重复查库。
    let mut existing_segment_rows = if p.is_resume {
        p.db.load_segments(&p.task_id).await?
    } else {
        Vec::new()
    };
    let from_hls = preprobed
        .as_ref()
        .and_then(|result| result.as_ref().ok())
        .and_then(|probe| probe.held.as_ref())
        .is_some_and(|resp| resp.extensions().get::<InspectedPrefix>().is_some());
    let source_changed = p.db.task_source_changed(&p.task_id).await?;
    let (resume_downloaded, resume_total, resume_identity, single_prefix) = if p.is_resume {
        let task = p.db.load_task_by_id(&p.task_id).await?;
        // Display counters can be updated before the writer syncs.
        let (downloaded, total) = task.as_ref().map_or((0, 0), |task| {
            (task.downloaded_bytes.max(0), task.total_bytes.max(0))
        });
        let has_segment_data = existing_segment_rows.iter().any(|s| s.downloaded_bytes > 0);
        let single_prefix = if source_changed && !from_hls && !has_segment_data {
            p.db.http_single_resume_bytes(&p.task_id).await?
        } else {
            0
        };
        let has_durable_bytes =
            source_changed && !from_hls && (single_prefix > 0 || has_segment_data);
        let identity = if has_durable_bytes {
            let identity = p.db.http_resume_identity(&p.task_id).await?;
            if identity.len() != 64 || total <= 0 || !p.spec.is_get_like() {
                return Err(DownloadError::UnverifiedSource);
            }
            Some(identity)
        } else {
            None
        };
        (downloaded, total, identity, single_prefix)
    } else {
        (0, 0, None, 0)
    };
    let verify_replacement = resume_identity.is_some();
    let restart_changed_source = from_hls || (source_changed && !verify_replacement);
    let resume_layout = p.is_resume && !restart_changed_source;
    let resume_downloaded = if restart_changed_source {
        0
    } else {
        resume_downloaded
    };
    let file_size_hint = if from_hls {
        0
    } else if verify_replacement {
        resume_total
    } else {
        p.hint_file_size
    };

    // Transition to status=5 (preparing) — probing server, resolving file info
    enter_run_phase(&p.db, &p.task_id, 5).await?;
    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: resume_downloaded,
            download_baseline: Some(resume_downloaded),
            total_bytes: resume_total,
            status: 5,
            error_message: String::new(),
            file_name: p.file_name.clone(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("HTTP progress receiver closed");
    }

    // `ProxyMode::Auto`：序幕没跑探测（续传 / 序幕不适用）时，在这里做探测
    // 竞速；胜出路径就地接管 client / 代理配置 / 路由上下文，后续多 CDN
    // 聚合与数据连接都用接管后的值。
    let persist_probe_adaptation = preprobed.is_none();
    let preprobed = match preprobed {
        None if !verify_replacement && auto_race_probe_applies(p) => {
            let kind = if held_probe_applies(p) {
                ProbeKind::Held
            } else {
                ProbeKind::HeadAndRange
            };
            Some(crate::auto_probe::race_probe(p, kind).await)
        }
        other => other,
    };
    let p: &DownloadParams = p;
    let client = &p.client;

    // 多 CDN 候选聚合（解析 + connect 预筛）与下方 probe 并行发起，不增加
    // 起飞延迟；静态门控（开关/https/Range 已验证/单连接域名/熔断标记）
    // 不通过时为 None。结果在多段分支收割；单流分支主动中止。
    let cdn_pending = if verify_replacement {
        None
    } else {
        crate::cdn::spawn_aggregation(&p.url, &p.cdn, p.range_verified, &p.task_id, &p.db)
    };

    // When the browser extension provides a file size hint, skip the probe
    // phase (HEAD + GET Range:0-0) entirely.  One-time CDN URLs (e.g.
    // Lanzou, ctbpsp.com signed URLs) treat every HTTP request as a download
    // attempt.  The probe would "consume" the URL token, leaving the actual
    // download to receive an HTML error page instead of the real file.
    //
    // hint_file_size semantics:
    //   > 0  — known file size from browser extension, skip probe
    //   -1   — size unknown but confirmed downloadable (webRequest sniffed),
    //          skip probe to preserve one-time tokens
    //    0   — no hint, run normal probe
    let mut applied_spec = None;
    // 单请求探测保留的首响应（见 [`resolve_file_info_held`]），稍后交给 `DownloadSpec`。
    let mut held_response: Option<reqwest::Response> = None;
    let mut probed_decision = crate::intercept::drive::ProbedDecision::default();
    let info = if file_size_hint != 0 {
        // fresh hint 任务：持久化 Range 验证状态。浏览器扩展 hint → 0（未验证，
        // coordinator 首响应证实支持后置回 1；resume 据此延续「首连接 plain GET」
        // 保守启动）；插件 rangeSupported 担保 → 1（resume 照常按已验证多段）。
        // 写失败仅降级（resume 落回 probe 路径，即改动前行为），不阻断下载。
        if !p.is_resume
            && let Err(e) =
                p.db.set_task_range_verified(&p.task_id, p.range_verified)
                    .await
        {
            log_info!(
                "[download] task {} 持久化 range_verified={} 失败：{:?}（resume 保守启动可能退化）",
                p.task_id,
                p.range_verified,
                e
            );
        }
        let name = if p.file_name.is_empty() {
            // Hint mode skips the HEAD probe entirely, so we have no response
            // headers to extract the filename from.  Try the URL path first;
            // if that also yields nothing (e.g. "/download?token=abc") fall
            // back to "download" so we never end up with an empty dest_path
            // that would point at the save directory itself.
            name_from_url(&p.url)
                .map(|r| r.name)
                .unwrap_or_else(|| "download".to_string())
        } else {
            p.file_name.clone()
        };
        // When hint is -1 (unknown size), use 0 as total_bytes so the
        // downloader treats it as unknown-length and reads until EOF.
        let effective_size = if file_size_hint > 0 {
            file_size_hint
        } else {
            0
        };
        log_info!(
            "[download] task {} using hint: name={}, size={} (probe skipped, hint={})",
            p.task_id,
            name,
            effective_size,
            file_size_hint
        );
        FileInfo {
            html_attachment: false,
            file_name: name,
            name_source: crate::naming::NameSource::Fallback,
            total_bytes: effective_size,
            // Hint 模式没有 probe：自动/显式多段任务仍按既有策略乐观尝试
            // Range；已持久化 range_verified 的恢复任务则必须沿用这份证据。
            // segment_count=1 只限制并发，不等于禁用 Range——单流暂停后的断点
            // 恢复仍需从临时文件缺口继续。fresh 单流没有既有字节，即使
            // supports_range=true，download_single 也会发普通 GET，不会额外消耗
            // 一次性 URL。非 GET 继续强制单流且禁止 Range，避免 POST 续传拼接。
            // 插件声明 `maxRangeBytes` 的源只接受有界 Range：单流也必须带 Range 窗口，视为支持。
            supports_range: (verify_replacement
                || (file_size_hint > 0
                    && (p.segment_count != 1
                        || p.range_verified
                        || p.spec.range_window_cap().is_some())))
                && p.spec.is_get_like(),
            content_type: String::new(),
            // Hint mode skips the probe, so no ETag/Last-Modified available.
            etag: String::new(),
            last_modified: String::new(),
            // Hint mode skips the probe — no Content-Encoding info.
            content_encoding_compressed: false,
        }
    } else {
        let (info, held) = if let Some(preprobed) = preprobed {
            // 启动序幕已用同一 client / spec 跑过完整探测并落库自适应请求头，
            // 这里不再发第二轮探测；单 GET 探测保留的首响应一并接手。
            let PreprobedInfo {
                info,
                adapted,
                held,
            } = preprobed?;
            log_info!(
                "[download] task {} reusing prelude probe result (probe skipped)",
                p.task_id
            );
            applied_spec = adapted.map(std::sync::Arc::new);
            (info, held)
        } else if held_probe_applies(p) {
            log_info!(
                "[download] task {} resolving file info via a single {} request...",
                p.task_id,
                if p.spec.is_get_like() {
                    "GET"
                } else {
                    p.spec.method.as_str()
                }
            );
            let (info, adapted, resp) = until_cancelled(
                &p.cancel_token,
                resolve_file_info_held(client, &p.url, &p.spec),
            )
            .await?;
            applied_spec = adapted.map(std::sync::Arc::new);
            (info, Some(resp))
        } else {
            log_info!("[download] task {} resolving file info...", p.task_id);
            // 非 GET 在这里同样只提交一次：`adapt_probe_request` 把它改走单请求探测并交回
            // 响应，作为数据连接（见 `download_single` 的 `use_held`）。
            let (info, adapted, held) = until_cancelled(
                &p.cancel_token,
                adapt_probe_request(client, &p.url, &p.spec, ProbeKind::HeadAndRange, None),
            )
            .await?;
            applied_spec = adapted.map(std::sync::Arc::new);
            (info, held)
        };
        if let Some(adapted) = &applied_spec {
            if let Some(identity) = active_identity {
                identity.publish(adapted.clone(), None);
            }
            if persist_probe_adaptation {
                persist_adapted_spec(&p.db, &p.task_id, adapted).await;
            }
        }
        held_response = held;
        log_info!(
            "[download] task {} resolved: name={}, size={}, range={}",
            p.task_id,
            info.file_name,
            info.total_bytes,
            info.supports_range
        );
        // probe 已经看过真实响应：把权威名 / Content-Type 记为命名证据，完成期据此
        // 精修启动序幕用 URL 占位的推断名（HEAD 被拒、CD 只在 GET 上下发等）。
        let disposition = if matches!(
            info.name_source,
            crate::naming::NameSource::Disposition | crate::naming::NameSource::QueryDisposition
        ) {
            info.file_name.as_str()
        } else {
            ""
        };
        record_naming_evidence(&p.db, &p.task_id, disposition, &info.content_type).await;
        if crate::intercept::wants(
            p.interceptor.as_ref(),
            crate::intercept_port::InterceptStage::Probed,
        ) {
            let task_ctx = crate::intercept::ctx::task_ctx(p, crate::url_kind::ProtocolKind::Http);
            let notes = crate::intercept::ActivityNotes::of(p);
            probed_decision = crate::intercept::drive::run_probed(
                p.interceptor.as_ref(),
                &notes,
                &p.cancel_token,
                &task_ctx,
                crate::intercept::patch::request_snapshot(
                    &p.url,
                    applied_spec.as_deref().unwrap_or(&p.spec),
                    &p.run_meta,
                ),
                crate::intercept::ctx::ConnectionsCtx {
                    segments: p.segment_count,
                    max_connections: p.connection_cap,
                    auto_max_connections: p.auto_max_connections,
                },
                crate::intercept::ctx::ProbeCtx {
                    total_bytes: info.total_bytes,
                    supports_range: info.supports_range,
                    file_name: info.file_name.clone(),
                    content_type: info.content_type.clone(),
                    etag: info.etag.clone(),
                    last_modified: info.last_modified.clone(),
                },
            )
            .await?;
        }
        info
    };
    // 本次运行内所有下载请求共享：首个数据请求需要切换到中性 UA 时，
    // 对其余分段 worker 与单流回退同时生效。
    let requested_segments = probed_decision.segments.unwrap_or(p.segment_count);
    let connection_cap = probed_decision.max_connections.unwrap_or(p.connection_cap);
    // 单请求探测的响应终点（跟随重定向后），供下方 HTML 安全网点出被带去的页面。
    let probe_final_url = held_response.as_ref().map(|resp| resp.url().clone());
    let current = applied_spec.unwrap_or_else(|| std::sync::Arc::new(p.spec.clone()));
    let mut spec = DownloadSpec::from_shared(current)
        .with_connection_cap(connection_cap)
        .with_probe_skipped(file_size_hint != 0)
        .with_held_response(held_response)
        .with_refresher(crate::intercept::Refresher::for_params(
            p,
            crate::url_kind::ProtocolKind::Http,
        ))
        .with_active_identity(active_identity);
    spec.html_only = html_only;
    if !html_only {
        let inferred = p.file_name.is_empty() || p.db.get_task_naming_state(&p.task_id).await?.0;
        spec.accepts_html_attachment = inferred;
        spec.expects_html = if inferred {
            // Only the requested URL, never a redirect or MIME-derived name,
            // can establish HTML intent for an inferred target.
            name_from_url(&p.url).is_some_and(|name| filename_looks_like_html(&name.name))
        } else {
            filename_looks_like_html(&p.file_name)
        };
    }
    spec.replacement_identity = resume_identity;
    let spec_ref = std::sync::Arc::new(spec);

    // A hinted filename is not response evidence; hinted downloads are checked when data arrives.
    if !(spec_ref.expects_html || spec_ref.accepts_html_attachment && info.html_attachment)
        && p.hint_file_size == 0
        && let Some(evidence) = html_evidence(&info.content_type, &info.file_name, info.name_source)
    {
        return Err(DownloadError::UnexpectedHtml(format!(
            "{UNEXPECTED_HTML_PREFIX}{}) instead of the expected file{} — {}",
            evidence.content_type(),
            evidence.detail(),
            html_response_hint(&p.url, probe_final_url.as_ref(), &p.spec.method)
        )));
    }
    if p.hint_file_size == 0 && is_youtube_stream_fragment(&info.content_type) {
        return Err(DownloadError::Other(YOUTUBE_STREAM_FRAGMENT_MESSAGE.into()));
    }

    // 早期取消检查：probe 完成后、创建文件之前检测 pause/delete，
    // 防止已取消的任务仍然在磁盘上创建临时文件。
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    // info.file_name 来自 probe，已经过 sanitize_filename；用户/API 显式提供的
    // p.file_name 是外部输入（RPC out / 管理 API file_name / 浏览器接管），必须
    // 清洗路径分隔符与 `..`，否则 save_dir.join(name) 可穿越 save_dir 落盘任意路径。
    let auto_name = if p.file_name.is_empty() {
        info.file_name.clone()
    } else {
        sanitize_filename(&p.file_name)
    };

    let save_dir = PathBuf::from(&p.save_dir);

    // Safety net: if filename is still empty after all resolution attempts,
    // abort early with a clear error instead of silently using save_dir as
    // the destination path (which would cause an OS-level write error or
    // corrupt the directory).
    if auto_name.is_empty() {
        return Err(DownloadError::Other(
            "could not determine a file name for this download — \
             please retry and specify a file name manually"
                .to_string(),
        ));
    }

    // 文件名由 DownloadManager 在 do_start_task 同步段统一决策（含 dedup 和
    // 兄弟任务预订协调），downloader 内不再做名称变更，避免双源决策导致的
    // 自我冲突或 reserved 集合污染（参见 PR #296 的回归 bug）。
    //
    // 仅当 p.file_name 为空时（极端兜底，正常路径不应发生），使用 probe
    // 结果作为文件名；此时也不做 dedup（manager 应在 spawn 前确保 file_name
    // 已 dedup）。
    let actual_name = auto_name.clone();
    let dest_path = save_dir.join(&actual_name);
    let temp_path = PathBuf::from(format!("{}{}", dest_path.display(), TEMP_EXT));
    crate::path_guard::ensure_parent(&temp_path).await?;
    // Keep ownership through mode changes, stale-data cleanup, verification and final rename.
    let _temp_file_guard = TempFileGuard::acquire(&temp_path, &p.task_id).await?;
    clean_http_restart_for_task(&save_dir, &p.task_id).await;

    if single_prefix > 0 && !existing_segment_rows.is_empty() {
        // A cancelled switch to multiple connections can leave an unwritten
        // plan over a single-stream prefix. Verify the response before writing.
        if !p.db.delete_unwritten_segment_plan(&p.task_id).await? {
            return Err(DownloadError::UnverifiedSource);
        }
        existing_segment_rows.clear();
    }

    if from_hls {
        // RootRequest confirmed a full file response; an assembled HLS prefix
        // can never be part of that HTTP representation.
        match tokio::fs::symlink_metadata(&temp_path).await {
            Ok(meta) if meta.is_file() => {
                let checkpoint = format!("hls_resume_{}", p.task_id);
                if p.db.get_config(&checkpoint).await?.is_none() {
                    return Err(DownloadError::UnverifiedSource);
                }
                tokio::fs::remove_file(&temp_path).await?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Err(DownloadError::UnverifiedSource),
            Err(error) => return Err(error.into()),
        }
        if !p
            .db
            .settle_source_change(&p.task_id, info.total_bytes)
            .await?
        {
            return Err(DownloadError::UnverifiedSource);
        }
        existing_segment_rows.clear();
    } else if restart_changed_source {
        // A changed HTML page always starts from zero. For other downloads,
        // only a matching zero-progress plan identifies a nonempty preallocation.
        match tokio::fs::symlink_metadata(&temp_path).await {
            Ok(meta) if meta.is_file() => {
                if html_only || meta.len() != 0 {
                    let owned = if html_only {
                        p.db.has_registered_http_partial(
                            &p.task_id,
                            crate::path_guard::file_name(&temp_path)?,
                        )
                        .await?
                    } else {
                        let planned_len = existing_segment_rows
                            .iter()
                            .map(|s| s.end_byte)
                            .max()
                            .and_then(|end| end.checked_add(1))
                            .and_then(|len| u64::try_from(len).ok());
                        planned_len == Some(meta.len())
                    };
                    if !owned {
                        return Err(DownloadError::UnverifiedSource);
                    }
                    // Unlink before dropping the rows: a failed unlink must not
                    // leave a preallocation looking like a single-stream prefix.
                    tokio::fs::remove_file(&temp_path).await?;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Err(DownloadError::UnverifiedSource),
            Err(error) => return Err(error.into()),
        }
        if !p
            .db
            .reset_http_source_change_for_restart(&p.task_id, &actual_name, info.total_bytes)
            .await?
        {
            return Err(DownloadError::UnverifiedSource);
        }
        existing_segment_rows.clear();
    }
    // For resume tasks we must NOT blindly overwrite total_bytes with the
    // freshly-probed value.  CDN servers frequently return a slightly different
    // Content-Length on each request (transfer-encoding overhead, dynamic header
    // injection, signed-URL padding, …).  Even a 1-byte difference would cause
    // download_multi_segment to conclude "file changed → delete all segments →
    // restart from zero".
    //
    // update_task_file_info_resume() applies a tolerance threshold: only
    // updates total_bytes when the delta exceeds 1 % of the stored size (or
    // 1 MiB, whichever is smaller).  It returns the *effective* total_bytes
    // that callers must use so everything (segments, progress bar, size checks)
    // is consistent with a single source of truth.
    //
    // For new downloads we still use the plain overwrite (update_task_file_info)
    // because there is no prior state to protect.
    let mut effective_total_bytes = if restart_changed_source {
        info.total_bytes
    } else if resume_layout {
        let (effective, updated) =
            p.db.update_task_file_info_resume(&p.task_id, &actual_name, info.total_bytes)
                .await?;
        if updated {
            log_info!(
                "[download] task {} resume: total_bytes updated {} → {} (genuine size change)",
                p.task_id,
                info.total_bytes, // probed value that was accepted
                effective
            );
        } else {
            log_info!(
                "[download] task {} resume: preserving stored total_bytes={} (probe={}, delta within tolerance)",
                p.task_id,
                effective,
                info.total_bytes
            );
        }
        effective
    } else {
        p.db.update_task_file_info(&p.task_id, &actual_name, info.total_bytes)
            .await?;
        info.total_bytes
    };

    // When resuming, also determine whether the server actually supports Range
    // requests.  The probe result is authoritative for new downloads, but for
    // resumes the probe may return supports_range=false for servers that only
    // advertise Accept-Ranges on the real GET (not HEAD).  If we have existing
    // segment rows in the DB the server clearly supported Range previously, so
    // trust that history and keep multi-segment mode.
    let effective_supports_range = info.supports_range || !existing_segment_rows.is_empty();

    // Resume 一致性校验所需的【版本标识】（ETag / Last-Modified）。
    //   • 首次下载（非续传）：用本次 probe 的值，并持久化到 DB，作为将来续传的基准。
    //   • 续传：用【首次下载时存的原值】而非本次重新 probe 的值，与 Range 响应
    //     的 validator 做后验比对。这样即使两次会话间文件被同长度替换，也不会把
    //     旧前缀与新尾部静默拼接（BUG-HTTP-SINGLE-RESUME-SPLICE）。
    let (resume_etag, resume_last_modified) = if verify_replacement {
        (String::new(), String::new())
    } else if resume_layout {
        let (oe, olm) = p.db.get_task_validator(&p.task_id).await?;
        if oe.is_empty() && olm.is_empty() {
            // 旧任务（升级前创建、无存档）或首次下载时服务器未提供 validator →
            // 退回本次 probe 值（退化为旧行为，不会更糟）。
            (info.etag.clone(), info.last_modified.clone())
        } else {
            (oe, olm)
        }
    } else {
        if !info.etag.is_empty() || !info.last_modified.is_empty() {
            // 失败仅记日志（不阻断下载）：若存储失败，将来续传会 get 到空值并
            // 回退到"用续传时重新 probe 的 validator"——退化为旧行为，可能无法检出
            // 跨会话文件变化（单流续传拼接的残余风险）。记日志使该退化可观测。
            if let Err(e) =
                p.db.set_task_validator(&p.task_id, &info.etag, &info.last_modified)
                    .await
            {
                log_info!(
                    "[download] task {} 警告：持久化 resume validator 失败：{:?}（续传一致性校验可能退化）",
                    p.task_id,
                    e
                );
            }
        }
        (info.etag.clone(), info.last_modified.clone())
    };

    // 二次取消检查：缩小 DB 已更新但文件尚未创建的竞争窗口。
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    enter_run_phase(&p.db, &p.task_id, 1).await?;

    // Immediately notify the host: status=1 with resolved file name & total size.
    // For resume tasks, send persisted downloaded bytes as baseline so speed
    // smoothing doesn't treat resumed bytes as a fresh in-interval delta.
    let initial_downloaded = resume_downloaded;
    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: initial_downloaded,
            download_baseline: Some(initial_downloaded),
            total_bytes: effective_total_bytes,
            status: 1,
            error_message: String::new(),
            file_name: actual_name.clone(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("HTTP progress receiver closed");
    }

    // `size_is_estimate`：本次规划的 total 是否为【未经验证的估计值】，统一由
    // range_verified 门控（fresh 由 manager 决定，resume 读 DB）。true 的情形：
    //   • fresh 的浏览器扩展 hint——total 取自扩展 hint（可能偏小的猜测），
    //     服务器在 206 `Content-Range` 分母里自报的真实大小才是权威值，
    //     coordinator 的扩容检查须采【零容差】（见 segment_coordinator::do_segment）；
    //     且 range_verdict 以 UNKNOWN 起步、零进度首段以 plain GET 起飞（保守启动）。
    //   • resume 一个【从未验证过 Range 能力】的 hint 任务（range_verified==false，
    //     download_manager 以 DB total 作 hint 传入）——延续保守启动语义。
    // false 的情形：probe 路径、已验证任务的 resume、以及 resolver 插件担保
    // rangeSupported 的 hint 任务（大小来自平台 API，Range 能力有插件背书）——
    // 按 SUPPORTED 起步、正常多段规划，保留 CDN 漂移容差。
    // 单 GET 探测路径同属「Range 未验证」：总大小来自 Content-Length（可能是压缩 /
    // 动态长度），Range 能力待首响应裁决，同样以 plain GET 单流起飞再升级。
    let size_is_estimate = !verify_replacement
        && ((file_size_hint > 0 && !p.range_verified) || spec_ref.has_held_response());

    // Dynamic segment calculation when user chose "auto" (segment_count <= 0).
    let mut segments = if verify_replacement && existing_segment_rows.is_empty() {
        1
    } else if requested_segments <= 0 {
        // When resuming, check if DB already has segment rows from a previous
        // run.  If so, reuse that count — avoids a redundant bandwidth probe
        // and guarantees segment definitions stay consistent with what's on disk.
        if !existing_segment_rows.is_empty() {
            // 对端的分段不是 HTTP 连接，不能抬高续传时的连接数。
            let n = existing_segment_rows
                .iter()
                .filter(|row| !row.from_peer)
                .count()
                .max(1) as i32;
            log_info!(
                "[download] task {} resume: reusing {} existing segment(s) from DB",
                p.task_id,
                n
            );
            n
        } else {
            // Segment rows were lost (e.g. crash between tasks.segments
            // update and insert_segments), or this is a fresh download.
            compute_segments_with_advisor(p, &info).await
        }
    } else {
        requested_segments
    };
    if connection_cap > 0 {
        segments = segments.min(connection_cap);
    }

    // BUG: a resume whose effective concurrency was forced down to 1 (domain
    // single-connection cache — see `is_single_conn_domain` in
    // `download_manager.rs` — or the user setting segments=1 directly) must
    // NOT collapse into the true single-stream path below when the DB still
    // holds a prior multi-segment layout: that path unconditionally deletes
    // the segment rows and the pre-allocated temp file (see the "switching
    // multi-segment → single-stream" branch further down), discarding every
    // byte already downloaded even though nothing about the file changed.
    // The coordinator already resumes existing DB segments under any
    // `worker_cap` (including 1 — the same value the domain-cap clamp forces
    // mid-flight on an already-running multi-segment download), so routing
    // through it here costs nothing and preserves progress instead of
    // silently restarting a large download from byte 0.
    let resume_has_segments = !existing_segment_rows.is_empty();

    // Use multi-segment when:
    //   • The server supports Range (probe confirmed)
    //   • File is > 1 MB (small files don't benefit from segmentation)
    //   • We asked for more than 1 segment, OR this resume already has a
    //     multi-segment layout on disk that must be preserved
    //   • Original HTTP method is GET-like — POST + Range:bytes=X-Y is undefined
    //     in HTTP standards and most servers will silently return 200 OK with
    //     full body, corrupting the assembled output. Force single-stream
    //     for non-GET to make uupdump-style form-POST downloads safe.
    let use_segments = if verify_replacement {
        resume_has_segments
    } else {
        effective_supports_range
            && !html_only
            && effective_total_bytes > 1_048_576
            && (segments > 1 || resume_has_segments)
            && p.spec.is_get_like()
    };
    if !p.spec.is_get_like() {
        log_info!(
            "[download] task {} method={:?} → forcing single-stream (non-GET cannot use Range/multi-segment)",
            p.task_id,
            p.spec.method
        );
    }

    log_info!(
        "[download] task {} mode={}, segments={}, temp={}, dest={}",
        p.task_id,
        if use_segments {
            "multi-segment"
        } else {
            "single"
        },
        segments,
        temp_path.display(),
        dest_path.display()
    );

    // Tracks whether we actually used multi-segment for the integrity check
    // below.  Flipped to false when the server doesn't support Range requests
    // and we auto-fall back to single-stream within this attempt.
    let mut actual_use_segments = use_segments;
    let single_result: Option<SingleDownloadResult> = if use_segments {
        // 多段下载：若服务器在 206 响应的 `Content-Range: bytes X-Y/<total>` 分母里
        // 自报的真实总大小大于规划（hint 偏小/文件仍在上传中增长），coordinator 会
        // 【就地扩容】——延长预分配 + 追加尾段 + 更新共享 planned_total，已下数据零
        // 丢弃（修复 BUG-HTTP-HINT-UNDERSIZED：绝不把完整文件的前缀静默当作完成）。
        // 成功返回值是【最终有效总大小】，据此校准 effective_total_bytes，供下方完整
        // 性检查与完成信号使用。
        //
        // 扩容配额（segment_coordinator::MAX_SIZE_EXPANSIONS）耗尽（文件持续增长/
        // 病态分母膨胀）时 TrueSizeLarger 才会冒泡到此处，落入下方通用 Err 分支以
        // status=4 显式终止——DB 段行与临时文件【保留】，用户重试时 resume 重新
        // probe 真实大小接着下（fail-loud 且不丢进度）。
        // 收割并行发起的候选聚合，构造节点池（存活 <2 或未发起 → 单节点池，
        // 行为与现状一致）。
        let nodes = crate::cdn::finish_pool(
            cdn_pending,
            client,
            &p.cdn,
            &p.db,
            &p.task_id,
            effective_total_bytes,
            segments,
            &p.sink,
        )
        .await;
        // summary 事件需要在多段下载结束后读取节点贡献统计。
        let nodes_for_summary = nodes.clone();
        // hint 解封仅 Auto 默认档：用户显式段数或自定义 auto_max 时尊重其天花板。
        let allow_hint_uncap = requested_segments <= 0
            && p.auto_max_connections == crate::segment_advisor::DEFAULT_AUTO_MAX_CONNECTIONS
            && connection_cap <= 0;
        let ms_outcome = download_multi_segment(
            &p.task_id,
            &p.url,
            &temp_path,
            effective_total_bytes,
            size_is_estimate,
            segments,
            nodes,
            &p.db,
            &p.progress_tx,
            &p.cancel_token,
            &p.speed_limiter,
            &spec_ref,
            p.sink.as_ref(),
            &resume_etag,
            &resume_last_modified,
            p.spawn_gen,
            allow_hint_uncap,
            p.auto_proxy.clone(),
            p.multi_nic.clone(),
            p.peer_source
                .clone()
                .filter(|_| !spec_ref.current().carries_credentials()),
        )
        .await;

        // 服务器无视 Range（RangeNotSupported）时回退单流只能发无 Range 请求；文件版本变化 /
        // 响应错位时服务器仍接受 Range，声明了 `maxRangeBytes` 的任务回退单流必须沿用有界 Range。
        let range_ignored = matches!(ms_outcome, Err(DownloadError::RangeNotSupported(_)));
        match ms_outcome {
            Ok(final_total) => {
                if final_total != effective_total_bytes {
                    log_info!(
                        "[download] task {} 多段结束后总大小由 coordinator 校准: {} -> {}\
                         （就地扩容/resume 漂移吸附），完整性检查以校准值为准",
                        p.task_id,
                        effective_total_bytes,
                        final_total
                    );
                    effective_total_bytes = final_total;
                }
                // 多节点池：发一条节点贡献统计（详情面板「日志」Tab），只算
                // 实际产生流量的节点。单节点池零事件。
                if nodes_for_summary.is_multi() {
                    let stats: Vec<crate::model::CdnNodeInfo> = nodes_for_summary
                        .node_stats()
                        .into_iter()
                        .filter(|n| n.bytes > 0)
                        .collect();
                    if !stats.is_empty() {
                        p.sink.emit(crate::events::EngineEvent::TaskCdnEvent {
                            task_id: p.task_id.clone(),
                            kind: "summary".to_string(),
                            host: if nodes_for_summary.host().is_empty() {
                                reqwest::Url::parse(&p.url)
                                    .ok()
                                    .and_then(|u| u.host_str().map(str::to_string))
                                    .unwrap_or_default()
                            } else {
                                nodes_for_summary.host().to_string()
                            },
                            nodes: stats,
                            ip: String::new(),
                            reason: String::new(),
                            candidates: 0,
                            alive: 0,
                            cap: 0,
                            auto_cap: false,
                        });
                    }
                }
                None
            }
            Err(DownloadError::RangeResumeRejected { .. }) if verify_replacement => {
                return Err(DownloadError::UnverifiedSource);
            }
            Err(DownloadError::RangeResumeRejected { total_bytes })
                if spec_ref.current().range_window_cap().is_none() =>
            {
                effective_total_bytes = total_bytes;
                // 原断点仍占磁盘空间；暂存文件需要额外容纳一份完整响应。
                if let Ok(required) = u64::try_from(effective_total_bytes)
                    && let Some(available) =
                        crate::disk_space::available_space_checked(save_dir.clone()).await
                    && available < required.saturating_add(crate::disk_space::PRECHECK_MARGIN)
                {
                    return Err(range_restart_failed(DownloadError::Other(format!(
                        "insufficient disk space for full GET: need {required} bytes plus margin, \
                         have {available}; partial download kept"
                    ))));
                }
                let staged = RangeRestart::create(&save_dir, &p.task_id)
                    .await
                    .map_err(range_restart_failed)?;
                let staged = range_restart.insert(staged);
                tracing::info!(task_id = %p.task_id, path = %staged.path.display(), "HTTP fallback staging file");
                log_info!(
                    "[download] task {} remaining Range requests returned 200; trying a full GET without discarding the checkpoint",
                    p.task_id
                );
                if let Err(error) = crate::task_activity::record(
                    &p.db,
                    p.sink.as_ref(),
                    &p.task_id,
                    "fallback",
                    "HTTP Range 续传失败，尝试普通 GET，保留原断点".to_string(),
                    Some(1),
                )
                .await
                {
                    tracing::error!(task_id = %p.task_id, %error, "failed to persist HTTP fallback");
                }
                let result = download_single_once(
                    &p.task_id,
                    &p.url,
                    &staged.path,
                    effective_total_bytes,
                    false,
                    client,
                    &p.db,
                    &p.progress_tx,
                    &p.cancel_token,
                    &p.speed_limiter,
                    &spec_ref,
                    "",
                    "",
                    false,
                    false,
                    false,
                )
                .await?;
                let len = tokio::fs::metadata(&staged.path).await?.len();
                // Require the replacement to match the final size established by the coordinator.
                if i64::try_from(len) != Ok(effective_total_bytes) {
                    return Err(DownloadError::Other(format!(
                        "received {len} bytes, expected {effective_total_bytes}"
                    )));
                }
                actual_use_segments = false;
                Some(result)
            }
            Err(
                error @ (DownloadError::RangeNotSupported(_)
                | DownloadError::VersionChanged(_)
                | DownloadError::RangeMisaligned(_)),
            ) => {
                if verify_replacement {
                    return Err(DownloadError::UnverifiedSource);
                }
                // 多段尝试中止，回退单流。三种触发：
                //   • RangeNotSupported：服务器无视 Range（返回 200 全量），或对任何
                //     带 Range 的请求直接回 4xx 且全程未服务过一个字节（coordinator
                //     在"全员被拒 + any_data==0"时归一为本变体，如 fnOS
                //     multiple-download 配额端点——仅裸 GET 可用）。
                //   • VersionChanged：文件在 probe 与分段请求间变了，响应 validator
                //     与落盘版本不匹配，旧数据作废需重下。
                //   • RangeMisaligned：服务器回 206 却发【从 0 的全量流】（Content-Range
                //     起点不符，如 123 盘失效签名 URL）；已写入段数据是错位垃圾，必须清空。
                // 深进度且 Range 持续收到 200 时走上面的独立临时文件，不清理有效断点。
                actual_use_segments = false;
                if let Err(e) = crate::task_activity::record(
                    &p.db,
                    p.sink.as_ref(),
                    &p.task_id,
                    "fallback",
                    format!("HTTP 分段回退单流：{error}"),
                    Some(1),
                )
                .await
                {
                    tracing::error!(task_id = %p.task_id, error = %e, "failed to persist HTTP fallback");
                }
                // 清空多段残留：删 DB segment 行 + 删预分配临时文件。对两种触发都正确：
                //   • 真·无 Range：预分配文件全零、无有效数据；
                //   • 版本变化：已完成段是【旧版本】字节，整体作废，必须删以重下新版本。
                discard_segment_data(&p.db, &p.task_id, &temp_path).await?;
                tracing::warn!(task_id = %p.task_id, "HTTP multi-segment transfer cleared stale progress and switched to one stream");
                let result = download_single(
                    &p.task_id,
                    &p.url,
                    &temp_path,
                    effective_total_bytes,
                    !range_ignored
                        && effective_supports_range
                        && spec_ref.current().range_window_cap().is_some(),
                    client,
                    &p.db,
                    p.sink.as_ref(),
                    &p.progress_tx,
                    &p.cancel_token,
                    &p.speed_limiter,
                    &spec_ref,
                    &resume_etag,
                    &resume_last_modified,
                    false,
                )
                .await?;
                Some(result)
            }
            Err(e) => return Err(e),
        }
    } else {
        // 单流路径不聚合：中止后台候选聚合任务（若已发起）。
        if let Some(pending) = cdn_pending {
            pending.abort();
        }
        // F025: 续传时从多段切换到单流（例如 effective_total_bytes 经容差修正后
        // <=1MB、用户改 segment_count=1、或 spec 变 non-GET）。上次多段运行已把临时
        // 文件【预分配到满尺寸】total_bytes 并写入部分数据，且 DB 仍有 segment 行。
        // 若直接进入 download_single：
        //   • existing_len==预分配满尺寸 → want_resume 因 existing_len<total 为假 →
        //     File::create 截断从 0 重下（丢弃所有进度，纯效率损失）；
        //   • 若同时命中"文件真实增长"使 new_total 变大 → existing_len<new_total 为真 →
        //     从旧 total 偏移 append，而预分配 [old_total,new_total] 是空洞零字节 →
        //     产出含空洞的损坏文件。
        // 与 RangeNotSupported 回退路径一致地清理：删除 DB segment 行 + 删除预分配
        // 的临时文件，使 download_single 从 existing_len=0 的干净状态开始，无损坏风险。
        if !existing_segment_rows.is_empty() {
            log_info!(
                "[download] task {} switching multi-segment → single-stream on resume; \
                 clearing {} stale segment(s) and pre-allocated temp file",
                p.task_id,
                existing_segment_rows.len()
            );
            discard_segment_data(&p.db, &p.task_id, &temp_path).await?;
            // 进度归零，避免 UI 显示陈旧的多段累计值。
            p.db.update_task_progress(&p.task_id, 0).await?;
        }
        let bytes_before = file_len_or_zero(&temp_path).await;
        let started = std::time::Instant::now();
        let result = download_single(
            &p.task_id,
            &p.url,
            &temp_path,
            effective_total_bytes,
            effective_supports_range,
            client,
            &p.db,
            p.sink.as_ref(),
            &p.progress_tx,
            &p.cancel_token,
            &p.speed_limiter,
            &spec_ref,
            &resume_etag,
            &resume_last_modified,
            resume_layout,
        )
        .await?;
        let transferred = file_len_or_zero(&temp_path)
            .await
            .saturating_sub(bytes_before);
        record_single_stream_rate(p, transferred, started.elapsed());
        Some(result)
    };
    let checkpoint_path = &temp_path;
    let (temp_path, mut preserve_stage) = match range_restart.as_mut() {
        Some(staged) => (&staged.path, Some(&mut staged.preserve_stage)),
        None => (checkpoint_path, None),
    };
    let used_range_restart = preserve_stage.is_some();

    // 单流解压场景：落盘字节是【解压后】大小，与 probe 的【压缩】
    // effective_total_bytes 无可比性——跳过基于大小的完整性校验，改为以磁盘实际
    // 大小为准更新 DB，避免把正确文件误判为 "size mismatch"（BUG-HTTP-DECOMPRESS-INTEGRITY）。
    let decompressed_single = single_result.as_ref().is_some_and(|r| r.decompressed);
    if decompressed_single {
        let file_len = tokio::fs::metadata(&temp_path)
            .await
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        log_info!(
            "[download] task {} single-stream decompressed: trusting on-disk size {} \
             (probe compressed size was {})",
            p.task_id,
            file_len,
            effective_total_bytes
        );
        p.db.update_task_total_bytes(&p.task_id, file_len).await?;
        effective_total_bytes = file_len;
    }

    // Integrity check — verify download completeness.
    // 解压路径已在上方处理，这里 effective_total_bytes 已被改写为磁盘实际大小，
    // 故 file_len == effective_total_bytes 自然成立、不会误杀。
    if effective_total_bytes > 0 && !decompressed_single {
        if actual_use_segments {
            // Multi-segment: file size is no progress signal — preallocated
            // files are total_bytes up front, grow-on-write files (non-sparse
            // filesystems) reach it once the tail lands.  Check DB progress.
            let segs = p.db.load_segments(&p.task_id).await?;
            let seg_total: i64 = segs.iter().map(|s| s.downloaded_bytes).sum();
            if seg_total < effective_total_bytes {
                return Err(DownloadError::Other(format!(
                    "segment integrity failed: expected {} bytes, segments downloaded {} bytes",
                    effective_total_bytes, seg_total
                )));
            }
            // Also verify actual file size on disk (guards against external
            // file deletion/truncation between download and this check).
            let file_len = tokio::fs::metadata(&temp_path)
                .await
                .map(|m| m.len() as i64)
                .unwrap_or(0);
            if file_len < effective_total_bytes {
                return Err(DownloadError::Other(format!(
                    "file integrity failed: disk size={} bytes, expected {} bytes",
                    file_len, effective_total_bytes
                )));
            }
        } else {
            // Single-thread: no pre-allocation, file size == downloaded bytes.
            let meta = tokio::fs::metadata(&temp_path).await?;
            let file_len = meta.len() as i64;
            if file_len != effective_total_bytes {
                // The stream ended normally — check whether the response had
                // its own Content-Length that matches the actual file.  This
                // handles servers (e.g. CNKI) where the browser-extension hint
                // size differs from what the server actually delivers to
                // FluxDown's own request (dynamic tokens, re-generated PDFs,
                // slight header drift, etc.).
                let resp_cl = single_result
                    .as_ref()
                    .map(|r| r.response_content_length)
                    .unwrap_or(-1);
                if file_len < effective_total_bytes
                    && html::is_error_body(temp_path, &p.file_name, file_len, effective_total_bytes)
                        .await?
                {
                    // 留着会被下次续传当成文件开头。独立暂存随本次失败自行清理。
                    if !used_range_restart {
                        discard_segment_data(&p.db, &p.task_id, temp_path).await?;
                        p.db.update_task_progress(&p.task_id, 0).await?;
                    }
                    return Err(DownloadError::Other(format!(
                        "size mismatch: expected {effective_total_bytes} bytes, got a \
                         {file_len}-byte error response"
                    )));
                }
                if resp_cl > 0 && file_len == resp_cl {
                    log_info!(
                        "[download] task {} size drift accepted: hint={} bytes, \
                         response content-length={}, file={} (stream completed normally)",
                        p.task_id,
                        effective_total_bytes,
                        resp_cl,
                        file_len
                    );
                    // Update DB so the stored total_bytes reflects reality.
                    p.db.update_task_total_bytes(&p.task_id, file_len).await?;
                    effective_total_bytes = file_len;
                } else if resp_cl <= 0 && file_len > 0 && file_len >= effective_total_bytes {
                    // Server didn't send Content-Length (chunked / connection-close
                    // framing) but the stream ended cleanly, and we received AT LEAST
                    // the expected size — no truncation is possible, so trust the file.
                    //
                    // Two dangerous cases are deliberately excluded (both fall through
                    // to the size-mismatch error below so the user can retry):
                    //   • BUG-HTTP-NO-CL-TRUNCATION: a probe-derived (reliable) total of
                    //     N, no Content-Length, clean close after K < N bytes.
                    //   • BUG-HTTP-HINT-UNDERSIZED (single-stream面): a browser *hint* of
                    //     N with no Content-Length and a clean close after K < N.  The
                    //     old `|| hint_file_size > 0` escape treated a hint as "unreliable,
                    //     may shrink" and accepted the K-byte prefix — but a no-CL stream
                    //     cannot tell a legitimately smaller file from a truncated one, so
                    //     silently keeping K bytes was data loss.  A genuinely regenerated
                    //     *larger* file still satisfies `file_len >= effective_total_bytes`
                    //     and is accepted; a regenerated smaller file that carries a real
                    //     Content-Length is already handled by the `resp_cl > 0` branch
                    //     above.  Only the ambiguous no-CL-and-shorter case now errors.
                    log_info!(
                        "[download] task {} no response content-length, trusting \
                         actual file size: expected={}, file={} (stream completed normally)",
                        p.task_id,
                        effective_total_bytes,
                        file_len
                    );
                    p.db.update_task_total_bytes(&p.task_id, file_len).await?;
                    effective_total_bytes = file_len;
                } else {
                    return Err(DownloadError::Other(format!(
                        "size mismatch: expected {} bytes, got {} bytes \
                         (response content-length={})",
                        effective_total_bytes, file_len, resp_cl
                    )));
                }
            }
        }
    }
    let _local_work = crate::transfer_activity::LocalWorkGuard::new(p.sink.clone());

    // Determine the actual downloaded size.  When the server didn't report
    // Content-Length (total_bytes == 0), read the real file size from disk so
    // that the completion signal carries accurate byte counts.
    let actual_total = if effective_total_bytes > 0 {
        effective_total_bytes // may have been corrected by size-drift logic above
    } else {
        match tokio::fs::metadata(&temp_path).await {
            Ok(m) => m.len() as i64,
            Err(e) => {
                log_info!(
                    "[download] task {} warning: cannot read temp file size: {}",
                    p.task_id,
                    e
                );
                0
            }
        }
    };

    // 注：旧版本会在此处读取 DB 中可能被 download_single / do_segment 更新过
    // 的"更好的文件名"（来自 GET 响应的 Content-Disposition），并再次 dedup
    // 以应用到磁盘文件名。该机制存在两个根本问题：
    //   1. 与 manager 的 reserved_temp_paths 协调断裂——better-name 不在
    //      manager 的预订集合中，可能与并发兄弟任务冲突。
    //   2. 与 manager 的"文件名唯一决策者"原则冲突。
    //
    // 浏览器扩展已在请求阶段解析 Content-Disposition 并作为 hint filename
    // 传入；命令行/手动新建任务也会在 manager 的 do_start_task 中通过 probe
    // 拿到 Content-Disposition。downloader 内部不再二次改名。

    // Only a confirmed checksum mismatch can invalidate the checkpoint, and
    // only if the path still names the file whose digest was read.
    let mut staged_hash = None;
    let mut staged_version = None;
    if !p.checksum.is_empty() {
        log_info!(
            "[download] task {} verifying checksum: {}",
            p.task_id,
            p.checksum
        );
        if let Some(preserve) = preserve_stage.as_deref_mut() {
            *preserve = true;
        }
        let (checksum, version) = inspect_checksum(temp_path, &p.checksum, &p.cancel_token).await?;
        let hash = match checksum {
            Ok(hash) => hash,
            Err(error) => {
                match discard_checksum_mismatch(
                    &p.db,
                    &p.task_id,
                    temp_path,
                    version,
                    used_range_restart,
                )
                .await
                {
                    Ok(()) => {
                        if let Some(preserve) = preserve_stage {
                            *preserve = false;
                        }
                    }
                    Err(cleanup_error) => {
                        crate::logger::report_warning(
                            "http-download",
                            "discard checksum-invalid partial",
                            &cleanup_error,
                        );
                    }
                }
                return Err(error);
            }
        };
        log_info!("[download] task {} checksum ok", p.task_id);
        staged_hash = Some(hash);
        staged_version = Some(version);
    }

    if let Some(source) = &p.peer_source
        && let Some(origin) = single_result.as_ref().and_then(|r| r.origin.as_ref())
        && spec_ref.request_for(&p.url).0 == p.url
        && let Ok(total_bytes) = u64::try_from(actual_total)
    {
        // 分段下载改为单连接之后，之前写入的对端字节也算在内。
        let peer_bytes = p.db.load_task_source_bytes(&p.task_id).await?.peer;
        let query = PeerQuery {
            task_id: p.task_id.clone(),
            url: p.url.clone(),
            total_bytes,
            etag: origin.etag.clone(),
            last_modified: origin.last_modified.clone(),
            route: origin.route.clone(),
        };
        source.completed(query, u64::try_from(peer_bytes).unwrap_or(0));
    }

    // F034: rename 前对临时文件做 sync_all，确保内核页缓存已持久化到存储介质。
    //
    // 之前各下载路径只做 BufWriter::flush（把用户态缓冲刷到内核），从不
    // sync_all/sync_data。在 ext4(data=writeback/ordered) 等文件系统、崩溃/掉电
    // 场景下，rename 的元数据可能先于文件数据落盘，导致重启后 dest 存在但内容
    // 为 0 字节或旧块，而 .fdownloading 已消失——用户得到一个"已完成"的损坏
    // 文件且无 temp 可恢复。IDM/aria2 在 finalize 前都会 fsync。
    //
    // 写入文件句柄此前已 drop，这里重新 open 临时文件后 sync_all。sync 失败属
    // 真实 IO 错误（如磁盘故障），向上传播而非静默忽略。
    //
    // 必须以写权限打开：sync_all 在 Windows 上映射到 FlushFileBuffers，而该
    // API 要求句柄具备写权限，对只读句柄（File::open 的默认行为）会返回
    // ERROR_ACCESS_DENIED (os error 5)，导致下载在 100% 完成后于 rename 前
    // 失败。Linux/macOS 的 fsync 允许只读 fd，故此 bug 仅在 Windows 触发。
    //
    // 单流路径(`single_result` 为 Some)在流结束时已由 `persist_single_progress`
    // flush + `sync_data` 同一个写句柄,此后到 rename 之间没有任何新写入(校验和只
    // 读),这里再 reopen + sync_all 只是重复一次整盘刷写(macOS 上是 F_FULLFSYNC,
    // 每次数毫秒,小文件批量下载时占掉一半以上的单任务耗时),故跳过。多段路径由
    // 多个 worker 各自写入,没有统一的「流结束」同步点,仍在此处整体 sync_all。
    if single_result.is_none() {
        let temp_file = OpenOptions::new()
            .write(true)
            .open(&temp_path)
            .await
            .map_err(|e| {
                DownloadError::Other(format!(
                    "failed to reopen {} for fsync before rename: {}",
                    temp_path.display(),
                    e
                ))
            })?;
        crate::output::flush_all(&temp_file).await.map_err(|e| {
            DownloadError::Other(format!(
                "failed to fsync {} before rename: {}",
                temp_path.display(),
                e
            ))
        })?;
    }

    // All data verified — move the temp file to its final destination.
    // This is the atomic moment the file "appears" as complete.
    //
    // 完成终验 + 原子占名:dest 可能在下载期间被占用——manager 的启动期
    // 名字预订对 BT 完成移动不可见(预订落盘为 `.fdownloading` 之前有秒级
    // 空档),同名 BT 任务此间完成即占走该名;用户/外部程序也可能放入同名
    // 文件。Windows 的 rename = MOVEFILE_REPLACE_EXISTING 会静默覆盖对方
    // 产物,且「先 exists 后 rename」存在 TOCTOU——改用 [`claim_rename`]
    // 的 `create_new` 原子占名,占名失败(AlreadyExists)则重新 dedup 换名
    // 重试;换名候选同时避开 DB 里同目录未完成任务已登记的 file_name
    // (兄弟任务预订名),防 DB 指针别名。
    //
    // 完成期定名：引擎推断的名字（HEAD 被拒 / 无 Content-Disposition 时的 URL 占位、
    // 无扩展名、脚本端点名）按实际响应证据与文件头魔数精修；显式名只在缺类型扩展名
    // 时补扩展名，主名不改。精修名没有启动期预订，同样经下方原子占名环避让冲突。
    let target_name = if html_only {
        actual_name.clone()
    } else {
        refine_completed_name(p, temp_path, &actual_name).await
    };
    let publication = ReusePublication::lock(&p.db).await;
    publication.ensure_not_moving(temp_path).await?;
    let mut chosen = target_name.clone();
    let mut avoid: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut avoid_loaded = false;
    // overwrite 模式的一次性删除机会:仅对原名尝试,删除后重试同名占名;
    // 再失败(占名与删除间被并发写者抢占)回落到既有 re-dedup 换名环。
    let mut overwrite_attempted = false;
    let mut attempt = 0u32;
    let (final_dest, finalize_lease) = loop {
        let dst = save_dir.join(&chosen);
        publication.ensure_not_moving(&dst).await?;
        match claim_rename_checked(temp_path, &dst, &mut staged_version).await {
            Ok(()) => {
                let lease = (!html_only).then(|| publication.protect_intermediate(dst.clone()));
                break (dst, lease);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                attempt += 1;
                // 5 次足够越过任何现实的并发突发;仍失败说明目录状态异常
                // (如 dedup 结果被外部持续抢占),报错保留 temp 供重试。
                if attempt > 5 {
                    return Err(DownloadError::Other(format!(
                        "failed to claim a destination name for {} after {} attempts \
                         (directory keeps racing us)",
                        dest_path.display(),
                        attempt
                    )));
                }
                if !avoid_loaded {
                    avoid_loaded = true;
                    if let Ok(names) =
                        p.db.list_active_sibling_file_names(&p.save_dir, &p.task_id)
                            .await
                    {
                        avoid = names.into_iter().map(|n| n.to_lowercase()).collect();
                    }
                }
                // overwrite 模式(config `file_exists_behavior`):dst 是磁盘上
                // 已存在的普通旧文件(非目录、不在兄弟任务 avoid 集)时,删除
                // 旧文件后按原名重试占名一次。avoid 命中/目录/删除失败都不覆盖,
                // 走下方既有换名环。
                if p.overwrite.permits(&chosen)
                    && !overwrite_attempted
                    && chosen == target_name
                    && !avoid.contains(&chosen.to_lowercase())
                {
                    overwrite_attempted = true;
                    let is_dir = tokio::fs::metadata(&dst)
                        .await
                        .map(|m| m.is_dir())
                        .unwrap_or(false);
                    if !is_dir {
                        crate::file_hash::act_on_stage(temp_path, &mut staged_version, |_| Ok(()))
                            .await?;
                        match publication.remove_unlinked_file(&dst).await {
                            Ok(()) => {
                                log_info!(
                                    "[download] task {} overwriting existing file '{}' (file_exists_behavior=overwrite)",
                                    p.task_id,
                                    dst.display()
                                );
                                continue;
                            }
                            Err(re) => {
                                log_info!(
                                    "[download] task {} failed to remove existing '{}' for overwrite: {}; falling back to rename",
                                    p.task_id,
                                    dst.display(),
                                    re
                                );
                            }
                        }
                    }
                }
                log_info!(
                    "[download] task {} destination '{}' is taken; re-deduping",
                    p.task_id,
                    dst.display()
                );
                // re-dedup 恒按保守语义(不授权覆盖):此环仅在原名已被抢占/
                // 覆盖失败后进入,再放行原名会原地打转直到 attempt 耗尽。
                chosen = dedup_filename(
                    &save_dir,
                    &target_name,
                    &std::collections::HashSet::new(),
                    &avoid,
                    &crate::file_exists::OverwritePolicy::Never,
                )
                .await;
            }
            Err(e) => {
                return Err(DownloadError::Other(format!(
                    "failed to rename {} → {}: {}",
                    temp_path.display(),
                    save_dir.join(&chosen).display(),
                    e
                )));
            }
        }
    };
    drop(publication);
    if let Some(preserve) = preserve_stage {
        *preserve = false;
    }
    // Publish the hash only when the file it describes has been installed.
    if let Some(hash) = staged_hash
        && let Err(error) = p.db.set_task_file_hash(&p.task_id, &hash).await
    {
        crate::logger::report_warning("http-download", "record verified file hash", &error);
    }
    if used_range_restart {
        // The replacement is verified and renamed; the checkpoint path is still guarded.
        if let Err(error) = discard_segment_data(&p.db, &p.task_id, checkpoint_path).await {
            crate::logger::report_warning("http-download", "clean old HTTP checkpoint", &error);
        }
        if let Err(error) = p.db.update_task_progress(&p.task_id, actual_total).await {
            crate::logger::report_warning("http-download", "persist completed restart", &error);
        }
    }
    let finalize_renamed = if chosen == actual_name {
        None
    } else {
        Some(chosen.clone())
    };
    if let Some(name) = &finalize_renamed {
        // rename 成功后落库(对齐 BT 完成路径:先落盘、后更新指针)。落库
        // 失败仅记日志——信号仍会携带新名,UI 与磁盘一致,DB 待下次修正。
        if let Err(e) =
            p.db.update_task_file_info(&p.task_id, name, actual_total)
                .await
        {
            log_info!(
                "[download] task {} failed to persist finalize rename '{}': {}",
                p.task_id,
                name,
                e
            );
        }
    }

    log_info!(
        "[download] task {} renamed {} → {}",
        p.task_id,
        temp_path.display(),
        final_dest.display()
    );

    if p.use_server_time {
        // 单流路径优先用【实际响应】锁存的 Last-Modified：服务器忽略 Range 返回
        // 200 全量时会从头覆盖，此时 probe/DB validator 可能已不属于磁盘内容。
        // 多段成功时 validator 已逐响应校验，probe/DB 值仍然正确。
        //
        // hint 模式（浏览器扩展 takeover，probe 被跳过）下 `resume_last_modified`
        // 恒为空串——do_segment 已把首个响应的 validator 落到 DB（见
        // segment_coordinator::check_cross_segment_validators 调用点），这里回读
        // 补上，否则大文件（走多段）的 use_server_time 会静默退化为本地完成时间
        // （此前只有单流下载受益）。
        let latched = single_result
            .as_ref()
            .and_then(|r| r.latched_last_modified.as_deref())
            .map(str::to_string);
        let last_modified = match latched {
            Some(lm) => lm,
            None if !resume_last_modified.is_empty() => resume_last_modified.clone(),
            None => {
                p.db.get_task_validator(&p.task_id)
                    .await
                    .map(|(_, lm)| lm)
                    .unwrap_or_default()
            }
        };
        apply_server_mtime(&final_dest, &last_modified, &p.task_id).await;
    }

    Ok(HttpOutput {
        total: actual_total,
        renamed: finalize_renamed,
        lease: finalize_lease,
    })
}

// ---------------------------------------------------------------------------
// Multi-segment download (delegates to SegmentCoordinator)
// ---------------------------------------------------------------------------

/// 成功时返回本次下载的【最终有效总大小】（就地扩容 / resume 漂移吸附后可能不同
/// 于入参 `total_bytes`），见 `run_coordinated_download` 的返回值文档。
#[allow(clippy::too_many_arguments)]
async fn download_multi_segment(
    task_id: &str,
    url: &str,
    dest: &Path,
    total_bytes: i64,
    // `total_bytes` 是否为【未经 probe 验证的估计值】（fresh hint 模式）。透传至
    // coordinator → do_segment，决定 Content-Range 分母扩容检查的漂移容差。
    size_is_estimate: bool,
    segment_count: i32,
    nodes: std::sync::Arc<crate::cdn::NodePool>,
    db: &Db,
    progress_tx: &ProgressSender,
    cancel_token: &CancellationToken,
    speed_limiter: &SpeedLimiter,
    spec: &std::sync::Arc<DownloadSpec>,
    sink: &dyn EventSink,
    etag: &str,
    last_modified: &str,
    spawn_gen: i64,
    allow_hint_uncap: bool,
    auto_proxy: Option<std::sync::Arc<crate::auto_proxy::AutoProxyCtx>>,
    multi_nic: Option<std::sync::Arc<crate::multi_nic::MultiNicInput>>,
    peer_source: Option<std::sync::Arc<dyn crate::peer_source::PeerSource>>,
) -> Result<i64, DownloadError> {
    crate::path_guard::ensure_parent(dest).await?;

    // NOTE: total_bytes arriving here is already the *effective* value returned
    // by update_task_file_info_resume — it is consistent with the stored segment
    // boundaries (small CDN drift has been filtered out).  The coordinator's own
    // effective_total_bytes logic (db_total vs probe) provides a second layer of
    // protection.  The pre-check below is therefore intentionally removed: it
    // compared the raw probed total_bytes against segment end_byte, which caused
    // false positives (CDN rounding) that silently wiped all progress.
    //
    // The coordinator itself handles the two genuine cases:
    //   • db_total <= probe_total  → trust DB segments, correct tasks.total_bytes
    //   • db_total >  probe_total  → file genuinely shrank, rebuild segments

    // Delegate to the IDM-style dynamic segment coordinator.
    let mut outcome = crate::segment_coordinator::run_coordinated_download(
        task_id,
        url,
        dest,
        total_bytes,
        size_is_estimate,
        segment_count,
        nodes.clone(),
        db,
        progress_tx,
        cancel_token,
        speed_limiter,
        spec,
        sink,
        etag,
        last_modified,
        crate::segment_coordinator::ReportScope::whole_task(),
        spawn_gen,
        allow_hint_uncap,
        auto_proxy.clone(),
        multi_nic.clone(),
        peer_source,
    )
    .await;
    // 对端的分段已归零，其余进度有效：总大小与 Range 能力都已由刚才的传输证实。
    if let Err(DownloadError::PeerContentRejected { total_bytes }) = outcome {
        // 界面在没有来源归因时读任务事实，其中还是作废前的数值。
        match db.load_task_by_id(task_id).await {
            Ok(Some(task)) => sink.emit(crate::events::EngineEvent::TaskChanged(Box::new(task))),
            Ok(None) => {}
            Err(error) => crate::logger::report_warning(
                "http-download",
                "publish the task after rejecting peer content",
                &error,
            ),
        }
        outcome = crate::segment_coordinator::run_coordinated_download(
            task_id,
            url,
            dest,
            total_bytes,
            false,
            segment_count,
            nodes,
            db,
            progress_tx,
            cancel_token,
            speed_limiter,
            spec,
            sink,
            etag,
            last_modified,
            crate::segment_coordinator::ReportScope::whole_task(),
            spawn_gen,
            allow_hint_uncap,
            auto_proxy,
            multi_nic,
            None,
        )
        .await;
    }
    // A cancelled transfer or a failed replacement can retain bytes committed
    // by individual workers since the last task-level save. A finished transfer
    // can still be paused while its checksum is verified.
    if (matches!(outcome, Ok(_) | Err(DownloadError::Cancelled))
        || (spec.verifies_replacement() && outcome.is_err()))
        && let Err(error) = db
            .sync_task_progress_from_segments(task_id, spawn_gen)
            .await
    {
        crate::logger::report_warning("http-download", "sync retained segment progress", &error);
    }
    outcome
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// 跨模块测试共享：构造带拦截器的最小 `DownloadParams`，以及可编程的 refresh 拦截器。
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use crate::intercept_port::{InterceptStage, InterceptorEntry, TaskInterceptor};
    use crate::job::DownloadParams;

    /// 构造最小 `DownloadParams`（内存库已插入同名任务，进度通道自动排空）。
    pub(crate) async fn params_with_interceptor(
        url: &str,
        interceptor: Arc<dyn TaskInterceptor>,
    ) -> Result<DownloadParams, Box<dyn std::error::Error>> {
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        db.insert_task("t-refresh", url, "f.bin", "", 0, 0, "", "", "", 0)
            .await?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        Ok(DownloadParams {
            spawn_gen: 1,
            unattended: true,
            preprobed: None,
            interceptor,
            connection_cap: 0,
            run_meta: crate::intercept_port::RunMeta::default(),
            auto_proxy: None,
            multi_nic: None,
            peer_source: None,
            task_id: "t-refresh".to_string(),
            url: url.to_string(),
            save_dir: String::new(),
            file_name: "f.bin".to_string(),
            segment_count: 0,
            is_resume: false,
            range_verified: true,
            db,
            client: reqwest::Client::builder().no_proxy().build()?,
            progress_tx: tx.into(),
            cancel_token: tokio_util::sync::CancellationToken::new(),
            sink: Arc::new(crate::NoopSink),
            cookies: String::new(),
            referrer: String::new(),
            speed_limiter: crate::speed_limiter::SpeedLimiter::new(0),
            hint_file_size: 0,
            proxy_config: crate::proxy_config::ProxyConfig::default(),
            selector: Arc::new(crate::NoopSelection),
            checksum: String::new(),
            extra_headers: std::collections::HashMap::new(),
            spec: crate::request_spec::RequestSpec::empty_get(),
            audio_url: None,
            auto_max_connections: 0,
            use_server_time: false,
            overwrite: crate::file_exists::OverwritePolicy::Never,
            ffmpeg_path: None,
            cdn: crate::cdn::CdnTaskInput::default(),
        })
    }

    /// 只声明 `refresh` 阶段的拦截器：第 n 次调用（从 1 起）的返回值由 `reply(n)` 决定，
    /// 并可人为拉长每次调用以暴露并发竞争。
    pub(crate) struct RefreshScript {
        entries: Vec<InterceptorEntry>,
        pub calls: AtomicUsize,
        delay: Duration,
        reply: Box<dyn Fn(usize) -> Option<String> + Send + Sync>,
    }

    impl RefreshScript {
        pub(crate) fn new(
            delay: Duration,
            reply: impl Fn(usize) -> Option<String> + Send + Sync + 'static,
        ) -> Self {
            Self {
                entries: vec![InterceptorEntry {
                    identity: "r@p".to_string(),
                    stages: vec![InterceptStage::Refresh],
                    fail_task: false,
                    ffmpeg_permitted: false,
                }],
                calls: AtomicUsize::new(0),
                delay,
                reply: Box::new(reply),
            }
        }
    }

    #[async_trait::async_trait]
    impl TaskInterceptor for RefreshScript {
        fn entries(&self) -> &[InterceptorEntry] {
            &self.entries
        }

        fn source_url(&self) -> &str {
            "https://example.com/source"
        }

        async fn call(
            &self,
            _identity: &str,
            _stage: InterceptStage,
            _arg_json: String,
            _file_root: Option<crate::intercept_port::FileScope>,
        ) -> Result<Option<String>, String> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            Ok((self.reply)(n))
        }
    }
}

/// 单流续传对异常 Range 响应的处置（本地 HTTP 服务驱动 `download_single`）。
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod single_resume_tests {
    use crate::db::Db;
    use crate::downloader::single::download_single;
    use crate::error::DownloadError;
    use crate::events::{EngineEvent, EventSink};
    use crate::request_spec::RequestSpec;
    use crate::speed_limiter::SpeedLimiter;
    use crate::temp_file_guard::TempFileGuard;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    struct NoopSink;
    impl EventSink for NoopSink {
        fn emit(&self, _event: EngineEvent) {}
    }

    const MIB: usize = 1024 * 1024;

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn response(status: &str, extra: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    /// 每个连接读一个请求，由 `handler(range_start)` 给出完整原始响应。
    async fn spawn_http(handler: impl Fn(Option<usize>) -> Vec<u8> + Send + Sync + 'static) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let text = String::from_utf8_lossy(&buf).to_lowercase();
                    let range_start = text
                        .lines()
                        .find_map(|l| l.strip_prefix("range: bytes="))
                        .and_then(|r| r.split('-').next())
                        .and_then(|n| n.trim().parse::<usize>().ok());
                    if let Err(error) = stream.write_all(&handler(range_start)).await {
                        tracing::debug!(%error, "test HTTP client closed connection");
                    }
                    if let Err(error) = stream.shutdown().await {
                        tracing::debug!(%error, "test HTTP client closed connection");
                    }
                });
            }
        });
        port
    }

    /// 预置 `partial` 字节的临时文件后对 `total` 字节目标发起续传。
    async fn resume(
        port: u16,
        partial: &[u8],
        total: i64,
        is_resume: bool,
    ) -> (Result<(), DownloadError>, Vec<u8>) {
        let dir = std::env::temp_dir().join(format!("fluxdown_single_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir).await.unwrap();
        let dest = dir.join("f.bin.fdownloading");
        std::fs::write(&dest, partial).unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(1024);
        let spec = RequestSpec {
            method: reqwest::Method::GET,
            cookies: String::new(),
            referrer: String::new(),
            extra_headers: std::collections::HashMap::new(),
            body: None,
            ..Default::default()
        };
        let res = download_single(
            "t1",
            &format!("http://127.0.0.1:{port}/f.bin"),
            &dest,
            total,
            true,
            &client,
            &db,
            &NoopSink,
            &tx.clone().into(),
            &CancellationToken::new(),
            &SpeedLimiter::new(0),
            &crate::http_exchange::DownloadSpec::new(spec),
            "",
            "",
            is_resume,
        )
        .await
        .map(|_| ());
        let on_disk = std::fs::read(&dest).unwrap();
        drop(db);
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "test directory cleanup failed");
        }
        (res, on_disk)
    }

    // The persistence fault, worker exit and queue drain share one engine lifetime.
    #[tokio::test]
    async fn completion_persistence_failure_publishes_error_and_drains_queue()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_completion_failure_{}",
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir).await?;
        // Both transfers must exercise publication followed by a rejected completion write.
        let default_dir = dir.join("default");
        tokio::fs::create_dir(&default_dir).await?;
        let db_url = crate::db::sqlite_url(&dir.join("completion.db"));
        let port = spawn_http(|_| response("200 OK", "", b"completed-file")).await;
        let mut engine = crate::Engine::new(
            crate::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: default_dir.to_string_lossy().into_owned(),
                app_data_dir: dir.to_string_lossy().into_owned(),
                bt_config: crate::bt_config::BtConfig::default(),
                proxy_config: crate::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: Some(db_url.clone()),
            },
            Arc::new(NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .await?;
        let injector = sqlx::AnyPool::connect(&db_url).await?;
        sqlx::query("CREATE TRIGGER reject_completion BEFORE UPDATE OF status ON tasks WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'completion write rejected'); END")
            .execute(&injector).await?;
        let mut done_rx = engine.manager.take_done_rx().expect("done receiver");
        let mut progress_rx = engine
            .manager
            .take_progress_rx()
            .expect("progress receiver");
        let mut ids = Vec::new();
        for file_name in ["first.bin", "next.bin"] {
            ids.push(
                engine
                    .manager
                    .create_task(crate::download_manager::NewTaskSpec {
                        url: format!("http://127.0.0.1:{port}/{file_name}"),
                        save_dir: dir.to_string_lossy().into_owned(),
                        file_name: file_name.to_owned(),
                        segments: 1,
                        ..Default::default()
                    })
                    .await
                    .expect("create HTTP task"),
            );
        }
        // 写库被拒会先有限重试，期间槽位已让给下一条；两条都要落到失败。
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                let done = done_rx.recv().await.expect("worker reports completion");
                engine.manager.on_task_done(done).await;
                let tasks = engine.db.load_all_tasks().await.expect("load tasks");
                if tasks.iter().all(|task| task.status == 4) {
                    break;
                }
            }
        })
        .await?;
        for (id, file_name) in ids.iter().zip(["first.bin", "next.bin"]) {
            let task = engine.db.load_task_by_id(id).await?.expect("task remains");
            assert_eq!(task.status, 4, "worker exit must not leave a running row");
            assert!(task.error_message.contains("completion write rejected"));
            assert_eq!(
                tokio::fs::read(dir.join(file_name)).await?,
                b"completed-file"
            );
        }
        let mut error_ids = std::collections::HashSet::new();
        while let Ok(progress) = progress_rx.try_recv() {
            assert_ne!(
                progress.status, 3,
                "failed persistence must not publish success"
            );
            if progress.status == 4 {
                assert!(progress.error_message.contains("completion write rejected"));
                error_ids.insert(progress.task_id);
            }
        }
        assert_eq!(error_ids, ids.into_iter().collect());
        engine.manager.shutdown().await;
        injector.close().await;
        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "test directory cleanup failed");
        }
        Ok(())
    }

    /// 外部捕获的分类路由：名字已知时建任务即落进分类目录；URL 末段没有扩展名（扩展名
    /// 在查询参数里）时先留在基准目录，完成前按响应推断出的最终文件名把产物移入命中分类
    /// 的目录，任务记录随之指向新位置。
    #[tokio::test]
    async fn category_route_follows_initial_and_final_file_names()
    -> Result<(), Box<dyn std::error::Error>> {
        const INITIAL_BODY: &[u8] = b"\xFF\xD8\xFF\xE0category-route-jpeg-abc";
        const HINTED_BODY: &[u8] = b"\xFF\xD8\xFF\xE0category-route-jpeg-def";
        let dir =
            std::env::temp_dir().join(format!("fluxdown_category_route_{}", uuid::Uuid::new_v4()));
        let base = dir.join("base");
        let pictures = dir.join("pictures");
        tokio::fs::create_dir_all(&base).await?;
        let base_dir = base.to_string_lossy().into_owned();
        let pictures_dir = pictures.to_string_lossy().into_owned();
        let initial_port =
            spawn_http(|_| response("200 OK", "Content-Type: image/jpeg\r\n", INITIAL_BODY)).await;
        let hinted_port =
            spawn_http(|_| response("200 OK", "Content-Type: image/jpeg\r\n", HINTED_BODY)).await;
        let mut engine = crate::Engine::new(
            crate::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: base_dir.clone(),
                app_data_dir: dir.to_string_lossy().into_owned(),
                bt_config: crate::bt_config::BtConfig::default(),
                proxy_config: crate::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: Some(format!(
                    "sqlite:{}?mode=rwc",
                    dir.join("route.db").to_string_lossy().replace('\\', "/")
                )),
            },
            Arc::new(NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .await?;
        let mut done_rx = engine.manager.take_done_rx().expect("done receiver");
        let route = crate::category_route::CategoryRoute {
            rules: vec![crate::category_route::CategoryRule {
                match_mode: "extension".to_owned(),
                extensions: vec!["jpg".to_owned()],
                save_dir: pictures_dir.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let known = engine
            .manager
            .create_task(crate::download_manager::NewTaskSpec {
                url: format!("http://127.0.0.1:{initial_port}/photo.JPG"),
                save_dir: base_dir.clone(),
                start_paused: true,
                category_route: Some(route.clone()),
                ..Default::default()
            })
            .await
            .expect("create named task");
        let known = engine
            .db
            .load_task_by_id(&known)
            .await?
            .expect("named task");
        assert_eq!(known.save_dir, pictures_dir);

        // 无 hint：开始下载前的探测拿到 `image/jpeg`，写盘前即改选分类目录；
        // 有 hint（扩展给了大小）：不探测，完成时按实际响应精修出 `.jpg` 后移入。
        for (name, port, hint, body) in [
            ("abc", initial_port, 0, INITIAL_BODY),
            ("def", hinted_port, HINTED_BODY.len() as i64, HINTED_BODY),
        ] {
            let id = engine
                .manager
                .create_task(crate::download_manager::NewTaskSpec {
                    url: format!("http://127.0.0.1:{port}/media/{name}?format=jpg&name=orig"),
                    save_dir: base_dir.clone(),
                    segments: 1,
                    hint_file_size: hint,
                    category_route: Some(route.clone()),
                    ..Default::default()
                })
                .await
                .expect("create unnamed task");
            let created = engine.db.load_task_by_id(&id).await?.expect("unnamed task");
            assert_eq!(created.save_dir, base_dir);
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let done = done_rx.recv().await.expect("worker reports completion");
                    assert_eq!(done.task_id, id);
                    let finished = matches!(
                        done.phase,
                        crate::download_manager::TaskDonePhase::Finished(_)
                    );
                    engine.manager.on_task_done(done).await;
                    if finished {
                        break;
                    }
                }
            })
            .await?;
            let task = engine.db.load_task_by_id(&id).await?.expect("task remains");
            assert_eq!(task.status, 3, "{name}: {}", task.error_message);
            assert_eq!(task.save_dir, pictures_dir, "{name}");
            assert_eq!(task.file_name, format!("{name}.jpg"));
            assert_eq!(tokio::fs::read(pictures.join(&task.file_name)).await?, body);
            assert!(!tokio::fs::try_exists(base.join(&task.file_name)).await?);
        }

        engine.manager.shutdown().await;
        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "test directory cleanup failed");
        }
        Ok(())
    }

    #[tokio::test]
    async fn refined_http_output_cannot_be_overwritten_before_category_routing()
    -> Result<(), Box<dyn std::error::Error>> {
        const JPEG: &[u8] = b"\xff\xd8\xff\xe0category route payload";
        let port = spawn_http(|_| response("200 OK", "Content-Type: image/jpeg\r\n", JPEG)).await;
        let root =
            std::env::temp_dir().join(format!("fluxdown-route-lease-{}", uuid::Uuid::new_v4()));
        let base = root.join("base");
        let pictures = root.join("pictures");
        let mut params = super::test_support::params_with_interceptor(
            &format!("http://127.0.0.1:{port}/photo"),
            crate::intercept::noop(),
        )
        .await?;
        params.save_dir = base.to_string_lossy().into_owned();
        params.file_name = "photo".into();
        params.hint_file_size = JPEG.len() as i64;
        params.segment_count = 1;
        params.db.update_task_status(&params.task_id, 1, "").await?;
        params
            .db
            .set_task_location(&params.task_id, &params.save_dir, &params.file_name)
            .await?;
        let route = crate::category_route::CategoryRoute {
            base_dir: params.save_dir.clone(),
            rules: vec![crate::category_route::CategoryRule {
                match_mode: "extension".into(),
                extensions: vec!["jpg".into()],
                save_dir: pictures.to_string_lossy().into_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        params
            .db
            .set_task_category_route(&params.task_id, &route.to_column()?)
            .await?;

        let output = super::run_download_inner(&mut params, None, false, &mut None, None).await?;
        assert_eq!(output.renamed.as_deref(), Some("photo.jpg"));
        let path = base.join("photo.jpg");
        let error = super::ReusePublication::lock(&params.db)
            .await
            .remove_unlinked_file(&path)
            .await
            .expect_err("another publisher cannot take the refined name before routing");
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);

        crate::category_route::finalize_output(
            &params,
            crate::url_kind::ProtocolKind::Http,
            output.lease,
        )
        .await?;
        let task = params.db.load_task_by_id(&params.task_id).await?.unwrap();
        assert_eq!(std::path::Path::new(&task.save_dir), pictures);
        assert_eq!(tokio::fs::read(pictures.join(task.file_name)).await?, JPEG);
        assert!(!path.exists());
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[derive(Default)]
    struct Completions(std::sync::Mutex<Vec<crate::peer_source::PeerQuery>>);

    #[async_trait::async_trait]
    impl crate::peer_source::PeerSource for Completions {
        async fn open(
            &self,
            _: crate::peer_source::PeerQuery,
        ) -> Option<Arc<dyn crate::peer_source::PeerFile>> {
            None
        }

        fn completed(&self, query: crate::peer_source::PeerQuery, peer_bytes: u64) {
            assert_eq!(peer_bytes, 0);
            self.0.lock().unwrap().push(query);
        }

        fn finished(&self, _: &str, _: &std::path::Path) {}
    }

    /// 源站不支持 Range 或用户限定单连接时不经过分段协调器，同样要让数据源知道。
    #[tokio::test]
    async fn a_download_over_one_connection_reports_its_origin()
    -> Result<(), Box<dyn std::error::Error>> {
        let body = Arc::new(vec![7_u8; 300_000]);
        for (hint, cookies, reported) in [(0, "", true), (300_000, "", true), (0, "a=1", false)] {
            let server = spawn_logging_server(body.clone(), false, "ETag: \"v1\"\r\n").await;
            let root =
                std::env::temp_dir().join(format!("fluxdown-origin-{}", uuid::Uuid::new_v4()));
            let url = format!("http://127.0.0.1:{}/f.bin", server.port);
            let mut params =
                super::test_support::params_with_interceptor(&url, crate::intercept::noop())
                    .await?;
            params.save_dir = root.to_string_lossy().into_owned();
            params.hint_file_size = hint;
            params.segment_count = 1;
            params.spec.cookies = cookies.into();
            let source = Arc::new(Completions::default());
            params.peer_source = Some(source.clone());
            super::run_download_inner(&mut params, None, false, &mut None, None).await?;
            let seen = std::mem::take(&mut *source.0.lock().unwrap());
            let expected = crate::peer_source::PeerQuery {
                task_id: params.task_id.clone(),
                url: url.clone(),
                total_bytes: 300_000,
                etag: "\"v1\"".into(),
                last_modified: String::new(),
                route: vec![crate::peer_source::OriginHop {
                    url,
                    address: Some(std::net::Ipv4Addr::LOCALHOST.into()),
                }],
            };
            assert_eq!(seen, if reported { vec![expected] } else { Vec::new() });
            tokio::fs::remove_dir_all(root).await?;
        }
        Ok(())
    }

    /// `(method, Range 头)`。
    type RequestRecord = (String, Option<String>);

    /// 记录每个请求 `(method, Range)` 的测试服务器。`one_time` 时只有第一个请求（任意
    /// method）能拿到文件，之后一律 403；否则是正常的 Range 服务器（HEAD / 206 / 200）。
    /// 响应体按块限速写出，让首条连接在升级多段前不会瞬间跑完。
    struct LoggingServer {
        port: u16,
        log: Arc<std::sync::Mutex<Vec<RequestRecord>>>,
    }

    impl LoggingServer {
        fn requests(&self) -> Vec<RequestRecord> {
            self.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    async fn spawn_logging_server(
        body: Arc<Vec<u8>>,
        one_time: bool,
        extra_headers: &'static str,
    ) -> LoggingServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let served_log = log.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let body = body.clone();
                let log = served_log.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let method = text.split_whitespace().next().unwrap_or("").to_owned();
                    let range = text.lines().find_map(|l| {
                        let (name, value) = l.split_once(':')?;
                        name.eq_ignore_ascii_case("range")
                            .then(|| value.trim().to_owned())
                    });
                    let first = {
                        let mut log = log
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        log.push((method.clone(), range.clone()));
                        log.len() == 1
                    };
                    let head = if one_time && !first {
                        b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    } else if let Some((start, end)) = range.as_deref().and_then(|r| {
                        let (s, e) = r.strip_prefix("bytes=")?.split_once('-')?;
                        let start = s.parse::<usize>().ok()?;
                        let end = e
                            .parse::<usize>()
                            .map_or(body.len() - 1, |end| end.min(body.len() - 1));
                        Some((start, end))
                    }) {
                        let payload = &body[start..=end];
                        let mut out = format!(
                            "HTTP/1.1 206 Partial Content\r\n{extra_headers}Accept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len(),
                            payload.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(payload);
                        out
                    } else {
                        let mut out = format!(
                            "HTTP/1.1 200 OK\r\n{extra_headers}Accept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        if method != "HEAD" {
                            out.extend_from_slice(&body);
                        }
                        out
                    };
                    // 头部（到第一个空行）立即发出，其后的 body 分块限速。
                    let split = head
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map_or(head.len(), |p| p + 4);
                    if stream.write_all(&head[..split]).await.is_err() {
                        return;
                    }
                    for chunk in head[split..].chunks(256 * 1024) {
                        if stream.write_all(chunk).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    if let Err(error) = stream.shutdown().await {
                        tracing::debug!(%error, "test HTTP client closed connection");
                    }
                });
            }
        });
        LoggingServer { port, log }
    }

    async fn route_test_engine(
        dir: &std::path::Path,
        default_dir: &str,
    ) -> Result<crate::Engine, Box<dyn std::error::Error>> {
        Ok(crate::Engine::new(
            crate::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: default_dir.to_owned(),
                app_data_dir: dir.to_string_lossy().into_owned(),
                bt_config: crate::bt_config::BtConfig::default(),
                proxy_config: crate::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.to_path_buf()),
                database_url: Some(crate::db::sqlite_url(&dir.join("held.db"))),
            },
            Arc::new(NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .await?)
    }

    /// 服务器接了连接却一直不应答：暂停要立刻生效，不能等探测超时。
    #[tokio::test]
    async fn cancelling_does_not_wait_for_a_silent_server() -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/silent.bin", listener.local_addr()?);
        let params = super::test_support::params_with_interceptor(&url, crate::intercept::noop())
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let cancel = params.cancel_token.clone();
        let run = tokio::spawn(super::run_download(params));
        let _connection = listener.accept().await?;
        cancel.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(5), run).await??;
        Ok(())
    }

    /// 一次性 URL（只有第一个请求有效）：fresh、无 hint 的任务只发一个 GET，其响应既给出
    /// 文件名（Content-Disposition）又成为数据连接——单流与多段（升级被拒后）都要下完整。
    #[tokio::test]
    async fn one_time_url_is_downloaded_from_the_single_probe_get()
    -> Result<(), Box<dyn std::error::Error>> {
        let body = Arc::new(data(3 * MIB));
        for segments in [1, 4] {
            let dir =
                std::env::temp_dir().join(format!("fluxdown_one_time_{}", uuid::Uuid::new_v4()));
            let base = dir.join("base");
            tokio::fs::create_dir_all(&base).await?;
            let base_dir = base.to_string_lossy().into_owned();
            let server = spawn_logging_server(
                body.clone(),
                true,
                "Content-Disposition: attachment; filename=\"bundle.zip\"\r\nContent-Type: application/zip\r\n",
            )
            .await;
            let mut engine = route_test_engine(&dir, &base_dir).await?;
            let mut done_rx = engine.manager.take_done_rx().expect("done receiver");
            let id = engine
                .manager
                .create_task(crate::download_manager::NewTaskSpec {
                    url: format!("http://127.0.0.1:{}/dl?token=once", server.port),
                    save_dir: base_dir.clone(),
                    segments,
                    ..Default::default()
                })
                .await
                .expect("create one-time task");
            let done = tokio::time::timeout(std::time::Duration::from_secs(30), done_rx.recv())
                .await?
                .expect("worker reports completion");
            assert_eq!(done.task_id, id);
            engine.manager.on_task_done(done).await;
            let task = engine.db.load_task_by_id(&id).await?.expect("task remains");
            assert_eq!(
                task.status, 3,
                "segments={segments}: {}",
                task.error_message
            );
            assert_eq!(task.file_name, "bundle.zip", "segments={segments}");
            assert_eq!(
                tokio::fs::read(base.join("bundle.zip")).await?,
                *body,
                "segments={segments}"
            );
            let requests = server.requests();
            assert_eq!(
                requests.first(),
                Some(&("GET".to_owned(), None)),
                "segments={segments}: the first request must be the plain data GET: {requests:?}"
            );
            assert!(
                requests.iter().all(|(method, _)| method == "GET"),
                "segments={segments}: no HEAD may be sent: {requests:?}"
            );
            if segments == 1 {
                assert_eq!(requests.len(), 1, "single stream sends exactly one request");
            }
            engine.manager.shutdown().await;
            drop(engine);
            if let Err(error) = tokio::fs::remove_dir_all(&dir).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%error, "test directory cleanup failed");
            }
        }
        Ok(())
    }

    /// 一次性 URL + 分类路由：分类按首响应的 Content-Disposition 扩展名命中，任务一开始就
    /// 落进分类目录，且整个过程只发了那一个 GET。
    #[tokio::test]
    async fn one_time_url_routes_by_content_disposition_name()
    -> Result<(), Box<dyn std::error::Error>> {
        let body = Arc::new(data(2 * MIB));
        let dir = std::env::temp_dir().join(format!("fluxdown_one_time_{}", uuid::Uuid::new_v4()));
        let base = dir.join("base");
        let archives = dir.join("archives");
        tokio::fs::create_dir_all(&base).await?;
        let base_dir = base.to_string_lossy().into_owned();
        let archives_dir = archives.to_string_lossy().into_owned();
        let server = spawn_logging_server(
            body.clone(),
            true,
            "Content-Disposition: attachment; filename=\"bundle.zip\"\r\nContent-Type: application/octet-stream\r\n",
        )
        .await;
        let mut engine = route_test_engine(&dir, &base_dir).await?;
        let mut done_rx = engine.manager.take_done_rx().expect("done receiver");
        let id = engine
            .manager
            .create_task(crate::download_manager::NewTaskSpec {
                url: format!("http://127.0.0.1:{}/dl?token=once", server.port),
                save_dir: base_dir.clone(),
                segments: 1,
                category_route: Some(crate::category_route::CategoryRoute {
                    rules: vec![crate::category_route::CategoryRule {
                        match_mode: "extension".to_owned(),
                        extensions: vec!["zip".to_owned()],
                        save_dir: archives_dir.clone(),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .expect("create one-time routed task");
        let done = tokio::time::timeout(std::time::Duration::from_secs(30), done_rx.recv())
            .await?
            .expect("worker reports completion");
        assert_eq!(done.task_id, id);
        engine.manager.on_task_done(done).await;
        let task = engine.db.load_task_by_id(&id).await?.expect("task remains");
        assert_eq!(task.status, 3, "{}", task.error_message);
        assert_eq!(task.save_dir, archives_dir);
        assert_eq!(task.file_name, "bundle.zip");
        assert_eq!(tokio::fs::read(archives.join("bundle.zip")).await?, *body);
        assert!(!tokio::fs::try_exists(base.join("bundle.zip")).await?);
        assert_eq!(server.requests(), vec![("GET".to_owned(), None)]);
        engine.manager.shutdown().await;
        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "test directory cleanup failed");
        }
        Ok(())
    }

    /// 正常 Range 服务器：fresh hint-0 任务仍升级为多段——恰好一个无 Range 的 GET 起步，
    /// 随后出现 `bytes=N-…` 的并发 Range 请求；全程没有 HEAD 与 `bytes=0-0`。
    #[tokio::test]
    async fn range_server_upgrades_single_probe_get_to_multi_segment()
    -> Result<(), Box<dyn std::error::Error>> {
        let body = Arc::new(data(16 * MIB));
        let dir = std::env::temp_dir().join(format!("fluxdown_upgrade_{}", uuid::Uuid::new_v4()));
        let base = dir.join("base");
        tokio::fs::create_dir_all(&base).await?;
        let base_dir = base.to_string_lossy().into_owned();
        let server = spawn_logging_server(body.clone(), false, "").await;
        let mut engine = route_test_engine(&dir, &base_dir).await?;
        let mut done_rx = engine.manager.take_done_rx().expect("done receiver");
        let id = engine
            .manager
            .create_task(crate::download_manager::NewTaskSpec {
                url: format!("http://127.0.0.1:{}/big.bin", server.port),
                save_dir: base_dir.clone(),
                segments: 4,
                ..Default::default()
            })
            .await
            .expect("create task");
        let done = tokio::time::timeout(std::time::Duration::from_secs(60), done_rx.recv())
            .await?
            .expect("worker reports completion");
        assert_eq!(done.task_id, id);
        engine.manager.on_task_done(done).await;
        let task = engine.db.load_task_by_id(&id).await?.expect("task remains");
        assert_eq!(task.status, 3, "{}", task.error_message);
        assert_eq!(tokio::fs::read(base.join("big.bin")).await?, *body);
        let requests = server.requests();
        assert!(
            requests.iter().all(|(method, _)| method == "GET"),
            "no HEAD may be sent: {requests:?}"
        );
        assert_eq!(
            requests.iter().filter(|(_, range)| range.is_none()).count(),
            1,
            "exactly one plain GET: {requests:?}"
        );
        assert!(
            requests
                .iter()
                .all(|(_, range)| range.as_deref() != Some("bytes=0-0")),
            "no bytes=0-0 probe: {requests:?}"
        );
        assert!(
            requests
                .iter()
                .filter(|(_, range)| range.as_deref().is_some_and(|r| !r.starts_with("bytes=0-")))
                .count()
                >= 1,
            "expected upgraded Range requests: {requests:?}"
        );
        engine.manager.shutdown().await;
        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "test directory cleanup failed");
        }
        Ok(())
    }

    /// hint 模式（扩展给了大小、跳过探测）下首个真实下载请求撞上 Cloudflare 式
    /// 404 质询：必须换中性 UA 重发并完成下载；切换对其后所有请求生效（整个任务只
    /// 被质询一次），并落库供续传沿用。单流与多段两条路径都要覆盖。
    #[tokio::test]
    async fn hint_mode_download_escapes_bot_challenge_once_and_persists_neutral_ua()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/141.0.0.0";
        let body = Arc::new(data(4 * MIB));
        // 被拒的两种形态：带 cf-mitigated 的 404 质询；无质询头的普通 403（fontmeme）。
        let variants = [
            ("404 Not Found", "cf-mitigated: challenge\r\n"),
            ("403 Forbidden", ""),
        ];
        for (segments, (reject_status, reject_headers)) in
            [4, 1].into_iter().flat_map(|n| variants.map(|v| (n, v)))
        {
            let challenged = Arc::new(AtomicUsize::new(0));
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let port = listener.local_addr()?.port();
            {
                let challenged = challenged.clone();
                let body = body.clone();
                tokio::spawn(async move {
                    while let Ok((mut stream, _)) = listener.accept().await {
                        let challenged = challenged.clone();
                        let body = body.clone();
                        tokio::spawn(async move {
                            let mut buf = Vec::new();
                            let mut tmp = [0u8; 1024];
                            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                let n = stream.read(&mut tmp).await.unwrap_or(0);
                                if n == 0 {
                                    return;
                                }
                                buf.extend_from_slice(&tmp[..n]);
                            }
                            let text = String::from_utf8_lossy(&buf).to_lowercase();
                            let browser = text
                                .lines()
                                .any(|l| l.starts_with("user-agent:") && l.contains("mozilla"));
                            let range = text
                                .lines()
                                .find_map(|l| l.strip_prefix("range: bytes="))
                                .and_then(|r| r.trim().split_once('-'))
                                .and_then(|(s, e)| {
                                    let start = s.parse::<usize>().ok()?;
                                    let end = e
                                        .parse::<usize>()
                                        .map_or(body.len() - 1, |end| end.min(body.len() - 1));
                                    Some((start, end))
                                });
                            let resp = if browser {
                                challenged.fetch_add(1, Ordering::SeqCst);
                                response(reject_status, reject_headers, b"")
                            } else if let Some((start, end)) = range {
                                response(
                                    "206 Partial Content",
                                    &format!(
                                        "Accept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\n",
                                        body.len()
                                    ),
                                    &body[start..=end],
                                )
                            } else {
                                response("200 OK", "Accept-Ranges: bytes\r\n", &body)
                            };
                            if let Err(error) = stream.write_all(&resp).await {
                                tracing::debug!(%error, "test HTTP client closed connection");
                            }
                            if let Err(error) = stream.shutdown().await {
                                tracing::debug!(%error, "test HTTP client closed connection");
                            }
                        });
                    }
                });
            }

            let dir = std::env::temp_dir()
                .join(format!("fluxdown_hint_challenge_{}", uuid::Uuid::new_v4()));
            tokio::fs::create_dir_all(&dir).await?;
            let mut engine = crate::Engine::new(
                crate::EngineConfig {
                    max_concurrent: 1,
                    speed_limit_bps: 0,
                    upload_limit_bps: 0,
                    default_save_dir: dir.to_string_lossy().into_owned(),
                    app_data_dir: dir.to_string_lossy().into_owned(),
                    bt_config: crate::bt_config::BtConfig::default(),
                    proxy_config: crate::proxy_config::ProxyConfig::default(),
                    user_agent: String::new(),
                    data_dir_override: Some(dir.clone()),
                    database_url: None,
                },
                Arc::new(NoopSink),
                Arc::new(crate::NoopSelection),
            )
            .await?;
            let mut done_rx = engine.manager.take_done_rx().expect("done receiver");
            let progress_rx = engine
                .manager
                .take_progress_rx()
                .expect("progress receiver");
            let reporter = tokio::spawn(crate::download_manager::progress_reporter(
                progress_rx,
                engine.db.clone(),
                engine.activity_sink.clone(),
            ));
            // 任务级浏览器 UA（Chrome 预设）+ 扩展转发的浏览器 UA：最坏组合。
            let mut headers = std::collections::HashMap::new();
            headers.insert("User-Agent".to_string(), BROWSER_UA.to_string());
            let id = engine
                .manager
                .create_task(crate::download_manager::NewTaskSpec {
                    url: format!("http://127.0.0.1:{port}/Rider.exe"),
                    save_dir: dir.to_string_lossy().into_owned(),
                    file_name: "Rider.exe".to_owned(),
                    segments,
                    user_agent: BROWSER_UA.to_owned(),
                    extra_headers: headers,
                    hint_file_size: body.len() as i64,
                    ..Default::default()
                })
                .await
                .expect("create HTTP task");
            let done = tokio::time::timeout(std::time::Duration::from_secs(20), done_rx.recv())
                .await?
                .expect("worker reports completion");
            engine.manager.on_task_done(done).await;

            let task = engine.db.load_task_by_id(&id).await?.expect("task remains");
            assert_eq!(
                task.status, 3,
                "segments={segments}: {}",
                task.error_message
            );
            assert_eq!(tokio::fs::read(dir.join("Rider.exe")).await?, *body);
            assert_eq!(
                challenged.load(Ordering::SeqCst),
                1,
                "segments={segments} {reject_status}: neutral UA must stick for every later request"
            );
            let (_, _, headers_json) = engine
                .db
                .load_task_request_context(&id)
                .await?
                .expect("request context");
            let persisted: std::collections::HashMap<String, String> =
                serde_json::from_str(&headers_json)?;
            let ua: Vec<_> = persisted
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(ua, [crate::http_client::DEFAULT_UA], "segments={segments}");

            engine.manager.shutdown().await;
            reporter.abort();
            drop(engine);
            if let Err(error) = tokio::fs::remove_dir_all(&dir).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%error, "test directory cleanup failed");
            }
        }
        Ok(())
    }

    /// 无质询头 403 换中性 UA 的触发门槛、「2xx 才落库」与重发上限（含刷新把 current
    /// 换回非中性身份的竞态：不得对同一非中性身份无限重发）。
    #[tokio::test]
    async fn plain_403_switch_is_gated_persists_after_success_and_terminates() {
        const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/141.0.0.0";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let text = String::from_utf8_lossy(&buf[..n]).to_string();
                    let resp = if text.contains(" /ok ") {
                        response("200 OK", "", b"ok")
                    } else if text.contains(" /limited ") {
                        response("429 Too Many Requests", "", b"")
                    } else if text.contains(" /challenge ") {
                        response("403 Forbidden", "cf-mitigated: challenge\r\n", b"")
                    } else {
                        response("403 Forbidden", "", b"")
                    };
                    if let Err(error) = stream.write_all(&resp).await {
                        tracing::debug!(%error, "test HTTP client closed connection");
                    }
                    if let Err(error) = stream.shutdown().await {
                        tracing::debug!(%error, "test HTTP client closed connection");
                    }
                });
            }
        });
        let client = reqwest::Client::new();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        db.insert_task("t", "http://127.0.0.1/f", "f.bin", "", 1, 0, "", "", "", 1)
            .await
            .unwrap();
        db.set_task_request_context("t", "", "", &format!(r#"{{"User-Agent":"{BROWSER}"}}"#))
            .await
            .unwrap();
        let persisted_ua = || async {
            let (_, _, json) = db.load_task_request_context("t").await.unwrap().unwrap();
            let h: std::collections::HashMap<String, String> = serde_json::from_str(&json).unwrap();
            h.get("User-Agent").cloned().unwrap_or_default()
        };
        async fn get(
            client: &reqwest::Client,
            port: u16,
            path: &str,
            spec: &crate::request_spec::RequestSpec,
        ) -> Result<reqwest::Response, DownloadError> {
            crate::http_exchange::build_request(
                client,
                &format!("http://127.0.0.1:{port}{path}"),
                reqwest::Method::GET,
                spec,
            )
            .send()
            .await
        }
        let mut browser = crate::request_spec::RequestSpec::empty_get();
        browser
            .extra_headers
            .insert("User-Agent".to_string(), BROWSER.to_string());
        let hinted =
            || crate::http_exchange::DownloadSpec::new(browser.clone()).with_probe_skipped(true);
        let trace = crate::http_request::RequestTrace::default();

        // 不触发：未跳过探测 / 429 / POST / 锁定 UA / 无非中性 UA。
        let resp = get(&client, port, "/deny", &browser).await.unwrap();
        let not_hinted = crate::http_exchange::DownloadSpec::new(browser.clone());
        assert!(
            not_hinted
                .escape_bot_challenge(&browser, &resp, &trace, &db, "t")
                .await
                .is_none()
        );
        let limited = get(&client, port, "/limited", &browser).await.unwrap();
        assert!(
            hinted()
                .escape_bot_challenge(&browser, &limited, &trace, &db, "t")
                .await
                .is_none()
        );
        let mut post = browser.clone();
        post.method = reqwest::Method::POST;
        assert!(
            hinted()
                .escape_bot_challenge(&post, &resp, &trace, &db, "t")
                .await
                .is_none()
        );
        let mut pinned = browser.clone();
        pinned.pins.user_agent = true;
        assert!(
            hinted()
                .escape_bot_challenge(&pinned, &resp, &trace, &db, "t")
                .await
                .is_none()
        );
        let bare = crate::request_spec::RequestSpec::empty_get();
        assert!(
            hinted()
                .escape_bot_challenge(&bare, &resp, &trace, &db, "t")
                .await
                .is_none()
        );
        // 已见 2xx 之后的 403（如拒绝多连接）不是 UA 问题。
        let after_success = hinted();
        after_success.confirm(&after_success.current());
        assert!(
            after_success
                .escape_bot_challenge(&browser, &resp, &trace, &db, "t")
                .await
                .is_none()
        );

        // 插件替换请求头且不含 UA：捕获的浏览器 UA 只经 client 发出，跳过探测与否都要切换。
        let mut replaced = crate::request_spec::RequestSpec::empty_get();
        replaced.initial_captured_user_agent = true;
        replaced.explicit_user_agent = true;
        for probe_skipped in [true, false] {
            let spec = crate::http_exchange::DownloadSpec::new(replaced.clone())
                .with_probe_skipped(probe_skipped);
            let used = spec.current();
            let neutral = spec
                .escape_bot_challenge(&used, &resp, &trace, &db, "t")
                .await
                .expect("captured UA sent by the client switches");
            assert!(crate::http_exchange::has_neutral_ua(&neutral));
            assert_eq!(
                persisted_ua().await,
                BROWSER,
                "not persisted before success"
            );
            assert!(
                spec.escape_bot_challenge(&neutral, &resp, &trace, &db, "t")
                    .await
                    .is_none(),
                "a request switches UA at most once"
            );
            spec.confirm(&neutral);
            spec.persist_confirmed_ua(&neutral, &db, "t").await;
            assert_eq!(persisted_ua().await, crate::http_client::DEFAULT_UA);
            db.set_task_request_context("t", "", "", &format!(r#"{{"User-Agent":"{BROWSER}"}}"#))
                .await
                .unwrap();
        }
        // 插件移除了 UA（固定）时，client 不再发出捕获值，不切换。
        let mut removed = replaced;
        removed.pins.user_agent = true;
        assert!(
            hinted()
                .escape_bot_challenge(&removed, &resp, &trace, &db, "t")
                .await
                .is_none()
        );

        // 触发：切换只改内存，重发失败不落库；重发 2xx 才落库。
        let spec = hinted();
        let used = spec.current();
        let neutral = spec
            .escape_bot_challenge(&used, &resp, &trace, &db, "t")
            .await
            .expect("browser UA 403 switches");
        assert!(crate::http_exchange::has_neutral_ua(&neutral));
        assert_eq!(
            persisted_ua().await,
            BROWSER,
            "not persisted before success"
        );
        let still_denied = get(&client, port, "/deny", &neutral).await.unwrap();
        assert!(
            spec.escape_bot_challenge(&neutral, &still_denied, &trace, &db, "t")
                .await
                .is_none(),
            "a request switches UA at most once"
        );
        assert_eq!(
            persisted_ua().await,
            BROWSER,
            "failed retry keeps the captured UA"
        );
        let ok = get(&client, port, "/ok", &neutral).await.unwrap();
        assert!(ok.status().is_success());
        spec.confirm(&neutral);
        spec.persist_confirmed_ua(&neutral, &db, "t").await;
        assert_eq!(persisted_ua().await, crate::http_client::DEFAULT_UA);

        // 竞态：切换后另一路用切换前的浏览器身份被拒并刷新：基线的「used 已不是 current
        // 就直接返回 current」让它拿到已切换的中性身份，质询随后不再重发。
        use super::test_support::RefreshScript;
        let script = Arc::new(RefreshScript::new(std::time::Duration::ZERO, |_| {
            Some(r#"{"setHeaders":{"X-Token":"tok"}}"#.to_string())
        }));
        let params = super::test_support::params_with_interceptor(
            "http://127.0.0.1:1/f.bin",
            script as Arc<dyn crate::intercept_port::TaskInterceptor>,
        )
        .await
        .unwrap();
        let spec = crate::http_exchange::DownloadSpec::new(browser.clone())
            .with_probe_skipped(true)
            .with_refresher(crate::intercept::Refresher::for_params(
                &params,
                crate::url_kind::ProtocolKind::Http,
            ));
        let before = spec.current();
        let challenge = get(&client, port, "/challenge", &browser).await.unwrap();
        assert!(
            spec.escape_bot_challenge(&before, &challenge, &trace, &db, "t")
                .await
                .is_some()
        );
        let fresh = spec
            .refresh_after_rejection(&before, reqwest::StatusCode::UNAUTHORIZED, None)
            .await
            .unwrap()
            .expect("refresh");
        assert!(crate::http_exchange::has_neutral_ua(&fresh));
        let challenge = get(&client, port, "/challenge", &fresh).await.unwrap();
        assert!(
            spec.escape_bot_challenge(&fresh, &challenge, &trace, &db, "t")
                .await
                .is_none(),
            "an already neutral request is never resent"
        );
    }

    #[tokio::test]
    async fn failed_stale_file_removal_preserves_segment_resume_layout() {
        let db = Db::connect("sqlite::memory:").await.expect("open DB");
        db.insert_task(
            "discard",
            "http://localhost/f",
            "f",
            "",
            2,
            100,
            "",
            "",
            "",
            1,
        )
        .await
        .expect("insert task");
        db.insert_segments("discard", &[(0, 0, 99)])
            .await
            .expect("insert segment");
        db.update_segment_progress("discard", 0, 10)
            .await
            .expect("save durable checkpoint");
        let path =
            std::env::temp_dir().join(format!("fluxdown_http_discard_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&path)
            .await
            .expect("create non-removable-as-file fixture");
        assert!(matches!(
            super::discard_segment_data(&db, "discard", &path).await,
            Err(DownloadError::Io(_))
        ));
        let rows = db
            .load_segments("discard")
            .await
            .expect("load preserved layout");
        assert_eq!(
            rows.iter()
                .map(|r| (r.index, r.start_byte, r.end_byte, r.downloaded_bytes))
                .collect::<Vec<_>>(),
            vec![(0, 0, 99, 10)],
            "failed invalidation cannot masquerade as a complete single-stream file on resume"
        );
        tokio::fs::remove_dir(path)
            .await
            .expect("remove fixture directory");
    }

    #[tokio::test]
    async fn failed_checkpoint_flush_does_not_advance_resume_progress() {
        let db = Db::connect("sqlite::memory:").await.expect("open DB");
        db.insert_task(
            "checkpoint",
            "http://localhost/f",
            "f",
            "",
            1,
            8,
            "",
            "",
            "",
            1,
        )
        .await
        .expect("insert task");
        let dir =
            std::env::temp_dir().join(format!("fluxdown_http_checkpoint_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&dir).await.unwrap();
        let path = dir.join("f.fdownloading");
        db.record_http_partial("checkpoint", "f.fdownloading")
            .await
            .unwrap();
        let mut writer = tokio::io::BufWriter::new(tokio::fs::File::create(&path).await.unwrap());
        writer.write_all(b"old").await.unwrap();
        crate::downloader::single::persist_single_progress(
            Some(&mut writer),
            Some(&db),
            "checkpoint",
            3,
            true,
        )
        .await
        .unwrap();
        drop(writer);
        db.update_task_progress_monotonic("checkpoint", 8)
            .await
            .unwrap();
        let file = tokio::fs::File::open(&path)
            .await
            .expect("open read-only fixture");
        let mut writer = tokio::io::BufWriter::with_capacity(1024, file);
        writer.write_all(b"new").await.expect("buffer write");
        assert!(matches!(
            crate::downloader::single::persist_single_progress(
                Some(&mut writer),
                Some(&db),
                "checkpoint",
                6,
                true
            )
            .await,
            Err(DownloadError::Io(_))
        ));
        assert_eq!(
            db.load_task_by_id("checkpoint")
                .await
                .expect("load task")
                .expect("task exists")
                .downloaded_bytes,
            8
        );
        assert_eq!(db.http_single_resume_bytes("checkpoint").await.unwrap(), 3);
        assert_eq!(tokio::fs::read(&path).await.expect("read fixture"), b"old");
        drop(writer);
        tokio::fs::remove_dir_all(dir)
            .await
            .expect("remove fixture");
    }

    #[tokio::test]
    async fn single_stream_rejects_other_writer_and_retries_after_release() {
        let dir =
            std::env::temp_dir().join(format!("fluxdown_single_lock_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir).await.unwrap();
        let dest = dir.join("f.bin.fdownloading");
        std::fs::write(&dest, b"existing partial data").unwrap();
        let first = TempFileGuard::acquire(&dest, "first").await.unwrap();
        let port = spawn_http(|_| response("200 OK", "", b"finished download")).await;
        let url = format!("http://127.0.0.1:{port}/f.bin");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(1024);
        let tx = crate::job::ProgressSender::from(tx);
        let cancel = CancellationToken::new();
        let limiter = SpeedLimiter::new(0);
        let spec = crate::http_exchange::DownloadSpec::new(RequestSpec {
            method: reqwest::Method::GET,
            cookies: String::new(),
            referrer: String::new(),
            extra_headers: std::collections::HashMap::new(),
            body: None,
            ..Default::default()
        });
        let attempt = || {
            download_single(
                "second", &url, &dest, 17, false, &client, &db, &NoopSink, &tx, &cancel, &limiter,
                &spec, "", "", false,
            )
        };
        assert!(matches!(
            attempt().await,
            Err(DownloadError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock
        ));
        assert_eq!(std::fs::read(&dest).unwrap(), b"existing partial data");
        drop(first);
        let paused = CancellationToken::new();
        paused.cancel();
        let paused_result = download_single(
            "second",
            &url,
            &dest,
            17,
            false,
            &client,
            &db,
            &NoopSink,
            &tx.clone(),
            &paused,
            &limiter,
            &spec,
            "",
            "",
            false,
        )
        .await;
        assert!(matches!(paused_result, Err(DownloadError::Cancelled)));
        assert_eq!(std::fs::read(&dest).unwrap(), b"existing partial data");
        let after_pause = TempFileGuard::acquire(&dest, "first").await.unwrap();
        drop(after_pause);
        let second = TempFileGuard::acquire(&dest, "second").await.unwrap();
        attempt().await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"finished download");
        drop(second);
        drop(db);
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "test directory cleanup failed");
        }
    }

    #[tokio::test]
    async fn single_stream_claims_partial_after_open_and_truncates_after_checkpoint() {
        let dir =
            std::env::temp_dir().join(format!("fluxdown_single_claim_{}", uuid::Uuid::new_v4()));
        let dest = dir.join("f.bin.fdownloading");
        let foreign_file = dest.join("payload");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(&foreign_file, b"foreign").unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let port = spawn_http(|_| response("200 OK", "", b"finished download")).await;
        let url = format!("http://127.0.0.1:{port}/f.bin");
        db.insert_task(
            "t1",
            &url,
            "f.bin",
            dir.to_str().unwrap(),
            1,
            0,
            "",
            "",
            "",
            0,
        )
        .await
        .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let tx = crate::job::ProgressSender::from(tx);
        let cancel = CancellationToken::new();
        let limiter = SpeedLimiter::new(0);
        let spec = crate::http_exchange::DownloadSpec::new(RequestSpec {
            method: reqwest::Method::GET,
            ..Default::default()
        });
        let attempt = || {
            download_single(
                "t1", &url, &dest, 17, false, &client, &db, &NoopSink, &tx, &cancel, &limiter,
                &spec, "", "", false,
            )
        };

        let open_error = attempt().await;
        let after_open = db.load_cleanup_task("t1").await.unwrap().unwrap();
        let foreign_contents = std::fs::read(&foreign_file).unwrap();

        std::fs::remove_dir_all(&dest).unwrap();
        let partial = b"existing partial data";
        std::fs::write(&dest, partial).unwrap();
        db.update_task_progress("t1", partial.len() as i64)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER fail_partial_registration BEFORE UPDATE OF http_partial_name ON tasks
             BEGIN SELECT RAISE(ABORT, 'checkpoint rejected'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let registration_error = attempt().await;
        let after_registration = db.load_cleanup_task("t1").await.unwrap().unwrap();
        let retained = std::fs::read(&dest).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(matches!(open_error, Err(DownloadError::Io(_))));
        assert!(after_open.http_partial_name.is_empty());
        assert_eq!(after_open.downloaded_bytes, 0);
        assert_eq!(foreign_contents, b"foreign");
        assert!(matches!(registration_error, Err(DownloadError::Db(_))));
        assert!(after_registration.http_partial_name.is_empty());
        assert_eq!(after_registration.downloaded_bytes, partial.len() as i64);
        assert_eq!(retained, partial);
    }

    #[tokio::test]
    async fn misaligned_nonzero_206_preserves_the_existing_checkpoint() {
        let dir =
            std::env::temp_dir().join(format!("fluxdown_misaligned_206_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&dir).await.unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let port = spawn_http(|range| {
            if range == Some(8) {
                response(
                    "206 Partial Content",
                    "Content-Range: bytes 4-15/16\r\nETag: \"new\"\r\n",
                    b"456789abcdef",
                )
            } else {
                response("500 Unexpected Request", "", b"")
            }
        })
        .await;
        let url = format!("http://127.0.0.1:{port}/f.bin");
        let id = "checkpoint";
        let partial_name = "f.bin.fdownloading";
        let dest = dir.join(partial_name);
        tokio::fs::write(&dest, b"01234567").await.unwrap();
        db.insert_task(
            id,
            &url,
            "f.bin",
            dir.to_str().unwrap(),
            1,
            16,
            "",
            "",
            "",
            2,
        )
        .await
        .unwrap();
        db.record_http_partial(id, partial_name).await.unwrap();
        let old_identity = "a".repeat(64);
        db.record_http_resume_identity(id, &old_identity, true)
            .await
            .unwrap();
        db.commit_http_single_progress(id, 8).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let result = download_single(
            id,
            &url,
            &dest,
            16,
            true,
            &client,
            &db,
            &NoopSink,
            &tx.clone().into(),
            &CancellationToken::new(),
            &SpeedLimiter::new(0),
            &crate::http_exchange::DownloadSpec::new(RequestSpec {
                method: reqwest::Method::GET,
                ..Default::default()
            }),
            "",
            "",
            true,
        )
        .await;
        let retained = tokio::fs::read(dest).await.unwrap();
        tokio::fs::remove_dir_all(dir).await.unwrap();

        assert!(matches!(result, Err(DownloadError::RangeMisaligned(_))));
        assert_eq!(retained, b"01234567");
        assert_eq!(db.http_single_resume_bytes(id).await.unwrap(), 8);
        assert_eq!(db.http_resume_identity(id).await.unwrap(), old_identity);
    }

    #[tokio::test]
    async fn resume_206_without_content_range_refetches_whole_file() {
        let full = Arc::new(data(2 * MIB + 100));
        let served = full.clone();
        let port = spawn_http(move |range| match range {
            // 按范围返回尾段却漏掉 Content-Range 的服务器。
            Some(start) => response("206 Partial Content", "", &served[start..]),
            None => response("200 OK", "", &served),
        })
        .await;
        let (res, on_disk) = resume(port, &full[..MIB + MIB / 2], full.len() as i64, true).await;
        res.unwrap();
        assert_eq!(on_disk, *full);
    }

    #[tokio::test]
    async fn resume_206_with_different_total_refetches_whole_file() {
        // 服务器文件比记录的总大小小：Content-Range 分母不一致时不得沿用旧前缀。
        let new_full = Arc::new(data(MIB + MIB / 2 + 7));
        let old_total = 3 * MIB;
        let served = new_full.clone();
        let port = spawn_http(move |range| match range {
            Some(start) => {
                let cr = format!(
                    "Content-Range: bytes {start}-{}/{}\r\n",
                    served.len() - 1,
                    served.len()
                );
                response("206 Partial Content", &cr, &served[start..])
            }
            None => response("200 OK", "", &served),
        })
        .await;
        let old_prefix = data(old_total);
        let (res, on_disk) =
            resume(port, &old_prefix[..MIB + MIB / 4], old_total as i64, true).await;
        res.unwrap();
        assert_eq!(on_disk, *new_full);
    }

    #[tokio::test]
    async fn resume_answered_by_mismatched_200_keeps_partial_data() {
        let full = data(2 * MIB);
        let port = spawn_http(|_| {
            response(
                "200 OK",
                "Content-Type: application/json\r\n",
                b"{\"code\":403}",
            )
        })
        .await;
        let partial = &full[..MIB + 10];
        let (res, on_disk) = resume(port, partial, full.len() as i64, true).await;
        assert!(res.is_err());
        assert_eq!(on_disk, partial);
    }

    /// 服务器在 Content-Length 未满足时关闭连接：错误必须点明响应不完整并带上已收 /
    /// 声明字节数，保留已收数据，仍属可自动重试的瞬时错误。
    #[tokio::test]
    async fn premature_eof_reports_incomplete_response_with_byte_counts() {
        let body = data(38);
        let mut raw =
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n".to_vec();
        raw.extend_from_slice(&body);
        let port = spawn_http(move |_| raw.clone()).await;
        let (res, on_disk) = resume(port, b"", 100, false).await;
        let err = res.unwrap_err();
        let message = err.to_string();
        // 按落库方式（downloader 单流错误收尾）拼出完整文案：根因链不能丢。
        let stored = format!(
            "{message}{}",
            std::error::Error::source(&err)
                .map(|s| crate::error::format_error_chain(s.source()))
                .unwrap_or_default()
        );
        assert!(
            stored.contains("end of file before message length reached"),
            "{stored}"
        );
        assert!(message.contains("incomplete download"), "{message}");
        assert!(message.contains("38 of 100 bytes"), "{message}");
        assert!(message.contains("62 bytes short"), "{message}");
        assert!(crate::net_failure::is_retriable_error(&message));
        assert_eq!(on_disk, body);
    }

    fn stall_message(
        body_start: i64,
        downloaded: i64,
        declared_end: Option<i64>,
    ) -> (DownloadError, String) {
        let error =
            crate::downloader::single::single_stall_error(10, body_start, downloaded, declared_end);
        let message = error.to_string();
        (error, message)
    }

    /// 已知声明长度且差额未补齐：给出已收 / 声明 / 差额；不下「服务器写错长度」的结论。
    #[test]
    fn stall_before_declared_length_reports_shortfall() {
        let (error, message) = stall_message(0, 150_468, Some(150_530));
        assert!(
            message.starts_with("download stalled: no data received for 10s"),
            "{message}"
        );
        assert!(message.contains("150468 of 150530 bytes"), "{message}");
        assert!(message.contains("62 bytes short"), "{message}");
        // 停滞分类与自动重试判据不因新文案失效。
        assert_eq!(
            crate::net_failure::classify_download_error(&error),
            Some(crate::net_failure::NetFailure::Stalled)
        );
        assert!(crate::net_failure::is_retriable_error(&message));
        // 续传响应的声明终点是文件偏移，差额按偏移计。
        let (_, resumed) = stall_message(1_000, 1_500, Some(5_000));
        assert!(resumed.contains("1500 of 5000 bytes"), "{resumed}");
        assert!(resumed.contains("3500 bytes short"), "{resumed}");
    }

    /// 无声明长度 / 压缩响应只报停滞事实；首字节前后分开表述，且不出现「不完整」断言。
    #[test]
    fn stall_without_declared_shortfall_only_reports_facts() {
        let (_, first_byte) = stall_message(0, 0, None);
        assert!(first_byte.contains("no body bytes yet"), "{first_byte}");
        let (_, mid) = stall_message(0, 4_096, None);
        assert!(mid.contains("after 4096 body bytes"), "{mid}");
        assert!(!mid.contains("incomplete"), "{mid}");
        let (_, full) = stall_message(0, 100, Some(100));
        assert!(!full.contains("incomplete"), "{full}");
        // 已收满声明长度但服务器没关连接：只陈述事实。
        assert!(full.contains("after 100 body bytes"), "{full}");
    }

    #[tokio::test]
    async fn resume_with_complete_temp_file_skips_download() {
        // 端口上没有服务：任何网络请求都会失败。
        let full = data(MIB + 3);
        let (res, on_disk) = resume(1, &full, full.len() as i64, true).await;
        res.unwrap();
        assert_eq!(on_disk, full);
    }
}
