//! HLS (HTTP Live Streaming) download engine.
//!
//! Fetches M3U8 playlists, downloads all segments with bounded concurrency,
//! optionally decrypts AES-128-CBC encrypted segments, and merges them into a
//! single output file — MPEG-TS (`.ts`) for classic playlists, or a
//! fragmented MP4 (`.mp4`) for fMP4/CMAF playlists that carry an
//! EXT-X-MAP initialization segment (#682).
//!
//! Architecture:
//! - Master playlist → auto-select highest bandwidth variant
//! - Media playlist → bounded-concurrency segment download with cancellation.
//!   Each segment downloads + decrypts on its own task; its connection permit
//!   (`Semaphore`) is returned as soon as the body is in memory, so a slow head
//!   segment never idles the other connections. Finished segments wait in a
//!   bounded reorder window (`ReorderWindow`: segments ahead + buffered bytes)
//!   and a single writer appends them in `seg_idx` order — one sequential write
//!   into one temp file, no per-segment part files and no merge pass.
//! - EXT-X-MAP (fMP4/CMAF) init segments are prefetched once per distinct
//!   `(uri, byte_range)` and prepended by the writer whenever the sticky map
//!   in effect changes (see `should_write_init`)
//! - AES-128-CBC decryption with shared key caching
//! - Progress = written bytes (writer side, never double-counted); speed and
//!   host traffic = body bytes as received (`SegmentMeter`), so the display
//!   follows the network instead of segment-sized write bursts. The speed
//!   limiter throttles those reads, not the writes. 点播总大小在全部落盘前由逐段
//!   大小证据(在途响应头 / 已下载 / 已写盘)与码率标注估算(`size_estimate`),
//!   只用于展示,收尾前收敛为实际字节。
//! - Resume checkpoints are throttled to `CHECKPOINT_INTERVAL` and topped up on exit
//! - Per-segment retry with exponential backoff
//! - 变体 AUDIO 组带独立 URI(EXT-X-MEDIA)时并行下载音轨,收尾用 ffmpeg 流复制
//!   与视频 mux;ffmpeg 不可用时只出视频并记录 warning 活动
//! - 直播(播放列表无 EXT-X-ENDLIST):按 EXT-X-TARGETDURATION(1–10s)轮询播放列表,
//!   按 media sequence 只追加新分片,播放列表出现 ENDLIST / 用户暂停或取消 / 播放列表
//!   连续拉取失败时,以已录内容走与点播相同的收尾(remux / 音轨 mux)定稿为完成文件

mod audio;
mod live;
mod packaging;
mod playlist;
mod segment;
mod transfer;
// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

use crate::url_kind::is_hls_url;
use audio::AudioRun;
use audio::AudioTrack;
use audio::audio_track_tag;
use audio::prepare_audio_track;
use audio::run_audio_track;
use live::LiveRecording;
use live::finalize_recording;
use live::run_live_recording;
pub(crate) use packaging::force_ts_extension;
use playlist::AudioPlaylist;
use playlist::FetchedPlaylist;
pub use playlist::HlsKey;
pub use playlist::HlsKeyMethod;
pub use playlist::HlsMap;
pub use playlist::HlsSegment;
pub use playlist::HlsVariant;
pub use playlist::M3u8Content;
use playlist::VariantId;
use playlist::filter_vod_track;
use playlist::match_saved_variant;
use playlist::parse_checkpoint_variant;
use playlist::parse_m3u8;
use playlist::reject_not_hls;
use playlist::root_playlist_forbidden;
use playlist::select_variant;
use playlist::trim_playlist_prefix;
use segment::HlsRequestCtx;
use segment::KeyCache;
use segment::MAX_RETRIES;
use segment::MapKey;
use segment::RETRY_BASE_DELAY;
use segment::RequestFailure;
use segment::SegmentMeter;
use segment::SegmentOutcome;
use segment::SegmentShared;
use segment::SmallResponse;
use segment::append_small_chunk;
use segment::audio_resume_key;
use segment::dispatch_segments;
use segment::prefetch_init_segments;
use segment::read_small;
use segment::segment_jobs;
use segment::should_write_init;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use transfer::CHECKPOINT_INTERVAL;
use transfer::ProgressSource;
use transfer::ReorderWindow;
use transfer::append_segment;
use transfer::finish_checkpoint;
use transfer::format_resume_checkpoint;
use transfer::hls_concurrency;
use transfer::hls_progress;
use transfer::hls_runtime;
use transfer::parse_resume_checkpoint;
use transfer::resume_is_usable;
use transfer::save_checkpoint;
use transfer::spawn_progress_sampler;
use transfer::use_http2_transport;

use crate::downloader::outcome::WorkerOutcome;
use crate::error::DownloadError;
use crate::events::EventSink;
use crate::http_exchange::{ActiveRequestIdentity, DownloadSpec};
use crate::intercept::ctx::{SegmentTrack, SelectVariantCtx, VariantCtx};
use crate::intercept::drive::run_select;
use crate::intercept::{ActivityNotes, Refresher, cap_connections, wants};
use crate::intercept_port::InterceptStage;
use crate::job::{DownloadParams, ProgressUpdate};
use crate::logger::{log_info, log_warn};
use crate::media_output::{effective_ffmpeg, ffmpeg_usable};
use crate::model::TaskRuntime;
use crate::naming::extract_from_url;
use crate::output;
use crate::output::build_audio_path;
use crate::path_guard::TEMP_EXT;
use crate::recording::{Control, journal, store::Track};
use crate::url_kind::ProtocolKind;

mod live_resume;
mod resume;
mod root;
mod size_estimate;

pub(crate) use live::finish_landed;
pub(crate) use resume::has_live_recording;
pub(crate) use root::RootRequest;

use resume::{ResumeTrack, VodResume, format_vod_checkpoint};
use size_estimate::{TaskProgress, TrackProgress, VariantBitrate};

/// 下载中的总量(估值或收尾前的实际字节)落库,供暂停 / 出错帧与重启后的列表显示
/// 进度。只是展示值:完成帧与 manager 的完成落库才是终值,故失败只告警。0 = 未知,不写。
async fn persist_display_total(db: &crate::db::Db, task_id: &str, total: i64) {
    if total <= 0 {
        return;
    }
    if let Err(error) = db.update_task_total_bytes(task_id, total).await {
        crate::logger::report_warning("hls-download", "persist_display_total", &error);
    }
}

// ---------------------------------------------------------------------------
// AES-128-CBC decryption
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// 执行一次 HLS 下载任务。
///
/// 单独运行一次（不经 manager）并落定终态。返回 `Some(params)` 表示 URL 不是 HLS，
/// 见 [`run_hls_download_with_root`]。
///
/// `discard` 只属于本次运行；与普通停止不同，取消它会阻止直播定稿。
pub async fn run_hls_download(
    mut params: DownloadParams,
    discard: &CancellationToken,
) -> Option<DownloadParams> {
    // 直接调用不经过 DownloadManager 的新任务定名序幕。
    if !params.is_resume && !params.file_name.is_empty() {
        params.file_name = force_ts_extension(&params.file_name);
    }
    let (db, progress_tx) = (params.db.clone(), params.progress_tx.clone());
    let task_id = params.task_id.clone();
    let control = Control::new(&task_id);
    let stop = std::mem::take(&mut params.cancel_token);
    let reads = params.cancel_token.clone();
    let run = run_hls_download_with_root(params, &control, RootRequest::Fetch(None));
    tokio::pin!(run);
    let mut stopped = false;
    let result = loop {
        tokio::select! {
            biased;
            _ = discard.cancelled() => {
                control.delete();
                reads.cancel();
                break run.await;
            }
            _ = stop.cancelled(), if !stopped => {
                stopped = true;
                control.save();
                reads.cancel();
            }
            result = &mut run => break result,
        }
    };
    match result {
        Ok(outcome) => {
            outcome.commit_standalone(&db, &task_id, &progress_tx).await;
            None
        }
        Err(mut params) => {
            params.cancel_token = stop;
            Some(*params)
        }
    }
}

#[derive(Debug)]
struct HlsOutput {
    total: i64,
    path: Arc<Path>,
    delivery: Option<journal::Delivery>,
}

async fn finish_output(
    p: &DownloadParams,
    output: HlsOutput,
) -> Result<WorkerOutcome, DownloadError> {
    let replaced =
        crate::category_route::finalize_output(p, ProtocolKind::Hls, Some(output.path)).await?;
    let recording = output.delivery.is_some();
    let (name, bytes) = replaced.unwrap_or((String::new(), output.total));
    if let Some(delivery) = output.delivery {
        let task =
            p.db.load_task_by_id(&p.task_id)
                .await?
                .ok_or_else(live_resume::conflict)?;
        let actual = Path::new(&task.save_dir).join(&task.file_name);
        journal::landed(&p.db, &p.task_id, delivery, &actual).await?;
        if task.total_bytes != bytes {
            p.db.update_task_file_info(&p.task_id, &task.file_name, bytes)
                .await?;
        }
        if task.downloaded_bytes != bytes {
            p.db.update_task_progress(&p.task_id, bytes).await?;
        }
    }
    let mut outcome = WorkerOutcome::completed(p.task_id.clone(), bytes, name);
    if recording && let WorkerOutcome::Completed(completion) = &mut outcome {
        let db = p.db.clone();
        let task_id = p.task_id.clone();
        completion.after_commit = Some(crate::downloader::outcome::AfterCommit::recording(
            async move {
                if let Err(error) = journal::reconcile(&db, &task_id).await {
                    crate::logger::report_warning("hls-download", "retire delivery", &error);
                }
            },
        ));
    }
    Ok(outcome)
}

pub(crate) async fn run_hls_download_with_root(
    mut params: DownloadParams,
    control: &Control,
    root: RootRequest<'_>,
) -> Result<WorkerOutcome, Box<DownloadParams>> {
    let result = match run_hls_download_inner(&mut params, control, root).await {
        Ok(output) => finish_output(&params, output).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(outcome) => Ok(outcome),
        Err(DownloadError::NotAnHlsPlaylist(_)) => Err(Box::new(params)),
        Err(error) => {
            if !matches!(error, DownloadError::Cancelled) {
                crate::logger::report_error("hls-download", "run task", &error);
            }
            Ok(WorkerOutcome::from_transfer_error(&error))
        }
    }
}

async fn run_hls_download_inner(
    p: &mut DownloadParams,
    control: &Control,
    root: RootRequest<'_>,
) -> Result<HlsOutput, DownloadError> {
    if p.db.recording_journal(&p.task_id).await?.is_some() {
        return Err(live_resume::conflict());
    }
    tracing::info!(task_id = %p.task_id, resume = p.is_resume, "HLS task starting");

    // Transition to status=5 (preparing)
    crate::downloader::enter_run_phase(&p.db, &p.task_id, 5).await?;
    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: 0,
            total_bytes: 0,
            status: 5,
            error_message: String::new(),
            file_name: p.file_name.clone(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("download progress receiver closed");
    }

    // 独立音轨需要 ffmpeg 合并；TS→MP4 也优先用它流复制。
    let candidate = effective_ffmpeg(p);
    let ffmpeg = ffmpeg_usable(candidate)
        .await
        .then(|| candidate.to_path_buf());
    run_hls_download_with_ffmpeg(p, ffmpeg, control, root).await
}

const PLAYLIST_GONE: &str = "直播播放列表已下线";

/// 输出文件名、成品路径与视频 temp 路径。
///
/// 文件名沿用 DownloadManager 预订的 `.ts`(dedup / 兄弟任务协调都按它做),
/// fMP4/CMAF 播放列表(存在 EXT-X-MAP)也不例外——其输出是分片 MP4 而非
/// MPEG-TS,但改扩展名统一放到完成后的 finalize(见 `convert_single`:源嗅探为 MP4
/// 时跳过转封装,走同一套占名协议按输出方案改名)。#682
fn output_paths(p: &DownloadParams) -> Result<(String, PathBuf, PathBuf), DownloadError> {
    let name = if p.file_name.is_empty() {
        let url_name = extract_from_url(&p.url).unwrap_or_else(|| "download.ts".to_string());
        force_ts_extension(&url_name)
    } else if crate::naming::is_safe_filename_component(&p.file_name) {
        // 续传可能已迁移到用户改名的断点，不能再改回 .ts 或截短预订名。
        p.file_name.clone()
    } else {
        return Err(DownloadError::Other("invalid HLS output name".into()));
    };
    let dest = Path::new(&p.save_dir).join(&name);
    let temp = PathBuf::from(format!("{}{}", dest.display(), TEMP_EXT));
    Ok((name, dest, temp))
}

/// 独立音轨的临时文件紧邻视频:`<stem>.audio.m4a.fdownloading`(与 DASH 音轨
/// sidecar 同名约定,任务删除时按同一规则清理)。
fn audio_temp_path(dest_path: &Path) -> PathBuf {
    PathBuf::from(format!(
        "{}{}",
        build_audio_path(dest_path).display(),
        TEMP_EXT
    ))
}

/// 播放列表请求被源站明确拒绝:已删除,或签名过期不再放行。
fn playlist_refused(error: &DownloadError) -> bool {
    use reqwest::StatusCode as Status;
    matches!(error, DownloadError::Request(e) if matches!(
        e.status(),
        Some(Status::NOT_FOUND | Status::GONE | Status::UNAUTHORIZED | Status::FORBIDDEN)
    ))
}

/// 恢复录制时已没有可录的内容:清单被拒绝,或能解析但没有分片(停播后只剩头部)。
fn playlist_ended(error: &DownloadError) -> bool {
    playlist_refused(error) || playlist::has_no_segments(error)
}

/// 源站明确表示播放列表已不存在、不再放行(签名过期、对象已删)或不再列出分片。与录制中一样连续失败
/// [`MAX_RETRIES`] 次才算数,免得一次抖动就提前结束录制;其间用户暂停即「停止并保存」,
/// 同样按已下线处理。
async fn recheck_playlist(
    p: &DownloadParams,
    url: &str,
    ctx: &HlsRequestCtx<'_>,
    fetched: Result<FetchedPlaylist, DownloadError>,
    recorded: bool,
) -> Result<Option<FetchedPlaylist>, DownloadError> {
    match fetched {
        Ok(playlist) => return Ok(Some(playlist)),
        Err(error) => {
            if !recorded || !playlist_ended(&error) {
                return Err(error);
            }
        }
    }
    for attempt in 1..MAX_RETRIES {
        tokio::select! {
            () = p.cancel_token.cancelled() => return Ok(None),
            () = tokio::time::sleep(RETRY_BASE_DELAY * 2u32.pow(attempt - 1)) => {}
        }
        match parse_m3u8(&p.client, url, ctx, &p.cancel_token).await {
            Ok(playlist) => return Ok(Some(playlist)),
            Err(RequestFailure::Retryable(DownloadError::Cancelled)) => return Ok(None),
            Err(RequestFailure::Retryable(error)) if playlist_ended(&error) => continue,
            Err(failure) => return Err(reject_not_hls(failure.into_error())),
        }
    }
    Ok(None)
}

/// 恢复直播录制时没有新内容可录(播放列表已下线、原画质已撤):用已录内容定稿。
async fn finalize_recorded(
    p: &mut DownloadParams,
    ffmpeg: Option<PathBuf>,
    _variant: Option<VariantId>,
    reason: &str,
    control: &Control,
) -> Result<HlsOutput, DownloadError> {
    let (actual_name, dest_path, temp_path) = output_paths(p)?;
    let resume_key = format!("hls_resume_{}", p.task_id);
    let audio_key = audio_resume_key(&p.task_id);
    let raw =
        p.db.get_config(&resume_key)
            .await?
            .ok_or_else(live_resume::conflict)?;
    let checkpoint = live_resume::Checkpoint::parse(Some(&raw))?;
    let video = match checkpoint {
        live_resume::Checkpoint::Live(id) => {
            Track::open(&p.db, control, &temp_path, &resume_key, true, id).await?
        }
        live_resume::Checkpoint::Legacy {
            position,
            tag,
            explicit_live: true,
        } => {
            let id = live_resume::identity(&p.url, &p.url, tag, None);
            Track::adopt_legacy(&p.db, control, &temp_path, &resume_key, &id, position).await?
        }
        _ => return Err(live_resume::conflict()),
    };
    let (downloaded_bytes, has_video) = (video.bytes(), video.units() > 0);
    drop(video);
    let mut audio_temp_path = None;
    let mut audio_bytes = 0;
    let mut _audio_lease = None;
    if let Some(raw) = p.db.get_config(&audio_key).await? {
        let checkpoint = live_resume::Checkpoint::parse(Some(&raw))?;
        let audio_path = self::audio_temp_path(&dest_path);
        _audio_lease =
            Some(output::reserve_audio_partial(&p.db, &p.task_id, &audio_path, true).await?);
        let audio = match checkpoint {
            live_resume::Checkpoint::Live(id) => {
                Track::open(&p.db, control, &audio_path, &audio_key, true, id).await?
            }
            live_resume::Checkpoint::Legacy {
                position,
                tag,
                explicit_live: true,
            } => {
                let id = live_resume::identity(&p.url, &p.url, tag, None);
                Track::adopt_legacy(&p.db, control, &audio_path, &audio_key, &id, position).await?
            }
            _ => return Err(live_resume::conflict()),
        };
        audio_bytes = audio.bytes();
        drop(audio);
        audio_temp_path = Some(audio_path);
    }
    let seal = control.seal(has_video)?;
    p.cancel_token = CancellationToken::new();
    p.overwrite = crate::file_exists::OverwritePolicy::Never;
    let delivery = journal::begin(
        &p.db,
        &p.task_id,
        seal,
        &temp_path,
        audio_temp_path.as_deref().filter(|_| audio_bytes > 0),
        &dest_path,
    )
    .await?;
    if audio_bytes == 0
        && let Some(audio) = audio_temp_path.take()
    {
        delivery.remove_empty_audio(&p.db, &audio).await?;
    }
    record_task_warning(
        &p.db,
        p.sink.as_ref(),
        &p.task_id,
        format!("{reason}；已按已录内容完成"),
    )
    .await;
    let (total, path) = finalize_recording(
        p,
        FinalizeInput {
            temp_path,
            dest_path,
            save_dir: PathBuf::from(&p.save_dir),
            audio_temp_path,
            ffmpeg,
            actual_name,
            resume_key: None,
            is_fmp4: false,
            downloaded_bytes,
            audio_bytes,
        },
        &p.cancel_token,
    )
    .await?;
    Ok(HlsOutput {
        total,
        path,
        delivery: Some(delivery),
    })
}

async fn run_hls_download_with_ffmpeg(
    p: &mut DownloadParams,
    ffmpeg: Option<PathBuf>,
    control: &Control,
    root: RootRequest<'_>,
) -> Result<HlsOutput, DownloadError> {
    // 续传检查点先于解析读取:(1) 据此沿用上次所选变体、不再重复弹窗并保证
    // 续传前后是同一画质;(2) 已有检查点说明此 URL 早已确认是 HLS,之后解析
    // 失败必须按真实错误上报,不能退回普通 HTTP 下载把清单文本当文件存下。
    let resume_seg_key = format!("hls_resume_{}", p.task_id);
    let saved_checkpoint = p.db.get_config(&resume_seg_key).await?;
    let saved_audio = p.db.get_config(&audio_resume_key(&p.task_id)).await?;
    let checkpoint = live_resume::Checkpoint::parse(saved_checkpoint.as_deref())?;
    let audio_checkpoint = live_resume::Checkpoint::parse(saved_audio.as_deref())?;
    if !p.is_resume && (saved_checkpoint.is_some() || saved_audio.is_some())
        || saved_checkpoint.is_none()
            && matches!(audio_checkpoint, live_resume::Checkpoint::Live(_))
    {
        return Err(live_resume::conflict());
    }
    let saved_idx = saved_checkpoint
        .as_deref()
        .map_or(0, |checkpoint| parse_resume_checkpoint(checkpoint).0);
    let saved_variant = saved_checkpoint
        .as_deref()
        .and_then(parse_checkpoint_variant);
    // 上次运行是直播录制且内容还在:流可能已经结束,清单只剩最后一个窗口甚至已下线。
    // 已录内容无法重下,只能接着录完并定稿,不能当点播从头下载。
    let recorded_live = match saved_checkpoint.as_deref() {
        Some(checkpoint)
            if !root.is_replacement()
                && (matches!(
                    live_resume::Checkpoint::parse(Some(checkpoint))?,
                    live_resume::Checkpoint::Live(_)
                ) || resume::has_live_recording(checkpoint)) =>
        {
            let (_, _, temp_path) = output_paths(p)?;
            match tokio::fs::metadata(&temp_path).await {
                Ok(metadata) => metadata.len() > 0,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(error.into()),
            }
        }
        _ => false,
    };
    // 同步录过的独立音轨:续录沿用它的标识,地址换了签名也还是同一条。
    let recorded_audio = recorded_live && saved_audio.is_some();
    // 无后缀的捕获任务由播放器明确识别为 HLS。签名过期后若拿到错误页，
    // 不能再当普通文件重放一次并把错误内容发布为成功。
    let replacing = root.is_replacement();
    let confirmed_hls = replacing || saved_checkpoint.is_some() || !is_hls_url(&p.url);
    let playlist_started = std::time::Instant::now();
    let (prefetch_time, prepared) = root.resolve(p).await;
    let playlist_elapsed = || (prefetch_time + playlist_started.elapsed()).as_millis() as u64;
    let root::PreparedRoot { spec, playlist, .. } = *prepared;
    let root_ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: &p.url,
    };
    let playlist = playlist.map_err(|e| if confirmed_hls { reject_not_hls(e) } else { e });
    let checked = recheck_playlist(p, &p.url, &root_ctx, playlist, recorded_live).await;
    let checked = match checked {
        Ok(playlist) => playlist,
        Err(error) => {
            tracing::info!(
                task_id = %p.task_id,
                outcome = match error {
                    DownloadError::Cancelled => "cancelled",
                    DownloadError::NotAnHlsPlaylist(_) => "not_hls",
                    _ => "failed",
                },
                elapsed_ms = playlist_elapsed(),
                "HLS root playlist lookup finished"
            );
            if matches!(error, DownloadError::NotAnHlsPlaylist(_)) {
                p.spec = (*spec.current()).clone();
                p.sync_request_mirrors();
            }
            return Err(error);
        }
    };
    let Some(FetchedPlaylist {
        content,
        raw: root_raw,
    }) = checked
    else {
        return finalize_recorded(p, ffmpeg, saved_variant, PLAYLIST_GONE, control).await;
    };
    let task_ctx = crate::intercept::ctx::task_ctx(p, ProtocolKind::Hls);
    let notes = ActivityNotes::of(p);

    // media_playlist_url 是"实际列出 segment/key 的播放列表 URL"：
    // master→media 两级结构里是选中的 media playlist(selected_uri),
    // 直接 media 路径里就是 p.url 本身。段/密钥的同源 cookie 判定必须以
    // 它为基准——master 与 media playlist 经常跨主机(master 在主域、
    // media+segments+key 在 CDN),用 master URL 判同源会错误剥离 CDN
    // 鉴权 cookie 导致 403/401。直接 media 路径下 media_playlist_url==p.url,
    // 行为不变。
    let mut abandon_resume = false;
    let (
        segments,
        media_sequence,
        media_playlist_url,
        is_fmp4,
        chosen_variant,
        live,
        audio_uri,
        media_raw,
        target_duration,
        variant_bitrate,
    ) = match content {
        M3u8Content::Master { variants } => {
            let selected =
                match checkpoint.selected(&p.url, &variants, ffmpeg.is_some() || recorded_audio) {
                    Ok(selected) => selected,
                    Err(_) if recorded_live && !replacing => {
                        // The persisted, proven prefix can be published without
                        // appending a single byte from an unavailable rendition.
                        return finalize_recorded(
                            p,
                            ffmpeg,
                            saved_variant,
                            "直播已不再提供原先录制的画质",
                            control,
                        )
                        .await;
                    }
                    Err(error) => return Err(error),
                };
            let saved_match = selected.or_else(|| {
                saved_variant
                    .as_ref()
                    .and_then(|s| match_saved_variant(&variants, s))
            });
            let variant_idx = match saved_match {
                Some(i) => {
                    log_info!(
                        "[hls-download] task {} resuming with previously selected variant {}",
                        p.task_id,
                        i
                    );
                    i
                }
                None => {
                    // 已有进度但无法确认上次画质(旧检查点且需要用户选择,或已记录
                    // 的变体在新清单里找不到):磁盘前缀可能属于另一画质,拼接会
                    // 产出错位/不可解码的文件,只能全量重下。单变体与无人值守任务
                    // 的自动选择是确定的,旧检查点照常续传。
                    if saved_idx > 0
                        && (saved_variant.is_some() || (variants.len() > 1 && !p.unattended))
                    {
                        if recorded_live {
                            let reason = "直播已不再提供原先录制的画质";
                            return finalize_recorded(p, ffmpeg, saved_variant, reason, control)
                                .await;
                        }
                        log_info!(
                            "[hls-download] task {} cannot identify the previously selected variant, \
                                 re-downloading from scratch",
                            p.task_id
                        );
                        abandon_resume = true;
                    }
                    let plugin_pick =
                        if wants(p.interceptor.as_ref(), InterceptStage::SelectVariant) {
                            let ctx = SelectVariantCtx {
                                task: &task_ctx,
                                format: "hls",
                                variants: variants
                                    .iter()
                                    .enumerate()
                                    .map(|(index, v)| VariantCtx {
                                        index,
                                        bandwidth: v.bandwidth,
                                        width: v.resolution.map(|r| r.0),
                                        height: v.resolution.map(|r| r.1),
                                        uri: v.uri.clone(),
                                        id: None,
                                        codecs: None,
                                    })
                                    .collect(),
                            };
                            match serde_json::to_value(&ctx) {
                                Ok(value) => {
                                    run_select(
                                        p.interceptor.as_ref(),
                                        &notes,
                                        &p.cancel_token,
                                        InterceptStage::SelectVariant,
                                        value,
                                        variants.len(),
                                    )
                                    .await?
                                }
                                Err(e) => {
                                    log_warn!("[hls-download] 画质选择上下文序列化失败: {e}");
                                    None
                                }
                            }
                        } else {
                            None
                        };
                    match plugin_pick {
                        Some(i) => i,
                        None => {
                            select_variant(
                                &p.task_id,
                                &variants,
                                p.selector.as_ref(),
                                &p.cancel_token,
                                p.unattended,
                            )
                            .await?
                        }
                    }
                }
            };

            if p.cancel_token.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }

            let Some(variant) = variants.get(variant_idx) else {
                return Err(DownloadError::Other(format!(
                    "selected HLS variant {} out of range ({} variants)",
                    variant_idx,
                    variants.len()
                )));
            };
            let selected_uri = variant.uri.clone();
            let chosen = VariantId::of(variant);
            let variant_bitrate = VariantBitrate {
                average: variant.average_bandwidth,
                peak: Some(variant.bandwidth),
            };

            // 变体的 AUDIO 组带独立 URI 时需要 ffmpeg 把音轨 mux 进视频;
            // 不可用就只下载视频流并留下 warning 活动,避免静默产出无声文件。
            let audio_uri = match variant.audio_uri.as_deref() {
                Some(uri) if ffmpeg.is_some() || recorded_audio => Some(uri.to_owned()),
                Some(_) => {
                    if saved_idx == 0 {
                        crate::log_warn!(
                            "[hls-download] task {} variant uses a separate EXT-X-MEDIA audio rendition \
                                 but ffmpeg is unavailable; only the video stream is downloaded",
                            p.task_id
                        );
                        if let Err(journal_error) = crate::task_activity::record(
                                &p.db,
                                p.sink.as_ref(),
                                &p.task_id,
                                "warning",
                                "该 HLS 流的音频是独立音轨（EXT-X-MEDIA），需要 ffmpeg 才能合并；当前未检测到可用的 ffmpeg，仅下载视频流，输出文件可能没有声音",
                                None,
                            )
                            .await
                            {
                                crate::log_error!(
                                    "[task-activity] failed to persist warning: {}",
                                    journal_error
                                );
                            }
                    }
                    None
                }
                None => None,
            };

            // 所选 variant 可能指向与 p.url 不同源的 CDN:ctx 对 Cookie 与凭据类
            // 请求头都按同源过滤,不会把原站点的会话/鉴权令牌带给第三方。
            // 此时已确认是 HLS,内容不是播放列表按真实失败处理。
            let fetched = parse_m3u8(&p.client, &selected_uri, &root_ctx, &p.cancel_token)
                .await
                .map_err(RequestFailure::into_error)
                .map_err(reject_not_hls);
            let Some(FetchedPlaylist {
                content: media_content,
                raw: media_raw,
            }) = recheck_playlist(p, &selected_uri, &root_ctx, fetched, recorded_live).await?
            else {
                return finalize_recorded(p, ffmpeg, saved_variant, PLAYLIST_GONE, control).await;
            };
            match media_content {
                M3u8Content::Media {
                    segments,
                    total_duration: _,
                    media_sequence,
                    has_map,
                    live,
                    target_duration,
                } => (
                    segments,
                    media_sequence,
                    selected_uri,
                    has_map,
                    Some(chosen),
                    live.then_some(target_duration),
                    audio_uri,
                    media_raw,
                    target_duration,
                    variant_bitrate,
                ),
                M3u8Content::Master { .. } => {
                    return Err(DownloadError::Other(
                        "nested master playlist not supported".to_string(),
                    ));
                }
            }
        }
        M3u8Content::Media {
            segments,
            total_duration: _,
            media_sequence,
            has_map,
            live,
            target_duration,
        } => (
            segments,
            media_sequence,
            p.url.clone(),
            has_map,
            None,
            live.then_some(target_duration),
            None,
            root_raw,
            target_duration,
            VariantBitrate::default(),
        ),
    };
    let recording = checkpoint.is_recording(live.is_some())?;
    if recording {
        if p.spec.method != reqwest::Method::GET || p.spec.body.is_some() || p.audio_url.is_some() {
            return Err(DownloadError::Other(
                "HLS recording requires a single HTTP(S) GET playlist".into(),
            ));
        }
        // A versioned track authenticates source selectors and rendition on
        // open. A legacy position cannot prove continuity across replacement.
        let legacy = matches!(checkpoint, live_resume::Checkpoint::Legacy { .. })
            || matches!(audio_checkpoint, live_resume::Checkpoint::Legacy { .. });
        if abandon_resume
            || replacing && legacy
            || saved_audio.is_some() && (audio_uri.is_none() || saved_checkpoint.is_none())
            || audio_uri.is_some() && saved_audio.is_none() && saved_idx != 0
            || p.is_resume
                && saved_checkpoint.is_none()
                && p.db
                    .load_task_by_id(&p.task_id)
                    .await?
                    .is_none_or(|row| row.downloaded_bytes != 0)
        {
            return Err(live_resume::conflict());
        }
    } else if audio_checkpoint.is_recording(false)? {
        return Err(live_resume::conflict());
    }
    tracing::info!(
        task_id = %p.task_id,
        segments = segments.len(),
        live = recording,
        fragmented_mp4 = is_fmp4,
        separate_audio = audio_uri.is_some(),
        elapsed_ms = playlist_elapsed(),
        "HLS playlist selected"
    );

    // 点播视频轨的插件分片过滤:被丢弃的分片不再下载,其余保持原绝对序号(AES-128
    // 隐式 IV 依赖它)。指纹随任务持久化,续传时过滤结果变化则放弃续传全量重下。
    let mut segments = segments;
    let mut is_fmp4 = is_fmp4;
    let mut video_filter = String::new();
    if !recording {
        let (kept, fingerprint) = filter_vod_track(
            p,
            &task_ctx,
            &notes,
            SegmentTrack::Video,
            &media_playlist_url,
            &media_raw,
            segments,
            media_sequence,
            target_duration,
        )
        .await?;
        segments = kept;
        video_filter = fingerprint;
        is_fmp4 = segments.iter().any(|s| s.map.is_some());
    }

    // 独立音轨的播放列表在创建任何文件之前解析:拿不到音轨就是真实失败,不能
    // 静默退化成无声输出。直播两轨可独立出现 ENDLIST；点播不能只下载直播音轨的快照。
    let audio_fetched = match &audio_uri {
        Some(uri) => {
            let fetched = parse_m3u8(&p.client, uri, &root_ctx, &p.cancel_token)
                .await
                .map_err(RequestFailure::into_error)
                .map_err(reject_not_hls);
            let Some(audio) =
                recheck_playlist(p, uri, &root_ctx, fetched, recorded_audio && !replacing).await?
            else {
                return finalize_recorded(p, ffmpeg, saved_variant, PLAYLIST_GONE, control).await;
            };
            Some(audio)
        }
        None => None,
    };
    let audio_playlist: Option<AudioPlaylist> = match audio_uri.zip(audio_fetched) {
        Some((uri, fetched)) => match fetched {
            FetchedPlaylist {
                content:
                    M3u8Content::Media {
                        target_duration: 0, ..
                    },
                ..
            } if replacing => {
                return Err(DownloadError::Other(
                    "replacement HLS audio playlist is missing EXT-X-TARGETDURATION".into(),
                ));
            }
            FetchedPlaylist {
                content:
                    M3u8Content::Media {
                        segments: audio_segments,
                        media_sequence: audio_sequence,
                        live: audio_live,
                        target_duration: audio_target_duration,
                        ..
                    },
                raw: audio_raw,
            } => match (recording, audio_live) {
                (false, true) => {
                    return Err(DownloadError::Other(
                        "HLS 独立音轨播放列表缺少 EXT-X-ENDLIST，无法下载".to_string(),
                    ));
                }
                _ => {
                    let mut audio_segments = audio_segments;
                    let mut filter = String::new();
                    if recording {
                        if !matches!(audio_checkpoint, live_resume::Checkpoint::Fresh)
                            && !audio_checkpoint.is_recording(audio_live)?
                        {
                            return Err(live_resume::conflict());
                        }
                    } else {
                        let (kept, fingerprint) = filter_vod_track(
                            p,
                            &task_ctx,
                            &notes,
                            SegmentTrack::Audio,
                            &uri,
                            &audio_raw,
                            audio_segments,
                            audio_sequence,
                            audio_target_duration,
                        )
                        .await?;
                        audio_segments = kept;
                        filter = fingerprint;
                    }
                    Some(AudioPlaylist {
                        uri,
                        segments: audio_segments,
                        media_sequence: audio_sequence,
                        live_target: audio_live.then_some(audio_target_duration),
                        raw: audio_raw,
                        filter,
                    })
                }
            },
            FetchedPlaylist {
                content: M3u8Content::Master { .. },
                ..
            } => {
                return Err(DownloadError::Other(
                    "nested master playlist not supported".to_string(),
                ));
            }
        },
        None => None,
    };

    if !recording
        && audio_playlist
            .as_ref()
            .is_some_and(|audio| audio.segments.is_empty())
    {
        return Err(DownloadError::Other(
            "HLS audio playlist has no segments".into(),
        ));
    }
    let segment_count = segments.len();
    log_info!(
        "[hls-download] task {} found {} segments, media_sequence={}",
        p.task_id,
        segment_count,
        media_sequence
    );

    if !recording && segment_count == 0 {
        return Err(DownloadError::Other(
            "HLS playlist has no segments".to_string(),
        ));
    }
    if replacing && target_duration == 0 {
        return Err(DownloadError::Other(
            "replacement HLS media playlist is missing EXT-X-TARGETDURATION".into(),
        ));
    }

    let (actual_name, dest_path, temp_path) = output_paths(p)?;
    let save_dir = PathBuf::from(&p.save_dir);
    let audio_track: Option<AudioTrack> = audio_playlist.map(|audio| AudioTrack {
        tag: audio_track_tag(&audio.uri),
        playlist_url: audio.uri,
        segments: audio.segments,
        media_sequence: audio.media_sequence,
        live_target: audio.live_target,
        raw: audio.raw,
        filter: audio.filter,
        filter_key: format!("hls_audio_filter_{}", p.task_id),
        temp_path: audio_temp_path(&dest_path),
        resume_key: audio_resume_key(&p.task_id),
    });
    let audio_temp_path = audio_track.as_ref().map(|t| t.temp_path.clone());

    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    if recording {
        crate::recording::journal::ensure_parent(&temp_path).await?;
    } else {
        crate::path_guard::ensure_parent(&temp_path).await?;
    }
    let _audio_lease = if let Some(track) = &audio_track {
        if recording {
            let registered = p.db.audio_partial_name(&p.task_id).await?;
            let expected = crate::path_guard::file_name(&track.temp_path)?;
            if let live_resume::Checkpoint::Legacy { position, tag, .. } = audio_checkpoint
                && (tag != Some(track.tag.as_str())
                    || crate::path_guard::regular_file_bytes(&track.temp_path).await?
                        != Some(position.1))
            {
                return Err(live_resume::conflict());
            }
            if registered != expected
                && (!registered.is_empty()
                    || matches!(audio_checkpoint, live_resume::Checkpoint::Live(_)))
            {
                return Err(live_resume::conflict());
            }
        }
        let legacy_checkpoint = saved_audio.is_some();
        Some(
            output::reserve_audio_partial(&p.db, &p.task_id, &track.temp_path, legacy_checkpoint)
                .await?,
        )
    } else {
        None
    };

    // 直播:没有总长度可言,从当前播放列表起持续录制,停止后按点播同一套收尾定稿。
    if recording {
        return run_live_recording(
            p,
            LiveRecording {
                rolling: live.is_some(),
                checkpoint,
                audio_checkpoint,
                segments,
                media_sequence,
                target_duration,
                playlist_url: media_playlist_url,
                is_fmp4,
                playlist_raw: media_raw,
                variant_tag: chosen_variant.as_ref().map(VariantId::encode),
                replacing,
                audio: audio_track,
                ffmpeg,
                temp_path,
                dest_path,
                actual_name,
                save_dir,
                resume_key: resume_seg_key,
                spec,
            },
            control,
        )
        .await;
    }

    let variant_tag = chosen_variant.as_ref().map(VariantId::encode);
    let video_filter_key = format!("hls_filter_{}", p.task_id);
    let video_track = ResumeTrack {
        segments: &segments,
        media_sequence,
        path: &temp_path,
        resume_key: &resume_seg_key,
        tag: variant_tag.as_deref(),
        filter_key: &video_filter_key,
        filter: &video_filter,
    };
    let meter = SegmentMeter::new(p.speed_limiter.clone());
    let key_cache: KeyCache = Arc::new(Mutex::new(HashMap::new()));
    let video_progress = Arc::new(TrackProgress::new(&segments));
    let shared = Arc::new(SegmentShared {
        client: p.client.clone(),
        spec: Arc::clone(&spec),
        playlist_url: media_playlist_url.clone(),
        header_origin_url: p.url.clone(),
        cancel: p.cancel_token.clone(),
        task_id: p.task_id.clone(),
        key_cache: Arc::clone(&key_cache),
        meter: meter.clone(),
        db: p.db.clone(),
        sink: p.sink.clone(),
        progress: Some(Arc::clone(&video_progress)),
    });
    let mut video_resume = VodResume::validate(
        &shared,
        &video_track,
        saved_checkpoint.as_deref(),
        replacing,
        abandon_resume,
    )
    .await?;
    let audio_progress = audio_track
        .as_ref()
        .map(|track| Arc::new(TrackProgress::new(&track.segments)));
    let prepared_audio = if let Some((track, written)) = audio_track.zip(audio_progress.clone()) {
        let run = AudioRun {
            shared: Arc::new(SegmentShared {
                client: p.client.clone(),
                spec: Arc::clone(&spec),
                playlist_url: track.playlist_url.clone(),
                header_origin_url: p.url.clone(),
                cancel: p.cancel_token.child_token(),
                task_id: p.task_id.clone(),
                db: p.db.clone(),
                sink: p.sink.clone(),
                key_cache,
                meter: meter.clone(),
                progress: Some(Arc::clone(&written)),
            }),
            track,
            written,
            segment_limit: p.segment_count,
            connection_cap: p.connection_cap,
        };
        let mut resume = prepare_audio_track(&run, p.is_resume, replacing).await?;
        if replacing {
            prefetch_init_segments(&run.shared, &run.track.segments, &mut resume.maps).await?;
        }
        Some((run, resume))
    } else {
        None
    };

    if replacing {
        prefetch_init_segments(&shared, &segments, &mut video_resume.maps).await?;
    }

    // Validate both renditions before replacing either file or checkpoint.
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let mut file = video_resume.open(&p.db, &video_track).await?;
    let prepared_audio = if let Some((run, mut resume)) = prepared_audio {
        let file = resume.open(&p.db, &run.track.resume_spec()).await?;
        run.written.resume(resume.bytes, resume.first_idx);
        Some((run, resume, file))
    } else {
        None
    };
    let skip_segments = video_resume.first_idx;
    let mut downloaded_bytes = video_resume.bytes;
    video_progress.resume(downloaded_bytes, skip_segments);
    let retained = downloaded_bytes
        + prepared_audio
            .as_ref()
            .map_or(0, |(_, resume, _)| resume.bytes);
    begin_hls_transfer(
        p,
        &actual_name,
        replacing,
        retained,
        prepared_audio.is_some(),
        None,
    )
    .await?;
    let transfer_started = std::time::Instant::now();
    let mut last_report = transfer_started;

    // -----------------------------------------------------------------------
    // Bounded-concurrency segment download.
    //
    // Each remaining segment downloads + decrypts on its own task. Its
    // connection permit (`Semaphore`, `concurrency` permits) is returned as
    // soon as the body is in memory; the buffer then waits in the reorder
    // window (`ReorderWindow`: bounded both in segments ahead of the writer
    // and in buffered bytes), so a slow head segment no longer idles the other
    // connections. A single writer — this function — drains finished segments
    // **strictly in `seg_idx` order** via a `BTreeMap`. Keeping all writes on
    // one task guarantees:
    //   • one sequential append into one temp file — no per-segment part
    //     files and no merge pass; byte order identical to a sequential run,
    //   • `downloaded_bytes` is accumulated exactly once per segment (no
    //     double-counting / loss under concurrency),
    //   • the resume checkpoint advances monotonically by completed prefix.
    // Speed is measured from received body bytes (`SegmentMeter`), and the
    // speed limiter throttles those reads rather than the writes.
    // Each task computes its IV from its own `seg_idx`, so AES-128-CBC
    // decryption stays correct regardless of completion order.
    // -----------------------------------------------------------------------
    let first_idx = skip_segments;
    let remaining = segment_count.saturating_sub(first_idx);
    let concurrency = cap_connections(
        hls_concurrency(p.segment_count, remaining),
        p.connection_cap,
    );
    log_info!(
        "[hls-download] task {} downloading {} remaining segment(s) with concurrency {}",
        p.task_id,
        remaining,
        concurrency
    );

    // -----------------------------------------------------------------------
    // EXT-X-MAP(fMP4/CMAF 初始化段,#682)预取。
    //
    // init 段(ftyp+moov)与媒体段走不同的写入语义——同一个 init 段通常被
    // 多个连续媒体段共享,必须只写入一次而非每段重复拼接。为保持单一有序
    // writer 的现有并发模型不变,这里在生成媒体段下载任务【之前】,顺序
    // 预取本次运行(`first_idx..segment_count`,即尚未落盘的剩余段)会用到
    // 的每个不同 init 段字节,缓存进 `map_bytes`;写入时机与去重判断见下方
    // writer 循环里的 `should_write_init`。
    //
    // 前缀验证已经缓存的 init 段可直接用于剩余分片，无需再次拉取。
    //
    // 复用 `download_segment_with_retry`(与媒体段完全相同的重试/退避/
    // Range 请求路径),`seg_idx` 传 `usize::MAX` 仅用于失败时的日志诊断,
    // 不代表真实段序号。
    // Sample independently of media writes, including during init prefetch.
    let progress = Arc::new(TaskProgress::new(
        Arc::clone(&video_progress),
        audio_progress,
        variant_bitrate,
    ));
    let mut sampler = spawn_progress_sampler(
        p.progress_tx.clone(),
        p.task_id.clone(),
        meter.clone(),
        ProgressSource::Vod(Arc::clone(&progress)),
        concurrency as u32,
    );
    if !replacing {
        prefetch_init_segments(&shared, &segments[first_idx..], &mut video_resume.maps).await?;
    }
    let mut prefix_proof = video_resume.proof;
    let map_bytes = video_resume.maps;

    // 独立音轨与视频并行下载。音轨出现真实错误时取消整个任务(视频 writer 随之
    // 以取消退出,收尾处用音轨的错误替换);用户取消/暂停时两边都以取消结束。
    let audio_handle = prepared_audio.map(|(run, resume, file)| {
        let parent = p.cancel_token.clone();
        tokio::spawn(async move {
            let result = run_audio_track(run, resume, file).await;
            if let Err(e) = &result
                && !matches!(e, DownloadError::Cancelled)
            {
                parent.cancel();
            }
            result
        })
    });

    let semaphore = Arc::new(Semaphore::new(concurrency));
    let window = Arc::new(ReorderWindow::new(first_idx, concurrency));
    // 已派发未写盘的段数不超过窗口段数上限,结果入队从不阻塞。
    let (result_tx, mut result_rx) = mpsc::channel::<SegmentOutcome>(window.max_ahead);

    let jobs = segment_jobs(&segments, first_idx);
    // dispatcher 持有唯一的发送端;它与其子任务全部结束后 channel 关闭,
    // writer 的 recv 循环才不会在末尾挂起。
    let dispatcher = tokio::spawn(dispatch_segments(
        jobs,
        shared,
        semaphore,
        Arc::clone(&window),
        result_tx,
    ));

    // In-order writer: buffer out-of-order completions and flush the contiguous
    // prefix starting at `next_to_write`.
    let mut pending: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut next_to_write = first_idx;
    // 最近一次落库的检查点覆盖到的段序号(不含)。
    let mut checkpointed = first_idx;
    // 同步失败后系统可能已丢弃脏页，再次同步成功也不能证明数据落盘。
    let mut checkpoint_failed = false;
    let mut last_checkpoint = std::time::Instant::now();
    let mut fatal_error: Option<DownloadError> = None;
    // EXT-X-MAP(#682):跟踪"磁盘上最后一次写入的 init 段"(uri, byte_range)。
    // 续传后，已验证前缀的最后一段带有磁盘上最后写入的 init 段。解析时已
    // 按 RFC 8216 粘性传播 map，同一 map 的连续分片无需重复写入。
    let mut last_written_map: Option<MapKey> = if first_idx == 0 {
        None
    } else {
        segments
            .get(first_idx - 1)
            .and_then(|s| s.map.as_ref())
            .map(|m| (m.uri.clone(), m.byte_range))
    };

    'writer: while next_to_write < segment_count {
        // Writer-side cancellation check (mirrors the original between-segment
        // check). Cancel the token so producers abort, flush progress, exit.
        if p.cancel_token.is_cancelled() {
            fatal_error = Some(DownloadError::Cancelled);
            break;
        }

        // If the next segment isn't buffered yet, wait for more completions.
        while !pending.contains_key(&next_to_write) {
            match result_rx.recv().await {
                Some((idx, Ok(data))) => {
                    pending.insert(idx, data);
                }
                Some((idx, Err(e))) => {
                    // A segment failed permanently. Cancel siblings and stop;
                    // the partial prefix already on disk is kept for resume.
                    tracing::debug!(
                        "[hls-download] task {} segment {} failed: {}",
                        p.task_id,
                        idx,
                        e
                    );
                    p.cancel_token.cancel();
                    fatal_error = Some(e);
                    break 'writer;
                }
                None => {
                    // Channel closed before producing `next_to_write`: every
                    // worker exited without delivering it. Besides a user
                    // cancel this means a worker died (panic), which must
                    // surface as a failure instead of leaving the task in
                    // "downloading" with nothing running.
                    if fatal_error.is_none() {
                        fatal_error = Some(if p.cancel_token.is_cancelled() {
                            DownloadError::Cancelled
                        } else {
                            DownloadError::Other(format!(
                                "HLS segment workers exited unexpectedly before segment {}",
                                next_to_write
                            ))
                        });
                    }
                    break 'writer;
                }
            }
        }

        // Flush every contiguous segment we already have, in order.
        while let Some(output_data) = pending.remove(&next_to_write) {
            let seg_idx = next_to_write;

            // Stop flushing promptly on cancellation. Segments already written
            // (the contiguous prefix) stay on disk with a matching checkpoint,
            // so a later resume continues cleanly; this in-memory segment and
            // the rest of `pending` are discarded (they will be re-downloaded).
            if p.cancel_token.is_cancelled() {
                drop(output_data);
                fatal_error = Some(DownloadError::Cancelled);
                break 'writer;
            }

            // EXT-X-MAP(#682):若本段生效的 init 段与磁盘上最后写入的不同
            // (首次出现,或播放列表中途切换了 init 段),需要在本段媒体字节
            // 之前先写入 init 字节。两者作为同一次"写入尝试"共享下面的
            // seg_start_pos 回退点与 downloaded_bytes 计数,任一部分失败都整体
            // 回退(避免只落盘半个 init 段或"init 有、媒体段无"的不一致状态)。
            let current_map_key = segments[seg_idx]
                .map
                .as_ref()
                .map(|m| (m.uri.clone(), m.byte_range));
            let init_chunk: Option<&[u8]> =
                if should_write_init(last_written_map.as_ref(), current_map_key.as_ref()) {
                    match current_map_key.as_ref().and_then(|k| map_bytes.get(k)) {
                        Some(data) => Some(data.as_slice()),
                        None => {
                            // 理论不可达:预取阶段已为 first_idx..segment_count 内
                            // 出现的每个不同 map 下载好字节;缺失说明预取逻辑与
                            // 这里的判定不一致(bug)。报错而非静默跳过 init 段——
                            // 跳过会产出不可解码的 fMP4 输出却标记任务完成。
                            fatal_error = Some(DownloadError::Other(format!(
                                "internal error: init segment for {:?} was not prefetched",
                                current_map_key
                            )));
                            break 'writer;
                        }
                    }
                } else {
                    None
                };

            // Write to file (init chunk, if any, then the media segment bytes).
            // 限速已在读取 body 时生效,这里整块追加。
            //
            // seg_start_pos 是本次写入前文件的逻辑长度。resume 时文件已被
            // truncate 到恰好 safe_size(== 初始 downloaded_bytes),此后每次
            // 迭代以 append 方式精确追加写入的字节数,故文件磁盘长度始终等于
            // downloaded_bytes —— 用它作为出错回退点是准确的。
            let seg_start_pos = downloaded_bytes;
            let written_len = match append_segment(&mut file, init_chunk, &output_data).await {
                Ok(written) => written,
                Err(e) => {
                    // 写入中途失败(常见:磁盘满 ENOSPC)。本次迭代(可能含 init 段
                    // + 媒体段)已部分写入,先把文件回退到写入前的长度,避免残留
                    // 半截数据污染后续 resume(与 dash_downloader 的
                    // set_len(start_pos) 兜底一致)。回退失败仅记录日志,不掩盖
                    // 原始写入错误。
                    if let Err(trunc_err) = file.set_len(seg_start_pos as u64).await {
                        tracing::error!(
                            "[hls] task {} segment {} rollback set_len({}) failed: {}",
                            p.task_id,
                            seg_idx,
                            seg_start_pos,
                            trunc_err
                        );
                    }
                    p.cancel_token.cancel();
                    fatal_error = Some(write_failure(e));
                    break 'writer;
                }
            };

            if init_chunk.is_some() {
                last_written_map = current_map_key;
            }
            downloaded_bytes += written_len;
            next_to_write += 1;
            video_progress.wrote(seg_idx, written_len, downloaded_bytes);
            window.written(next_to_write, output_data.len());

            // 检查点记录已完整落盘的连续前缀及兼容证据。按间隔节流，退出时补写。
            if last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL {
                if let Err(error) = save_checkpoint(
                    &mut file,
                    &temp_path,
                    &p.db,
                    &resume_seg_key,
                    &format_vod_checkpoint(
                        &mut prefix_proof,
                        &video_track,
                        &map_bytes,
                        next_to_write,
                        downloaded_bytes,
                    ),
                )
                .await
                {
                    checkpoint_failed = true;
                    fatal_error = Some(error);
                    p.cancel_token.cancel();
                    break 'writer;
                }
                checkpointed = next_to_write;
                last_checkpoint = std::time::Instant::now();
                persist_display_total(&p.db, &p.task_id, progress.snapshot().1).await;
            }

            // Progress reporting (every 200ms)
            if last_report.elapsed().as_millis() >= 200 {
                let (written, total) = progress.snapshot();
                if p.progress_tx
                    .send(hls_progress(
                        &p.task_id,
                        &meter,
                        written,
                        total,
                        concurrency as u32,
                        Some(progress.fragments()),
                    ))
                    .await
                    .is_err()
                {
                    tracing::debug!("download progress receiver closed");
                    p.cancel_token.cancel();
                    fatal_error = Some(DownloadError::Cancelled);
                    break 'writer;
                }
                last_report = std::time::Instant::now();
            }

            log_info!(
                "[hls-download] task {} segment {}/{} done, {} bytes total",
                p.task_id,
                seg_idx + 1,
                segment_count,
                downloaded_bytes
            );
        }
    }

    // Ensure producers stop and are reaped before we touch the file further.
    // On error/cancel the token is already cancelled; either way drain the
    // handles so no task outlives this function.
    if fatal_error.is_some() {
        p.cancel_token.cancel();
    }
    // Drop the receiver FIRST: on the error/cancel path the writer stopped
    // recv'ing, so a producer parked in `tx.send().await` (bounded channel at
    // capacity) would block forever and hang the join below. Closing the
    // receiver makes those sends return `Err` immediately, letting every
    // producer unwind. On the success path the channel is already drained, so
    // this is a no-op.
    drop(result_rx);
    match dispatcher.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            if matches!(fatal_error, None | Some(DownloadError::Cancelled)) {
                fatal_error = Some(error);
            } else {
                crate::logger::report_warning("hls-download", "join_segment_dispatcher", &error);
            }
        }
        Err(error) if error.is_cancelled() && p.cancel_token.is_cancelled() => {
            tracing::debug!("HLS segment dispatcher cancelled");
        }
        Err(error) => {
            crate::logger::report_error("hls-download", "join_segment_dispatcher", &error);
            if matches!(fatal_error, None | Some(DownloadError::Cancelled)) {
                fatal_error = Some(DownloadError::Other(format!(
                    "HLS segment dispatcher failed: {error}"
                )));
            }
        }
    }
    // 音轨在采样器停止之前收尾:视频先完成时,音轨剩余进度仍要持续上报。
    let audio_result = match audio_handle {
        Some(handle) => Some(match handle.await {
            Ok(result) => result,
            Err(error) if error.is_cancelled() && p.cancel_token.is_cancelled() => {
                tracing::debug!("HLS audio worker cancelled");
                Err(DownloadError::Cancelled)
            }
            Err(error) => {
                crate::logger::report_error("hls-download", "join_audio_worker", &error);
                Err(DownloadError::Other(format!(
                    "HLS audio track task failed: {error}"
                )))
            }
        }),
        None => None,
    };
    sampler.abort();
    if let Err(error) = (&mut sampler.0).await {
        if error.is_cancelled() {
            tracing::debug!("HLS progress sampler stopped");
        } else {
            crate::logger::report_error("hls-download", "join_progress_sampler", &error);
            if matches!(fatal_error, None | Some(DownloadError::Cancelled)) {
                fatal_error = Some(DownloadError::Other(format!(
                    "HLS progress sampler failed: {error}"
                )));
            }
        }
    }
    let mut audio_bytes = 0i64;
    match audio_result {
        Some(Ok(n)) => audio_bytes = n,
        Some(Err(DownloadError::Cancelled)) => {
            if fatal_error.is_none() {
                fatal_error = Some(DownloadError::Cancelled);
            }
        }
        // 音轨的真实错误触发了任务级取消,视频侧只会看到 Cancelled:以音轨错误为准。
        Some(Err(e)) => {
            if matches!(fatal_error, None | Some(DownloadError::Cancelled)) {
                fatal_error = Some(e);
            }
        }
        None => {}
    }
    tracing::info!(
        task_id = %p.task_id,
        outcome = match &fatal_error {
            None => "completed",
            Some(DownloadError::Cancelled) => "cancelled",
            Some(_) => "failed",
        },
        segments_written = next_to_write - first_idx,
        video_bytes = downloaded_bytes,
        audio_bytes,
        elapsed_ms = transfer_started.elapsed().as_millis() as u64,
        "HLS VOD transfer finished"
    );

    let checkpoint = (next_to_write > checkpointed && !checkpoint_failed).then(|| {
        format_vod_checkpoint(
            &mut prefix_proof,
            &video_track,
            &map_bytes,
            next_to_write,
            downloaded_bytes,
        )
    });
    if finish_checkpoint(
        &mut file,
        &temp_path,
        &p.db,
        &resume_seg_key,
        checkpoint.as_deref(),
        &mut fatal_error,
    )
    .await
        && !checkpoint_failed
    {
        checkpointed = next_to_write;
    }
    video_progress.mark_checkpoint(checkpointed);
    if let Some(err) = fatal_error {
        let (written, total) = progress.snapshot();
        if let Err(error) = p.db.update_task_progress(&p.task_id, written).await {
            crate::logger::report_warning("hls-download", "persist_failed_progress", &error);
        }
        persist_display_total(&p.db, &p.task_id, total).await;
        if let Some(fragments) = progress.checkpointed_fragments()
            && p.progress_tx
                .send(ProgressUpdate {
                    task_id: p.task_id.clone(),
                    runtime: Some(hls_runtime(
                        &p.task_id,
                        &meter.tracker,
                        concurrency as u32,
                        Some(fragments),
                    )),
                    cache_runtime_only: true,
                    ..Default::default()
                })
                .await
                .is_err()
        {
            tracing::debug!("download progress receiver closed");
        }
        return Err(err);
    }

    drop(file);

    // 全部分段已落盘:总量从估值收敛为实际字节(进度 = 100%),先落库再上报。manager
    // 对下载中帧有 500ms 节流,最后一帧若被吞,转封装 / mux 期间会一直停在 9x%;
    // 携带文件名的帧必定转发(名字不变,只用于越过节流)。
    let total_written = downloaded_bytes + audio_bytes;
    persist_display_total(&p.db, &p.task_id, total_written).await;
    if p.progress_tx
        .send(ProgressUpdate {
            file_name: actual_name.clone(),
            ..hls_progress(
                &p.task_id,
                &meter,
                total_written,
                total_written,
                concurrency as u32,
                Some(progress.fragments()),
            )
        })
        .await
        .is_err()
    {
        tracing::debug!("download progress receiver closed");
    }

    let (total, path) = finalize_recording(
        p,
        FinalizeInput {
            temp_path,
            dest_path,
            save_dir,
            audio_temp_path,
            ffmpeg,
            actual_name,
            resume_key: Some(resume_seg_key),
            is_fmp4,
            downloaded_bytes,
            audio_bytes,
        },
        &p.cancel_token,
    )
    .await?;
    Ok(HlsOutput {
        total,
        path,
        delivery: None,
    })
}

async fn begin_hls_transfer(
    p: &DownloadParams,
    actual_name: &str,
    replacing: bool,
    retained: i64,
    has_audio: bool,
    live_runtime: Option<TaskRuntime>,
) -> Result<(), DownloadError> {
    if replacing {
        if !has_audio {
            p.db.delete_config(&audio_resume_key(&p.task_id)).await?;
        }
        p.db.confirm_hls_source(&p.task_id, retained).await?;
    }
    p.db.update_task_file_info(&p.task_id, actual_name, 0)
        .await?;
    crate::downloader::enter_run_phase(&p.db, &p.task_id, 1).await?;
    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            runtime: live_runtime,
            downloaded_bytes: retained,
            status: 1,
            file_name: actual_name.to_owned(),
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("download progress receiver closed");
    }
    Ok(())
}

/// [`finalize_recording`] 的输入:录制阶段结束后落盘产物的全部事实。
struct FinalizeInput {
    temp_path: PathBuf,
    dest_path: PathBuf,
    save_dir: PathBuf,
    audio_temp_path: Option<PathBuf>,
    ffmpeg: Option<PathBuf>,
    actual_name: String,
    /// Only VOD may retire its checkpoints here. Live delivery owns both until reconciliation.
    resume_key: Option<String>,
    is_fmp4: bool,
    downloaded_bytes: i64,
    audio_bytes: i64,
}

/// 收尾改名后的文件名帧(状态仍为下载中;外层持久化完成状态后才发终帧)。
async fn send_output_frame(p: &DownloadParams, path: &Path, size: i64) {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: size,
            total_bytes: size,
            status: 1,
            error_message: String::new(),
            file_name,
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("download progress receiver closed");
    }
}

/// 段写盘失败 → 任务错误。磁盘满给出明确提示,便于用户区分"磁盘满"与普通 IO 错误。
fn write_failure(e: std::io::Error) -> DownloadError {
    if e.kind() == std::io::ErrorKind::StorageFull || e.raw_os_error() == Some(28) {
        DownloadError::Other("磁盘空间不足，请清理磁盘后重试".to_string())
    } else {
        DownloadError::Io(e)
    }
}

/// 把毫秒级精度的 f32 时长转成 f64(避免 `6.006f32 as f64` 的尾数噪声)。
fn duration_f64(d: f32) -> f64 {
    d.to_string()
        .parse::<f64>()
        .unwrap_or_else(|_| f64::from(d))
}

/// 记录一条 warning 活动;写入失败只留日志,不影响录制。
async fn record_task_warning(
    db: &crate::db::Db,
    sink: &dyn EventSink,
    task_id: &str,
    message: impl Into<String>,
) {
    if let Err(journal_error) =
        crate::task_activity::record(db, sink, task_id, "warning", message, None).await
    {
        crate::log_error!(
            "[task-activity] failed to persist warning: {}",
            journal_error
        );
    }
}
