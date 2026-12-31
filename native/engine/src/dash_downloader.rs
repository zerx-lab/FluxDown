use crate::category_route::record_audio_output;
use crate::media_output::effective_ffmpeg;
use crate::media_output::ffmpeg_usable;
use crate::output::build_audio_path;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use futures_util::StreamExt;
use reqwest::Client;
use tokio::fs::File;
use tokio::io::{AsyncBufReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};

use crate::db::{DashPairVideoCheckpoint, DashRawVideo};
use crate::downloader::DB_SAVE_INTERVAL_SECS;
use crate::downloader::outcome::WorkerOutcome;
use crate::error::DownloadError;
use crate::events::EventSink;
use crate::http_client::{SEGMENT_HEADER_TIMEOUT, SEGMENT_IDLE_TIMEOUT, SMALL_REQUEST_TIMEOUT};
use crate::http_exchange::{DownloadSpec, Rejection};
use crate::http_request::RequestTrace;
use crate::intercept_port::InterceptStage;
use crate::job::ProgressSender;
use crate::job::{DownloadParams, ProgressUpdate};
use crate::logger::log_info;
use crate::model::HlsQualityOption;
use crate::model::{TaskRuntime, TaskSegment};
use crate::naming::{extract_from_url, sanitize_filename};
use crate::output;
use crate::path_guard::TEMP_EXT;
use crate::publication::ReusePublication;
use crate::recording::{Control, journal};
use crate::request_spec::RequestSpec;
use crate::selection::SelectionOutcome;
use crate::transfer_activity::TransferTracker;

mod checkpoint;

use checkpoint::TrackPrefix;

mod live;

fn dash_runtime(task_id: &str, state: &ProgressState) -> TaskRuntime {
    TaskRuntime {
        task_id: task_id.to_owned(),
        sampled_at_ms: chrono::Utc::now().timestamp_millis(),
        sample_sequence: crate::transfer_activity::next_sample_sequence(),
        active_transfers: Some(state.tracker.active()),
        connected_peers: None,
        parallelism_limit: Some(1),
        total_bytes: state.total_bytes,
        segments: state
            .geometry
            .iter()
            .map(|s| TaskSegment {
                index: s.index,
                start_byte: s.start_byte,
                end_byte: s.end_byte,
                downloaded_bytes: s.downloaded_bytes,
                active: s.active,
            })
            .collect(),
        ..Default::default()
    }
}

const MAX_RETRIES: u32 = 3;
const RETRY_BASE_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
const QUALITY_SELECTION_TIMEOUT_SECS: u64 = 60;
const MAX_SEGMENTS: usize = 100_000;
/// 轨对模式：单轨超过该大小且探测到全长（= Range 能力有 206 实证）时，
/// 走 segment_coordinator 多段并发下载；否则保持单流。与 advisor 的
/// SINGLE_SEGMENT_THRESHOLD 对齐（2MB 以下拆分无收益）。
const MULTI_SEGMENT_TRACK_THRESHOLD: i64 = 2 * 1024 * 1024;

#[derive(Clone)]
struct DashSegment {
    /// 清单给出的原始地址。续传指纹只看它，不受插件地址改写影响。
    url: String,
    range: Option<String>,
    /// 仅 DASH SegmentTemplate：`$Number$` 取值。
    number: Option<u64>,
    /// 仅 DASH SegmentTemplate：`$Time$` 取值。
    time: Option<u64>,
    /// 插件 `segments` 阶段改写后的请求地址（如逐片签名）；`None` = 请求 `url`。
    rewritten: Option<String>,
}

impl DashSegment {
    /// 实际发请求用的地址。
    fn fetch_url(&self) -> &str {
        self.rewritten.as_deref().unwrap_or(&self.url)
    }
}

struct ProgressState {
    downloaded_bytes: i64,
    /// 已知总大小（0 = 未知）。track-pair 模式下为两轨 Content-Length 之和。
    total_bytes: i64,
    last_report: std::time::Instant,
    last_db_save: std::time::Instant,
    tracker: TransferTracker,
    geometry: Vec<crate::job::SegmentProgressInfo>,
}

/// 一次 DASH 请求发送失败的归类。
enum SendFailure {
    /// 瞬时失败（网络错误、响应头超时）：调用方按各自的重试策略处理。
    Transient(DownloadError),
    /// 服务器拒绝凭据且插件没有换发（401 / 403 / 410），响应已释放。
    Refused(reqwest::Error),
    /// 不可重试：取消，或插件 `refresh` 阶段要求中止任务。
    Abort(DownloadError),
}

impl SendFailure {
    fn into_error(self) -> DownloadError {
        match self {
            Self::Transient(e) | Self::Abort(e) => e,
            Self::Refused(e) => e.into(),
        }
    }
}

/// 以请求身份 `spec` 构造一次 DASH GET：以用户清单 `reference_url` 为凭据锚点，Cookie /
/// Authorization / Referer 按 [`crate::credential_scope`] 逐跳判定，按站点请求头随身份切换。
fn dash_get<'s>(
    client: &Client,
    spec: &'s RequestSpec,
    reference_url: &str,
    url: &str,
    range: Option<&str>,
) -> crate::http_request::HttpRequest<'s> {
    let req = crate::http_exchange::build_request(client, url, reqwest::Method::GET, spec)
        .anchor(reference_url);
    match range {
        Some(r) => req.header("Range", format!("bytes={r}")),
        None => req,
    }
}

enum DashRequest {
    Manifest,
    TrackProbe,
    Segment,
}

/// 一次 DASH 运行内发请求用的上下文。请求身份（Cookie / Referer / 请求头 / 按站点
/// 请求头）全部取自运行级共享的 [`DownloadSpec`]，凭据刷新后其后的请求立即换用新身份。
struct SegmentDownloadContext<'a> {
    client: &'a Client,
    /// 运行级请求身份；被拒（401 / 403 / 410）时经插件 `refresh` 阶段换发。
    spec: &'a DownloadSpec,
    /// Cookie / 凭据类请求头的同源判定基准。
    reference_url: &'a str,
    cancel_token: &'a tokio_util::sync::CancellationToken,
    task_id: &'a str,
    /// 块级进度上报通道（200ms 节流，见 stream_segment）。
    progress_tx: &'a ProgressSender,
    /// 块级 DB 进度持久化（5s 节流，单调写入防进度回退）。
    db: &'a crate::db::Db,
    sink: &'a dyn EventSink,
    offline_pair: bool,
}

impl SegmentDownloadContext<'_> {
    /// 以身份 `used` 发出一次请求，与取消、响应头超时竞速；不判定状态码。
    async fn send_once(
        &self,
        used: &RequestSpec,
        what: &str,
        header_timeout: std::time::Duration,
        url: &str,
        range: Option<&str>,
        trace: &mut RequestTrace,
    ) -> Result<reqwest::Response, SendFailure> {
        let req = dash_get(self.client, used, self.reference_url, url, range);
        tokio::select! {
            _ = self.cancel_token.cancelled() => Err(SendFailure::Abort(DownloadError::Cancelled)),
            sent = tokio::time::timeout(header_timeout, req.send_tracked(trace)) => match sent {
                Ok(Ok(resp)) => Ok(resp),
                Ok(Err(e)) => Err(SendFailure::Transient(e)),
                Err(_) => Err(SendFailure::Transient(DownloadError::Other(format!(
                    "{what} stalled: no response headers within {header_timeout:?}"
                )))),
            },
        }
    }

    /// 发请求并返回响应；除 [`SendFailure::Refused`] 外不判定状态码。中性 UA 脱困与
    /// 插件凭据刷新各至多重发一次。
    async fn send(
        &self,
        kind: DashRequest,
        url: &str,
        range: Option<&str>,
    ) -> Result<reqwest::Response, SendFailure> {
        let (what, header_timeout) = match kind {
            DashRequest::Manifest => ("DASH manifest", SMALL_REQUEST_TIMEOUT),
            DashRequest::TrackProbe => ("DASH probe", SMALL_REQUEST_TIMEOUT),
            DashRequest::Segment => ("DASH segment", SEGMENT_HEADER_TIMEOUT),
        };
        let mut retried_ua = false;
        let mut refreshed = false;
        loop {
            let (target, used) = self.spec.request_for(url);
            let mut trace = RequestTrace::default();
            let resp = self
                .send_once(&used, what, header_timeout, &target, range, &mut trace)
                .await?;
            if resp.status().is_success() {
                match kind {
                    DashRequest::Segment => self.spec.confirm(&used),
                    // 证明当前凭据有效，但首个数据请求仍可在普通 403 时切换 UA。
                    DashRequest::Manifest | DashRequest::TrackProbe => {
                        self.spec.confirm_metadata(&used);
                    }
                }
                self.spec
                    .persist_confirmed_ua(&used, self.db, self.task_id)
                    .await;
                return Ok(resp);
            }
            if !retried_ua
                && self
                    .spec
                    .escape_bot_challenge(&used, &resp, &trace, self.db, self.task_id)
                    .await
                    .is_some()
            {
                retried_ua = true;
                continue;
            }
            if refreshed {
                return Ok(resp);
            }
            match self
                .spec
                .refresh_rejected(&used, resp)
                .await
                .map_err(SendFailure::Abort)?
            {
                Rejection::Resend => refreshed = true,
                Rejection::Unhandled(resp) => return Ok(resp),
                Rejection::Refused(error) => return Err(SendFailure::Refused(error)),
            }
        }
    }
}

/// 音频轨的请求身份：沿用当前凭据，但 UA 脱困、刷新次数与成功记录独立于视频轨。
/// 两轨常在不同主机，视频轨成功不能证明音频轨的首个 403 与 UA 无关。
///
/// 凭据仍归属画面地址：音轨地址可能由网页给出，跨站时不能收到画面站点的登录状态。
fn audio_identity(p: &DownloadParams, video: &DownloadSpec) -> Arc<DownloadSpec> {
    Arc::new(
        DownloadSpec::new(RequestSpec {
            credential_origin: Some(p.url.clone()),
            ..(*video.current()).clone()
        })
        .with_connection_cap(p.connection_cap)
        .with_refresher(crate::intercept::Refresher::for_params(
            p,
            crate::url_kind::ProtocolKind::Dash,
        )),
    )
}

fn request_ctx<'a>(
    p: &'a DownloadParams,
    spec: &'a DownloadSpec,
    reference_url: &'a str,
) -> SegmentDownloadContext<'a> {
    SegmentDownloadContext {
        client: &p.client,
        spec,
        reference_url,
        cancel_token: &p.cancel_token,
        task_id: &p.task_id,
        progress_tx: &p.progress_tx,
        db: &p.db,
        sink: p.sink.as_ref(),
        offline_pair: p.audio_url.is_some() && p.spec.offline_delivery.is_some(),
    }
}

/// 单独运行一次 DASH 下载并落定终态（不经 manager）。
pub async fn run_dash_download(params: DownloadParams) {
    let (db, progress_tx) = (params.db.clone(), params.progress_tx.clone());
    let task_id = params.task_id.clone();
    let control = Control::new(&task_id);
    run_dash_download_with_identity(params, None, Some(&control))
        .await
        .commit_standalone(&db, &task_id, &progress_tx)
        .await;
}

pub(crate) async fn run_dash_download_with_identity(
    mut params: DownloadParams,
    active_identity: Option<&std::sync::Arc<crate::http_exchange::ActiveRequestIdentity>>,
    control: Option<&Control>,
) -> WorkerOutcome {
    let local = Control::new(&params.task_id);
    let control = control.unwrap_or(&local);
    let mut failed_audio = false;
    let result = async {
        if params
            .db
            .recording_journal(&params.task_id)
            .await?
            .is_some()
        {
            return Err(DownloadError::Other(
                "DASH recording delivery unresolved".into(),
            ));
        }
        let (total, landed, delivery) =
            run_dash_download_inner(&mut params, active_identity, &mut failed_audio, control)
                .await?;
        let replaced = crate::category_route::finalize_output(
            &params,
            crate::url_kind::ProtocolKind::Dash,
            Some(landed.clone()),
        )
        .await?;
        let total = replaced.as_ref().map_or(total, |(_, size)| *size);
        let recording = delivery.is_some();
        if let Some(delivery) = delivery {
            let task = params
                .db
                .load_task_by_id(&params.task_id)
                .await?
                .ok_or_else(|| {
                    DownloadError::Other("DASH task missing after publication".into())
                })?;
            let path = Path::new(&task.save_dir).join(&task.file_name);
            if replaced.as_ref().map_or_else(
                || path != landed.as_ref(),
                |(name, _)| name != &task.file_name,
            ) {
                return Err(DownloadError::Other("DASH recording output changed".into()));
            }
            journal::landed(&params.db, &params.task_id, delivery, &path).await?;
            if task.total_bytes != total {
                params
                    .db
                    .update_task_file_info(&params.task_id, &task.file_name, total)
                    .await?;
            }
            if task.downloaded_bytes != total {
                params
                    .db
                    .update_task_progress(&params.task_id, total)
                    .await?;
            }
        }
        Ok((total, recording))
    }
    .await;
    match result {
        Ok((total, recording)) => {
            let file_name = match params.db.load_task_by_id(&params.task_id).await {
                Ok(Some(task)) => task.file_name,
                _ => String::new(),
            };
            let mut outcome = WorkerOutcome::completed(params.task_id.clone(), total, file_name);
            if recording && let WorkerOutcome::Completed(completion) = &mut outcome {
                let db = params.db.clone();
                let task_id = params.task_id.clone();
                completion.after_commit = Some(crate::downloader::outcome::AfterCommit::recording(
                    async move {
                        if let Err(error) = journal::reconcile(&db, &task_id).await {
                            crate::logger::report_warning(
                                "dash-download",
                                "retire recording receipt",
                                &error,
                            );
                        }
                    },
                ));
            }
            outcome
        }
        Err(error) => {
            if !matches!(error, DownloadError::Cancelled) {
                crate::logger::report_error("dash-download", "run task", &error);
            }
            let mut outcome = WorkerOutcome::from_transfer_error(&error);
            if let WorkerOutcome::Failed(failure) = &mut outcome {
                failure.fully_downloaded = false;
                failure.failed_audio = Some(failed_audio);
            }
            outcome
        }
    }
}

enum Rendered {
    Separate,
    Product(crate::media_output::Product),
    Output(crate::media_output::Produced),
}

// VOD publishes raw tracks before muxing. Recordings must instead render from
// their sealed partials and publish once, without changing either watermark.
async fn render_tracks(
    p: &DownloadParams,
    dest: &Path,
    audio: Option<&Path>,
    total_bytes: i64,
    target: &Path,
    recording: bool,
) -> Result<Rendered, DownloadError> {
    use crate::media_output::{MuxInputs, StageInput, StageOutcome};
    use crate::media_plan::{OutputPlan, SourceFormat};
    let save_dir = target
        .parent()
        .ok_or_else(|| DownloadError::Other("invalid DASH output".into()))?;
    let file_name = crate::path_guard::file_name(target)?;
    let global = OutputPlan::load(&p.db).await;
    let source = SourceFormat::sniff(dest).await;
    let shutdown_fallback = || async {
        crate::media_output::record_warning(
            p,
            "DASH 停机时结束封装，已原样保存录制轨道".to_owned(),
        )
        .await;
        if audio.is_some() {
            Rendered::Separate
        } else {
            Rendered::Output(crate::media_output::Produced::Keep { ext: source.ext() })
        }
    };
    if recording && p.db.closing.is_cancelled() && !p.cancel_token.is_cancelled() {
        return Ok(shutdown_fallback().await);
    }
    // ffmpeg 只在需要时探测：无插件参与且方案用不到 ffmpeg 时不起进程。
    let wants_stage = crate::intercept::wants(
        p.interceptor.as_ref(),
        crate::intercept_port::InterceptStage::Remux,
    );
    let mut ffmpeg: Option<Option<&Path>> = None;
    let candidate = effective_ffmpeg(p);
    let probe = || async {
        tokio::select! {
            biased;
            _ = p.cancel_token.cancelled() => false,
            _ = p.db.closing.cancelled(), if recording => false,
            result = ffmpeg_usable(candidate) => result,
        }
    };
    if wants_stage {
        ffmpeg = Some(probe().await.then_some(candidate));
    }
    if recording && p.db.closing.is_cancelled() && !p.cancel_token.is_cancelled() {
        return Ok(shutdown_fallback().await);
    }

    let stage_cancel = p.cancel_token.child_token();
    let stage = crate::media_output::plugin_stage(
        p,
        StageInput {
            protocol: crate::url_kind::ProtocolKind::Dash,
            save_dir,
            video: dest,
            audio,
            source,
            file_name,
            total_bytes,
            ffmpeg_available: ffmpeg.flatten().is_some(),
        },
        &global,
        &stage_cancel,
    );
    let stage = if recording {
        crate::media_output::abandon_on_shutdown(&p.db, &stage_cancel, stage).await
    } else {
        stage.await
    };
    let (plan, workspace) = match stage {
        Err(DownloadError::Cancelled)
            if recording && p.db.closing.is_cancelled() && !p.cancel_token.is_cancelled() =>
        {
            return Ok(shutdown_fallback().await);
        }
        Err(error) => return Err(error),
        Ok(StageOutcome::Plan { plan, workspace }) => (plan, workspace),
        Ok(StageOutcome::Product(product)) => return Ok(Rendered::Product(product)),
    };

    let mut steps = crate::media_output::plan_steps(&plan, &global, source, audio.is_some(), true);
    let needs_ffmpeg = steps
        .iter()
        .any(|s| matches!(s, crate::media_output::Step::Ffmpeg(_)));
    let ffmpeg = match ffmpeg {
        Some(probed) => probed,
        None if needs_ffmpeg => probe().await.then_some(candidate),
        None => None,
    };
    if ffmpeg.is_none() && needs_ffmpeg {
        steps = crate::media_output::plan_steps(&plan, &global, source, audio.is_some(), false);
    }
    let render_cancel = p.cancel_token.child_token();
    let inputs = MuxInputs {
        task_id: &p.task_id,
        video: dest,
        audio,
        work_dir: save_dir,
        ffmpeg,
        expected_bytes: u64::try_from(total_bytes).unwrap_or(0),
        cancel: &render_cancel,
        workspace: workspace.as_ref(),
    };
    let work = crate::media_output::produce(&inputs, &steps);
    let produced = if recording {
        crate::media_output::abandon_on_shutdown(&p.db, &render_cancel, work).await
    } else {
        work.await
    };
    let produced = match produced {
        Ok((produced, fallback)) => {
            if let Some(message) = fallback {
                crate::media_output::record_warning(p, message).await;
            }
            produced
        }
        Err(DownloadError::Cancelled)
            if recording && p.db.closing.is_cancelled() && !p.cancel_token.is_cancelled() =>
        {
            return Ok(shutdown_fallback().await);
        }
        Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
        Err(error) if audio.is_some() => {
            log_info!(
                "[dash-download] task {} audio+video mux failed: {}",
                p.task_id,
                error
            );
            crate::media_output::record_warning(
                p,
                format!("音频轨与视频合并失败（{error}），已分别保存视频和音频"),
            )
            .await;
            return Ok(Rendered::Separate);
        }
        Err(error) => return Err(error),
    };
    Ok(Rendered::Output(produced))
}

async fn finish_output(
    p: &DownloadParams,
    raw_video: Arc<Path>,
    audio: Option<&Path>,
    total_bytes: i64,
) -> Result<(Arc<Path>, bool), DownloadError> {
    use crate::media_output::Produced;
    let dest = raw_video.as_ref();
    let checkpoint = dash_resume_key(&p.task_id);
    let save_dir = dest
        .parent()
        .ok_or_else(|| DownloadError::Other("invalid DASH output".into()))?;
    let file_name = crate::path_guard::file_name(dest)?;
    let stem = dest
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let avoid = crate::media_output::sibling_avoid(p).await;
    let produced = match render_tracks(p, dest, audio, total_bytes, dest, false).await? {
        Rendered::Separate => return Ok((raw_video, false)),
        Rendered::Output(produced) => produced,
        Rendered::Product(product) => {
            let (path, _) =
                crate::media_output::adopt_product(p, save_dir, product, Some(dest), &avoid)
                    .await?;
            if path.as_ref() != dest {
                remove_file_logged(dest).await;
            }
            if let Some(audio) = audio
                && let Err(error) =
                    output::remove_muxed_audio(&p.db, &p.task_id, audio, false).await
            {
                crate::logger::report_warning("dash-download", "remove_temporary_file", &error);
            }
            return Ok((path, true));
        }
    };
    let current_ext = dest.extension().and_then(|e| e.to_str()).unwrap_or("");
    let (src, ext) = match produced {
        Produced::Keep { ext: Some(ext) } if !ext.eq_ignore_ascii_case(current_ext) => {
            (dest.to_path_buf(), ext.to_string())
        }
        Produced::Keep { .. } => return Ok((raw_video, true)),
        Produced::File { path, ext } => (path, ext),
    };
    // 原始轨在发布前已落盘，只有新产物需要同步。
    if src != dest {
        crate::media_output::sync_product(&src).await?;
    }
    let desired = format!("{stem}.{ext}");
    let publication = ReusePublication::lock(&p.db).await;
    publication.ensure_not_moving(dest).await?;
    let final_path = if desired == file_name {
        publication.ensure_not_moving(&src).await?;
        crate::media_output::replace_dash_raw_track(&p.db, &checkpoint, &src, dest).await?;
        raw_video
    } else {
        let chosen = match crate::output::claim_output_name_locked(
            &publication,
            &src,
            save_dir,
            &desired,
            &p.overwrite,
            &avoid,
            false,
        )
        .await
        {
            Ok(chosen) => chosen,
            Err(error) => {
                // 产物占名失败：清理临时产物，视频轨原样保留。
                if src != dest {
                    remove_file_logged(&src).await;
                }
                return Err(error);
            }
        };
        let path = save_dir.join(&chosen);
        let size = tokio::fs::metadata(&path)
            .await
            .map(|m| i64::try_from(m.len()).unwrap_or(i64::MAX))
            .unwrap_or(total_bytes);
        // The final filename and its finalized checkpoint must change together.
        if let Err(error) =
            p.db.record_dash_final_output(&p.task_id, &chosen, size, &checkpoint)
                .await
        {
            // 任务记录仍指向原名：撤回改名（原样定稿）或移除产物，避免留下孤儿文件。
            if src == dest {
                if let Err(rename_error) = crate::output::claim_rename(&path, dest).await {
                    crate::logger::report_warning(
                        "dash-download",
                        "restore_output_name",
                        &rename_error,
                    );
                }
            } else {
                remove_file_logged(&path).await;
            }
            return Err(error.into());
        }
        if src != dest {
            remove_file_logged(dest).await;
        }
        log_info!(
            "[dash-download] task {} output finalized as '{}'",
            p.task_id,
            chosen
        );
        publication.protect_intermediate(path)
    };
    drop(publication);
    if let Some(audio) = audio
        && let Err(error) = output::remove_muxed_audio(&p.db, &p.task_id, audio, false).await
    {
        crate::logger::report_warning("dash-download", "remove_temporary_file", &error);
    }
    Ok((final_path, true))
}

async fn remove_file_logged(path: &Path) {
    if let Err(error) = tokio::fs::remove_file(path).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("dash-download", "remove_temporary_file", &error);
    }
}

async fn run_dash_download_inner(
    p: &mut DownloadParams,
    active_identity: Option<&std::sync::Arc<crate::http_exchange::ActiveRequestIdentity>>,
    failed_audio: &mut bool,
    control: &Control,
) -> Result<(i64, Arc<Path>, Option<journal::Delivery>), DownloadError> {
    tracing::info!(task_id = %p.task_id, resume = p.is_resume, "DASH task starting");
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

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

    // 本次运行共享的请求身份：MPD 拉取、分片请求、轨对探测与多段协调器都取自它。
    // 无插件声明 `refresh` 阶段时刷新器为 None，被拒请求按原逻辑处理。
    let spec = std::sync::Arc::new(
        DownloadSpec::new(p.spec.clone())
            .with_connection_cap(p.connection_cap)
            .with_refresher(crate::intercept::Refresher::for_params(
                p,
                crate::url_kind::ProtocolKind::Dash,
            ))
            .with_active_identity(active_identity),
    );

    let saved = live::resume_selection(p).await?;
    // 离散音视频轨对旁路：调用方已直接给出视频轨(p.url)+音频轨(p.audio_url)两条
    // 直链，无需（也无法）拉取 .mpd manifest 解析。直接把两条 URL 当单分段下载后 mux。
    if let Some(audio_url) = p.audio_url.as_deref()
        && !audio_url.is_empty()
    {
        if saved.is_some() {
            return Err(DownloadError::Other(
                "cannot resume a DASH recording as a track pair".into(),
            ));
        }
        return run_track_pair_inner(p, &spec, audio_url, failed_audio)
            .await
            .map(|(bytes, path)| (bytes, path, None));
    }

    if saved.is_some() {
        let (bytes, path, delivery) = live::record(p, &spec, control, saved, None).await?;
        return Ok((bytes, path, Some(delivery)));
    }

    // 相对 BaseURL/SegmentTemplate 必须以清单的最终 URL(重定向后)为基准解析。
    let task_ctx = crate::intercept::ctx::task_ctx(p, crate::url_kind::ProtocolKind::Dash);
    let notes = crate::intercept::ActivityNotes::of(p);
    let started = std::time::Instant::now();
    let manifest = fetch_and_parse_mpd(p, &spec).await;
    tracing::info!(
        task_id = %p.task_id,
        outcome = match &manifest {
            Ok(_) => "parsed",
            Err(DownloadError::Cancelled) => "cancelled",
            Err(_) => "failed",
        },
        periods = manifest.as_ref().map_or(0, |(mpd, _, _)| mpd.periods.len()),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "DASH manifest lookup finished"
    );
    let (mpd, mpd_base_url, mpd_raw) = manifest?;
    if live::dynamic(&mpd) {
        let (bytes, path, delivery) =
            live::record(p, &spec, control, None, Some((mpd, mpd_base_url, mpd_raw))).await?;
        return Ok((bytes, path, Some(delivery)));
    }
    if !p.is_resume {
        // 全新开始:清掉上一轮遗留的续传检查点,避免误续传过期数据。
        p.db.delete_config(&dash_resume_key(&p.task_id)).await?;
    }
    // 多 Period DASH 只支持下载单个 Period（不做拼接）：默认首个，
    // 插件可通过 selectPeriod 阶段指定其它 Period。
    let period_index = pick_period(
        p.interceptor.as_ref(),
        &p.cancel_token,
        &task_ctx,
        &notes,
        &mpd,
        &mpd_raw,
    )
    .await?;
    if mpd.periods.len() > 1 {
        log_info!(
            "[dash-download] task {} MPD contains {} Period(s), 仅下载第 {} 个 Period",
            p.task_id,
            mpd.periods.len(),
            period_index + 1,
        );
    }
    let period = mpd
        .periods
        .get(period_index)
        .ok_or_else(|| DownloadError::Other("MPD contains no Period".to_string()))?;

    let (best_video, repr) = select_video(p, period).await?;
    let (video_init, video_segments) =
        build_segment_list(&mpd_base_url, &mpd, period, best_video, repr)?;
    let video_segments = filter_segments(
        p.interceptor.as_ref(),
        &p.cancel_token,
        &task_ctx,
        &notes,
        crate::intercept_port::InterceptStage::Segments,
        crate::intercept::ctx::SegmentTrack::Video,
        &p.url,
        period_index,
        repr.id.clone(),
        &mpd_raw,
        video_segments,
    )
    .await?;

    if video_segments.is_empty() {
        return Err(DownloadError::Other(
            "DASH representation has no media segments".to_string(),
        ));
    }

    let actual_name = output_name(p);
    let save_dir = PathBuf::from(&p.save_dir);

    p.db.update_task_file_info(&p.task_id, &actual_name, 0)
        .await?;

    // 早期取消检查：MPD 解析完成后、创建文件之前检测 pause/delete，
    // 防止已取消的任务仍然在磁盘上创建临时文件。
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    crate::downloader::enter_run_phase(&p.db, &p.task_id, 1).await?;

    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: 0,
            total_bytes: 0,
            status: 1,
            error_message: String::new(),
            file_name: actual_name.clone(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("download progress receiver closed");
    }

    let dest_path = save_dir.join(&actual_name);

    let mut progress_state = ProgressState {
        downloaded_bytes: 0,
        total_bytes: 0,
        last_report: std::time::Instant::now(),
        last_db_save: std::time::Instant::now(),
        tracker: TransferTracker::new(),
        geometry: Vec::new(),
    };

    let (video_bytes, dest_path) = download_track(
        p,
        &spec,
        &p.url,
        &video_init,
        &video_segments,
        &dest_path,
        &mut progress_state,
        Some(DashTrack::Video),
        DashTrack::Video,
        "",
    )
    .await?;

    if video_bytes > 0 {
        progress_state.geometry = vec![crate::job::SegmentProgressInfo {
            index: -1,
            start_byte: 0,
            end_byte: video_bytes - 1,
            downloaded_bytes: video_bytes,
            active: Some(false),
        }];
    }
    let audio_adaptation = period.adaptations.iter().find(|a| is_audio_adaptation(a));
    let audio_track = if let Some(audio) = audio_adaptation {
        if audio.representations.is_empty() {
            None
        } else {
            let audio_repr = audio
                .representations
                .iter()
                .max_by_key(|r| r.bandwidth.unwrap_or(0))
                .ok_or_else(|| DownloadError::Other("audio Representation missing".to_string()))?;
            let (audio_init, audio_segments) =
                build_segment_list(&mpd_base_url, &mpd, period, audio, audio_repr)?;
            let audio_segments = filter_segments(
                p.interceptor.as_ref(),
                &p.cancel_token,
                &task_ctx,
                &notes,
                crate::intercept_port::InterceptStage::Segments,
                crate::intercept::ctx::SegmentTrack::Audio,
                &p.url,
                period_index,
                audio_repr.id.clone(),
                &mpd_raw,
                audio_segments,
            )
            .await?;
            if audio_segments.is_empty() {
                None
            } else {
                let audio_path = build_audio_path(&dest_path);
                // Keep the audio checkpoint and partial if this transfer fails.
                Some(
                    download_track(
                        p,
                        &audio_identity(p, &spec),
                        &p.url,
                        &audio_init,
                        &audio_segments,
                        &audio_path,
                        &mut progress_state,
                        Some(DashTrack::Audio),
                        DashTrack::Audio,
                        "",
                    )
                    .await?,
                )
            }
        }
    } else {
        None
    };
    let _local_work = crate::transfer_activity::LocalWorkGuard::new(p.sink.clone());

    // --- 输出：插件 remux 阶段 → 音视频合并 / 转封装（按输出容器设置）---
    // ffmpeg 缺失或全部封装失败时保留双文件（用户可手动合并）。
    let audio_bytes = audio_track.as_ref().map_or(0, |(bytes, _)| *bytes);
    let audio_path = audio_track
        .as_ref()
        .filter(|(bytes, _)| *bytes > 0)
        .map(|(_, path)| path.as_ref());
    if audio_bytes > 0 {
        let total_downloaded = video_bytes + audio_bytes;
        match crate::downloader::enter_run_phase(&p.db, &p.task_id, 5).await {
            Ok(()) => {}
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            Err(e) => {
                crate::logger::report_warning("dash-download", "update_task_status_preparing", &e);
            }
        }
        if p.progress_tx
            .send(ProgressUpdate {
                task_id: p.task_id.clone(),
                downloaded_bytes: total_downloaded,
                total_bytes: total_downloaded,
                status: 5,
                error_message: String::new(),
                file_name: String::new(),
                segment_details: None,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("download progress receiver closed");
        }
    }
    let (dest_path, mux_succeeded) =
        finish_output(p, dest_path, audio_path, video_bytes + audio_bytes).await?;
    if !mux_succeeded && let Some(audio_path) = audio_path {
        tracing::warn!(task_id = %p.task_id, "DASH mux failed; keeping separate audio and video");
        record_audio_output(p, audio_path).await?;
    }

    // 上报大小（BUG-DASH-MUX-SIZE-MISMATCH）：
    //   • 已合并为单文件（无音轨 或 mux 成功）→ 以 dest_path 实际磁盘大小为准
    //     （容器重打包后与 video+audio 之和不同）。
    //   • mux 失败 → 磁盘上是 video + 独立 audio 两个文件，dest_path 仅为 video，
    //     故以 video_bytes + audio_bytes 之和上报，避免漏算 audio。
    let total = if mux_succeeded {
        match tokio::fs::metadata(&dest_path).await {
            Ok(meta) => meta.len() as i64,
            Err(_) => video_bytes + audio_bytes,
        }
    } else {
        video_bytes + audio_bytes
    };
    p.db.update_task_progress(&p.task_id, total).await?;
    if let Err(error) = p.db.delete_config(&dash_resume_key(&p.task_id)).await {
        crate::logger::report_warning("dash-download", "remove_checkpoint", &error);
    }
    Ok((total, dest_path, None))
}

fn output_name(p: &DownloadParams) -> String {
    if !p.file_name.is_empty() {
        return sanitize_filename(&p.file_name);
    }
    let name = extract_from_url(&p.url).unwrap_or_else(|| "download.mpd".to_string());
    Path::new(&name)
        .with_extension("mp4")
        .to_string_lossy()
        .into_owned()
}

async fn select_video<'a>(
    p: &DownloadParams,
    period: &'a dash_mpd::Period,
) -> Result<(&'a dash_mpd::AdaptationSet, &'a dash_mpd::Representation), DownloadError> {
    let adaptations: Vec<_> = period
        .adaptations
        .iter()
        .filter(|a| is_video_adaptation(a))
        .collect();
    let best = select_best_adaptation(&adaptations)?;
    let representations = &best.representations;
    let index = match pick_variant(
        p.interceptor.as_ref(),
        &p.cancel_token,
        &crate::intercept::ctx::task_ctx(p, crate::url_kind::ProtocolKind::Dash),
        &crate::intercept::ActivityNotes::of(p),
        best,
    )
    .await?
    {
        Some(i) => i,
        None => {
            select_representation(
                &p.task_id,
                representations,
                best,
                p.selector.as_ref(),
                &p.cancel_token,
                p.unattended,
            )
            .await?
        }
    };
    let repr = representations
        .get(index)
        .ok_or_else(|| DownloadError::Other("selected representation missing".into()))?;
    Ok((best, repr))
}

/// 轨道探测结果：全长与服务器 `Last-Modified`。
#[derive(Debug, Default)]
struct TrackProbe {
    /// `Content-Range` 全长；`None` = 未知（探测失败 / 服务器未给全长）。
    len: Option<i64>,
    /// A full response can verify a saved track, but does not prove range support.
    verified_full_len: Option<i64>,
    /// 响应的 `Last-Modified`（空串 = 未提供或探测失败），供「使用服务器文件时间」。
    last_modified: String,
    rejected: Option<reqwest::StatusCode>,
    transport: Option<DownloadError>,
}

fn retained_track_transport_error(error: DownloadError) -> DownloadError {
    // Preserve the typed network classification before adding probe context.
    // A failed delivery URL may contain a signed query string.
    let error = match error {
        DownloadError::Request(request) => DownloadError::Request(request.without_url()),
        other => other,
    };
    DownloadError::Other(format!(
        "track probe failed; retained direct-track checkpoint: {}",
        crate::downloader::download_terminal_error_message(&error)
    ))
}

fn retained_track_rejection(p: &DownloadParams, status: reqwest::StatusCode) -> DownloadError {
    DownloadError::TrackProbeRejected {
        status,
        // The scheduler recognizes this marker and resumes through the
        // resolver instead of treating the expired URL as a permanent 403.
        context: if p.spec.offline_delivery.is_none() {
            "track probe failed"
        } else {
            "delivery probe rejected"
        },
    }
}

/// 用 `Range: bytes=0-0` 探测轨道全长（解析 `Content-Range: bytes 0-0/N` 的 N）
/// 并顺带记下 `Last-Modified`。探测失败时保留原因，让调用方在不能回退单流时上报。
async fn probe_track(
    p: &DownloadParams,
    spec: &DownloadSpec,
    url: &str,
    saved_video: Option<(&Path, &DashRawVideo)>,
) -> Result<TrackProbe, DownloadError> {
    // 两轨都以画面地址为凭据基准：画面即它自己，跨站的音轨收不到画面站点的登录状态。
    let ctx = request_ctx(p, spec, &p.url);
    match ctx.send(DashRequest::TrackProbe, url, Some("0-0")).await {
        Ok(resp) if resp.status().is_success() => {
            let mut probe = track_probe_from_headers(resp.status(), resp.headers());
            if resp.status() == reqwest::StatusCode::OK
                && let Some((path, video)) = saved_video
            {
                // Neither the URL nor Content-Length identifies the representation.
                // Use the probe body as evidence without rewriting the saved track.
                let received = AtomicI64::new(0);
                let verification = tokio::select! {
                    biased;
                    _ = p.cancel_token.cancelled() => None,
                    result = full_track_matches(p, resp, path, video, &received) => Some(result),
                };
                report_track_verification(p, video.bytes, &received, false).await;
                let verification = verification.ok_or(DownloadError::Cancelled)?;
                const UNVERIFIED: &str =
                    "video source could not be verified: retained direct-pair checkpoints";
                match verification {
                    Ok(true) => probe.verified_full_len = Some(video.bytes),
                    Ok(false) => return Err(DownloadError::Other(UNVERIFIED.to_string())),
                    Err(error) => {
                        return Err(DownloadError::Other(format!("{UNVERIFIED} ({error})")));
                    }
                }
            }
            Ok(probe)
        }
        Ok(resp) => Ok(TrackProbe {
            rejected: Some(resp.status()),
            ..TrackProbe::default()
        }),
        Err(SendFailure::Refused(error)) => Ok(TrackProbe {
            rejected: error.status(),
            ..TrackProbe::default()
        }),
        Err(SendFailure::Transient(error)) => Ok(TrackProbe {
            transport: Some(error),
            ..TrackProbe::default()
        }),
        Err(SendFailure::Abort(e)) => Err(e),
    }
}

async fn full_track_matches(
    p: &DownloadParams,
    response: reqwest::Response,
    path: &Path,
    video: &DashRawVideo,
    received: &AtomicI64,
) -> std::io::Result<bool> {
    let encoding = crate::http_resume::detect_content_encoding(response.headers());
    let mut remaining = video.bytes as u64;
    if encoding.is_none() && response.content_length().is_some_and(|n| n != remaining) {
        return Ok(false);
    }
    let mut file = BufReader::new(File::open(path).await?);
    let raw = response.bytes_stream().inspect(|result| {
        if let Ok(chunk) = result {
            received.fetch_add(chunk.len() as i64, Ordering::Relaxed);
        }
    });
    let mut stream = crate::downloader::maybe_decompress_stream(raw, encoding);
    let period = std::time::Duration::from_millis(200);
    let mut samples = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    samples.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    report_track_verification(p, video.bytes, received, true).await;
    loop {
        let read = tokio::time::timeout(SEGMENT_IDLE_TIMEOUT, stream.next());
        tokio::pin!(read);
        let chunk = loop {
            tokio::select! {
                _ = samples.tick() => report_track_verification(p, video.bytes, received, true).await,
                result = &mut read => break result,
            }
        };
        let Some(chunk) = chunk
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "DASH video stalled"))?
        else {
            return Ok(remaining == 0 && video.matches_file(path).await?);
        };
        let chunk = chunk?;
        let mut n = chunk.len() as u64;
        let too_long = n > remaining;
        while n != 0 {
            n -= p.speed_limiter.consume(n).await;
        }
        if too_long {
            return Ok(false);
        }
        remaining -= chunk.len() as u64;

        let mut remote = chunk.as_ref();
        while !remote.is_empty() {
            let local = file.fill_buf().await?;
            let n = local.len().min(remote.len());
            if n == 0 || local[..n] != remote[..n] {
                return Ok(false);
            }
            file.consume(n);
            remote = &remote[n..];
        }
    }
}

async fn report_track_verification(
    p: &DownloadParams,
    retained: i64,
    received: &AtomicI64,
    active: bool,
) {
    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: retained,
            transfer_bytes: Some(received.load(Ordering::Relaxed)),
            end_transfer_measurement: !active,
            status: 1,
            runtime: Some(TaskRuntime {
                task_id: p.task_id.clone(),
                sampled_at_ms: chrono::Utc::now().timestamp_millis(),
                sample_sequence: crate::transfer_activity::next_sample_sequence(),
                active_transfers: Some(u32::from(active)),
                parallelism_limit: Some(1),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("download progress receiver closed");
    }
}

fn track_probe_from_headers(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> TrackProbe {
    // Only a response to the requested byte proves the representation's length.
    let len = (status == reqwest::StatusCode::PARTIAL_CONTENT)
        .then(|| headers.get(reqwest::header::CONTENT_RANGE))
        .flatten()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once('/'))
        .filter(|(range, _)| range.eq_ignore_ascii_case("bytes 0-0"))
        .and_then(|(_, total)| total.parse::<i64>().ok())
        .filter(|n| *n > 0);
    let last_modified = headers
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    TrackProbe {
        len,
        verified_full_len: None,
        last_modified,
        rejected: None,
        transport: None,
    }
}

/// 轨对模式的单轨下载调度：优先多段并发，条件不满足或多段被服务器拒绝时
/// 回退单流（既有 `download_track` 路径），保持既往行为为兜底。
///
/// 多段前提（全部满足）：
///   • `track_len = Some(n)`——`probe_track` 拿到全长即服务器已用
///     206 + Content-Range 履行过 Range 请求，Range 能力有实证；
///   • n 超过 [`MULTI_SEGMENT_TRACK_THRESHOLD`]（小轨拆分无收益）；
///   • 原始请求是 GET 族（POST + Range 未定义，禁多段）。
#[allow(clippy::too_many_arguments)]
async fn download_track_best_effort(
    p: &DownloadParams,
    spec: &std::sync::Arc<DownloadSpec>,
    url: &str,
    single_segs: &[DashSegment],
    dest_path: &Path,
    role: DashTrack,
    may_resume_legacy_audio: bool,
    probe: &mut TrackProbe,
    progress_base: i64,
    pair_total: i64,
    progress_state: &mut ProgressState,
) -> Result<(i64, Arc<Path>), DownloadError> {
    let track_len = probe.len;
    if let Some(len) = track_len
        && len > MULTI_SEGMENT_TRACK_THRESHOLD
        && p.spec.is_get_like()
    {
        match download_track_coordinated(
            p,
            spec,
            url,
            dest_path,
            role,
            may_resume_legacy_audio,
            len,
            progress_base,
            pair_total,
            &probe.last_modified,
        )
        .await
        {
            Ok(done) => return Ok(done),
            // 与 HTTP 路径相同的三类"多段不可行"错误 → 清理多段残留（段行 +
            // 预分配临时文件）后回退单流；其余错误（取消/IO/磁盘满等）原样上抛
            // ——取消时段行与临时文件由 coordinated 路径【保留】以支持真续传。
            Err(
                error @ (DownloadError::RangeNotSupported(_)
                | DownloadError::VersionChanged(_)
                | DownloadError::RangeMisaligned(_)),
            ) => {
                log_info!(
                    "[dash-download] task {} track multi-segment aborted ({}) — \
                     falling back to single-stream",
                    p.task_id,
                    error
                );
                p.db.delete_segments(&p.task_id).await?;
                let temp = PathBuf::from(format!("{}{}", dest_path.display(), TEMP_EXT));
                match tokio::fs::remove_file(&temp).await {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(DownloadError::Io(e)),
                }
            }
            Err(e) => return Err(e),
        }
    } else {
        // 暂停不能落进破坏性单流回退（清行 + File::create 截断 temp）。
        if p.cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        // 本轨存在跨暂停保留的多段进度、而本次探测拿不到全长（直链过期 403/
        // 瞬时网络错）：单流回退会清行 + 截断 temp，GB 级进度全灭。fail-loud
        // 保现场——置错误态等自动重试/下次 resume 重新 resolve 拿新直链。
        // 探测成功但低于阈值/非 GET 时（track_len=Some 分支未命中）说明有
        // 权威新信息，残留行确属陈旧，清掉走单流是安全的。
        if track_len.is_none() {
            let existing = p.db.load_segments(&p.task_id).await?;
            if !existing.is_empty() {
                if let Some(error) = probe.transport.take() {
                    return Err(retained_track_transport_error(error));
                }
                if let Some(status) = probe.rejected {
                    return Err(retained_track_rejection(p, status));
                }
                return Err(DownloadError::Other(format!(
                    "track probe failed with {} resumable segment row(s) retained; \
                     refusing single-stream fallback that would destroy resume state",
                    existing.len()
                )));
            }
        }
        // 单流路径不消费段行：清掉可能残留的多段行（探测成功但低于阈值/
        // 非 GET 的画质切换残留），防止暂停/重启时渲染陈旧分布。
        p.db.delete_segments(&p.task_id).await?;
    }
    download_track(
        p,
        spec,
        url,
        &None,
        single_segs,
        dest_path,
        progress_state,
        None,
        role,
        &probe.last_modified,
    )
    .await
}

/// 用 segment_coordinator 多段并发下载一条完整轨道（IDM 式动态分段 + 分布图）。
///
/// coordinator 以【本轨相对坐标】工作（段行/Range/扩容），任务级映射经
/// [`ReportScope`] 在其发射边界完成：进度 +`progress_base`、总量覆盖为两轨
/// 合计 `pair_total`、快照/拆分事件平移并合成前序轨 100% 前缀段；
/// `owns_task_total=false` 抑制 tasks.total_bytes 被单轨长度覆盖。
///
/// 段行生命周期（真续传）：
///   • 起飞【不】清行——coordinator 的 resume-from-rows 直接续传上次暂停的
///     本轨进度（行归属由其 coverage/漂移校验兜底：若行实为另一轨/另一画质
///     的残留，尺寸不符会触发自动重建，绝不错拼字节）；
///   • 成功后清行 + rename 临时文件；
///   • 取消（暂停）【保留】行与临时文件，resume 续传；
///   • 其余错误保留现场（fail-loud + 数据保留，与 HTTP 路径一致）。
#[allow(clippy::too_many_arguments)]
async fn download_track_coordinated(
    p: &DownloadParams,
    spec: &std::sync::Arc<DownloadSpec>,
    url: &str,
    dest_path: &Path,
    role: DashTrack,
    may_resume_legacy_audio: bool,
    track_len: i64,
    progress_base: i64,
    pair_total: i64,
    last_modified: &str,
) -> Result<(i64, Arc<Path>), DownloadError> {
    let temp_path = PathBuf::from(format!("{}{}", dest_path.display(), TEMP_EXT));
    let _audio_lease = if role == DashTrack::Audio {
        let legacy_checkpoint =
            may_resume_legacy_audio && p.db.has_segment_checkpoint(&p.task_id).await?;
        Some(output::reserve_audio_partial(&p.db, &p.task_id, &temp_path, legacy_checkpoint).await?)
    } else {
        None
    };

    let seg_count = if p.segment_count > 0 {
        p.segment_count
    } else {
        let advice = crate::segment_advisor::advise_static(&crate::segment_advisor::AdvisorInput {
            total_bytes: track_len,
            supports_range: true,
        });
        if p.auto_max_connections > 0 {
            advice.segments.min(p.auto_max_connections)
        } else {
            advice.segments
        }
    };
    let seg_count = if p.connection_cap > 0 {
        seg_count.min(p.connection_cap).max(1)
    } else {
        seg_count
    };
    log_info!(
        "[dash-download] task {} track multi-segment: len={}, segments={}, base={}",
        p.task_id,
        track_len,
        seg_count,
        progress_base
    );

    let scope = crate::segment_coordinator::ReportScope {
        base: progress_base,
        // 总量取「两轨探测合计」与「前序轨实际 + 本轨」的较大者：
        //   • 单侧 probe 失败（pair_total=0）→ 用后者作下界；
        //   • 前序轨实际字节 > 其探测值（重定向/就地扩容）→ 同样不越界。
        // 恒保证 downloaded ≤ total、快照前缀段不出界（绝不让 UI 超 100%）。
        total_override: pair_total.max(progress_base + track_len),
        owns_task_total: false,
        // track_len 来自本轨 206 Content-Range 分母，权威值：resume 漂移
        // 吸附与扩容检查零容差，防近长跨轨/跨画质残留行被错认（C2）。
        strict_total: true,
    };
    let result = crate::segment_coordinator::run_coordinated_download(
        &p.task_id,
        url,
        &temp_path,
        track_len,
        false, // 全长来自 206 Content-Range 分母，权威值
        seg_count,
        // DASH 轨对不聚合（P0 边界：per-节点 ALPN 例外延后），单节点池
        // 包裹任务 client，行为与现状一致。
        crate::cdn::NodePool::single(p.client.clone()),
        &p.db,
        &p.progress_tx,
        &p.cancel_token,
        &p.speed_limiter,
        spec,
        p.sink.as_ref(),
        "",
        "",
        scope,
        p.spawn_gen,
        false, // DASH 轨：段数由轨长顾问决定，不走 hint 解封
        // DASH 轨对不做 Auto 多路径（v1 边界：轨对是短分段串行流，改道收益
        // 低且与 mux 时序纠缠）；启动期先验起飞/failover 已覆盖代理选择。
        None,
        // 轨对是大文件 HTTP 分段流，额外网卡链路直接增益；规划与挂载全在
        // coordinator 内完成，与 mux 时序无关。
        p.multi_nic.clone(),
        None,
    )
    .await;

    if result.is_err() && role == DashTrack::Audio {
        p.db.checkpoint_audio_partial(&p.task_id, &temp_path)
            .await?;
    }
    match result {
        Ok(final_total) => {
            // 本轨完成：段行使命结束，清掉（下一轨/完成态不再引用）。
            p.db.delete_segments(&p.task_id).await?;
            let final_path = finalize_track_rename(
                p,
                &temp_path,
                dest_path,
                role,
                None,
                final_total,
                last_modified,
            )
            .await?;
            Ok((final_total, final_path))
        }
        // 取消 = 暂停：保留段行 + 临时文件，resume 经 coordinator
        // resume-from-rows 真续传（ephemeral 直链过期无妨——resume 重新
        // resolve 拿新 URL，字节区间对同一内容仍有效）。
        Err(e) => Err(e),
    }
}

/// 轨道完成落盘：`temp` → `dest`，返回实际落盘路径。调用方必须已同步 `temp`：单流由
/// [`TrackPrefix::finish`] 完成，多段由 coordinator 在每段完成时完成。
///
/// - 视频轨是对外可见的最终文件：按 [`crate::downloader::claim_final_name`] 的
///   `create_new` 占名不覆盖同名旧文件；原名被占时 dedup 换名并把新文件名写回 DB
///   （完成信号随后上报）。清单视频可替换本任务的旧文件；直链轨对续传不能仅凭
///   `is_resume` 覆盖一个未通过校验的视频。
/// - 音频轨使用视频的伴生名并登记实际产物；续传只可替换已登记的本任务音频。
///   其他文件仍用排他占名，不得覆盖。
async fn finalize_track_rename(
    p: &DownloadParams,
    temp: &Path,
    dest: &Path,
    role: DashTrack,
    video_checkpoint: Option<&DashCheckpoint>,
    bytes: i64,
    last_modified: &str,
) -> Result<Arc<Path>, DownloadError> {
    if role == DashTrack::Audio {
        let publication = ReusePublication::lock(&p.db).await;
        publication.ensure_not_moving(temp).await?;
        publication.ensure_not_moving(dest).await?;
        let name = crate::path_guard::file_name(dest)?;
        if p.is_resume && p.db.audio_output_name(&p.task_id).await? == name {
            match publication.remove_unlinked_file(dest).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        output::publish_audio(&p.db, &p.task_id, temp, dest).await?;
        return Ok(publication.protect_intermediate(dest.to_path_buf()));
    }

    let (Some(save_dir), Some(name)) = (dest.parent(), dest.file_name().and_then(|n| n.to_str()))
    else {
        return Err(DownloadError::Other(format!(
            "invalid destination path: {}",
            dest.display()
        )));
    };
    let avoid: std::collections::HashSet<String> =
        p.db.list_active_sibling_file_names(&p.save_dir, &p.task_id)
            .await
            .map(|names| names.into_iter().map(|n| n.to_lowercase()).collect())
            .unwrap_or_default();
    let publication = ReusePublication::lock(&p.db).await;
    let chosen = crate::output::claim_output_name_locked(
        &publication,
        temp,
        save_dir,
        name,
        &if p.is_resume {
            if video_checkpoint.is_some() {
                crate::file_exists::OverwritePolicy::Any
            } else {
                crate::file_exists::OverwritePolicy::Never
            }
        } else {
            p.overwrite.clone()
        },
        &avoid,
        !p.is_resume,
    )
    .await?;
    let track = save_dir.join(&chosen);
    // The actual filename and raw-track checkpoint must describe the same file.
    let recorded = if let Some(checkpoint) = video_checkpoint {
        p.db.record_dash_video_output(&p.task_id, &chosen, &checkpoint.encode())
            .await
    } else {
        p.db.record_dash_pair_video_output(&p.task_id, &track, bytes, last_modified)
            .await
    };
    if let Err(error) = recorded {
        if let Err(rollback) = crate::output::claim_rename(&track, temp).await {
            crate::logger::report_error("dash-download", "roll back video publication", &rollback);
        }
        return Err(error.into());
    }
    if chosen != name {
        log_info!(
            "[dash-download] task {} destination '{}' is taken; finalized as '{}'",
            p.task_id,
            name,
            chosen
        );
    }
    Ok(publication.protect_intermediate(track))
}

/// Resume only from a regular file still available for this worker to remux.
async fn lease_existing_track(
    p: &DownloadParams,
    path: &Path,
    expected: i64,
) -> Result<Option<Arc<Path>>, DownloadError> {
    let publication = ReusePublication::lock(&p.db).await;
    if publication.is_protected(path).await
        || crate::path_guard::regular_file_bytes(path).await? != Some(expected)
    {
        return Ok(None);
    }
    Ok(Some(publication.protect_intermediate(path.to_path_buf())))
}

/// 离散音视频轨对下载旁路：`p.url` 为视频轨、`audio_url` 为音频轨，两条均为
/// 可直接 GET 的完整轨道直链（如 DASH 分离的 m4s）。分别下载后按输出容器设置用 ffmpeg
/// 合并为单文件。与 MPD manifest 解析路径共用 `download_track` / `finish_output`
/// / `build_audio_path`，不依赖 `dash_mpd` 解析，因此对任何提供离散轨对的站点通用。
async fn run_track_pair_inner(
    p: &DownloadParams,
    spec: &std::sync::Arc<DownloadSpec>,
    audio_url: &str,
    failed_audio: &mut bool,
) -> Result<(i64, Arc<Path>), DownloadError> {
    tracing::info!(task_id = %p.task_id, "DASH using direct audio/video tracks");

    // 持久化音频轨标记：插件惰性 resolve 产生的轨对在 create_task 时 audio_url
    // 为空，DB 无记录 → 删除路径的 sidecar 门控（load_audio_url().is_some()）
    // 永远不命中，音频文件成孤儿。此处在下载起点兜底落库（幂等 UPDATE；
    // ephemeral 链接过期无妨——删除门控只看 is_some，resume 会重新 resolve）。
    if let Err(e) = p.db.save_audio_url(&p.task_id, audio_url).await {
        log_info!(
            "[dash-download] task {} save_audio_url failed: {}（删除任务时 sidecar 清理可能失效）",
            p.task_id,
            e
        );
    }

    // 输出文件名：轨对合并产物统一为 .mp4（视频轨常见扩展名 .m4s 不适合最终容器）。
    let auto_name = if p.file_name.is_empty() {
        let url_name = extract_from_url(&p.url).unwrap_or_else(|| "download".to_string());
        Path::new(&url_name)
            .with_extension("mp4")
            .to_string_lossy()
            .into_owned()
    } else {
        sanitize_filename(&p.file_name)
    };

    let save_dir = PathBuf::from(&p.save_dir);
    let dest_path = save_dir.join(&auto_name);

    // Before raw-video checkpoints existed, an audio checkpoint is evidence
    // that video had been published. Never apply this fallback to a finalized pair.
    let (video_checkpoint, audio_partial) = if p.is_resume {
        (
            p.db.dash_pair_video_checkpoint(&p.task_id).await?,
            p.db.audio_partial_name(&p.task_id).await?,
        )
    } else {
        (DashPairVideoCheckpoint::Finalized, String::new())
    };
    let offline = p.spec.offline_delivery.is_some();
    let legacy_audio = if !offline && matches!(&video_checkpoint, DashPairVideoCheckpoint::Legacy) {
        let audio_path = build_audio_path(&dest_path);
        let name = crate::path_guard::file_name(&audio_path)?;
        let partial_path = audio_path.with_file_name(format!("{name}{TEMP_EXT}"));
        audio_partial.strip_suffix(TEMP_EXT) == Some(name)
            || (p.db.audio_output_name(&p.task_id).await? == name
                && crate::path_guard::regular_file_bytes(&audio_path)
                    .await?
                    .is_some())
            || (audio_partial.is_empty()
                && crate::path_guard::regular_file_bytes(&partial_path)
                    .await?
                    .is_some()
                && p.db.has_segment_checkpoint(&p.task_id).await?
                && p.db
                    .list_task_ids_by_file(
                        &p.save_dir,
                        crate::path_guard::file_name(&partial_path)?,
                    )
                    .await?
                    .iter()
                    .all(|owner| owner == &p.task_id))
    } else {
        false
    };
    let unverified = match &video_checkpoint {
        DashPairVideoCheckpoint::Unverified(bytes) if !offline => Some(*bytes),
        _ => None,
    };
    let (validated, published_video) =
        if matches!(&video_checkpoint, DashPairVideoCheckpoint::Raw(_))
            || unverified.is_some()
            || legacy_audio
        {
            let publication = ReusePublication::lock(&p.db).await;
            if publication.is_protected(&dest_path).await {
                (None, None)
            } else {
                let validated = video_checkpoint.validated(&dest_path).await?;
                let bytes = if let Some(video) = &validated {
                    Some(video.bytes)
                } else if unverified.is_some() || legacy_audio {
                    let video_temp = dest_path.with_file_name(format!("{auto_name}{TEMP_EXT}"));
                    if tokio::fs::try_exists(video_temp).await? {
                        None
                    } else {
                        crate::path_guard::regular_file_bytes(&dest_path)
                            .await?
                            .filter(|size| unverified.is_none_or(|expected| *size == expected))
                    }
                } else {
                    None
                };
                let track =
                    bytes.map(|bytes| (bytes, publication.protect_intermediate(dest_path.clone())));
                (validated, track)
            }
        } else {
            (None, None)
        };

    // 只更新文件名，不触碰 total_bytes：resume 再入时 total 已是有意义的
    // 轨对合计，若像旧代码那样 update_task_file_info(name, 0) 会在任一
    // re-probe 失败时把总量永久归零（C5），拖垮暂停/重启后的分布图比例尺。
    p.db.update_task_file_name(&p.task_id, &auto_name, false)
        .await?;

    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    crate::downloader::enter_run_phase(&p.db, &p.task_id, 1).await?;
    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: published_video
                .as_ref()
                .filter(|_| !legacy_audio)
                .map_or(0, |(bytes, _)| *bytes),
            total_bytes: 0,
            status: 1,
            error_message: String::new(),
            file_name: auto_name.clone(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("download progress receiver closed");
    }

    // 两轨大小：Range 0-0 探测 Content-Range 全长（googlevideo 等 CDN 通用；
    // 失败 → None = 未知，UI 退化为只显示已下载字节，不阻塞下载）。
    // 探测成功本身就是服务器履行 Range 请求（206 + Content-Range）的硬证据，
    // 下方据此决定该轨能否走多段并发；失败（配额型端点等）自动保持单流。
    let started = std::time::Instant::now();
    let mut video_probe = match validated.as_ref().filter(|_| offline) {
        Some(video) => TrackProbe {
            len: Some(video.bytes),
            last_modified: video.last_modified.clone(),
            ..TrackProbe::default()
        },
        None => {
            let saved = validated.as_ref().map(|video| (dest_path.as_path(), video));
            probe_track(p, spec, &p.url, saved).await?
        }
    };
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let video_len = video_probe.len.or(video_probe.verified_full_len);
    // 断网时问不到大小不等于视频变了；没有分段记录的小音轨也不能让已完成的视频重下。
    if published_video.is_some()
        && video_len.is_none()
        && let Some(error) = video_probe.transport.take()
    {
        return Err(retained_track_transport_error(error));
    }
    if published_video.is_some()
        && video_len.is_none()
        && let Some(status) = video_probe.rejected
        && crate::net_failure::is_retriable_http_status(status.as_u16())
    {
        return Err(retained_track_rejection(p, status));
    }
    if published_video.is_some()
        && video_len.is_none()
        && p.db.has_segment_checkpoint(&p.task_id).await?
    {
        // A re-resolved URL may have changed, but without a remote length we
        // cannot establish that. Retry without touching the completed video
        // or allowing the video downloader to consume the audio's segments.
        if let Some(status) = video_probe.rejected {
            return Err(retained_track_rejection(p, status));
        }
        return Err(DownloadError::Other(
            "video track length could not be verified: retained direct-pair checkpoints".into(),
        ));
    }
    let audio_spec = audio_identity(p, spec);
    let mut audio_probe = probe_track(p, &audio_spec, audio_url, None)
        .await
        .inspect_err(|_| *failed_audio = true)?;
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let audio_len = audio_probe.len;
    tracing::info!(
        task_id = %p.task_id,
        video_length_known = video_len.is_some(),
        audio_length_known = audio_len.is_some(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "DASH direct-track probes finished"
    );
    let total_bytes = match (video_len, audio_len) {
        (Some(v), Some(a)) => v + a,
        _ => 0,
    };
    if total_bytes > 0 {
        p.db.update_task_file_info(&p.task_id, &auto_name, total_bytes)
            .await?;
    }

    let mut progress_state = ProgressState {
        downloaded_bytes: 0,
        total_bytes,
        last_report: std::time::Instant::now(),
        last_db_save: std::time::Instant::now(),
        tracker: TransferTracker::new(),
        geometry: Vec::new(),
    };

    // 每条轨道即一个完整媒体流 → 单分段、无 init、无 range（单流回退路径用）。
    let video_seg = [DashSegment {
        url: p.url.clone(),
        range: None,
        number: None,
        time: None,
        rewritten: None,
    }];
    let audio_seg = [DashSegment {
        url: audio_url.to_string(),
        range: None,
        number: None,
        time: None,
        rewritten: None,
    }];

    // Non-offline pairs may be re-resolved on resume. Keep the remote-length
    // check for them and for legacy pairs before recording the raw track.
    let completed_video = published_video.filter(|(bytes, _)| video_len == Some(*bytes));
    let video_already_complete = completed_video.is_some();
    let (video_bytes, dest_path) = if let Some((v, track)) = completed_video {
        if validated.is_none() {
            let _publication = ReusePublication::lock(&p.db).await;
            p.db.record_dash_pair_video_output(&p.task_id, &track, v, &video_probe.last_modified)
                .await?;
        }
        log_info!(
            "[dash-download] task {} video track already complete ({} bytes) — skipping",
            p.task_id,
            v
        );
        // 立即上报一帧，让 UI 恢复后马上显示视频轨部分的进度与分布前缀。
        if p.progress_tx
            .send(ProgressUpdate {
                task_id: p.task_id.clone(),
                downloaded_bytes: v,
                total_bytes,
                status: 1,
                error_message: String::new(),
                file_name: String::new(),
                segment_details: Some(vec![crate::job::SegmentProgressInfo {
                    index: -1,
                    start_byte: 0,
                    end_byte: v - 1,
                    downloaded_bytes: v,
                    active: Some(false),
                }]),
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("download progress receiver closed");
        }
        (v, track)
    } else {
        if !audio_partial.is_empty() || legacy_audio {
            // The video must not consume audio's rows. Unlink only the currently
            // associated partial, and only while no other task claims it.
            let audio_path = build_audio_path(&dest_path);
            let name = crate::path_guard::file_name(&audio_path)?;
            let path = audio_path.with_file_name(format!("{name}{TEMP_EXT}"));
            let name = crate::path_guard::file_name(&path)?;
            if audio_partial == name {
                let _lease =
                    crate::temp_file_guard::TempFileGuard::acquire(&path, &p.task_id).await?;
                let owners = p.db.list_task_ids_by_file(&p.save_dir, name).await?;
                if matches!(owners.as_slice(), [owner] if owner == &p.task_id) {
                    match tokio::fs::remove_file(&path).await {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            p.db.discard_dash_audio_checkpoint(&p.task_id).await?;
        }
        download_track_best_effort(
            p,
            spec,
            &p.url,
            &video_seg,
            &dest_path,
            DashTrack::Video,
            false,
            &mut video_probe,
            0,
            total_bytes,
            &mut progress_state,
        )
        .await?
    };
    // 多段/跳过路径不经 progress_state 累计（coordinator 自行上报），此处校准
    // 基线，保证音频轨阶段的单流进度上报包含视频轨已下字节。
    progress_state.downloaded_bytes = progress_state.downloaded_bytes.max(video_bytes);
    if video_bytes > 0 {
        progress_state.geometry = vec![crate::job::SegmentProgressInfo {
            index: -1,
            start_byte: 0,
            end_byte: video_bytes - 1,
            downloaded_bytes: video_bytes,
            active: Some(false),
        }];
    }

    let audio_path = build_audio_path(&dest_path);
    // mux 阶段取消后，已登记的音轨可以复用；不能仅凭同名和大小认领音频。
    let audio_temp = PathBuf::from(format!("{}{}", audio_path.display(), TEMP_EXT));
    let owns_audio =
        p.db.audio_output_name(&p.task_id).await? == crate::path_guard::file_name(&audio_path)?;
    let resume_audio = match audio_len {
        Some(bytes) if owns_audio && !tokio::fs::try_exists(&audio_temp).await? => {
            lease_existing_track(p, &audio_path, bytes)
                .await?
                .map(|track| (bytes, track))
        }
        _ => None,
    };
    let (audio_bytes, audio_path) = if let Some((a, track)) = resume_audio {
        log_info!(
            "[dash-download] task {} audio track already complete ({} bytes) — skipping",
            p.task_id,
            a
        );
        (a, track)
    } else {
        download_track_best_effort(
            p,
            &audio_spec,
            audio_url,
            &audio_seg,
            &audio_path,
            DashTrack::Audio,
            // Only when video was already complete on entry can surviving
            // task-level segment rows belong to the interrupted audio track.
            video_already_complete,
            &mut audio_probe,
            video_bytes,
            total_bytes,
            &mut progress_state,
        )
        .await
        .inspect_err(|_| *failed_audio = true)?
    };
    // 终态校准：任务级总大小 = 两轨实际字节合计。coordinator 的任务级写入已被
    // owns_task_total=false 门控，此处是唯一权威落点——同时兜住「探测失败、
    // 前面从未写过 total」的路径（此时 DB 里还是旧值/0）。
    p.db.update_task_total_bytes(&p.task_id, video_bytes + audio_bytes)
        .await?;
    // 终帧分布快照：把两轨合成为一个 100% 全覆盖段。音频轨走单流时不产生
    // 分段快照，宿主缓存的最后一帧仍是视频轨阶段的（只覆盖 [0, 视频轨长)），
    // 完成后分布图尾部会留灰——此帧以任务级坐标系覆盖全量，消除残留。
    let pair_actual = video_bytes + audio_bytes;
    if pair_actual > 0
        && p.progress_tx
            .send(ProgressUpdate {
                task_id: p.task_id.clone(),
                downloaded_bytes: pair_actual,
                total_bytes: pair_actual,
                status: 1,
                error_message: String::new(),
                file_name: String::new(),
                segment_details: Some(vec![crate::job::SegmentProgressInfo {
                    index: 0,
                    start_byte: 0,
                    end_byte: pair_actual - 1,
                    downloaded_bytes: pair_actual,
                    active: Some(false),
                }]),
                ..Default::default()
            })
            .await
            .is_err()
    {
        tracing::debug!("download progress receiver closed");
    }
    let _local_work = crate::transfer_activity::LocalWorkGuard::new(p.sink.clone());

    // 插件 remux 阶段 → 合并两轨 / 转封装；ffmpeg 缺失/失败时保留双文件（与 manifest
    // 路径一致的优雅降级）。
    if audio_bytes > 0 {
        let pair_actual = video_bytes + audio_bytes;
        match crate::downloader::enter_run_phase(&p.db, &p.task_id, 5).await {
            Ok(()) => {}
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            Err(e) => {
                crate::logger::report_warning("dash-download", "update_task_status_preparing", &e);
            }
        }
        if p.progress_tx
            .send(ProgressUpdate {
                task_id: p.task_id.clone(),
                downloaded_bytes: pair_actual,
                total_bytes: pair_actual,
                status: 5,
                error_message: String::new(),
                file_name: String::new(),
                segment_details: None,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("download progress receiver closed");
        }
    }
    let (dest_path, mux_succeeded) = finish_output(
        p,
        dest_path,
        (audio_bytes > 0).then_some(audio_path.as_ref()),
        video_bytes + audio_bytes,
    )
    .await?;
    // A same-size remux product must not count as retained raw video on retry.
    p.db.set_config(
        &dash_resume_key(&p.task_id),
        crate::db::Db::DASH_FINALIZED_CHECKPOINT,
    )
    .await?;
    if !mux_succeeded {
        tracing::warn!(task_id = %p.task_id, "DASH direct-track mux failed; keeping separate audio and video");
        record_audio_output(p, &audio_path).await?;
    }

    if p.use_server_time {
        let separate_audio = audio_bytes > 0 && !mux_succeeded;
        for (path, last_modified) in track_pair_mtime_targets(
            &dest_path,
            &audio_path,
            &video_probe.last_modified,
            &audio_probe.last_modified,
            audio_bytes > 0,
            separate_audio,
        ) {
            crate::downloader::apply_server_mtime(&path, last_modified, &p.task_id).await;
        }
    }

    let total = if mux_succeeded {
        match tokio::fs::metadata(&dest_path).await {
            Ok(meta) => meta.len() as i64,
            Err(_) => video_bytes + audio_bytes,
        }
    } else {
        video_bytes + audio_bytes
    };
    p.db.update_task_progress(&p.task_id, total).await?;
    Ok((total, dest_path))
}

/// 轨对完成后「使用服务器文件时间」的落点：
/// - 未产生音频（`has_audio = false`）：只有视频文件，取视频轨时间；
/// - mux 成功：合并产物在 `dest`，取视频轨时间，视频轨未提供时退用音频轨；
/// - mux 失败（`separate_audio`）：两个独立文件各取本轨时间。
fn track_pair_mtime_targets<'a>(
    dest: &Path,
    audio_path: &Path,
    video_last_modified: &'a str,
    audio_last_modified: &'a str,
    has_audio: bool,
    separate_audio: bool,
) -> Vec<(PathBuf, &'a str)> {
    if separate_audio {
        return vec![
            (dest.to_path_buf(), video_last_modified),
            (audio_path.to_path_buf(), audio_last_modified),
        ];
    }
    let merged = if video_last_modified.is_empty() && has_audio {
        audio_last_modified
    } else {
        video_last_modified
    };
    vec![(dest.to_path_buf(), merged)]
}

/// `selectPeriod` 阶段：多 Period 且有插件声明时让插件选择要下载的 Period，
/// 否则（或插件未选择）取首个。
async fn pick_period(
    ic: &dyn crate::intercept_port::TaskInterceptor,
    cancel: &tokio_util::sync::CancellationToken,
    task: &crate::intercept::ctx::TaskCtx,
    notes: &crate::intercept::ActivityNotes,
    mpd: &dash_mpd::MPD,
    raw: &[u8],
) -> Result<usize, DownloadError> {
    use crate::intercept::{ctx, drive, wants};

    if mpd.periods.len() <= 1 || !wants(ic, InterceptStage::SelectPeriod) {
        return Ok(0);
    }
    let (manifest_text, manifest_text_omitted) = ctx::manifest_text(raw);
    let periods = mpd
        .periods
        .iter()
        .enumerate()
        .map(|(index, period)| ctx::PeriodCtx {
            index,
            id: period.id.clone(),
            start_seconds: period.start.map(|d| d.as_secs_f64()),
            duration_seconds: period.duration.map(|d| d.as_secs_f64()),
            has_video: period.adaptations.iter().any(is_video_adaptation),
            has_audio: period.adaptations.iter().any(is_audio_adaptation),
        })
        .collect();
    let arg = serde_json::to_value(ctx::SelectPeriodCtx {
        task,
        manifest_text,
        manifest_text_omitted,
        periods,
    })
    .map_err(|e| DownloadError::Other(format!("构造 selectPeriod 上下文失败: {e}")))?;
    let picked = drive::run_select(
        ic,
        notes,
        cancel,
        InterceptStage::SelectPeriod,
        arg,
        mpd.periods.len(),
    )
    .await?;
    Ok(picked.unwrap_or(0))
}

/// `selectVariant` 阶段：候选为视频 AdaptationSet 的 Representation；
/// 插件未声明或未选择时返回 `None`，由调用方走原有选择逻辑。
async fn pick_variant(
    ic: &dyn crate::intercept_port::TaskInterceptor,
    cancel: &tokio_util::sync::CancellationToken,
    task: &crate::intercept::ctx::TaskCtx,
    notes: &crate::intercept::ActivityNotes,
    best_video: &dash_mpd::AdaptationSet,
) -> Result<Option<usize>, DownloadError> {
    use crate::intercept::{ctx, drive, wants};

    if !wants(ic, InterceptStage::SelectVariant) {
        return Ok(None);
    }
    let variants: Vec<ctx::VariantCtx> = best_video
        .representations
        .iter()
        .enumerate()
        .map(|(index, r)| ctx::VariantCtx {
            index,
            bandwidth: r.bandwidth.unwrap_or(0),
            width: r.width,
            height: r.height,
            uri: r
                .BaseURL
                .first()
                .map(|b| b.base.clone())
                .unwrap_or_default(),
            id: r.id.clone(),
            codecs: r.codecs.clone(),
        })
        .collect();
    let count = variants.len();
    let arg = serde_json::to_value(ctx::SelectVariantCtx {
        task,
        format: "dash",
        variants,
    })
    .map_err(|e| DownloadError::Other(format!("构造 selectVariant 上下文失败: {e}")))?;
    Ok(drive::run_select(ic, notes, cancel, InterceptStage::SelectVariant, arg, count).await?)
}

/// `a-b` 形式的 Range 转为 `{offset, length}`；解析失败为 `None`。
fn parse_byte_range(range: &str) -> Option<crate::intercept::ctx::ByteRangeCtx> {
    let (a, b) = range.trim().split_once('-')?;
    let offset: u64 = a.trim().parse().ok()?;
    let end: u64 = b.trim().parse().ok()?;
    let length = end.checked_sub(offset)?.checked_add(1)?;
    Some(crate::intercept::ctx::ByteRangeCtx { offset, length })
}

/// `segments` / `liveSegments` 阶段：按插件的 drop 结果删除媒体分片（init 不在列表内，天然保留），
/// 并把 rewrite 结果记为分片的请求地址；其余分片保持原有顺序。
#[allow(clippy::too_many_arguments)]
async fn filter_segments(
    ic: &dyn crate::intercept_port::TaskInterceptor,
    cancel: &tokio_util::sync::CancellationToken,
    task: &crate::intercept::ctx::TaskCtx,
    notes: &crate::intercept::ActivityNotes,
    stage: crate::intercept_port::InterceptStage,
    track: crate::intercept::ctx::SegmentTrack,
    playlist_url: &str,
    period_index: usize,
    representation_id: Option<String>,
    raw: &[u8],
    segments: Vec<DashSegment>,
) -> Result<Vec<DashSegment>, DownloadError> {
    use crate::intercept::{ctx, drive, wants};

    if segments.is_empty() || !wants(ic, stage) {
        return Ok(segments);
    }
    let (manifest_text, manifest_text_omitted) = ctx::manifest_text(raw);
    let header = ctx::SegmentsHeader {
        task,
        format: "dash",
        track,
        playlist_url: playlist_url.to_string(),
        manifest_text,
        manifest_text_omitted,
        media_sequence: None,
        target_duration: None,
        period_index: Some(period_index),
        representation_id,
    };
    let items: Vec<ctx::SegmentItem> = segments
        .iter()
        .enumerate()
        .map(|(i, s)| ctx::SegmentItem {
            id: i as u64,
            uri: s.url.clone(),
            byte_range: s.range.as_deref().and_then(parse_byte_range),
            number: s.number,
            time: s.time,
            ..Default::default()
        })
        .collect();
    let mut decision = drive::run_segments(ic, notes, cancel, stage, &header, &items).await?;
    if decision.dropped.is_empty() && decision.rewrites.is_empty() {
        return Ok(segments);
    }
    // 改写只写入 `rewritten`：`url` 保持清单原样，续传指纹据此计算，
    // 逐次签名不同（甚至路径不同）的地址不会让续传失效。
    Ok(segments
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !decision.dropped.contains(&(*i as u64)))
        .map(|(i, mut s)| {
            s.rewritten = decision.rewrites.remove(&(i as u64));
            s
        })
        .collect())
}

async fn fetch_and_parse_mpd(
    p: &DownloadParams,
    spec: &DownloadSpec,
) -> Result<(dash_mpd::MPD, String, bytes::Bytes), DownloadError> {
    // 请求的就是用户提交的清单 URL 本身：它同时是同源判定基准。
    let ctx = request_ctx(p, spec, &p.url);
    let resp = ctx
        .send(DashRequest::Manifest, &p.url, None)
        .await
        .map_err(SendFailure::into_error)?
        .error_for_status()?;
    // 返回重定向后的最终 URL:调用方据此解析相对 BaseURL(RFC 3986 §5.1)。
    let final_url = resp.url().to_string();
    let bytes = tokio::select! {
        _ = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
        body = tokio::time::timeout(SMALL_REQUEST_TIMEOUT, resp.bytes()) => match body {
            Ok(body) => body?,
            Err(_) => {
                return Err(DownloadError::Other(format!(
                    "request timed out after {}s",
                    SMALL_REQUEST_TIMEOUT.as_secs()
                )));
            }
        },
    };
    let mpd = live::parse_manifest(&bytes)?;
    Ok((mpd, final_url, bytes))
}

fn adaptation_matches(a: &dash_mpd::AdaptationSet, kind: &str) -> bool {
    let matches = |content: Option<&str>, mime: Option<&str>| {
        content.is_some_and(|ct| ct.eq_ignore_ascii_case(kind))
            || mime
                .and_then(|mt| mt.split_once('/'))
                .is_some_and(|(top, _)| top.eq_ignore_ascii_case(kind))
    };
    if a.contentType.is_some() || a.mimeType.is_some() {
        return matches(a.contentType.as_deref(), a.mimeType.as_deref());
    }
    // The common attributes can instead be declared by each Representation.
    a.representations
        .iter()
        .any(|r| matches(r.contentType.as_deref(), r.mimeType.as_deref()))
}

fn is_video_adaptation(a: &dash_mpd::AdaptationSet) -> bool {
    adaptation_matches(a, "video")
}

fn is_audio_adaptation(a: &dash_mpd::AdaptationSet) -> bool {
    adaptation_matches(a, "audio")
}

fn select_best_adaptation<'a>(
    adaptations: &[&'a dash_mpd::AdaptationSet],
) -> Result<&'a dash_mpd::AdaptationSet, DownloadError> {
    let best = adaptations
        .iter()
        .max_by_key(|a| {
            let max_bw = a
                .representations
                .iter()
                .map(|r| r.bandwidth.unwrap_or(0))
                .max()
                .unwrap_or(0);
            (a.representations.len() as u64, max_bw)
        })
        .ok_or_else(|| DownloadError::Other("no video adaptation".to_string()))?;
    Ok(*best)
}

async fn select_representation(
    task_id: &str,
    representations: &[dash_mpd::Representation],
    adaptation: &dash_mpd::AdaptationSet,
    selector: &dyn crate::selection::HostSelection,
    cancel_token: &tokio_util::sync::CancellationToken,
    unattended: bool,
) -> Result<usize, DownloadError> {
    let auto_select_best = || -> Result<usize, DownloadError> {
        let best = representations
            .iter()
            .enumerate()
            .max_by_key(|(_, r)| r.bandwidth.unwrap_or(0))
            .map(|(i, _)| i)
            .ok_or_else(|| DownloadError::Other("no representations".to_string()))?;
        log_info!(
            "[dash-download] task {} auto-selected representation index {}",
            task_id,
            best
        );
        Ok(best)
    };

    // 单一码率不必问；无人值守任务（RSS/免打扰接管）也不弹——没人会来点
    // 弹窗，白等一个选择超时。两者都直接取最高码率（与超时默认值一致）。
    if representations.len() <= 1 || unattended {
        log_info!(
            "[dash-download] task {} skipping quality dialog ({} representation(s), unattended={})",
            task_id,
            representations.len(),
            unattended
        );
        return auto_select_best();
    }

    let options: Vec<HlsQualityOption> = representations
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let width = r.width.or(adaptation.width).unwrap_or(0) as i64;
            let height = r.height.or(adaptation.height).unwrap_or(0) as i64;
            HlsQualityOption {
                index: i as i32,
                bandwidth: r.bandwidth.unwrap_or(0) as i64,
                width,
                height,
            }
        })
        .collect();

    log_info!(
        "[dash-download] task {} requesting quality selection ({} representations) via HostSelection (timeout={}s)",
        task_id,
        representations.len(),
        QUALITY_SELECTION_TIMEOUT_SECS
    );

    let timeout_duration = std::time::Duration::from_secs(QUALITY_SELECTION_TIMEOUT_SECS);

    tokio::select! {
        _ = cancel_token.cancelled() => {
            Err(DownloadError::Cancelled)
        }
        outcome = selector.select_hls_quality(task_id, &options, timeout_duration) => {
            let idx = match &outcome {
                SelectionOutcome::UserChose(idx) => {
                    log_info!(
                        "[dash-download] task {} user selected representation {}",
                        task_id, idx
                    );
                    *idx
                }
                SelectionOutcome::TimedOutDefaulted(idx) => {
                    log_info!(
                        "[dash-download] task {} quality selection timed out ({}s), defaulting to representation {}",
                        task_id, QUALITY_SELECTION_TIMEOUT_SECS, idx
                    );
                    *idx
                }
                SelectionOutcome::NoSelectorConfigured(idx) => {
                    log_info!(
                        "[dash-download] task {} no selector configured, defaulting to representation {}",
                        task_id, idx
                    );
                    *idx
                }
            };
            let _ = representations.get(idx as usize).ok_or_else(|| {
                DownloadError::Other(format!(
                    "invalid DASH quality index: {} (have {} representations)",
                    idx,
                    representations.len()
                ))
            })?;
            Ok(idx as usize)
        }
    }
}

fn resolve_url_template(
    template: &str,
    repr_id: &str,
    bandwidth: u64,
    number: Option<u64>,
    time: Option<u64>,
) -> String {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        if matches!(chars.peek(), Some('$')) {
            let _ = chars.next();
            out.push('$');
            continue;
        }

        let mut token = String::new();
        let mut closed = false;
        for nc in chars.by_ref() {
            if nc == '$' {
                closed = true;
                break;
            }
            token.push(nc);
        }

        if !closed {
            out.push('$');
            out.push_str(&token);
            break;
        }

        let (name, width) = parse_token_format(&token);
        let replacement = match name.as_str() {
            "RepresentationID" => Some(repr_id.to_string()),
            "Bandwidth" => Some(format_with_width(bandwidth, width)),
            "Number" => number.map(|v| format_with_width(v, width)),
            "Time" => time.map(|v| format_with_width(v, width)),
            _ => None,
        };

        if let Some(value) = replacement {
            out.push_str(&value);
        } else {
            out.push('$');
            out.push_str(&token);
            out.push('$');
        }
    }
    out
}

fn parse_token_format(token: &str) -> (String, Option<usize>) {
    if let Some((name, fmt)) = token.split_once('%') {
        let width = fmt
            .trim_end_matches('d')
            .trim_start_matches('0')
            .parse::<usize>()
            .ok();
        (name.to_string(), width)
    } else {
        (token.to_string(), None)
    }
}

fn format_with_width<T: std::fmt::Display>(value: T, width: Option<usize>) -> String {
    if let Some(w) = width {
        format!("{:0width$}", value, width = w)
    } else {
        value.to_string()
    }
}

fn resolve_base_url(
    mpd_url: &str,
    mpd: &dash_mpd::MPD,
    period: &dash_mpd::Period,
    adaptation: &dash_mpd::AdaptationSet,
    representation: &dash_mpd::Representation,
) -> Result<String, DownloadError> {
    let mut base = mpd_url.to_string();

    if let Some(url) = first_base(&mpd.base_url) {
        base = join_base(&base, url)?;
    }
    if let Some(url) = first_base(&period.BaseURL) {
        base = join_base(&base, url)?;
    }
    if let Some(url) = first_base(&adaptation.BaseURL) {
        base = join_base(&base, url)?;
    }
    if let Some(url) = first_base(&representation.BaseURL) {
        base = join_base(&base, url)?;
    }

    Ok(base)
}

fn first_base(urls: &[dash_mpd::BaseURL]) -> Option<&str> {
    urls.iter().map(|u| u.base.as_str()).find(|s| !s.is_empty())
}

fn join_base(current: &str, next: &str) -> Result<String, DownloadError> {
    if next.starts_with("http://") || next.starts_with("https://") {
        return Ok(next.to_string());
    }
    match url::Url::parse(current) {
        Ok(base) => match base.join(next) {
            Ok(mut joined) => {
                if joined.query().is_none()
                    && let Some(base_query) = base.query()
                    && matches!(joined.scheme(), "http" | "https")
                    && crate::credential_scope::same_origin(&base, &joined)
                {
                    joined.set_query(Some(base_query));
                }
                Ok(joined.to_string())
            }
            Err(e) => Err(DownloadError::Other(format!(
                "invalid base url join: base={current}, next={next}, error={e}"
            ))),
        },
        Err(e) => Err(DownloadError::Other(format!(
            "invalid base url: base={current}, error={e}"
        ))),
    }
}

fn build_segment_list(
    mpd_url: &str,
    mpd: &dash_mpd::MPD,
    period: &dash_mpd::Period,
    adaptation: &dash_mpd::AdaptationSet,
    representation: &dash_mpd::Representation,
) -> Result<(Option<DashSegment>, Vec<DashSegment>), DownloadError> {
    let base = resolve_base_url(mpd_url, mpd, period, adaptation, representation)?;
    if let Some(template) = merged_segment_template(period, adaptation, representation) {
        let fallback_duration_secs = mpd.mediaPresentationDuration.map(|d| d.as_secs_f64());
        return build_from_template(
            &base,
            period,
            representation,
            &template,
            fallback_duration_secs,
        );
    }
    if let Some(list) = merged_segment_list(period, adaptation, representation) {
        return build_from_list(&base, &list);
    }
    Err(DownloadError::Other(
        "no SegmentTemplate or SegmentList for DASH representation".to_string(),
    ))
}

fn merged_segment_template(
    period: &dash_mpd::Period,
    adaptation: &dash_mpd::AdaptationSet,
    representation: &dash_mpd::Representation,
) -> Option<dash_mpd::SegmentTemplate> {
    let mut out = period.SegmentTemplate.clone().unwrap_or_default();
    let mut has_any = period.SegmentTemplate.is_some();

    if let Some(t) = &adaptation.SegmentTemplate {
        has_any = true;
        if t.media.is_some() {
            out.media = t.media.clone();
        }
        if t.initialization.is_some() {
            out.initialization = t.initialization.clone();
        }
        if t.timescale.is_some() {
            out.timescale = t.timescale;
        }
        if t.duration.is_some() {
            out.duration = t.duration;
        }
        if t.startNumber.is_some() {
            out.startNumber = t.startNumber;
        }
        if t.SegmentTimeline.is_some() {
            out.SegmentTimeline = t.SegmentTimeline.clone();
        }
        if t.Initialization.is_some() {
            out.Initialization = t.Initialization.clone();
        }
        if t.presentationTimeOffset.is_some() {
            out.presentationTimeOffset = t.presentationTimeOffset;
        }
    }

    if let Some(t) = &representation.SegmentTemplate {
        has_any = true;
        if t.media.is_some() {
            out.media = t.media.clone();
        }
        if t.initialization.is_some() {
            out.initialization = t.initialization.clone();
        }
        if t.timescale.is_some() {
            out.timescale = t.timescale;
        }
        if t.duration.is_some() {
            out.duration = t.duration;
        }
        if t.startNumber.is_some() {
            out.startNumber = t.startNumber;
        }
        if t.SegmentTimeline.is_some() {
            out.SegmentTimeline = t.SegmentTimeline.clone();
        }
        if t.Initialization.is_some() {
            out.Initialization = t.Initialization.clone();
        }
        if t.presentationTimeOffset.is_some() {
            out.presentationTimeOffset = t.presentationTimeOffset;
        }
    }

    if has_any { Some(out) } else { None }
}

fn merged_segment_list(
    period: &dash_mpd::Period,
    adaptation: &dash_mpd::AdaptationSet,
    representation: &dash_mpd::Representation,
) -> Option<dash_mpd::SegmentList> {
    let mut out = period.SegmentList.clone().unwrap_or_default();
    let mut has_any = period.SegmentList.is_some();

    if let Some(list) = &adaptation.SegmentList {
        has_any = true;
        if list.Initialization.is_some() {
            out.Initialization = list.Initialization.clone();
        }
        if !list.segment_urls.is_empty() {
            out.segment_urls = list.segment_urls.clone();
        }
        if list.timescale.is_some() {
            out.timescale = list.timescale;
        }
        if list.duration.is_some() {
            out.duration = list.duration;
        }
    }

    if let Some(list) = &representation.SegmentList {
        has_any = true;
        if list.Initialization.is_some() {
            out.Initialization = list.Initialization.clone();
        }
        if !list.segment_urls.is_empty() {
            out.segment_urls = list.segment_urls.clone();
        }
        if list.timescale.is_some() {
            out.timescale = list.timescale;
        }
        if list.duration.is_some() {
            out.duration = list.duration;
        }
    }

    if has_any { Some(out) } else { None }
}

fn build_from_template(
    base: &str,
    period: &dash_mpd::Period,
    representation: &dash_mpd::Representation,
    template: &dash_mpd::SegmentTemplate,
    fallback_duration_secs: Option<f64>,
) -> Result<(Option<DashSegment>, Vec<DashSegment>), DownloadError> {
    let media_tpl_str = template.media.as_deref().unwrap_or("");
    let init_tpl_str = template.initialization.as_deref().unwrap_or("");
    let needs_repr_id =
        media_tpl_str.contains("$RepresentationID$") || init_tpl_str.contains("$RepresentationID$");
    let needs_bandwidth =
        media_tpl_str.contains("$Bandwidth$") || init_tpl_str.contains("$Bandwidth$");

    if needs_repr_id && representation.id.is_none() {
        return Err(DownloadError::Other(
            "SegmentTemplate references $RepresentationID$ but Representation@id is missing"
                .to_string(),
        ));
    }
    if needs_bandwidth && representation.bandwidth.is_none() {
        return Err(DownloadError::Other(
            "SegmentTemplate references $Bandwidth$ but Representation@bandwidth is missing"
                .to_string(),
        ));
    }

    let repr_id = representation
        .id
        .clone()
        .unwrap_or_else(|| "repr".to_string());
    let bandwidth = representation.bandwidth.unwrap_or(0);

    // 正确配对 init URL 与 @range：
    // - @initialization 属性（URL 字符串）优先，但它本身不携带 @range；
    // - <Initialization> 子元素的 sourceURL 与 range 来自同一元素，可一起使用。
    // 若把 @initialization 属性 URL 与 <Initialization> 元素的 range 混用，
    // 会把不相关的 URL 和 range 组合，导致 HTTP Range 请求错误（BUG-DASH-INIT-RANGE-MIX）。
    let init_seg: Option<DashSegment> = if let Some(attr_url) = template.initialization.as_deref() {
        // @initialization 属性给出 URL，不附带 range
        let resolved = resolve_url_template(attr_url, &repr_id, bandwidth, None, None);
        let full_url = join_base(base, &resolved)?;
        Some(DashSegment {
            url: full_url,
            range: None,
            number: None,
            time: None,
            rewritten: None,
        })
    } else if let Some(elem) = template.Initialization.as_ref() {
        // <Initialization> 子元素：sourceURL 与 range 来自同一元素，可配对使用
        if let Some(src_url) = elem.sourceURL.as_deref() {
            let resolved = resolve_url_template(src_url, &repr_id, bandwidth, None, None);
            let full_url = join_base(base, &resolved)?;
            Some(DashSegment {
                url: full_url,
                range: elem.range.clone(),
                number: None,
                time: None,
                rewritten: None,
            })
        } else {
            None
        }
    } else {
        None
    };

    let media_template = template
        .media
        .clone()
        .ok_or_else(|| DownloadError::Other("SegmentTemplate missing media".to_string()))?;

    let start_number = template.startNumber.unwrap_or(1);

    let mut media_segments = Vec::new();

    if let Some(ref timeline) = template.SegmentTimeline {
        let mut current_time: u64 = 0;
        let mut number = start_number;
        let timescale = template.timescale.unwrap_or(1);
        let period_end_time = fallback_duration_secs
            .or_else(|| period.duration.map(|d| d.as_secs_f64()))
            .and_then(|secs| {
                if secs.is_finite() {
                    let units = (secs * timescale as f64).round();
                    if units.is_finite() && units >= 0.0 {
                        Some(units as u64)
                    } else {
                        None
                    }
                } else {
                    None
                }
            });

        for (idx, s) in timeline.segments.iter().enumerate() {
            if s.d == 0 {
                return Err(DownloadError::Other(
                    "SegmentTimeline contains zero duration".to_string(),
                ));
            }
            let mut time_value = s.t.unwrap_or(current_time);
            let repeat = match s.r {
                None => 0u64,
                Some(r) if r >= 0 => r as u64,
                Some(-1) => {
                    let next_t = timeline.segments.get(idx + 1).and_then(|next| next.t);
                    if let Some(t) = next_t {
                        // 后续 S 元素带显式 @t：本段须精确填满 [time_value, t)。
                        // 连续时间轴中 (t - time_value) 应为 s.d 的整数倍，故用
                        // floor 计数；若用 ceil 会多生成一个越过下一段起点的
                        // 重叠/越界分段。
                        let total = t.saturating_sub(time_value);
                        if total == 0 {
                            // 区间长度为 0（畸形/重复时间戳）：跳过该 S，不生成
                            // 任何分段，避免越界伪段（F030）。
                            current_time = time_value;
                            continue;
                        }
                        (total / s.d).saturating_sub(1)
                    } else if let Some(end) = period_end_time {
                        // 末段：以 period/MPD 时长作结束时间。period_end_time 以
                        // 0 为基线，而时间轴 @t 可能以 presentationTimeOffset
                        // (PTO) 为基线；需把 PTO 加回 end_time 才能与 time_value
                        // 处于同一坐标系，否则 saturating_sub 会下溢为 0 而只生成
                        // 1 个分段，造成严重内容缺失（F028）。
                        let pto = template.presentationTimeOffset.unwrap_or(0);
                        let end_time = pto.saturating_add(end);
                        let total = end_time.saturating_sub(time_value);
                        if total == 0 {
                            // 末段 @t 恰为 period 结束（或上述下溢场景）：区间为空，
                            // 跳过该 S，消除原实现产生的越界伪分段（F030）。
                            current_time = time_value;
                            continue;
                        }
                        // 末段时长通常不是分段时长的整数倍：必须用 ceil 才能涵盖
                        // 最后一个不足整段的分段，否则视频结尾被截断（F027）。
                        // 注意此处与 @duration 分支（下方 div_ceil）语义对齐。
                        total.div_ceil(s.d).saturating_sub(1)
                    } else {
                        return Err(DownloadError::Other(
                            "cannot determine r=-1 repeat count".to_string(),
                        ));
                    }
                }
                Some(other) => {
                    return Err(DownloadError::Other(format!(
                        "unsupported SegmentTimeline repeat count: {other}"
                    )));
                }
            };

            let needed = media_segments
                .len()
                .saturating_add(repeat as usize)
                .saturating_add(1);
            if needed > MAX_SEGMENTS {
                return Err(DownloadError::Other(format!(
                    "segment count exceeds MAX_SEGMENTS ({MAX_SEGMENTS})"
                )));
            }

            for _ in 0..=repeat {
                let url = resolve_url_template(
                    &media_template,
                    &repr_id,
                    bandwidth,
                    Some(number),
                    Some(time_value),
                );
                media_segments.push(DashSegment {
                    url: join_base(base, &url)?,
                    range: None,
                    number: Some(number),
                    time: Some(time_value),
                    rewritten: None,
                });
                number += 1;
                time_value = time_value.saturating_add(s.d);
            }
            current_time = time_value;
        }
    } else if let Some(duration) = template.duration {
        if duration == 0.0 {
            return Err(DownloadError::Other(
                "SegmentTemplate@duration is zero".to_string(),
            ));
        }
        let timescale = template.timescale.unwrap_or(1);
        if timescale == 0 {
            return Err(DownloadError::Other(
                "SegmentTemplate@timescale is zero".to_string(),
            ));
        }
        let period_duration_nanos = period
            .duration
            .map(|d| d.as_nanos())
            .or_else(|| {
                fallback_duration_secs.and_then(|s| {
                    std::time::Duration::try_from_secs_f64(s)
                        .ok()
                        .map(|d| d.as_nanos())
                })
            })
            .ok_or_else(|| {
                DownloadError::Other(
                    "SegmentTemplate missing SegmentTimeline and period/MPD duration".to_string(),
                )
            })?;
        let total_units = period_duration_nanos
            .checked_mul(timescale as u128)
            .and_then(|v| v.checked_div(1_000_000_000))
            .ok_or_else(|| {
                DownloadError::Other(
                    "segment count calculation overflow (duration * timescale)".to_string(),
                )
            })?;
        // duration 为 f64（清单中常见小数，如 2.5），不能 as u128 向零截断；
        // 用浮点除法+ceil 计算段数，避免 duration=2.5 时少/多算一段（BUG-DASH-DURATION-TRUNCATION）。
        let seg_count_f = (total_units as f64 / duration).ceil();
        if !seg_count_f.is_finite() || seg_count_f < 0.0 {
            return Err(DownloadError::Other(
                "SegmentTemplate@duration yields non-finite segment count".to_string(),
            ));
        }
        let seg_count_usize = seg_count_f as usize;
        if seg_count_usize > MAX_SEGMENTS {
            return Err(DownloadError::Other(format!(
                "segment count exceeds MAX_SEGMENTS ({MAX_SEGMENTS})"
            )));
        }
        let pto = template.presentationTimeOffset.unwrap_or(0);
        for (number, n) in (start_number..).zip(0..seg_count_usize) {
            // $Time$ 按每段独立计算（而非累加），消除小数 duration 的逐段漂移：
            //   time = presentationTimeOffset + round((n - 0) * duration)
            // n 从 0 开始，number 从 startNumber 开始（BUG-DASH-DURATION-TRUNCATION）。
            let time_value = pto.saturating_add((n as f64 * duration).round() as u64);
            let url = resolve_url_template(
                &media_template,
                &repr_id,
                bandwidth,
                Some(number),
                Some(time_value),
            );
            media_segments.push(DashSegment {
                url: join_base(base, &url)?,
                range: None,
                number: Some(number),
                time: Some(time_value),
                rewritten: None,
            });
        }
    } else {
        return Err(DownloadError::Other(
            "SegmentTemplate missing SegmentTimeline and duration".to_string(),
        ));
    }

    Ok((init_seg, media_segments))
}

fn build_from_list(
    base: &str,
    list: &dash_mpd::SegmentList,
) -> Result<(Option<DashSegment>, Vec<DashSegment>), DownloadError> {
    let init = list
        .Initialization
        .as_ref()
        .and_then(|i| i.sourceURL.clone())
        .map(|u| {
            Ok::<DashSegment, DownloadError>(DashSegment {
                url: join_base(base, &u)?,
                range: list.Initialization.as_ref().and_then(|i| i.range.clone()),
                number: None,
                time: None,
                rewritten: None,
            })
        })
        .transpose()?;

    let mut media_segments = Vec::new();
    for seg in &list.segment_urls {
        let seg_url = if let Some(ref media) = seg.media {
            join_base(base, media)?
        } else {
            base.to_string()
        };
        media_segments.push(DashSegment {
            url: seg_url,
            range: seg.mediaRange.clone(),
            number: None,
            time: None,
            rewritten: None,
        });
        if media_segments.len() > MAX_SEGMENTS {
            return Err(DownloadError::Other(format!(
                "segment count exceeds MAX_SEGMENTS ({MAX_SEGMENTS})"
            )));
        }
    }

    Ok((init, media_segments))
}

/// MPD 路径下载的轨道标识,用于断点检查点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DashTrack {
    Video,
    Audio,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TrackProgress {
    /// 整轨已下载并改名到最终路径,`bytes` 为轨道字节数。
    Done { bytes: i64, fingerprint: u64 },
    /// 前 `idx` 个段(含 init)已完整落盘,累计 `bytes` 字节。
    Partial {
        idx: usize,
        bytes: i64,
        fingerprint: u64,
    },
}

impl TrackProgress {
    fn encode(&self) -> String {
        match self {
            Self::Done { bytes, fingerprint } => format!("done:{bytes}:{fingerprint:x}"),
            Self::Partial {
                idx,
                bytes,
                fingerprint,
            } => format!("seg:{idx}:{bytes}:{fingerprint:x}"),
        }
    }

    fn decode(s: &str) -> Option<Self> {
        let mut it = s.split(':');
        match it.next()? {
            "done" => Some(Self::Done {
                bytes: it.next()?.parse().ok()?,
                fingerprint: u64::from_str_radix(it.next()?, 16).ok()?,
            }),
            "seg" => Some(Self::Partial {
                idx: it.next()?.parse().ok()?,
                bytes: it.next()?.parse().ok()?,
                fingerprint: u64::from_str_radix(it.next()?, 16).ok()?,
            }),
            _ => None,
        }
    }
}

/// MPD 下载的续传检查点:`dash1;v=<进度>;a=<进度>`。一个任务要么是 HLS 要么是
/// DASH,故复用 `hls_resume_<id>` 这一任务级 config 键,任务删除时由 DB 层一并清理。
#[derive(Default, Clone, Debug, PartialEq, Eq)]
struct DashCheckpoint {
    video: Option<TrackProgress>,
    audio: Option<TrackProgress>,
}

impl DashCheckpoint {
    fn encode(&self) -> String {
        let mut out = String::from("dash1");
        if let Some(v) = &self.video {
            out.push_str(";v=");
            out.push_str(&v.encode());
        }
        if let Some(a) = &self.audio {
            out.push_str(";a=");
            out.push_str(&a.encode());
        }
        out
    }

    fn parse(s: &str) -> Self {
        let mut cp = Self::default();
        let mut parts = s.split(';');
        if parts.next() != Some("dash1") {
            return cp;
        }
        for part in parts {
            if let Some(v) = part.strip_prefix("v=") {
                cp.video = TrackProgress::decode(v);
            } else if let Some(a) = part.strip_prefix("a=") {
                cp.audio = TrackProgress::decode(a);
            }
        }
        cp
    }

    fn get(&self, track: DashTrack) -> Option<&TrackProgress> {
        match track {
            DashTrack::Video => self.video.as_ref(),
            DashTrack::Audio => self.audio.as_ref(),
        }
    }

    fn set(&mut self, track: DashTrack, progress: TrackProgress) {
        match track {
            DashTrack::Video => self.video = Some(progress),
            DashTrack::Audio => self.audio = Some(progress),
        }
    }

    /// 移除一条轨道的进度，返回原先是否有记录。
    fn clear(&mut self, track: DashTrack) -> bool {
        match track {
            DashTrack::Video => self.video.take().is_some(),
            DashTrack::Audio => self.audio.take().is_some(),
        }
    }
}

fn dash_resume_key(task_id: &str) -> String {
    format!("hls_resume_{task_id}")
}

async fn load_dash_checkpoint(p: &DownloadParams) -> Result<DashCheckpoint, DownloadError> {
    Ok(p.db
        .get_config(&dash_resume_key(&p.task_id))
        .await?
        .map(|s| DashCheckpoint::parse(&s))
        .unwrap_or_default())
}

async fn save_dash_checkpoint(
    p: &DownloadParams,
    cp: &DashCheckpoint,
) -> Result<(), DownloadError> {
    p.db.set_config(&dash_resume_key(&p.task_id), &cp.encode())
        .await?;
    Ok(())
}

/// 段列表指纹(FNV-1a):续传前比对,清单变了(段数/路径/Range)就不能沿用磁盘前缀。
/// URL 去掉 query/fragment——签名 token 每次拉取都会变,但段本身没变。
fn segments_fingerprint(init_seg: &Option<DashSegment>, media_segs: &[DashSegment]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for seg in init_seg.iter().chain(media_segs.iter()) {
        let path = seg.url.split(['?', '#']).next().unwrap_or_default();
        feed(path.as_bytes());
        feed(b"\0");
        feed(seg.range.as_deref().unwrap_or_default().as_bytes());
        feed(b"\n");
    }
    hash
}

/// `resume_track = Some(_)`(MPD 路径)时按段持久化检查点,暂停/出错后保留
/// 临时文件供续传;`None`(轨对单流回退)保持出错即清理的旧行为。
#[allow(clippy::too_many_arguments)]
async fn download_track(
    p: &DownloadParams,
    spec: &std::sync::Arc<DownloadSpec>,
    reference_url: &str,
    init_seg: &Option<DashSegment>,
    media_segs: &[DashSegment],
    dest_path: &Path,
    progress_state: &mut ProgressState,
    resume_track: Option<DashTrack>,
    role: DashTrack,
    last_modified: &str,
) -> Result<(i64, Arc<Path>), DownloadError> {
    // 薄包装: 计算临时文件路径;无检查点的轨道在内部任意错误路径(取消/分段
    // 失败/flush/rename)退出后统一 best-effort 异步清理 .fdownloading 临时文件,
    // 避免泄漏。带检查点的轨道保留它:检查点只记录已完整落盘的段,续传时
    // 会截断到该偏移,丢弃半截数据。
    let temp_path = PathBuf::from(format!("{}{}", dest_path.display(), TEMP_EXT));
    let started = std::time::Instant::now();
    let _audio_lease = if role == DashTrack::Audio {
        Some(
            output::reserve_audio_partial(
                &p.db,
                &p.task_id,
                &temp_path,
                resume_track.is_some_and(|track| track == DashTrack::Audio)
                    && matches!(
                        load_dash_checkpoint(p).await?.get(DashTrack::Audio),
                        Some(TrackProgress::Partial { .. })
                    ),
            )
            .await?,
        )
    } else {
        None
    };
    let result = download_track_inner(
        p,
        spec,
        reference_url,
        init_seg,
        media_segs,
        dest_path,
        &temp_path,
        progress_state,
        resume_track,
        role,
        last_modified,
    )
    .await;
    if result.is_err() && resume_track.is_some() && role == DashTrack::Audio {
        p.db.checkpoint_audio_partial(&p.task_id, &temp_path)
            .await?;
    }
    if result.is_err() && resume_track.is_none() {
        if role == DashTrack::Audio {
            if let Err(error) =
                output::remove_muxed_audio(&p.db, &p.task_id, &temp_path, true).await
            {
                crate::logger::report_warning("dash-download", "remove_temporary_audio", &error);
            }
        } else {
            remove_file_logged(&temp_path).await;
        }
    }
    tracing::info!(
        task_id = %p.task_id,
        track = match role {
            DashTrack::Video => "video",
            DashTrack::Audio => "audio",
        },
        outcome = match &result {
            Ok(_) => "completed",
            Err(DownloadError::Cancelled) => "cancelled",
            Err(_) => "failed",
        },
        media_segments = media_segs.len(),
        track_bytes = result.as_ref().ok().map(|(bytes, _)| *bytes),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "DASH track transfer finished"
    );
    result
}

#[allow(clippy::too_many_arguments)]
async fn download_track_inner(
    p: &DownloadParams,
    spec: &std::sync::Arc<DownloadSpec>,
    reference_url: &str,
    init_seg: &Option<DashSegment>,
    media_segs: &[DashSegment],
    dest_path: &Path,
    temp_path: &Path,
    progress_state: &mut ProgressState,
    resume_track: Option<DashTrack>,
    role: DashTrack,
    last_modified: &str,
) -> Result<(i64, Arc<Path>), DownloadError> {
    crate::path_guard::ensure_parent(temp_path).await?;

    let fingerprint = segments_fingerprint(init_seg, media_segs);
    let total_segments = init_seg.iter().count() + media_segs.len();
    let mut checkpoint = DashCheckpoint::default();
    let mut start_idx = 0usize;
    let mut total_track: i64 = 0;
    let mut resumed_file: Option<File> = None;

    if let Some(track) = resume_track {
        checkpoint = load_dash_checkpoint(p).await?;
        match checkpoint.get(track) {
            Some(TrackProgress::Done {
                bytes,
                fingerprint: fp,
            }) if *fp == fingerprint => {
                // 整轨已完成并改名:以磁盘实际大小核对后直接跳过,避免暂停在音频
                // 阶段时重下整条视频轨。
                if let Some(track) = lease_existing_track(p, dest_path, *bytes).await? {
                    if role == DashTrack::Audio {
                        p.db.record_audio_output(
                            &p.task_id,
                            crate::path_guard::file_name(dest_path)?,
                        )
                        .await?;
                    }
                    progress_state.downloaded_bytes += *bytes;
                    return Ok((*bytes, track));
                }
            }
            Some(TrackProgress::Partial {
                idx,
                bytes,
                fingerprint: fp,
            }) if *fp == fingerprint && *idx <= total_segments && *bytes > 0 => {
                let on_disk = output::existing_len(temp_path)
                    .await?
                    .and_then(|len| i64::try_from(len).ok())
                    .unwrap_or(0);
                // 磁盘不足检查点记录的字节数(上次崩溃丢了缓冲)时无法续传。
                if on_disk >= *bytes {
                    let mut f = tokio::fs::OpenOptions::new()
                        .write(true)
                        .open(temp_path)
                        .await?;
                    f.set_len(*bytes as u64).await?;
                    f.seek(std::io::SeekFrom::Start(*bytes as u64)).await?;
                    resumed_file = Some(f);
                    start_idx = *idx;
                    total_track = *bytes;
                    progress_state.downloaded_bytes += *bytes;
                    log_info!(
                        "[dash-download] task {} resuming track from segment {} ({} bytes)",
                        p.task_id,
                        idx,
                        bytes
                    );
                }
            }
            _ => {}
        }
    }

    let mut file = match resumed_file {
        Some(f) => f,
        None => {
            // 旧检查点描述的是即将截断的文件，留着会在崩溃后认领尚未同步的新数据。
            if let Some(track) = resume_track
                && checkpoint.clear(track)
            {
                save_dash_checkpoint(p, &checkpoint).await?;
            }
            File::create(temp_path).await?
        }
    };

    let ctx = request_ctx(p, spec, reference_url);
    let mut prefix = TrackPrefix::new(
        p,
        temp_path,
        resume_track,
        fingerprint,
        checkpoint,
        (start_idx, total_track),
    );
    if let Err(error) = write_segments(
        p,
        &ctx,
        (init_seg, media_segs),
        &mut file,
        &mut prefix,
        progress_state,
    )
    .await
    {
        let error = prefix.interrupted(&mut file, error).await;
        // 使用单调写入：resume 从 0 开始重下时，不覆盖 DB 中更大的存量进度值，
        // 避免进度回退（BUG-DASH-RESUME-FULL-REDOWNLOAD）。
        if let Err(db_error) =
            p.db.update_task_progress_monotonic(&p.task_id, progress_state.downloaded_bytes)
                .await
        {
            crate::logger::report_warning("dash-download", "persist_failed_progress", &db_error);
        }
        return Err(error);
    }
    let (total_track, checkpoint) = prefix.finish(&mut file).await?;
    drop(file);

    let video_checkpoint = (resume_track == Some(DashTrack::Video)).then_some(&checkpoint);
    let final_path = finalize_track_rename(
        p,
        temp_path,
        dest_path,
        role,
        video_checkpoint,
        total_track,
        last_modified,
    )
    .await?;
    if resume_track == Some(DashTrack::Audio) {
        save_dash_checkpoint(p, &checkpoint).await?;
    }

    Ok((total_track, final_path))
}

/// 从 `prefix` 之后的首个分片起，依次把其余分片写入 `file`。
async fn write_segments(
    p: &DownloadParams,
    ctx: &SegmentDownloadContext<'_>,
    (init_seg, media_segs): (&Option<DashSegment>, &[DashSegment]),
    file: &mut File,
    prefix: &mut TrackPrefix<'_>,
    progress_state: &mut ProgressState,
) -> Result<(), DownloadError> {
    let segments = init_seg.iter().chain(media_segs.iter());
    for (idx, segment) in segments.enumerate().skip(prefix.segments()) {
        if p.cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }

        // 块内已由 stream_segment 逐 chunk 累加 progress_state，
        // 此处只累计轨道字节数，避免重复计数。
        let seg_bytes = download_segment_with_retry(
            ctx,
            segment.fetch_url(),
            segment.range.as_deref(),
            idx,
            file,
            &p.speed_limiter,
            progress_state,
        )
        .await?;
        prefix.push(file, seg_bytes).await?;

        if progress_state.last_report.elapsed().as_millis() >= 200 {
            if p.progress_tx
                .send(ProgressUpdate {
                    task_id: p.task_id.clone(),
                    downloaded_bytes: progress_state.downloaded_bytes,
                    total_bytes: progress_state.total_bytes,
                    status: 1,
                    error_message: String::new(),
                    file_name: String::new(),
                    segment_details: if progress_state.geometry.is_empty() {
                        None
                    } else {
                        Some(progress_state.geometry.clone())
                    },
                    runtime: Some(dash_runtime(&p.task_id, progress_state)),
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("download progress receiver closed");
                return Err(DownloadError::Cancelled);
            }
            progress_state.last_report = std::time::Instant::now();
        }

        if progress_state.last_db_save.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS {
            // 单调写入，避免进度回退（BUG-DASH-RESUME-FULL-REDOWNLOAD）。
            p.db.update_task_progress_monotonic(&p.task_id, progress_state.downloaded_bytes)
                .await?;
            progress_state.last_db_save = std::time::Instant::now();
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_segment_with_retry(
    ctx: &SegmentDownloadContext<'_>,
    url: &str,
    range: Option<&str>,
    seg_idx: usize,
    file: &mut File,
    speed_limiter: &crate::speed_limiter::SpeedLimiter,
    progress_state: &mut ProgressState,
) -> Result<i64, DownloadError> {
    let mut attempts = 0u32;
    loop {
        let start_pos = file
            .stream_position()
            .await
            .map_err(|e| DownloadError::Other(format!("failed to get file position: {e}")))?;
        // 快照进度：失败重试会 set_len 回退本段已写字节，进度须同步回滚。
        let progress_snapshot = progress_state.downloaded_bytes;
        let geometry_len = progress_state.geometry.len();

        let outcome = match open_segment(ctx, url, range).await {
            Ok(resp) => stream_segment(ctx, resp, range, file, speed_limiter, progress_state).await,
            // 取消 / 插件要求中止：不是瞬时错误，不进入重试。
            Err(SendFailure::Abort(e)) => return Err(e),
            Err(failure) => Err(failure.into_error()),
        };
        match outcome {
            Ok(written) => return Ok(written),
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            Err(DownloadError::Db(error)) => return Err(DownloadError::Db(error)),
            Err(e) => {
                file.set_len(start_pos).await?;
                file.seek(std::io::SeekFrom::Start(start_pos)).await?;
                progress_state.downloaded_bytes = progress_snapshot;
                progress_state.geometry.truncate(geometry_len);

                attempts += 1;
                if attempts >= MAX_RETRIES {
                    return Err(DownloadError::Other(crate::net_failure::append_tag(
                        format!(
                            "DASH segment {} failed after {} attempts: {}",
                            seg_idx,
                            MAX_RETRIES,
                            crate::error::download_error_chain_text(&e)
                        ),
                        crate::net_failure::classify_download_error(&e),
                    )));
                }
                tracing::debug!(
                    "[dash-download] task {} segment {} attempt {}/{} failed: {}",
                    ctx.task_id,
                    seg_idx,
                    attempts,
                    MAX_RETRIES,
                    e
                );
                if let Err(journal_error) = crate::task_activity::record(
                    ctx.db,
                    ctx.sink,
                    ctx.task_id,
                    "retry",
                    format!(
                        "DASH 段 {seg_idx} 第 {attempts}/{MAX_RETRIES} 次尝试失败，即将重试：{e}"
                    ),
                    None,
                )
                .await
                {
                    crate::log_error!("[task-activity] failed to persist retry: {}", journal_error);
                }
                let delay = RETRY_BASE_DELAY * 2u32.saturating_pow(attempts - 1);
                tokio::select! {
                    _ = ctx.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}

/// 发出分片请求并取得成功响应（身份脱困由共享发送路径处理）。
async fn open_segment(
    ctx: &SegmentDownloadContext<'_>,
    url: &str,
    range: Option<&str>,
) -> Result<reqwest::Response, SendFailure> {
    // 等待响应头设上限:挂起的连接按 stalled 报错,复用段重试与 auto-retry。
    let sent = match ctx.send(DashRequest::Segment, url, range).await {
        Ok(resp) => resp.error_for_status(),
        Err(SendFailure::Refused(error)) => Err(error),
        Err(failure) => return Err(failure),
    };
    sent.map_err(|error| {
        let expired = ctx.offline_pair
            && matches!(
                error.status().map(|status| status.as_u16()),
                Some(401 | 403 | 404 | 410)
            );
        if expired {
            SendFailure::Abort(error.into())
        } else {
            SendFailure::Transient(error.into())
        }
    })
}

/// Stream a single segment's response directly to file with speed limiting and
/// cancellation support on each chunk.  Returns bytes written.
async fn stream_segment(
    ctx: &SegmentDownloadContext<'_>,
    resp: reqwest::Response,
    range: Option<&str>,
    file: &mut File,
    speed_limiter: &crate::speed_limiter::SpeedLimiter,
    progress_state: &mut ProgressState,
) -> Result<i64, DownloadError> {
    // Range 请求必须返回 206 Partial Content。若服务器/中间代理忽略 Range 返回
    // 200 全量响应，本函数会把整份资源写入文件——而这些 range 段会被拼接到同一
    // 文件，导致重复/超长内容，文件损坏且不可播放。这里显式拒绝非 206 响应，让
    // download_segment_with_retry 重试或最终失败（与 segment_coordinator.rs 的
    // 既有防护对齐）。SegmentTemplate 路径 range 恒为 None，不受影响（F029/F032）。
    if range.is_some() && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(DownloadError::Other(format!(
            "DASH range segment expected 206 Partial Content, got {}",
            resp.status()
        )));
    }

    // Transparently decompress if the server returned compressed content.
    let encoding = crate::http_resume::detect_content_encoding(resp.headers());
    if encoding.is_some() {
        log_info!(
            "[dash] segment decompressing Content-Encoding: {:?}",
            encoding
        );
    }

    // 提前 EOF 截断防护（F032）：无 Content-Encoding（写入字节数即原始字节数）时记录期望
    // 字节数，EOF 后断言 written == expected。压缩段解压后 written 必然 != 压缩后的长度，
    // 故必须跳过，否则会误伤合法压缩分段。Range 段先核对返回的区间就是请求的区间。
    let mut html_head = crate::downloader::declares_html(resp.headers()).then(Vec::new);
    let expected_len = match range.and_then(parse_byte_range) {
        Some(requested) => {
            let length = crate::downloader::checked_range_len(
                resp.headers(),
                requested.offset,
                requested.length,
            )?;
            encoding.is_none().then_some(length)
        }
        None if encoding.is_none() && range.is_none() => resp.content_length(),
        None => None,
    };

    let geometry_index = progress_state.geometry.len() as i32;
    let geometry_pos = progress_state.downloaded_bytes;
    if let Some(length) = resp
        .content_length()
        .filter(|_| encoding.is_none())
        .and_then(|n| i64::try_from(n).ok())
        && length > 0
    {
        progress_state
            .geometry
            .push(crate::job::SegmentProgressInfo {
                index: geometry_index,
                start_byte: geometry_pos,
                end_byte: geometry_pos.saturating_add(length).saturating_sub(1),
                downloaded_bytes: 0,
                active: Some(true),
            });
    }
    let raw_stream = resp.bytes_stream();
    let mut stream = crate::downloader::maybe_decompress_stream(raw_stream, encoding);
    let mut written: i64 = 0;

    loop {
        let chunk = {
            let _transfer = progress_state.tracker.start(geometry_index);
            tokio::select! {
                _ = ctx.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                c = tokio::time::timeout(SEGMENT_IDLE_TIMEOUT, stream.next()) => match c {
                    Ok(c) => c,
                    Err(_) => {
                        return Err(DownloadError::Other(format!(
                            "DASH segment stalled: no data for {:?}",
                            SEGMENT_IDLE_TIMEOUT
                        )));
                    }
                },
            }
        };
        let Some(chunk_result) = chunk else {
            break;
        };
        let chunk_data = chunk_result.map_err(DownloadError::Io)?;
        if chunk_data.is_empty() {
            continue;
        }

        // 签名过期的 CDN 会用 200 返回网页，不能写进成品；已写部分由重试回退。
        if let Some(head) = &mut html_head {
            let room = crate::downloader::SNIFF_HEAD_BYTES as usize - head.len();
            head.extend_from_slice(&chunk_data[..chunk_data.len().min(room)]);
            if crate::downloader::has_html_signature(head) {
                return Err(DownloadError::Other(
                    "DASH segment: server returned an HTML page instead of media data".to_string(),
                ));
            }
        }

        let mut offset = 0usize;
        let chunk_len = chunk_data.len();
        while offset < chunk_len {
            let remaining = (chunk_len - offset) as u64;
            let allowed = tokio::select! {
                _ = ctx.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                a = speed_limiter.consume(remaining) => a.min(remaining),
            };
            if allowed == 0 {
                tokio::task::yield_now().await;
                continue;
            }
            let end = offset + allowed as usize;
            file.write_all(&chunk_data[offset..end]).await?;
            offset = end;
        }
        written += chunk_len as i64;
        progress_state.downloaded_bytes += chunk_len as i64;
        if let Some(segment) = progress_state.geometry.last_mut()
            && segment.index == geometry_index
        {
            segment.downloaded_bytes = written;
        }

        // 块级进度上报（200ms 节流）：track-pair 模式整轨即单 segment，若只在
        // segment 完成后上报，UI 将全程无进度（BUG：YouTube 240MB 轨 0% 挂满全场）。
        if progress_state.last_report.elapsed().as_millis() >= 200 {
            if ctx
                .progress_tx
                .send(ProgressUpdate {
                    task_id: ctx.task_id.to_string(),
                    downloaded_bytes: progress_state.downloaded_bytes,
                    total_bytes: progress_state.total_bytes,
                    status: 1,
                    error_message: String::new(),
                    file_name: String::new(),
                    segment_details: if progress_state.geometry.is_empty() {
                        None
                    } else {
                        Some(progress_state.geometry.clone())
                    },
                    runtime: Some(dash_runtime(ctx.task_id, progress_state)),
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("download progress receiver closed");
                return Err(DownloadError::Cancelled);
            }
            progress_state.last_report = std::time::Instant::now();
        }
        // 块级 DB 持久化（5s 节流，单调写入防进度回退）。
        if progress_state.last_db_save.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS {
            ctx.db
                .update_task_progress_monotonic(ctx.task_id, progress_state.downloaded_bytes)
                .await?;
            progress_state.last_db_save = std::time::Instant::now();
        }
    }

    // 提前 EOF 截断检测（F032）：流正常结束（stream.next() 返回 None）可能源自
    // 服务器在分段中途关闭连接（TCP RST / chunked 提前 EOF，而非 reqwest error），
    // 此时分段只写入了部分字节却被当作成功。若服务器声明了精确 Content-Length 且
    // 无压缩（或 Range 段核对出了区间长度），写入字节数应与之相等；不等说明被截断，返回 Err 触发重试（重试前由
    // download_segment_with_retry 的 set_len(start_pos) 回退本段已写字节）。
    if let Some(segment) = progress_state.geometry.last_mut()
        && segment.index == geometry_index
    {
        segment.active = Some(false);
    }
    if let Some(expected) = expected_len
        && written as u64 != expected
    {
        return Err(DownloadError::Other(format!(
            "DASH segment truncated: wrote {written} bytes, expected {expected}"
        )));
    }

    Ok(written)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use crate::intercept_port::InterceptStage;
    mod durability;

    use super::{build_from_template, resolve_url_template};
    use crate::url_kind::is_dash_url;

    #[cfg(unix)]
    pub(super) mod live;

    /// 构造一个仅含 SegmentTimeline 的最小 SegmentTemplate，用于驱动
    /// build_from_template 的 r=-1 末段计数测试。
    fn template_with_timeline(
        timeline: dash_mpd::SegmentTimeline,
        timescale: Option<u64>,
        pto: Option<u64>,
    ) -> dash_mpd::SegmentTemplate {
        dash_mpd::SegmentTemplate {
            media: Some("seg-$Time$.m4s".to_string()),
            timescale,
            startNumber: Some(1),
            SegmentTimeline: Some(timeline),
            presentationTimeOffset: pto,
            ..Default::default()
        }
    }

    fn s_elem(t: Option<u64>, d: u64, r: Option<i64>) -> dash_mpd::S {
        dash_mpd::S {
            t,
            d,
            r,
            ..Default::default()
        }
    }

    /// F027: r=-1 末段计数应使用 ceil，否则丢失最后一个不足整段的分段。
    /// period_end_time=25, d=10 → floor 给 2 段（错误），ceil 给 3 段（正确）。
    #[test]
    fn test_timeline_r_minus_one_uses_ceil_for_last_segment() {
        let timeline = dash_mpd::SegmentTimeline {
            segments: vec![s_elem(Some(0), 10, Some(-1))],
        };
        let template = template_with_timeline(timeline, Some(1), None);
        let period = dash_mpd::Period::default();
        let repr = dash_mpd::Representation::default();
        let (_init, segs) = build_from_template(
            "https://cdn.example.com/base/",
            &period,
            &repr,
            &template,
            Some(25.0),
        )
        .expect("build_from_template should succeed");
        assert_eq!(segs.len(), 3, "ceil(25/10) = 3 segments expected");
    }

    /// F030: r=-1 且区间长度为 0（period_end_time == t）时不应生成任何伪分段。
    #[test]
    fn test_timeline_r_minus_one_zero_interval_produces_no_segments() {
        let timeline = dash_mpd::SegmentTimeline {
            segments: vec![s_elem(Some(25), 10, Some(-1))],
        };
        let template = template_with_timeline(timeline, Some(1), None);
        let period = dash_mpd::Period::default();
        let repr = dash_mpd::Representation::default();
        let (_init, segs) = build_from_template(
            "https://cdn.example.com/base/",
            &period,
            &repr,
            &template,
            Some(25.0),
        )
        .expect("build_from_template should succeed");
        assert!(
            segs.is_empty(),
            "zero-length interval must not produce a pseudo-segment"
        );
    }

    /// F028: 时间轴 @t 以 presentationTimeOffset 为基线时，末段结束时间须加回
    /// PTO 才能正确计数；否则 saturating_sub 下溢为 0，只生成 1（或 0）段。
    /// pto=1000, t=1000, period_end_time(相对)=30, d=10 → 对齐后 total=30,
    /// ceil(30/10)=3 段。
    #[test]
    fn test_timeline_r_minus_one_honours_presentation_time_offset() {
        let timeline = dash_mpd::SegmentTimeline {
            segments: vec![s_elem(Some(1000), 10, Some(-1))],
        };
        let template = template_with_timeline(timeline, Some(1), Some(1000));
        let period = dash_mpd::Period::default();
        let repr = dash_mpd::Representation::default();
        let (_init, segs) = build_from_template(
            "https://cdn.example.com/base/",
            &period,
            &repr,
            &template,
            Some(30.0),
        )
        .expect("build_from_template should succeed");
        assert_eq!(
            segs.len(),
            3,
            "PTO-aligned end_time should yield ceil(30/10) = 3 segments"
        );
    }

    /// 回归保护：带显式 next_t 的 r=-1 分段须用 floor（精确填满区间），避免
    /// 生成越过下一段起点的重叠/越界分段。t0=0,d=10,next_t=30 → 3 段（第一个 S），
    /// next S 自身再生成 1 段，共 4 段。
    #[test]
    fn test_timeline_r_minus_one_with_next_t_uses_floor() {
        let timeline = dash_mpd::SegmentTimeline {
            segments: vec![s_elem(Some(0), 10, Some(-1)), s_elem(Some(30), 10, None)],
        };
        let template = template_with_timeline(timeline, Some(1), None);
        let period = dash_mpd::Period::default();
        let repr = dash_mpd::Representation::default();
        let (_init, segs) = build_from_template(
            "https://cdn.example.com/base/",
            &period,
            &repr,
            &template,
            Some(100.0),
        )
        .expect("build_from_template should succeed");
        // 第一个 S: floor((30-0)/10) = 3 段; 第二个 S: 1 段 → 共 4 段。
        assert_eq!(segs.len(), 4, "floor count for explicit next_t boundary");
    }

    #[test]
    fn template_segments_carry_number_and_time() {
        let timeline = dash_mpd::SegmentTimeline {
            segments: vec![s_elem(Some(100), 10, Some(1)), s_elem(None, 5, None)],
        };
        let mut template = template_with_timeline(timeline, Some(1), None);
        template.startNumber = Some(7);
        let period = dash_mpd::Period::default();
        let repr = dash_mpd::Representation::default();
        let (init, segs) = build_from_template(
            "https://cdn.example.com/base/",
            &period,
            &repr,
            &template,
            None,
        )
        .expect("build_from_template should succeed");
        assert!(init.is_none());
        let got: Vec<(Option<u64>, Option<u64>)> =
            segs.iter().map(|s| (s.number, s.time)).collect();
        assert_eq!(
            got,
            vec![
                (Some(7), Some(100)),
                (Some(8), Some(110)),
                (Some(9), Some(120)),
            ]
        );
    }

    struct NullSink;
    impl crate::events::EventSink for NullSink {
        fn emit(&self, _event: crate::events::EngineEvent) {}
    }

    async fn test_notes() -> crate::intercept::ActivityNotes {
        let db = crate::db::Db::connect("sqlite::memory:").await.expect("db");
        db.insert_task(
            "t1",
            "https://example.com/a.mpd",
            "a.mp4",
            "/tmp",
            1,
            0,
            "",
            "",
            "",
            0,
        )
        .await
        .expect("insert task");
        crate::intercept::ActivityNotes::new(db, std::sync::Arc::new(NullSink), "t1".to_string())
    }

    fn test_task_ctx() -> crate::intercept::ctx::TaskCtx {
        crate::intercept::ctx::TaskCtx {
            id: "t1".to_string(),
            url: "https://example.com/a.mpd".to_string(),
            source_url: "https://example.com/a.mpd".to_string(),
            file_name: "a.mp4".to_string(),
            save_dir: "/tmp".to_string(),
            protocol: crate::url_kind::ProtocolKind::Dash.as_str(),
            track_pair: false,
            is_resume: false,
        }
    }

    #[tokio::test]
    async fn dash_drop_keeps_init_and_order() {
        use crate::intercept::drive::tests::{ScriptedInterceptor, entry};

        let ic = ScriptedInterceptor::new(vec![entry("a@b", &[InterceptStage::Segments], false)])
            .reply("a@b", InterceptStage::Segments, Ok(Some(r#"{"drop":[1]}"#)));
        let notes = test_notes().await;
        let init = seg("https://cdn.example.com/init.mp4", None);
        let media = vec![
            seg("https://cdn.example.com/s0.m4s", Some("0-99")),
            seg("https://cdn.example.com/s1.m4s", None),
            seg("https://cdn.example.com/s2.m4s", None),
        ];
        let kept = super::filter_segments(
            &ic,
            &tokio_util::sync::CancellationToken::new(),
            &test_task_ctx(),
            &notes,
            InterceptStage::Segments,
            crate::intercept::ctx::SegmentTrack::Video,
            "https://example.com/a.mpd",
            0,
            Some("v1".to_string()),
            b"<MPD/>",
            media,
        )
        .await
        .expect("filter");
        let urls: Vec<&str> = kept.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://cdn.example.com/s0.m4s",
                "https://cdn.example.com/s2.m4s"
            ]
        );
        // init 分片独立于媒体列表，不参与过滤。
        assert_eq!(init.url, "https://cdn.example.com/init.mp4");

        let seen = ic.seen.lock().expect("seen lock");
        let (_, _, ctx) = &seen[0];
        assert_eq!(ctx["format"], "dash");
        assert_eq!(ctx["track"], "video");
        assert_eq!(ctx["representationId"], "v1");
        assert_eq!(ctx["periodIndex"], 0);
        assert_eq!(ctx["segments"][0]["id"], 0);
        assert_eq!(ctx["segments"][0]["byteRange"]["offset"], 0);
        assert_eq!(ctx["segments"][0]["byteRange"]["length"], 100);
        assert!(ctx["segments"][1]["byteRange"].is_null());
    }

    #[tokio::test]
    async fn period_selection_defaults_to_first() {
        use crate::intercept::drive::tests::{ScriptedInterceptor, entry};

        let mpd = dash_mpd::MPD {
            periods: vec![dash_mpd::Period::default(), dash_mpd::Period::default()],
            ..Default::default()
        };
        let notes = test_notes().await;
        let cancel = tokio_util::sync::CancellationToken::new();
        let task = test_task_ctx();

        // 无插件：默认首个。
        let none = crate::intercept::noop();
        let idx = super::pick_period(none.as_ref(), &cancel, &task, &notes, &mpd, b"")
            .await
            .expect("pick");
        assert_eq!(idx, 0);

        // 插件未返回 select：仍为首个。
        let silent =
            ScriptedInterceptor::new(vec![entry("a@b", &[InterceptStage::SelectPeriod], false)]);
        let idx = super::pick_period(&silent, &cancel, &task, &notes, &mpd, b"")
            .await
            .expect("pick");
        assert_eq!(idx, 0);

        // 插件选择第二个。
        let chooser =
            ScriptedInterceptor::new(vec![entry("a@b", &[InterceptStage::SelectPeriod], false)])
                .reply(
                    "a@b",
                    InterceptStage::SelectPeriod,
                    Ok(Some(r#"{"select":1}"#)),
                );
        let idx = super::pick_period(&chooser, &cancel, &task, &notes, &mpd, b"<MPD/>")
            .await
            .expect("pick");
        assert_eq!(idx, 1);
    }

    type Handler = std::sync::Arc<dyn Fn(&str) -> (u16, Vec<u8>) + Send + Sync>;
    type Hits = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// 请求行里的目标（路径 + 查询）。
    fn request_target(request: &str) -> &str {
        request.split_whitespace().nth(1).unwrap_or_default()
    }

    /// 按 `handler(原始请求)` 返回 `(状态码, body)` 的本地服务器，记录收到的原始请求。
    async fn serve(handler: Handler) -> (std::net::SocketAddr, Hits) {
        serve_with_headers(move |request| {
            let (status, body) = handler(request);
            (status, String::new(), body)
        })
        .await
    }

    async fn serve_with_headers(
        handler: impl Fn(&str) -> (u16, String, Vec<u8>) + Send + Sync + 'static,
    ) -> (std::net::SocketAddr, Hits) {
        serve_response(move |request| {
            let (status, headers, body) = handler(request);
            let reason = match status {
                200 => "OK",
                206 => "Partial Content",
                403 => "Forbidden",
                _ => "Not Found",
            };
            let mut response = format!(
                "HTTP/1.1 {status} {reason}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            response.extend(body);
            response
        })
        .await
    }

    async fn serve_response(
        handler: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static,
    ) -> (std::net::SocketAddr, Hits) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind");
        let address = listener.local_addr().expect("local addr");
        let hits: Hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let handler = std::sync::Arc::new(handler);
        let log = std::sync::Arc::clone(&hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let handler = std::sync::Arc::clone(&handler);
                let log = std::sync::Arc::clone(&log);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let response = handler(&request);
                    log.lock().expect("hits lock").push(request);
                    if let Err(error) = socket.write_all(&response).await {
                        tracing::debug!(%error, "DASH fixture client disconnected");
                    }
                });
            }
        });
        (address, hits)
    }

    fn hit_targets(hits: &Hits) -> Vec<String> {
        hits.lock()
            .expect("hits lock")
            .iter()
            .map(|r| request_target(r).to_string())
            .collect()
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let id = uuid::Uuid::new_v4();
        let dir = std::env::temp_dir().join(format!("fluxdown_dash_{tag}_{id}"));
        std::fs::create_dir(&dir).expect("create DASH fixture directory");
        dir
    }

    /// 把进度通道排空，避免下载器的进度上报在有界通道上阻塞。
    fn drained_progress() -> tokio::sync::mpsc::Sender<crate::job::ProgressUpdate> {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        tx
    }

    fn dash_params(
        url: &str,
        dir: &std::path::Path,
        db: &crate::db::Db,
        interceptor: std::sync::Arc<dyn crate::intercept_port::TaskInterceptor>,
        is_resume: bool,
    ) -> crate::job::DownloadParams {
        crate::job::DownloadParams {
            spawn_gen: 1,
            unattended: true,
            preprobed: None,
            interceptor,
            connection_cap: 0,
            run_meta: crate::intercept_port::RunMeta::default(),
            auto_proxy: None,
            multi_nic: None,
            peer_source: None,
            task_id: "t-dash".to_string(),
            url: url.to_string(),
            save_dir: dir.to_string_lossy().to_string(),
            file_name: "out.mp4".to_string(),
            segment_count: 0,
            is_resume,
            range_verified: true,
            db: db.clone(),
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("client"),
            progress_tx: drained_progress().into(),
            cancel_token: tokio_util::sync::CancellationToken::new(),
            sink: std::sync::Arc::new(NullSink),
            cookies: String::new(),
            referrer: String::new(),
            speed_limiter: crate::speed_limiter::SpeedLimiter::new(0),
            hint_file_size: 0,
            proxy_config: crate::proxy_config::ProxyConfig::default(),
            selector: std::sync::Arc::new(crate::NoopSelection),
            checksum: String::new(),
            extra_headers: std::collections::HashMap::new(),
            spec: crate::request_spec::RequestSpec::empty_get(),
            audio_url: None,
            auto_max_connections: 0,
            use_server_time: false,
            overwrite: crate::file_exists::OverwritePolicy::Never,
            ffmpeg_path: None,
            cdn: crate::cdn::CdnTaskInput::default(),
        }
    }

    async fn dash_db(dir: &std::path::Path) -> crate::db::Db {
        let db = crate::db::Db::connect("sqlite::memory:").await.expect("db");
        db.insert_task(
            "t-dash",
            "http://127.0.0.1/m.mpd",
            "out.mp4",
            &dir.to_string_lossy(),
            0,
            0,
            "",
            "",
            "",
            0,
        )
        .await
        .expect("insert task");
        db
    }

    #[tokio::test]
    async fn dash_remux_preserves_product_referenced_by_completed_reuse() {
        use crate::intercept::drive::tests::{ScriptedInterceptor, entry};
        use crate::intercept_port::InterceptStage::Remux;
        use std::sync::Arc;

        let dir = scratch_dir("referenced_product");
        let db = dash_db(&dir).await;
        let referenced = dir.join("existing.mp4");
        std::fs::write(&referenced, b"reused file").unwrap();
        db.insert_task(
            "adopter",
            "http://127.0.0.1/file",
            "existing.mp4",
            &dir.to_string_lossy(),
            11,
            11,
            "",
            "",
            "",
            0,
        )
        .await
        .unwrap();
        db.set_exists_decision("adopter", crate::file_exists::ExistsDecision::Reuse.as_db())
            .await
            .unwrap();
        db.update_task_status("adopter", 3, "").await.unwrap();

        let url = "http://127.0.0.1/m.mpd";
        let original = dir.join("out.mp4");
        std::fs::write(&original, b"raw video").unwrap();
        let hook = ScriptedInterceptor::new(vec![entry("a@b", &[Remux], true)]).reply(
            "a@b",
            Remux,
            Ok(Some(r#"{"output":"existing.mp4"}"#)),
        );
        let params = dash_params(url, &dir, &db, Arc::new(hook), false);
        let video = super::ReusePublication::lock(&db)
            .await
            .protect_intermediate(original.clone());
        let result = super::finish_output(&params, video, None, 9).await;
        assert!(matches!(
            result,
            Err(super::DownloadError::PluginAbort(message)) if message.contains("不存在")
        ));
        assert_eq!(std::fs::read(referenced).unwrap(), b"reused file");
        assert_eq!(std::fs::read(original).unwrap(), b"raw video");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn fresh_progress() -> super::ProgressState {
        super::ProgressState {
            downloaded_bytes: 0,
            total_bytes: 0,
            last_report: std::time::Instant::now(),
            last_db_save: std::time::Instant::now(),
            tracker: super::TransferTracker::new(),
            geometry: Vec::new(),
        }
    }

    /// 与 `run_dash_download_inner` 相同的运行级请求身份。
    fn run_spec(p: &crate::job::DownloadParams) -> std::sync::Arc<super::DownloadSpec> {
        std::sync::Arc::new(super::DownloadSpec::new(p.spec.clone()).with_refresher(
            crate::intercept::Refresher::for_params(p, crate::url_kind::ProtocolKind::Dash),
        ))
    }

    #[tokio::test]
    async fn pr1241_legacy_dash_audio_requires_its_segment_checkpoint() {
        let dir = scratch_dir("legacy_audio");
        let db = dash_db(&dir).await;
        let url = "http://127.0.0.1:1/audio";
        let p = dash_params(
            url,
            &dir,
            &db,
            std::sync::Arc::new(crate::intercept::NoopInterceptor),
            true,
        );
        let dest = dir.join("out.audio.m4a");
        let temp = format!("{}{}", dest.display(), super::TEMP_EXT);
        std::fs::write(&temp, b"legacy audio").unwrap();
        p.cancel_token.cancel();
        let spec = run_spec(&p);
        let run = || {
            super::download_track_coordinated(
                &p,
                &spec,
                url,
                &dest,
                super::DashTrack::Audio,
                true,
                12,
                12,
                24,
                "",
            )
        };
        let without_checkpoint = run().await;
        db.insert_segments(&p.task_id, &[(0, 0, 11)]).await.unwrap();
        let with_checkpoint = run().await;
        let registered = db.audio_partial_name(&p.task_id).await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(
            matches!(without_checkpoint, Err(super::DownloadError::Io(error))
            if error.kind() == std::io::ErrorKind::AlreadyExists)
        );
        assert!(matches!(
            with_checkpoint,
            Err(super::DownloadError::Cancelled)
        ));
        assert_eq!(registered, "out.audio.m4a.fdownloading");
    }

    #[tokio::test]
    async fn direct_pair_video_revalidation_never_overwrites_a_replacement_or_unlinks_stale_audio()
    {
        let (address, _) = serve(std::sync::Arc::new(|request| {
            match request_target(request) {
                "/video" => (200, b"raw video".to_vec()),
                _ => (403, Vec::new()),
            }
        }))
        .await;
        let dir = scratch_dir("pair_replaced_video");
        let db = dash_db(&dir).await;
        let mut p = dash_params(
            &format!("http://{address}/video"),
            &dir,
            &db,
            std::sync::Arc::new(crate::intercept::NoopInterceptor),
            true,
        );
        p.spec.offline_delivery = Some(Vec::new().into());
        let audio_url = format!("http://{address}/audio");
        p.audio_url = Some(audio_url.clone());
        p.overwrite = crate::file_exists::OverwritePolicy::Any;
        let video = dir.join("out.mp4");
        std::fs::write(&video, b"raw video").unwrap();
        db.record_dash_pair_video_output(&p.task_id, &video, 9, "")
            .await
            .unwrap();
        std::fs::rename(&video, dir.join("previous.mp4")).unwrap();
        std::fs::write(&video, b"new video").unwrap();

        let stale = "old.audio.m4a.fdownloading";
        let audio = dir.join(stale);
        std::fs::write(&audio, b"another task's paused partial").unwrap();
        db.record_audio_partial(&p.task_id, stale).await.unwrap();
        db.insert_task(
            "other",
            "https://example.test/video",
            "old.mp4",
            &p.save_dir,
            0,
            0,
            "",
            "",
            "",
            0,
        )
        .await
        .unwrap();
        db.update_task_status("other", 2, "").await.unwrap();
        db.record_audio_partial("other", stale).await.unwrap();

        let spec = run_spec(&p);
        let mut failed_audio = false;
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::run_track_pair_inner(&p, &spec, &audio_url, &mut failed_audio),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().to_string().contains("403"));
        let task = db.load_task_by_id(&p.task_id).await.unwrap().unwrap();
        assert_ne!(
            task.file_name, "out.mp4",
            "video should publish under a safe name"
        );
        assert_eq!(
            std::fs::read(dir.join(task.file_name)).unwrap(),
            b"raw video"
        );
        assert_eq!(std::fs::read(&video).unwrap(), b"new video");
        assert_eq!(
            std::fs::read(audio).unwrap(),
            b"another task's paused partial"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn direct_pair_audio_on_another_site_never_receives_the_video_credentials() {
        const BODY: usize = 4 * 1024 * 1024;
        // 支持 Range：音轨走探测 + 分段的完整路径。
        let (address, hits) = serve_with_headers(|request| {
            let range = request.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                let (start, end) = name
                    .eq_ignore_ascii_case("range")
                    .then(|| value.trim().strip_prefix("bytes=")?.split_once('-'))??;
                let end = end.parse().unwrap_or(BODY - 1).min(BODY - 1);
                Some((start.parse::<usize>().ok()?, end))
            });
            let (start, end) = range.unwrap_or((0, BODY - 1));
            let headers = format!(
                "Accept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{BODY}\r\nContent-Type: audio/mp4\r\n"
            );
            (206, headers, vec![b'a'; end - start + 1])
        })
        .await;
        for (audio_host, expected) in [("localhost", false), ("127.0.0.1", true)] {
            hits.lock().unwrap().clear();
            let dir = scratch_dir("pair_credentials");
            let db = dash_db(&dir).await;
            let mut p = dash_params(
                &format!("http://127.0.0.1:{}/video", address.port()),
                &dir,
                &db,
                std::sync::Arc::new(crate::intercept::NoopInterceptor),
                false,
            );
            p.segment_count = 4;
            p.spec.cookies = "session=secret".to_owned();
            p.spec
                .extra_headers
                .insert("Authorization".to_owned(), "Basic c2VjcmV0".to_owned());
            let audio_url = format!("http://{audio_host}:{}/audio", address.port());
            p.audio_url = Some(audio_url.clone());
            let spec = run_spec(&p);
            let mut failed_audio = false;
            tokio::time::timeout(
                std::time::Duration::from_secs(20),
                super::run_track_pair_inner(&p, &spec, &audio_url, &mut failed_audio),
            )
            .await
            .unwrap()
            .unwrap();
            std::fs::remove_dir_all(dir).unwrap();

            let requests = hits.lock().unwrap().clone();
            let carries = |request: &str| {
                let request = request.to_ascii_lowercase();
                (
                    request.contains("\r\ncookie: session=secret"),
                    request.contains("\r\nauthorization: basic"),
                )
            };
            let of = |target: &str| {
                requests
                    .iter()
                    .filter(|request| request_target(request) == target)
                    .map(|request| carries(request))
                    .collect::<Vec<_>>()
            };
            let (video, audio) = (of("/video"), of("/audio"));
            assert!(video.iter().all(|sent| *sent == (true, true)), "{video:?}");
            assert!(audio.len() > 1, "probe and body: {audio:?}");
            assert!(
                audio.iter().all(|sent| *sent == (expected, expected)),
                "{audio_host}: {audio:?}"
            );
        }
    }

    #[tokio::test]
    async fn direct_pair_resume_preserves_raw_video_adopted_by_another_task() {
        let dir = scratch_dir("pair_linked_video");
        let db = dash_db(&dir).await;
        let (address, _) = serve(std::sync::Arc::new(|request| {
            if request_target(request) == "/video" {
                (200, b"new video".to_vec())
            } else {
                (403, Vec::new())
            }
        }))
        .await;
        let mut p = dash_params(
            &format!("http://{address}/video"),
            &dir,
            &db,
            std::sync::Arc::new(crate::intercept::NoopInterceptor),
            true,
        );
        p.overwrite = crate::file_exists::OverwritePolicy::Any;
        let video = dir.join("out.mp4");
        std::fs::write(&video, b"raw video").unwrap();
        db.record_dash_pair_video_output(&p.task_id, &video, 9, "")
            .await
            .unwrap();
        db.insert_task(
            "adopter",
            "https://example.test/video",
            "out.mp4",
            &p.save_dir,
            9,
            9,
            "",
            "",
            "",
            0,
        )
        .await
        .unwrap();
        db.set_exists_decision("adopter", crate::file_exists::ExistsDecision::Reuse.as_db())
            .await
            .unwrap();
        db.update_task_status("adopter", 3, "").await.unwrap();

        let audio_url = format!("http://{address}/audio");
        let spec = run_spec(&p);
        let mut failed_audio = false;
        let error = super::run_track_pair_inner(&p, &spec, &audio_url, &mut failed_audio)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("403"));
        assert!(failed_audio);
        let task = db.load_task_by_id(&p.task_id).await.unwrap().unwrap();
        assert_ne!(task.file_name, "out.mp4");
        assert_eq!(
            std::fs::read(dir.join(task.file_name)).unwrap(),
            b"new video"
        );
        assert_eq!(std::fs::read(video).unwrap(), b"raw video");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn direct_pair_resume_adopts_legacy_audio_segment_rows_after_a_finished_video() {
        let audio_len = super::MULTI_SEGMENT_TRACK_THRESHOLD + 1;
        let (address, hits) = serve_with_headers(move |request| {
            let path = request_target(request);
            if request
                .lines()
                .any(|line| line.eq_ignore_ascii_case("range: bytes=0-0"))
            {
                let total = if path == "/video" { 9 } else { audio_len };
                return (
                    206,
                    format!("Content-Range: bytes 0-0/{total}\r\n"),
                    vec![0],
                );
            }
            if path == "/video" {
                (200, String::new(), b"raw video".to_vec())
            } else {
                (403, String::new(), Vec::new())
            }
        })
        .await;
        let dir = scratch_dir("legacy_pair_resume");
        let db = dash_db(&dir).await;
        let p = dash_params(
            &format!("http://{address}/video"),
            &dir,
            &db,
            std::sync::Arc::new(crate::intercept::NoopInterceptor),
            true,
        );
        let video = dir.join("out.mp4");
        let audio_name = "out.audio.m4a.fdownloading";
        std::fs::write(&video, b"raw video").unwrap();
        let audio_file = std::fs::File::create(dir.join(audio_name)).unwrap();
        audio_file.set_len(audio_len as u64).unwrap();
        drop(audio_file);
        db.insert_segments(&p.task_id, &[(0, 0, audio_len - 1)])
            .await
            .unwrap();
        db.update_segment_progress(&p.task_id, 0, 16).await.unwrap();

        let spec = run_spec(&p);
        let audio_url = format!("http://{address}/audio");
        let resumed_audio = || {
            hits.lock().unwrap().iter().any(|request| {
                request_target(request) == "/audio"
                    && request.to_ascii_lowercase().contains("range: bytes=16-")
            })
        };
        let mut failed_audio = false;
        let resume = super::run_track_pair_inner(&p, &spec, &audio_url, &mut failed_audio);
        tokio::pin!(resume);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                result = &mut resume => result,
                () = async {
                    while !resumed_audio() {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                } => {
                    p.cancel_token.cancel();
                    resume.await
                }
            }
        })
        .await
        .unwrap();
        assert!(result.is_err());
        assert_eq!(db.audio_partial_name(&p.task_id).await.unwrap(), audio_name);
        assert_eq!(
            db.load_segments(&p.task_id).await.unwrap()[0].downloaded_bytes,
            16
        );
        assert_eq!(
            db.validated_pair_video_bytes(&p.task_id, &video)
                .await
                .unwrap(),
            Some(9)
        );
        assert!(resumed_audio());
        assert_eq!(
            hits.lock()
                .unwrap()
                .iter()
                .filter(|request| request_target(request) == "/video")
                .count(),
            1,
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 按 `id` 顺序给每个分片返回改写地址的 `segments` 阶段，对清单分片做过滤。
    async fn rewritten_run(
        address: std::net::SocketAddr,
        prefix: &str,
        sig: &str,
    ) -> Vec<DashSegment> {
        use crate::intercept::drive::tests::{ScriptedInterceptor, entry};

        let reply = format!(
            r#"{{"rewrite":[{{"id":0,"uri":"http://{address}/{prefix}/s0.m4s?sig={sig}"}},{{"id":1,"uri":"http://{address}/{prefix}/s1.m4s?sig={sig}"}}]}}"#
        );
        let ic = ScriptedInterceptor::new(vec![entry("a@b", &[InterceptStage::Segments], false)])
            .reply("a@b", InterceptStage::Segments, Ok(Some(&reply)));
        let notes = test_notes().await;
        super::filter_segments(
            &ic,
            &tokio_util::sync::CancellationToken::new(),
            &test_task_ctx(),
            &notes,
            InterceptStage::Segments,
            crate::intercept::ctx::SegmentTrack::Video,
            &format!("http://{address}/m.mpd"),
            0,
            Some("v1".to_string()),
            b"<MPD/>",
            manifest_segments(address),
        )
        .await
        .expect("filter")
    }

    fn manifest_segments(address: std::net::SocketAddr) -> Vec<DashSegment> {
        vec![
            seg(&format!("http://{address}/s0.m4s"), None),
            seg(&format!("http://{address}/s1.m4s"), None),
        ]
    }

    #[tokio::test]
    async fn dash_rewrite_keeps_resume_fingerprint() {
        let handler: Handler = std::sync::Arc::new(|request| match request_target(request) {
            "/a/s0.m4s?sig=1" => (200, b"AAAA".to_vec()),
            "/a/s1.m4s?sig=1" => (200, b"BBBB".to_vec()),
            _ => (404, Vec::new()),
        });
        let (address, hits) = serve(handler).await;

        // 同一清单两次运行：改写出不同签名、甚至不同路径的地址。
        let run_a = rewritten_run(address, "a", "1").await;
        let run_b = rewritten_run(address, "b", "2").await;
        let plain = manifest_segments(address);
        assert_ne!(run_a[0].fetch_url(), run_b[0].fetch_url());
        assert_eq!(
            run_a[0].fetch_url(),
            format!("http://{address}/a/s0.m4s?sig=1")
        );
        assert_eq!(run_a[0].url, plain[0].url, "清单原始地址保持不变");
        let fingerprint = |segs: &[DashSegment]| segments_fingerprint(&None, segs);
        assert_eq!(fingerprint(&run_a), fingerprint(&plain));
        assert_eq!(fingerprint(&run_a), fingerprint(&run_b));

        let dir = scratch_dir("rewrite_resume");
        let db = dash_db(&dir).await;
        let manifest_url = format!("http://{address}/m.mpd");
        let dest = dir.join("out.mp4");

        // 第一次运行：请求的是改写后的地址。
        let first = dash_params(&manifest_url, &dir, &db, crate::intercept::noop(), false);
        let (bytes, _) = super::download_track(
            &first,
            &run_spec(&first),
            &manifest_url,
            &None,
            &run_a,
            &dest,
            &mut fresh_progress(),
            Some(DashTrack::Video),
            DashTrack::Video,
            "",
        )
        .await
        .expect("first run");
        assert_eq!(bytes, 8);
        assert_eq!(
            hit_targets(&hits),
            vec!["/a/s0.m4s?sig=1".to_string(), "/a/s1.m4s?sig=1".to_string()]
        );
        assert_eq!(std::fs::read(&dest).expect("read output"), b"AAAABBBB");

        // 第二次运行（续传）：改写地址全变，检查点仍判定整轨已完成，不再发任何请求。
        let second = dash_params(&manifest_url, &dir, &db, crate::intercept::noop(), true);
        let (bytes, _) = super::download_track(
            &second,
            &run_spec(&second),
            &manifest_url,
            &None,
            &run_b,
            &dest,
            &mut fresh_progress(),
            Some(DashTrack::Video),
            DashTrack::Video,
            "",
        )
        .await
        .expect("second run");
        assert_eq!(bytes, 8);
        assert_eq!(hit_targets(&hits).len(), 2, "续传不应重新请求任何分片");
        assert_eq!(std::fs::read(&dest).expect("read output"), b"AAAABBBB");
    }

    /// 刷新阶段换发 `X-Token`；带令牌的请求才放行。
    fn token_gate(body: &'static [u8]) -> Handler {
        std::sync::Arc::new(move |request| {
            if request.to_ascii_lowercase().contains("x-token: tok-new") {
                (200, body.to_vec())
            } else {
                (403, Vec::new())
            }
        })
    }

    fn refresh_interceptor(
        fail_task: bool,
        reply: Result<Option<&str>, &str>,
    ) -> std::sync::Arc<crate::intercept::drive::tests::ScriptedInterceptor> {
        use crate::intercept::drive::tests::{ScriptedInterceptor, entry};
        std::sync::Arc::new(
            ScriptedInterceptor::new(vec![entry("a@b", &[InterceptStage::Refresh], fail_task)])
                .reply("a@b", InterceptStage::Refresh, reply),
        )
    }

    #[tokio::test]
    async fn dash_site_ua_can_fall_back_on_metadata_or_first_segment() {
        let uses_site_ua = |request: &str| {
            request
                .lines()
                .any(|line| line.eq_ignore_ascii_case("user-agent: Site-UA"))
        };
        for rejected_path in ["/m.mpd", "/track", "/s0.m4s"] {
            let (address, hits) = serve(std::sync::Arc::new(move |request| {
                let path = request_target(request);
                if path == rejected_path && uses_site_ua(request) {
                    (403, Vec::new())
                } else if path == "/m.mpd" {
                    (200, b"<MPD><Period/></MPD>".to_vec())
                } else {
                    (200, b"data".to_vec())
                }
            }))
            .await;
            let dir = scratch_dir("site_ua_fallback");
            let db = dash_db(&dir).await;
            let origin = format!("http://dash-ua.test:{}", address.port());
            let mut p = dash_params(
                &format!("{origin}/m.mpd"),
                &dir,
                &db,
                crate::intercept::noop(),
                false,
            );
            p.client = reqwest::Client::builder()
                .no_proxy()
                .resolve("dash-ua.test", address)
                .build()
                .expect("client");
            p.spec.site_user_agent_rules = crate::site_user_agent::Rules::parse(
                r#"[{"domain":"dash-ua.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
            )
            .expect("site UA rules");
            let original = db
                .load_task_request_context(&p.task_id)
                .await
                .expect("context");
            let spec = run_spec(&p);

            super::fetch_and_parse_mpd(&p, &spec)
                .await
                .expect("manifest");
            super::probe_track(&p, &spec, &format!("{origin}/track"), None)
                .await
                .expect("track probe");
            let ctx = super::request_ctx(&p, &spec, &p.url);
            for path in ["/s0.m4s", "/s1.m4s"] {
                super::open_segment(&ctx, &format!("{origin}{path}"), None)
                    .await
                    .map_err(super::SendFailure::into_error)
                    .expect("segment");
            }

            let mut expected = vec!["/m.mpd", "/track", "/s0.m4s", "/s1.m4s"];
            let retry_at = expected
                .iter()
                .position(|&path| path == rejected_path)
                .unwrap();
            expected.insert(retry_at, rejected_path);
            assert_eq!(hit_targets(&hits), expected);
            assert_eq!(
                db.load_task_request_context(&p.task_id)
                    .await
                    .expect("context"),
                original,
            );
            {
                let raw = hits.lock().expect("hits lock");
                assert!(raw[..=retry_at].iter().all(|request| uses_site_ua(request)));
                assert!(
                    raw[retry_at + 1..]
                        .iter()
                        .all(|request| request.lines().any(|line| line
                            .to_ascii_lowercase()
                            .starts_with("user-agent: fluxdown/")))
                );
            }
            db.close().await;
            std::fs::remove_dir_all(&dir).expect("remove DASH fixture directory");
        }
    }

    #[tokio::test]
    async fn dash_segment_rejection_refreshes_credentials() {
        let (address, hits) = serve(token_gate(b"SEG!")).await;
        let ic = refresh_interceptor(false, Ok(Some(r#"{"setHeaders":{"X-Token":"tok-new"}}"#)));
        let dir = scratch_dir("segment_refresh");
        let db = dash_db(&dir).await;
        let manifest_url = format!("http://{address}/m.mpd");
        let p = dash_params(&manifest_url, &dir, &db, ic.clone(), false);
        let spec = run_spec(&p);
        let dest = dir.join("out.mp4");

        let (bytes, _) = super::download_track(
            &p,
            &spec,
            &manifest_url,
            &None,
            &manifest_segments(address),
            &dest,
            &mut fresh_progress(),
            Some(DashTrack::Video),
            DashTrack::Video,
            "",
        )
        .await
        .expect("download after refresh");
        assert_eq!(bytes, 8);
        assert_eq!(std::fs::read(&dest).expect("read output"), b"SEG!SEG!");

        // 首片被拒一次、刷新后重发成功；第二片直接带新身份，不再被拒。
        assert_eq!(hit_targets(&hits), vec!["/s0.m4s", "/s0.m4s", "/s1.m4s"]);
        {
            let raw = hits.lock().expect("hits lock");
            assert!(!raw[0].to_ascii_lowercase().contains("x-token"));
            assert!(raw[1].to_ascii_lowercase().contains("x-token: tok-new"));
        }
        let seen = ic.seen.lock().expect("seen lock");
        assert_eq!(seen.len(), 1, "单飞：整次运行只询问插件一次");
        assert_eq!(seen[0].2["status"], 403);
        assert_eq!(seen[0].2["stage"], "refresh");
        assert_eq!(
            seen[0].2["request"]["url"],
            format!("http://{address}/s0.m4s")
        );
    }

    #[tokio::test]
    async fn dash_manifest_rejection_refreshes_credentials() {
        let (address, hits) = serve(token_gate(
            br#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static"><Period/></MPD>"#,
        ))
        .await;
        let ic = refresh_interceptor(false, Ok(Some(r#"{"setHeaders":{"X-Token":"tok-new"}}"#)));
        let dir = scratch_dir("manifest_refresh");
        let db = dash_db(&dir).await;
        let p = dash_params(
            &format!("http://{address}/m.mpd"),
            &dir,
            &db,
            ic.clone(),
            false,
        );

        let (mpd, _, raw) = super::fetch_and_parse_mpd(&p, &run_spec(&p))
            .await
            .expect("manifest after refresh");
        assert_eq!(mpd.periods.len(), 1);
        assert!(!raw.is_empty());
        assert_eq!(hit_targets(&hits), vec!["/m.mpd", "/m.mpd"]);
        assert_eq!(ic.seen.lock().expect("seen lock").len(), 1);
    }

    #[tokio::test]
    async fn dash_refresh_abort_is_not_retried_as_transient() {
        // 插件以 onFailure=fail 中止：任务立即失败，不进入分片重试（否则会反复询问插件）。
        let (address, hits) = serve(std::sync::Arc::new(|_| (403, Vec::new()))).await;
        let ic = refresh_interceptor(true, Err("boom"));
        let dir = scratch_dir("refresh_abort");
        let db = dash_db(&dir).await;
        let manifest_url = format!("http://{address}/m.mpd");
        let p = dash_params(&manifest_url, &dir, &db, ic.clone(), false);

        let err = super::download_track(
            &p,
            &run_spec(&p),
            &manifest_url,
            &None,
            &manifest_segments(address),
            &dir.join("out.mp4"),
            &mut fresh_progress(),
            Some(DashTrack::Video),
            DashTrack::Video,
            "",
        )
        .await
        .expect_err("refresh abort fails the task");
        assert!(err.to_string().contains("boom"), "got: {err}");
        assert_eq!(hit_targets(&hits).len(), 1);
        assert_eq!(ic.seen.lock().expect("seen lock").len(), 1);
    }

    #[test]
    fn test_is_dash_url() {
        assert!(is_dash_url("https://example.com/manifest.mpd"));
        assert!(is_dash_url("https://example.com/manifest.MPD"));
        assert!(is_dash_url("https://example.com/manifest.mpd?token=abc"));
        assert!(is_dash_url("https://example.com/manifest.mpd#frag"));
        assert!(!is_dash_url("https://example.com/stream.m3u8"));
    }

    #[test]
    fn test_resolve_url_template_basic() {
        let out = resolve_url_template(
            "video/$RepresentationID$/$Number$.m4s",
            "v1",
            1000,
            Some(5),
            Some(10),
        );
        assert_eq!(out, "video/v1/5.m4s");
    }

    #[test]
    fn test_resolve_url_template_format() {
        let out = resolve_url_template(
            "seg-$Number%05d$-$Time%08d$.m4s",
            "v1",
            1000,
            Some(7),
            Some(42),
        );
        assert_eq!(out, "seg-00007-00000042.m4s");
    }

    #[test]
    fn test_resolve_url_template_escape() {
        let out = resolve_url_template("seg-$$-$Bandwidth$.m4s", "v1", 500, None, None);
        assert_eq!(out, "seg-$-500.m4s");
    }

    #[test]
    fn test_resolve_url_template_unclosed() {
        let out = resolve_url_template("seg-$Number", "v1", 0, Some(7), None);
        assert_eq!(out, "seg-$Number");
    }

    use super::{DashCheckpoint, DashSegment, DashTrack, TrackProgress, segments_fingerprint};

    fn seg(url: &str, range: Option<&str>) -> DashSegment {
        DashSegment {
            url: url.to_string(),
            range: range.map(str::to_string),
            number: None,
            time: None,
            rewritten: None,
        }
    }

    #[test]
    fn dash_checkpoint_roundtrips_both_tracks() {
        let mut cp = DashCheckpoint::default();
        cp.set(
            DashTrack::Video,
            TrackProgress::Done {
                bytes: 1234,
                fingerprint: 0xdead_beef,
            },
        );
        cp.set(
            DashTrack::Audio,
            TrackProgress::Partial {
                idx: 7,
                bytes: 99,
                fingerprint: 0x1,
            },
        );
        assert_eq!(DashCheckpoint::parse(&cp.encode()), cp);
    }

    #[test]
    fn dash_checkpoint_rejects_foreign_or_garbled_values() {
        // 旧版 HLS 检查点("idx:bytes:seq")不是 DASH 检查点,绝不能被解读为进度。
        assert_eq!(DashCheckpoint::parse("5:1024:0"), DashCheckpoint::default());
        assert_eq!(DashCheckpoint::parse(""), DashCheckpoint::default());
        let partly = DashCheckpoint::parse("dash1;v=seg:x:1:2;a=done:5:ff");
        assert_eq!(partly.video, None);
        assert_eq!(
            partly.audio,
            Some(TrackProgress::Done {
                bytes: 5,
                fingerprint: 0xff
            })
        );
    }

    #[test]
    fn segments_fingerprint_ignores_signature_but_tracks_manifest_changes() {
        let init = Some(seg("https://cdn.example/init.mp4?sig=a", None));
        let segs = vec![
            seg("https://cdn.example/s1.m4s?sig=a", None),
            seg("https://cdn.example/s2.m4s?sig=a", Some("0-99")),
        ];
        let base = segments_fingerprint(&init, &segs);

        let rotated_init = Some(seg("https://cdn.example/init.mp4?sig=b", None));
        let rotated = vec![
            seg("https://cdn.example/s1.m4s?sig=b", None),
            seg("https://cdn.example/s2.m4s?sig=b", Some("0-99")),
        ];
        assert_eq!(segments_fingerprint(&rotated_init, &rotated), base);

        let mut shorter = segs.clone();
        shorter.pop();
        assert_ne!(segments_fingerprint(&init, &shorter), base);

        let mut other_range = segs.clone();
        other_range[1].range = Some("0-199".to_string());
        assert_ne!(segments_fingerprint(&init, &other_range), base);
    }

    #[tokio::test]
    async fn test_ffmpeg_copy_to_mp4_fallback() {
        let Some(ffmpeg_bin) = std::env::var("FLUXDOWN_TEST_FFMPEG")
            .ok()
            .map(std::path::PathBuf::from)
        else {
            eprintln!("[skip] 未设置 FLUXDOWN_TEST_FFMPEG，跳过真实 ffmpeg 回退测试");
            return;
        };
        if !ffmpeg_bin.exists() {
            eprintln!("[skip] FLUXDOWN_TEST_FFMPEG 指定的二进制不存在: {ffmpeg_bin:?}");
            return;
        }

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let temp_dir_path =
            std::env::temp_dir().join(format!("fluxdown_mux_test_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&temp_dir_path).expect("create temp dir");

        struct ScopedDir(std::path::PathBuf);
        impl Drop for ScopedDir {
            fn drop(&mut self) {
                if let Err(e) = std::fs::remove_dir_all(&self.0)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("failed to clean up test dir: {e}");
                }
            }
        }
        let _guard = ScopedDir(temp_dir_path.clone());

        let v_path = temp_dir_path.join("test_v.mp4");
        let a_path = temp_dir_path.join("test_a.wav");
        let out_path = temp_dir_path.join("out.mp4");

        // 1. 生成 0.2 秒的 x264 视频
        let mut gen_v = std::process::Command::new(&ffmpeg_bin);
        gen_v
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=32x32:rate=10",
                "-t",
                "0.2",
                "-c:v",
                "libx264",
            ])
            .arg(&v_path);
        assert!(
            gen_v.status().map(|s| s.success()).unwrap_or(false),
            "生成测试视频失败"
        );

        // 2. 生成 0.2 秒的 adpcm_ms 音频（WAV 容器，纯内置原生编解码器）
        // MP4 容器 muxer 明确不支持将 adpcm_ms 裸流直接复制（-c copy）入容器，
        // 必然触发 "Could not find tag for codec adpcm_ms in stream #1, codec not currently supported in container"
        let mut gen_a = std::process::Command::new(&ffmpeg_bin);
        gen_a
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440",
                "-t",
                "0.2",
                "-c:a",
                "adpcm_ms",
            ])
            .arg(&a_path);
        assert!(
            gen_a.status().map(|s| s.success()).unwrap_or(false),
            "生成测试音频失败"
        );

        // 3. 验证初次纯 -c copy 确实会失败，以确保测试并非在空转
        let mut verify_fail = std::process::Command::new(&ffmpeg_bin);
        verify_fail
            .args(["-y", "-i"])
            .arg(&v_path)
            .arg("-i")
            .arg(&a_path)
            .args(["-c", "copy", "-f", "mp4"])
            .arg(temp_dir_path.join("direct_copy.mp4"));
        let direct_copy_status = verify_fail.status().map(|s| s.success()).unwrap_or(false);
        assert!(
            !direct_copy_status,
            "direct -c copy 必须失败才能证明回退生效"
        );

        // 4. MP4 流复制封装，断言其通过 AAC 回退路径成功输出
        let cancel = tokio_util::sync::CancellationToken::new();
        let res = crate::media_output::copy_to_mp4(
            &v_path,
            Some(&a_path),
            &out_path,
            100_000,
            &cancel,
            &ffmpeg_bin,
        )
        .await;
        assert!(res.is_ok(), "MP4 封装必须通过 AAC 回退成功: {res:?}");
        assert!(out_path.exists(), "产物 out.mp4 必须存在");

        // 5. probe 产物：验证音频轨确实被重编码为 aac
        let probe = std::process::Command::new(&ffmpeg_bin)
            .arg("-i")
            .arg(&out_path)
            .output()
            .expect("probe output");
        let probe_stderr = String::from_utf8_lossy(&probe.stderr);
        assert!(
            probe_stderr.contains("Audio: aac"),
            "回退产物必须为 aac 音频: {probe_stderr}"
        );

        // 6. 验证取消语义：当 cancel_token 取消时，应当返回 Cancelled 且清理产物
        let cancel_tok = tokio_util::sync::CancellationToken::new();
        cancel_tok.cancel();
        let out_cancelled = temp_dir_path.join("out_cancelled.mp4");
        let res_cancelled = crate::media_output::copy_to_mp4(
            &v_path,
            Some(&a_path),
            &out_cancelled,
            100_000,
            &cancel_tok,
            &ffmpeg_bin,
        )
        .await;
        assert!(
            matches!(res_cancelled, Err(super::DownloadError::Cancelled)),
            "已取消的调用必须返回 DownloadError::Cancelled: {res_cancelled:?}"
        );
        assert!(!out_cancelled.exists(), "取消调用的输出文件必须被清理");

        // 7. 测试 audio = None 时正常复制，不走回退
        let out_video_only = temp_dir_path.join("out_v_only.mp4");
        let res_v = crate::media_output::copy_to_mp4(
            &v_path,
            None,
            &out_video_only,
            100_000,
            &cancel,
            &ffmpeg_bin,
        )
        .await;
        assert!(res_v.is_ok(), "audio = None 时纯视频封装应成功");
        assert!(out_video_only.exists(), "out_video_only.mp4 产物应存在");
    }

    fn no_range_pair_response(request: &str, known_length: bool, body: &str) -> Vec<u8> {
        if matches!(request_target(request), "/video" | "/replacement") {
            let length = if known_length {
                format!("Content-Length: {}\r\n", body.len())
            } else {
                String::new()
            };
            format!("HTTP/1.1 200 OK\r\n{length}Connection: close\r\n\r\n{body}").into_bytes()
        } else {
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        }
    }

    #[tokio::test]
    async fn direct_pair_audio_retry_reuses_video_when_server_ignores_range() {
        for known_length in [true, false] {
            let (address, hits) = serve_response(move |request| {
                no_range_pair_response(request, known_length, "raw video")
            })
            .await;
            let dir = scratch_dir("reuse_pair_video");
            let db = dash_db(&dir).await;
            let mut p = dash_params(
                &format!("http://{address}/video"),
                &dir,
                &db,
                std::sync::Arc::new(crate::intercept::NoopInterceptor),
                false,
            );
            let audio_url = format!("http://{address}/audio");
            let (progress_tx, mut progress) = tokio::sync::mpsc::channel(32);
            p.progress_tx = progress_tx.into();
            for resume in [false, true] {
                p.is_resume = resume;
                let spec = run_spec(&p);
                let error = super::run_track_pair_inner(&p, &spec, &audio_url, &mut false)
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains("403"), "{error}");
                if !resume {
                    while progress.try_recv().is_ok() {}
                }
            }
            let samples: Vec<_> = std::iter::from_fn(|| progress.try_recv().ok())
                .filter(|sample| sample.transfer_bytes.is_some())
                .collect();
            assert!(
                samples
                    .iter()
                    .any(|sample| { sample.runtime.as_ref().unwrap().active_transfers == Some(1) })
            );
            let last = samples.last().expect("verification transfer sample");
            assert_eq!(last.transfer_bytes, Some(9));
            assert!(last.end_transfer_measurement);
            assert_eq!(last.runtime.as_ref().unwrap().active_transfers, Some(0));
            assert!(samples.iter().all(|sample| sample.downloaded_bytes == 9));
            assert_eq!(std::fs::read(dir.join("out.mp4")).unwrap(), b"raw video");
            assert_eq!(
                db.load_task_by_id(&p.task_id)
                    .await
                    .unwrap()
                    .unwrap()
                    .file_name,
                "out.mp4"
            );
            let requests = hits.lock().unwrap();
            let full_video_gets = requests
                .iter()
                .filter(|request| {
                    request_target(request) == "/video"
                        && !request
                            .lines()
                            .any(|line| line.to_ascii_lowercase().starts_with("range:"))
                })
                .count();
            assert_eq!(
                full_video_gets, 1,
                "an audio failure must not publish another video"
            );
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn direct_pair_audio_retry_retains_checkpoints_when_no_range_video_changes() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        for (retry_path, known_length, body) in [
            ("/video", true, "new video"),
            ("/replacement", true, "new video"),
            ("/video", false, "new video"),
            ("/video", false, "raw video plus extra bytes"),
            ("/video", false, "raw"),
        ] {
            let changed = Arc::new(AtomicBool::new(false));
            let (address, hits) = serve_response({
                let changed = changed.clone();
                move |request| {
                    let body = if changed.load(Ordering::Relaxed) {
                        body
                    } else {
                        "raw video"
                    };
                    no_range_pair_response(request, known_length, body)
                }
            })
            .await;
            let dir = scratch_dir("unverified_pair_video");
            let db = dash_db(&dir).await;
            let mut p = dash_params(
                &format!("http://{address}/video"),
                &dir,
                &db,
                crate::intercept::noop(),
                false,
            );
            let video = dir.join("out.mp4");
            let audio_url = format!("http://{address}/audio");
            let initial_error =
                super::run_track_pair_inner(&p, &run_spec(&p), &audio_url, &mut false)
                    .await
                    .unwrap_err();
            assert!(initial_error.to_string().contains("403"), "{initial_error}");
            let audio_name = "out.audio.m4a.fdownloading";
            let audio = dir.join(audio_name);
            std::fs::write(&audio, b"audio partial").unwrap();
            db.record_audio_partial(&p.task_id, audio_name)
                .await
                .unwrap();
            db.insert_segments(&p.task_id, &[(0, 0, 19)]).await.unwrap();
            db.update_segment_progress(&p.task_id, 0, 13).await.unwrap();

            hits.lock().unwrap().clear();
            changed.store(true, Ordering::Relaxed);
            p.is_resume = true;
            p.url = format!("http://{address}{retry_path}");
            let error = super::run_track_pair_inner(&p, &run_spec(&p), &audio_url, &mut false)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("video source could not be verified"),
                "{retry_path} (known length: {known_length}, body: {body:?}): {error}"
            );
            assert_eq!(hit_targets(&hits), [retry_path]);
            assert_eq!(std::fs::read(&video).unwrap(), b"raw video");
            assert_eq!(
                db.validated_pair_video_bytes(&p.task_id, &video)
                    .await
                    .unwrap(),
                Some(9)
            );
            assert_eq!(std::fs::read(audio).unwrap(), b"audio partial");
            assert_eq!(db.audio_partial_name(&p.task_id).await.unwrap(), audio_name);
            assert_eq!(
                db.load_segments(&p.task_id).await.unwrap()[0].downloaded_bytes,
                13
            );
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn direct_pair_probe_status_is_retriable_without_discarding_audio() {
        for (rejected, status) in [
            ("/audio", reqwest::StatusCode::FORBIDDEN),
            ("/video", reqwest::StatusCode::FORBIDDEN),
            ("/audio", reqwest::StatusCode::SERVICE_UNAVAILABLE),
            ("/video", reqwest::StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let (address, hits) = serve_response(move |request| {
                if request_target(request) == rejected {
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .into_bytes()
                } else {
                    b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/9\r\nContent-Length: 1\r\nConnection: close\r\n\r\nr"
                        .to_vec()
                }
            })
            .await;
            let dir = scratch_dir("retry_pair_probe");
            let db = dash_db(&dir).await;
            let p = dash_params(
                &format!("http://{address}/video"),
                &dir,
                &db,
                crate::intercept::noop(),
                true,
            );
            let video = dir.join("out.mp4");
            std::fs::write(&video, b"raw video").unwrap();
            db.record_dash_pair_video_output(&p.task_id, &video, 9, "")
                .await
                .unwrap();
            let audio_name = "out.audio.m4a.fdownloading";
            let audio = dir.join(audio_name);
            std::fs::write(&audio, b"audio partial").unwrap();
            db.record_audio_partial(&p.task_id, audio_name)
                .await
                .unwrap();
            db.insert_segments(&p.task_id, &[(0, 0, 19)]).await.unwrap();
            db.update_segment_progress(&p.task_id, 0, 13).await.unwrap();

            let error = super::run_track_pair_inner(
                &p,
                &run_spec(&p),
                &format!("http://{address}/audio"),
                &mut false,
            )
            .await
            .unwrap_err();
            assert!(
                matches!(&error, super::DownloadError::TrackProbeRejected { status: actual, .. } if *actual == status),
                "{error}"
            );
            let error = error.to_string();
            assert!(crate::net_failure::is_retriable_error(&error), "{error}");
            assert_eq!(std::fs::read(audio).unwrap(), b"audio partial");
            assert_eq!(
                db.load_segments(&p.task_id).await.unwrap()[0].downloaded_bytes,
                13
            );
            assert_eq!(hit_targets(&hits).last().unwrap(), rejected);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn direct_pair_probe_refusal_persists_cause_and_network_tag_for_both_tracks() {
        for offline in [false, true] {
            let dir = scratch_dir("refused_pair_probe");
            let db = dash_db(&dir).await;
            // On macOS a bound, non-listening socket can time out rather than
            // refuse. Use a closed loopback listener as in the HTTP probe test.
            let address = std::net::TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap();
            let mut p = dash_params(
                &format!("http://{address}/video?token=secret"),
                &dir,
                &db,
                crate::intercept::noop(),
                true,
            );
            p.audio_url = Some(format!("http://{address}/audio?token=secret"));
            // An offline pair trusts its verified video and probes audio only.
            if offline {
                p.spec.offline_delivery = Some(Vec::new().into());
            }
            let video = dir.join("out.mp4");
            std::fs::write(&video, b"raw video").unwrap();
            db.record_dash_pair_video_output(&p.task_id, &video, 9, "")
                .await
                .unwrap();
            let name = "out.audio.m4a.fdownloading";
            std::fs::write(dir.join(name), b"audio partial").unwrap();
            db.record_audio_partial(&p.task_id, name).await.unwrap();
            db.insert_segments(&p.task_id, &[(0, 0, 19)]).await.unwrap();
            db.update_segment_progress(&p.task_id, 0, 13).await.unwrap();

            super::run_dash_download(p).await;
            let task = db.load_task_by_id("t-dash").await.unwrap().unwrap();
            let message = task.error_message;
            assert_eq!(task.status, 4);
            assert!(message.contains("track probe failed"), "{message}");
            assert!(message.contains(" → "), "{message}");
            assert!(!message.contains("token=secret"));
            assert_eq!(
                crate::net_failure::tag_of(&message),
                Some(crate::net_failure::NetFailure::Refused),
                "{message}"
            );
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"audio partial");
            assert_eq!(
                db.load_segments("t-dash").await.unwrap()[0].downloaded_bytes,
                13
            );
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn track_probe_reads_length_and_last_modified() {
        use reqwest::StatusCode;
        use reqwest::header::{CONTENT_RANGE, HeaderMap, HeaderValue, LAST_MODIFIED};
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_RANGE,
            HeaderValue::from_static("bytes 0-0/240334643"),
        );
        headers.insert(
            LAST_MODIFIED,
            HeaderValue::from_static("Wed, 18 Mar 2026 12:28:19 GMT"),
        );
        let probe = super::track_probe_from_headers(StatusCode::PARTIAL_CONTENT, &headers);
        assert_eq!(probe.len, Some(240_334_643));
        assert_eq!(probe.last_modified, "Wed, 18 Mar 2026 12:28:19 GMT");
        let full_response = super::track_probe_from_headers(StatusCode::OK, &headers);
        assert_eq!(full_response.len, None);
        assert_eq!(full_response.last_modified, probe.last_modified);

        // 全长未知（`*`）不影响服务器时间；无 Last-Modified 时为空串。
        let mut unknown = HeaderMap::new();
        unknown.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 0-0/*"));
        let probe = super::track_probe_from_headers(StatusCode::PARTIAL_CONTENT, &unknown);
        assert_eq!(probe.len, None);
        assert!(probe.last_modified.is_empty());
    }

    #[test]
    fn track_pair_mtime_targets_cover_merged_and_separate_outputs() {
        use std::path::{Path, PathBuf};
        let dest = Path::new("/d/pair.mp4");
        let audio = Path::new("/d/pair.audio.m4a");
        let video_lm = "Mon, 01 Jan 2024 00:00:00 GMT";
        let audio_lm = "Tue, 02 Jan 2024 00:00:00 GMT";

        // mux 成功：合并产物取视频轨时间。
        assert_eq!(
            super::track_pair_mtime_targets(dest, audio, video_lm, audio_lm, true, false),
            vec![(PathBuf::from("/d/pair.mp4"), video_lm)]
        );
        // 视频轨未提供时间：合并产物退用音频轨。
        assert_eq!(
            super::track_pair_mtime_targets(dest, audio, "", audio_lm, true, false),
            vec![(PathBuf::from("/d/pair.mp4"), audio_lm)]
        );
        // 没有音频产物：视频文件不得借用音频轨时间。
        assert_eq!(
            super::track_pair_mtime_targets(dest, audio, "", audio_lm, false, false),
            vec![(PathBuf::from("/d/pair.mp4"), "")]
        );
        // mux 失败：两个独立文件各取本轨时间。
        assert_eq!(
            super::track_pair_mtime_targets(dest, audio, video_lm, audio_lm, true, true),
            vec![
                (PathBuf::from("/d/pair.mp4"), video_lm),
                (PathBuf::from("/d/pair.audio.m4a"), audio_lm),
            ]
        );
    }
}
