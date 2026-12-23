//! HTTP / HLS / DASH / FTP 任务的 worker 入口：起跑前定名、内容复用与协议分派。

use super::PreludeCtx;
use super::ReservedTempPath;
use super::StartOrigin;
use super::TaskDone;
use super::TaskDonePhase;
use super::browser::recover_offline_audio;
use super::content_reuse;
use super::create::dedup_filename_sync;
use super::create::reserve_deduped_name;
use super::deletion::path_is_absent;
use super::download_temp_path;
use super::finish_worker_reservation;
use super::is_torrent_file_url;
use super::lock_reserved;
use super::prelude_shares_downloader_probe;
use super::reserved_snapshot;
use super::send_task_done;
use super::worker_panicked;
use crate::dash_downloader;
use crate::downloader;
use crate::downloader::outcome;
use crate::downloader::outcome::WorkerOutcome;
use crate::downloader::outcome::adopted;
use crate::downloader::outcome::existing_file_frame;
use crate::events::EngineEvent;
use crate::file_exists::FileExistsBehavior;
use crate::ftp_downloader;
use crate::hls_downloader;
use crate::http_exchange::ActiveRequestIdentity;
use crate::job::DownloadParams;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::model::TaskInfo;
use crate::naming;
use crate::path_guard::is_safe_file_name;
use crate::path_guard::task_target_path;
use crate::protocol_proxy::DownloadProtocol;
use futures_util::FutureExt;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use tokio::sync::Semaphore;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Active workers own a reserved name. Paused workers need proof that the
/// object at that name is still the one left by their previous run.
pub(super) enum ChecksumPartial {
    Unclaimed,
    Reserved {
        reservation: ReservedTempPath,
        hls_http_fallback: bool,
    },
    /// Worker ended, but file identity has not been captured. Still reserved.
    PendingIdentity {
        reservation: ReservedTempPath,
        hls_http_fallback: bool,
    },
    Retained {
        path: PathBuf,
        file: Arc<std::fs::File>,
        hls_http_fallback: bool,
    },
}

pub(super) type ChecksumClaim = Arc<Mutex<ChecksumPartial>>;

pub(super) fn checksum_temp_path(task: &TaskInfo) -> Option<PathBuf> {
    is_safe_file_name(&task.file_name).then(|| download_temp_path(&task.save_dir, &task.file_name))
}

pub(super) async fn open_checksum_partial(path: PathBuf) -> std::io::Result<Option<std::fs::File>> {
    tokio::task::spawn_blocking(move || {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Ok(None),
            Err(error) if path_is_absent(&error) => return Ok(None),
            Err(error) => return Err(error),
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            libc::O_NONBLOCK | libc::O_NOFOLLOW,
        );
        let file = match options.open(path) {
            Ok(file) => file,
            Err(error) if path_is_absent(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(file.metadata()?.is_file().then_some(file))
    })
    .await
    .map_err(std::io::Error::other)?
}

/// Complete a worker's handoff, or retry a handoff that could not inspect the
/// file. Keep the reservation until the identity is captured or the file is absent.
pub(super) async fn finish_checksum_claim(
    claim: &ChecksumClaim,
    worker_ended: bool,
) -> std::io::Result<()> {
    let (path, hls_http_fallback) = {
        let mut claim = claim.lock().unwrap_or_else(|error| error.into_inner());
        if worker_ended && matches!(&*claim, ChecksumPartial::Reserved { .. }) {
            let ChecksumPartial::Reserved {
                reservation,
                hls_http_fallback,
            } = std::mem::replace(&mut *claim, ChecksumPartial::Unclaimed)
            else {
                unreachable!("claim locked during reservation handoff");
            };
            *claim = ChecksumPartial::PendingIdentity {
                reservation,
                hls_http_fallback,
            };
        }
        match &*claim {
            ChecksumPartial::PendingIdentity {
                reservation,
                hls_http_fallback,
            } => (reservation.path.clone(), *hls_http_fallback),
            _ => return Ok(()),
        }
    };
    let file = open_checksum_partial(path.clone()).await?;
    let mut claim = claim.lock().unwrap_or_else(|error| error.into_inner());
    if matches!(&*claim, ChecksumPartial::PendingIdentity { reservation, .. } if reservation.path == path)
    {
        *claim = match file {
            Some(file) => ChecksumPartial::Retained {
                path,
                file: Arc::new(file),
                hls_http_fallback,
            },
            None => ChecksumPartial::Unclaimed,
        };
    }
    Ok(())
}

/// A checksum claim owns the guard through the identity handoff. Other workers
/// carry the guard directly and release it as soon as they stop writing.
pub(super) fn claim_worker_reservation(
    claim: Option<&ChecksumClaim>,
    reservation: ReservedTempPath,
    hls_http_fallback: bool,
) -> Option<ReservedTempPath> {
    if let Some(claim) = claim {
        *claim.lock().unwrap_or_else(|error| error.into_inner()) = ChecksumPartial::Reserved {
            reservation,
            hls_http_fallback,
        };
        None
    } else {
        Some(reservation)
    }
}

pub(super) async fn check_checksum_partial(
    claim: &ChecksumClaim,
    path: &Path,
) -> std::io::Result<bool> {
    let file = {
        let claim = claim.lock().unwrap_or_else(|error| error.into_inner());
        match &*claim {
            ChecksumPartial::Reserved { reservation, .. } => return Ok(reservation.path == path),
            ChecksumPartial::PendingIdentity { reservation, .. } if reservation.path == path => {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            ChecksumPartial::Retained {
                path: saved, file, ..
            } if saved == path => Arc::clone(file),
            _ => return Ok(false),
        }
    };
    match open_checksum_partial(path.to_owned()).await? {
        Some(current) => crate::file_hash::same_file(&file, &current),
        None => Ok(false),
    }
}

pub(super) async fn checksum_partial_owned(claim: &ChecksumClaim, path: &Path) -> bool {
    check_checksum_partial(claim, path).await.unwrap_or(false)
}

/// HLS 分类误判恢复：`hls_downloader::run_hls_download` 返回
/// `Some(params)` 时，`params.file_name` 仍是 `finalize_start_file_name`
/// Step 3 强制归一化过的 `.ts` 名字——但内容其实根本不是 HLS 播放列表
/// （典型场景：WebDAV 把普通文件恰好命名为 `.m3u8`）。这里把文件名换回
/// 从 URL 重新解出的原始扩展名（`.m3u8`/`.m3u`），使随后交棒的普通 HTTP
/// 下载器把文件按字面原样保存，而不是继续顶着一个暗示"视频文件"的
/// `.ts` 名字。
///
/// Reserve the actual HTTP path before releasing the abandoned HLS reservation.
pub(super) async fn reserve_non_hls_file_name(
    params: &mut DownloadParams,
    reserved: &Arc<Mutex<HashSet<PathBuf>>>,
) -> Result<ReservedTempPath, tokio::task::JoinError> {
    let restored =
        naming::extract_from_url(&params.url).unwrap_or_else(|| "download.m3u8".to_string());
    let (deduped, temp) = reserve_deduped_name(
        reserved,
        Path::new(&params.save_dir),
        &restored,
        &params.overwrite,
        false,
        false,
    )
    .await?;
    log_info!(
        "[download] task {} not an HLS playlist, falling back to plain HTTP download as {}",
        params.task_id,
        deduped
    );
    params.file_name = deduped;
    Ok(temp)
}

pub(super) async fn existing_temp_conflict(
    temp_path: &Path,
    reserved: &Mutex<HashSet<PathBuf>>,
) -> bool {
    let on_disk = match tokio::fs::try_exists(temp_path).await {
        Ok(found) => found,
        Err(error) => {
            crate::logger::report_warning("download-manager", "probe temp file", &error);
            true
        }
    };
    on_disk || lock_reserved(reserved).contains(temp_path)
}

/// [`finalize_start_file_name`] 的结果：调用方据此决定是否继续启动下载器。
pub(super) enum StartPrelude {
    /// The task was cancelled before claiming a download path.
    Cancelled,
    /// 文件名持久化失败：不启动下载器，也不发布完成态。
    Failed {
        error: crate::error::DownloadError,
    },
    /// 继续启动下载器；`Some` 持有 `.fdownloading` 路径的预订。
    Proceed(Option<ReservedTempPath>),
    /// Adopt a same-name final file without downloading the body or taking ownership.
    SkipExisting {
        size: i64,
    },
    AdoptedExisting(content_reuse::ReusedOutput),
    /// 需要询问用户：未预订任何临时路径，调用方让出并发槽后等待答复。
    AwaitDecision(crate::selection::FileConflict),
}

/// 协议对「文件已存在」询问/跳过的支持程度。
pub(super) fn ask_support(
    protocol: DownloadProtocol,
    params: &DownloadParams,
) -> crate::file_exists::AskSupport {
    use crate::file_exists::AskSupport;
    if matches!(protocol, DownloadProtocol::Hls | DownloadProtocol::Bt)
        || params.audio_url.is_some()
    {
        AskSupport::None
    } else if matches!(protocol, DownloadProtocol::Dash | DownloadProtocol::Ed2k) {
        AskSupport::NoSkip
    } else if params.spec.method != reqwest::Method::GET || params.spec.body.is_some() {
        // 答复后以恢复路径重入；非 GET 请求体只在内存，引擎重启后无法重入，不能询问。
        AskSupport::None
    } else {
        AskSupport::WithSkip
    }
}

/// 启动序幕落库引擎选定的名字及其来源（`name_inferred`，见 db schema 注释）。
pub(super) async fn persist_start_name(
    db: &crate::db::Db,
    task_id: &str,
    file_name: &str,
    inferred: bool,
) -> Result<(), crate::error::DbError> {
    db.set_task_file_name_with_source(task_id, file_name, inferred)
        .await
}

/// 启动序幕的名称 / 大小探测。
///
/// 满足 [`prelude_shares_downloader_probe`] 的任务用与下载相同的 client / spec 跑
/// `resolve_file_info_held`：只发【一个】与数据下载同规格的请求（GET 类无 HEAD、无 Range
/// 0-0，一次性 URL 的令牌不被探测消耗；非 GET 按原 method + body 只提交一次），响应头给出
/// 名称 / 大小，响应本身保留为第一条数据连接；含传输抖动重试与 UA / Referer 自适应。成功后：
/// - 名称 / 大小按 [`crate::meta_prober::ProbedMeta::from_file_info`] 派生（HTML
///   页面不产出名字）；
/// - 自适应后的 spec 与下载器一样即时落库，并连同 `FileInfo` 与保留的响应存入
///   `params.preprobed`，`run_download_inner` 据此跳过第二轮探测。
///
/// 探测失败返回空结果并把错误存入 `params.preprobed`：序幕按 URL 兜底命名，下载器
/// 直接上报该错误，不再重跑同一套重试阶梯。被取消时不设 `preprobed`。其余任务走
/// `meta_prober`（裸 HEAD / FTP / magnet / ed2k）。
pub(super) async fn probe_start_meta(
    params: &mut DownloadParams,
    active_identity: Option<&ActiveRequestIdentity>,
) -> crate::meta_prober::ProbedMeta {
    if let Some(Ok(probe)) = &params.preprobed {
        return crate::meta_prober::ProbedMeta::from_file_info(&probe.info);
    }
    if !prelude_shares_downloader_probe(params) {
        return tokio::select! {
            _ = params.cancel_token.cancelled() => crate::meta_prober::ProbedMeta::default(),
            r = crate::meta_prober::probe_task_meta(
                &params.url,
                &params.file_name,
                &params.client,
                &params.proxy_config,
                &params.spec,
            ) => r,
        };
    }
    let probe_started = std::time::Instant::now();
    let resolved = if crate::auto_probe::applies(params) {
        // Auto 多路径：起飞路径不及时应答 / 断在传输层时并行放出备选路径，
        // 胜出路径就地接管 params（client、代理配置、路由上下文与标签）。
        match crate::auto_probe::race_probe(params, crate::job::ProbeKind::Held).await {
            Err(crate::error::DownloadError::Cancelled) => {
                return crate::meta_prober::ProbedMeta::default();
            }
            Ok(crate::job::PreprobedInfo {
                info,
                adapted,
                held: Some(held),
            }) => Ok((info, adapted, held)),
            Ok(_) => Err(crate::error::DownloadError::Other(
                "single probe request returned no response".to_string(),
            )),
            Err(error) => Err(error),
        }
    } else {
        tokio::select! {
            _ = params.cancel_token.cancelled() => return crate::meta_prober::ProbedMeta::default(),
            r = downloader::resolve_file_info_held(
                &params.client,
                &params.url,
                &params.spec,
            ) => r,
        }
    };
    match resolved {
        Ok((info, adapted, held)) => {
            tracing::info!(
                task_id = %params.task_id,
                elapsed_ms = probe_started.elapsed().as_millis(),
                outcome = "ready",
                "HTTP probe completed"
            );
            if let Some(adapted_spec) = &adapted {
                if let Some(identity) = active_identity {
                    identity.publish_spec(adapted_spec, None);
                }
                crate::http_exchange::persist_adapted_spec(
                    &params.db,
                    &params.task_id,
                    adapted_spec,
                )
                .await;
            }
            let meta = crate::meta_prober::ProbedMeta::from_file_info(&info);
            params.preprobed = Some(Ok(crate::job::PreprobedInfo {
                info,
                adapted,
                held: Some(held),
            }));
            meta
        }
        Err(error) => {
            tracing::info!(
                task_id = %params.task_id,
                elapsed_ms = probe_started.elapsed().as_millis(),
                transport_failure = ?crate::net_failure::classify_download_error(&error),
                outcome = "failed",
                "HTTP probe completed"
            );
            params.preprobed = Some(Err(error));
            crate::meta_prober::ProbedMeta::default()
        }
    }
}

/// spawned task 启动序幕：文件名最终决策。manager 仍是唯一决策链——本函数
/// 是 `do_start_task` 派生任务的第一步，下载器自身不变更文件名；决策执行
/// 从 actor 内联挪到各任务自己的序幕，probe 的网络往返不再阻塞 actor
/// （期间暂停/删除等信号照常处理，创建任务后的 AllTasks 快照即刻送达）。
///
/// 流程：
///   1. 名称未知 → 先复读 DB（任务在 pending 队列等待期间，背景 probe
///      可能已把文件名写库；复用可避免对一次性 CDN URL 重复 probe 消耗 token）
///   2. 仍未知 → await probe（携带任务鉴权上下文，与真正下载同源，避免
///      鉴权站点把缺鉴权的裸 HEAD 重定向到登录页、用错误页的
///      Content-Disposition 污染文件名）；取消令牌可中断等待——下载器随后
///      会在自己的取消检查点走正常终态路径，此处不重复终态处理
///   3. HLS 归一化为 .ts / DASH 空名兜底为 .mp4（与各下载器最终落盘名
///      一致，否则不同前缀名会在下载器内塌缩为同一路径，绕过 dedup
///      导致两个任务静默覆盖同一文件）
///   4. `skip_if_exists` 命中且磁盘上已有同名最终文件 → 直接返回
///      `SkipExisting`，不进入 dedup（调用方据此把任务标记为已完成）
///   5. 临界区（锁内无 `.await`）：dedup → 预订 insert。共享互斥锁把各
///      任务序幕与删除路径的释放串行化，等价于旧 actor 同步段的原子性；
///      每任务 dedup 恰好一次，预订集合此刻只含兄弟任务，无自我冲突
///   6. dedup 改名时落库（预订已在锁内完成，兄弟任务经预订集合感知冲突，
///      不依赖 DB 中的名字）
///
/// `Proceed` carries the reservation until the worker stops (or until a checksum
/// claim captures the partial's identity). An unknown name has no reservation.
pub(super) async fn finalize_start_file_name(
    params: &mut DownloadParams,
    reserved: &Arc<Mutex<HashSet<std::path::PathBuf>>>,
    ctx: PreludeCtx,
    reuse: (bool, &mut bool),
    active_identity: Option<&ActiveRequestIdentity>,
    hls_root: &mut hls_downloader::RootRequest<'_>,
    completion: (&mpsc::Sender<TaskDone>, u64),
) -> StartPrelude {
    let (fresh_download, allow_reuse) = reuse;
    // Step 1: DB 复读；存储故障不能被当成「尚无名字」继续落盘。
    let is_hls = ctx.protocol == DownloadProtocol::Hls;
    if params.file_name.is_empty() && !is_hls {
        match params.db.load_task_by_id(&params.task_id).await {
            Ok(Some(task)) => params.file_name = task.file_name,
            Ok(None) => {
                return StartPrelude::Failed {
                    error: crate::error::DownloadError::Other("task no longer exists".to_string()),
                };
            }
            Err(error) => {
                return StartPrelude::Failed {
                    error: error.into(),
                };
            }
        }
    }

    // Step 2: probe（名称仍未知时）。hint 任务（浏览器扩展 / 插件给了大小）不探测：
    // 一次性签名 URL 会被任何请求消耗，下载器也承诺跳过 probe；名字由下方 URL 兜底
    // 占位，完成期再按实际 GET 响应精修。探到的大小留给「文件已存在」询问展示。
    // 普通 HTTP(S) 任务复用同一轮 HEAD 和 Range GET 探测，HLS 在下方复用根清单。
    let mut probed_total: Option<i64> = None;
    if !is_hls && params.file_name.is_empty() && params.hint_file_size == 0 {
        let probed = probe_start_meta(params, active_identity).await;
        probed_total = Some(probed.total_bytes);
        if !probed.file_name.is_empty() {
            params.file_name = probed.file_name;
            if let Err(error) = persist_start_name(
                &params.db,
                &params.task_id,
                &params.file_name,
                probed.name_inferred,
            )
            .await
            {
                return StartPrelude::Failed {
                    error: error.into(),
                };
            }
            params.sink.emit(EngineEvent::TaskMetaProbed {
                task_id: params.task_id.clone(),
                file_name: params.file_name.clone(),
                total_bytes: 0,
            });
        }
    } else if !is_hls
        && params.hint_file_size == 0
        && naming::needs_type_extension(&params.file_name)
        && prelude_shares_downloader_probe(params)
    {
        // Step 2b：显式名（新建对话框重命名 / API `out=`）缺类型扩展名。下载器本来就要
        // 探测，序幕代跑同一轮并经 `preprobed` 交给它复用，不多发请求。扩展名取自探测
        // 得出的完整名（CD > 重定向后的 CDN 路径 > 脚本端点名按 Content-Type 换扩展名），
        // 不是请求链接的后缀；拿不到可信扩展名（无扩展名 CDN 对象 + octet-stream）时
        // 保持原名，完成期再按实际 GET 证据与文件头魔数补。必须在「文件已存在」判断与
        // dedup 之前完成，二者都按最终名工作。
        let probed = probe_start_meta(params, active_identity).await;
        probed_total = Some(probed.total_bytes);
        if let Some(name) =
            naming::complete_extension_from_name(&params.file_name, &probed.file_name)
        {
            params.file_name = name;
            if let Err(error) = params
                .db
                .set_task_file_name(&params.task_id, &params.file_name)
                .await
            {
                return StartPrelude::Failed {
                    error: error.into(),
                };
            }
            params.sink.emit(EngineEvent::TaskMetaProbed {
                task_id: params.task_id.clone(),
                file_name: params.file_name.clone(),
                total_bytes: 0,
            });
        }
    }

    // 根清单只为尚未定名的任务提前获取。交接原解析结果（包括失败），不重放请求，
    // 不使用清单大小。归一化必须先于分类、冲突判断和临时路径预订。
    if is_hls {
        let (ts_name, provisional) = if params.file_name.is_empty() {
            match hls_root.prepare_name(params).await {
                Some(name) => (hls_downloader::force_ts_extension(name), false),
                None => {
                    // 失败仍由 HLS 下载器执行原有的报错 / HTTP 回退流程。重试可重新定名。
                    let name = naming::name_from_url(&params.url)
                        .map(|resolved| resolved.name)
                        .unwrap_or_else(|| "download.ts".to_string());
                    (hls_downloader::force_ts_extension(&name), true)
                }
            }
        } else {
            (hls_downloader::force_ts_extension(&params.file_name), false)
        };
        if ts_name != params.file_name {
            params.file_name = ts_name;
            if let Err(error) =
                persist_start_name(&params.db, &params.task_id, &params.file_name, provisional)
                    .await
            {
                return StartPrelude::Failed {
                    error: error.into(),
                };
            }
        }
    }

    // DASH：成品是 MP4，名称统一归一化为 .mp4。空名用 URL 末段兜底（与 DASH
    // 下载器空名分支一致），使空名 DASH 任务也纳入 dedup + 预订协调；探测得到
    // 的 manifest 名（`manifest.mpd`）同样要把 .mpd 换成 .mp4，否则成品是
    // .mpd 后缀的 MP4。其余扩展名的非空名原样使用。必须在 dedup/预订之前完成。
    let is_dash =
        ctx.protocol == DownloadProtocol::Dash && crate::url_kind::is_dash_url(&params.url);
    if is_dash {
        let is_mpd = params.file_name.to_ascii_lowercase().ends_with(".mpd");
        if params.file_name.is_empty() || is_mpd {
            let base = if params.file_name.is_empty() {
                naming::extract_from_url(&params.url).unwrap_or_else(|| "download.mpd".to_string())
            } else {
                params.file_name.clone()
            };
            let new_name = Path::new(&base)
                .with_extension("mp4")
                .to_string_lossy()
                .into_owned();
            if new_name != params.file_name {
                params.file_name = new_name;
                if let Err(error) = params
                    .db
                    .set_task_file_name(&params.task_id, &params.file_name)
                    .await
                {
                    return StartPrelude::Failed {
                        error: error.into(),
                    };
                }
            }
        }
    } else if params.file_name.is_empty()
        && (params.url.starts_with("http://") || params.url.starts_with("https://"))
        && !is_hls
        && !is_torrent_file_url(&params.url)
        && let Some(url_name) = naming::name_from_url(&params.url)
    {
        // 探测失败（超时/连接错误/HEAD 被挡）时名称仍空：若放任 Proceed(None)，
        // 同名任务（常见于同一 URL 重复添加）会在下载器内得到同一个名字而共享
        // 同一个 .fdownloading。用 URL 末段兜底，使其同样纳入 dedup + 预订；
        // 路径段只是占位（标记为推断名），完成期按实际 GET 响应精修。
        let inferred = url_name.source != naming::NameSource::QueryDisposition;
        params.file_name = url_name.name;
        if let Err(error) =
            persist_start_name(&params.db, &params.task_id, &params.file_name, inferred).await
        {
            return StartPrelude::Failed {
                error: error.into(),
            };
        }
    }

    // 冲突探测和预订必须使用下载器实际打开的名字，不能先预订 `.env.` 再写 `.env`。
    if !params.file_name.is_empty()
        && (params.file_name.len() > naming::MAX_FILENAME_BYTES
            || !naming::is_safe_filename_component(&params.file_name))
    {
        params.file_name = naming::sanitize_filename(&params.file_name);
        if ctx.origin != StartOrigin::RestartMissing
            && let Err(error) = params
                .db
                .set_task_file_name(&params.task_id, &params.file_name)
                .await
        {
            return StartPrelude::Failed {
                error: error.into(),
            };
        }
    }

    // Step 3.2：分类目录路由（外部捕获）。名字此刻已尽量确定（服务器文件名 / 类型推断 /
    // 插件 resolve），尚未写任何文件：按它重选目录，使后续「文件已存在」判断、去重、
    // 临时文件都落在最终目录，完成时通常无需移动。
    if let Err(error) = crate::category_route::route_before_start(params).await {
        return StartPrelude::Failed {
            error: error.into(),
        };
    }

    // Step 3.5：文件已存在决策——磁盘上已有同名最终文件时，在 dedup 之前按
    // 契约优先级选择动作。必须在 Step 4 之前判断：dedup 一旦介入就会把
    // file_name 改成不冲突的新名字，届时就再也对不上磁盘上这份文件了。
    if params.file_name.is_empty() {
        if ctx.origin == StartOrigin::RestartMissing {
            return StartPrelude::Failed {
                error: crate::error::DownloadError::Other("missing redownload file name".into()),
            };
        }
        return StartPrelude::Proceed(None);
    }
    let save_path = std::path::PathBuf::from(&params.save_dir);
    // Overwrite authorizes the primary output, not an existing audio companion.
    // A manifest can declare separate audio even when audio_url is absent.
    let companion_audio = !ctx.html_only && (params.audio_url.is_some() || is_hls || is_dash);
    let support = ask_support(ctx.protocol, params);
    let mut clear_skip = false;
    if !ctx.html_only
        && let Some(candidate) = task_target_path(&params.save_dir, &params.file_name)
    {
        let existing = match tokio::fs::metadata(&candidate).await {
            Ok(metadata) if metadata.is_file() => Some(metadata),
            Ok(_) => None,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                crate::logger::report_warning("download-manager", "stat existing file", &error);
                None
            }
        };
        use crate::file_exists::{AskSupport, ExistsDecision};
        let requires_checksum = !fresh_download && !params.checksum.is_empty();
        let mut decision = match params.db.get_exists_decision(&params.task_id).await {
            Ok(value) => ExistsDecision::from_db(&value),
            Err(error) => {
                return StartPrelude::Failed {
                    error: error.into(),
                };
            }
        };
        // 答过「跳过」但最终没有认领（文件已消失、名字被占等）：成品归本任务，决定作废。
        clear_skip = decision == ExistsDecision::Skip;
        let mut temp_conflict = false;
        if existing.is_some() {
            let temp_path = save_path.join(format!(
                "{}{}",
                params.file_name,
                crate::path_guard::TEMP_EXT
            ));
            temp_conflict = existing_temp_conflict(&temp_path, reserved).await;
            if requires_checksum
                && support == AskSupport::WithSkip
                && !temp_conflict
                && (decision == ExistsDecision::Skip
                    || (decision == ExistsDecision::None
                        && matches!(
                            ctx.global,
                            FileExistsBehavior::Skip | FileExistsBehavior::Ask
                        )))
            {
                let verified =
                    downloader::verify_checksum(&candidate, &params.checksum, &params.cancel_token)
                        .await;
                if params.cancel_token.is_cancelled() {
                    return StartPrelude::Cancelled;
                }
                match verified {
                    Ok((checksum, hashed_file)) => {
                        temp_conflict = existing_temp_conflict(&temp_path, reserved).await;
                        if params.cancel_token.is_cancelled() {
                            return StartPrelude::Cancelled;
                        }
                        if !temp_conflict {
                            match content_reuse::adopt_verified_existing(
                                params,
                                hashed_file,
                                checksum,
                                decision,
                                completion,
                            )
                            .await
                            {
                                Ok(Some(output)) => return StartPrelude::AdoptedExisting(output),
                                Ok(None) => {}
                                Err(error) => {
                                    return StartPrelude::Failed {
                                        error: error.into(),
                                    };
                                }
                            }
                        }
                    }
                    Err(crate::error::DownloadError::Cancelled) => return StartPrelude::Cancelled,
                    Err(crate::error::DownloadError::ChecksumMismatch(_)) => {}
                    Err(error) => crate::logger::report_warning(
                        "download-manager",
                        "verify existing file checksum",
                        &error,
                    ),
                }
            }
        }
        if params.cancel_token.is_cancelled() {
            return StartPrelude::Cancelled;
        }
        if requires_checksum && decision == ExistsDecision::Skip {
            decision = ExistsDecision::None;
        }
        if let Some(mut metadata) = existing {
            let mut facts = crate::file_exists::ExistsFacts {
                final_file_exists: true,
                temp_conflict,
                decision,
                global: ctx.global,
                support: if requires_checksum && support == AskSupport::WithSkip {
                    AskSupport::NoSkip
                } else {
                    support
                },
                unattended: params.unattended,
                can_prompt: params.selector.can_prompt(),
            };
            if fresh_download {
                // Explicit redownload cannot adopt an unrelated file as its result.
                // An explicit Overwrite still follows the normal new-download policy.
                if matches!(facts.decision, ExistsDecision::Skip | ExistsDecision::Reuse) {
                    facts.decision = ExistsDecision::Rename;
                }
                if facts.support == crate::file_exists::AskSupport::WithSkip {
                    facts.support = crate::file_exists::AskSupport::NoSkip;
                }
            }
            use crate::file_exists::ExistsAction;
            let mut action = crate::file_exists::decide(&facts);
            let mut relocating = false;
            if action == ExistsAction::Skip {
                match adopt_existing(params, &candidate).await {
                    Ok(Some(current)) => metadata = current,
                    Ok(None) => {
                        action = ExistsAction::Dedup;
                        relocating = true;
                    }
                    Err(error) => {
                        return StartPrelude::Failed {
                            error: error.into(),
                        };
                    }
                }
            }
            // Keep a global conflict decision once we commit to a separate output.
            // A resume no longer encounters the conflict after the name is bound.
            if relocating
                || facts.decision == ExistsDecision::None
                    && matches!(
                        ctx.global,
                        FileExistsBehavior::Rename | FileExistsBehavior::Overwrite
                    )
            {
                let decision = if action == ExistsAction::Overwrite {
                    ExistsDecision::Overwrite
                } else {
                    params.overwrite = crate::file_exists::OverwritePolicy::Never;
                    ExistsDecision::Rename
                };
                if let Err(error) = params
                    .db
                    .set_exists_decision(&params.task_id, decision.as_db())
                    .await
                {
                    return StartPrelude::Failed {
                        error: error.into(),
                    };
                }
                *allow_reuse = false;
                clear_skip = false;
            }
            match action {
                crate::file_exists::ExistsAction::Skip => {
                    return StartPrelude::SkipExisting {
                        size: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
                    };
                }
                crate::file_exists::ExistsAction::Overwrite => {
                    if params.overwrite == crate::file_exists::OverwritePolicy::Never {
                        params.overwrite =
                            crate::file_exists::OverwritePolicy::Only(params.file_name.clone());
                    }
                }
                crate::file_exists::ExistsAction::Ask { allow_skip } => {
                    // 来源优先级：hint（扩展 / 插件给的大小）> 本次序幕探测 > 库内已知大小
                    // > 现场补一次探测（仅非 hint 任务：一次性 URL 由 hint 承诺不探测）。
                    let mut incoming_size = if params.hint_file_size > 0 {
                        Some(params.hint_file_size)
                    } else if let Some(total) = probed_total.filter(|total| *total > 0) {
                        Some(total)
                    } else {
                        match params.db.load_task_by_id(&params.task_id).await {
                            Ok(Some(task)) if task.total_bytes > 0 => Some(task.total_bytes),
                            Ok(_) => None,
                            Err(error) => {
                                return StartPrelude::Failed {
                                    error: error.into(),
                                };
                            }
                        }
                    };
                    if incoming_size.is_none()
                        && params.hint_file_size == 0
                        && probed_total.is_none()
                    {
                        let probed = tokio::select! {
                            _ = params.cancel_token.cancelled() => {
                                crate::meta_prober::ProbedMeta::default()
                            }
                            r = crate::meta_prober::probe_task_meta(
                                &params.url,
                                &params.file_name,
                                &params.client,
                                &params.proxy_config,
                                &params.spec,
                            ) => r,
                        };
                        if probed.total_bytes > 0 {
                            incoming_size = Some(probed.total_bytes);
                        }
                    }
                    let rename_preview = {
                        let snapshot = reserved_snapshot(reserved);
                        let preview_dir = save_path.clone();
                        let preview_name = params.file_name.clone();
                        match tokio::task::spawn_blocking(move || {
                            dedup_filename_sync(
                                &preview_dir,
                                &preview_name,
                                &snapshot,
                                &crate::file_exists::OverwritePolicy::Never,
                                is_hls,
                                companion_audio,
                            )
                        })
                        .await
                        {
                            Ok(chosen) => chosen,
                            Err(error) => {
                                return StartPrelude::Failed {
                                    error: crate::error::DownloadError::Other(format!(
                                        "preview renamed file name: {error}"
                                    )),
                                };
                            }
                        }
                    };
                    let existing_modified_unix_ms = metadata
                        .modified()
                        .ok()
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok());
                    return StartPrelude::AwaitDecision(crate::selection::FileConflict {
                        file_name: params.file_name.clone(),
                        save_dir: params.save_dir.clone(),
                        existing_size: Some(metadata.len()),
                        existing_modified_unix_ms,
                        incoming_size,
                        rename_preview,
                        allow_skip,
                    });
                }
                crate::file_exists::ExistsAction::Dedup => {}
            }
        }
    }

    // Step 4: dedup + 预订。磁盘探测在锁外（阻塞池）完成，锁内只核对 / 插入预订集合，
    // 冲突自动重试（见 [`reserve_deduped_name_blocking`]）。答复后磁盘状态可能已变，
    // dedup 在此重新探测：旧文件已消失则保留原名。
    let (deduped, temp) = match reserve_deduped_name(
        reserved,
        &save_path,
        &params.file_name,
        &params.overwrite,
        is_hls,
        companion_audio,
    )
    .await
    {
        Ok(reservation) => reservation,
        Err(error) => {
            return StartPrelude::Failed {
                error: crate::error::DownloadError::Other(format!(
                    "reserve download file name: {error}"
                )),
            };
        }
    };
    if params.cancel_token.is_cancelled() {
        return StartPrelude::Cancelled;
    }
    if ctx.origin == StartOrigin::RestartMissing {
        return match params
            .db
            .bind_missing_task_restart(&params.task_id, &deduped)
            .await
        {
            Ok(true) => {
                params.file_name = deduped;
                StartPrelude::Proceed(Some(temp))
            }
            Ok(false) => StartPrelude::Failed {
                error: crate::error::DownloadError::Other("redownload is no longer pending".into()),
            },
            Err(error) => StartPrelude::Failed {
                error: error.into(),
            },
        };
    }
    // Step 5: dedup 改名落库。
    let persisted = if deduped != params.file_name {
        params
            .db
            .set_task_file_name(&params.task_id, &deduped)
            .await
    } else {
        Ok(())
    };
    if let Err(error) = persisted {
        return StartPrelude::Failed {
            error: error.into(),
        };
    }
    if params.cancel_token.is_cancelled() {
        return StartPrelude::Cancelled;
    }
    // A task taking its own output must stop being treated as an adoption.
    if clear_skip && let Err(error) = params.db.set_exists_decision(&params.task_id, "").await {
        return StartPrelude::Failed {
            error: error.into(),
        };
    }
    params.file_name = deduped;
    StartPrelude::Proceed(Some(temp))
}

/// 「跳过」会把磁盘上的文件记为本任务的成品。别的任务正在搬走它、还没写完或刚搬走时返回 `None`：
/// 认领后它会随那个任务的收尾消失。
///
/// 名字与决定在同一把锁内落库：搬移先写日志再持锁查归属，两边总有一方看得到对方。
async fn adopt_existing(
    params: &DownloadParams,
    path: &Path,
) -> Result<Option<std::fs::Metadata>, crate::error::DbError> {
    let db = &params.db;
    let _publication = db.lock_reuse_publication().await;
    // 插件可能刚改过名，库里还是旧名。
    db.set_task_file_name(&params.task_id, &params.file_name)
        .await?;
    if content_reuse::output_in_flux(db, path).await? {
        return Ok(None);
    }
    let existing = tokio::fs::metadata(path)
        .await
        .ok()
        .filter(std::fs::Metadata::is_file);
    if existing.is_some() {
        db.set_exists_decision(
            &params.task_id,
            crate::file_exists::ExistsDecision::Skip.as_db(),
        )
        .await?;
    }
    Ok(existing)
}

/// 「文件已存在」询问的等待上限；超时按重命名处理。
pub(super) const FILE_EXISTS_PROMPT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(60);

/// 非 BT 下载 spawned task 的共享输入（start 与 resume 两条入口共用）。
pub(super) struct HttpFamilyRun {
    pub(super) params: DownloadParams,
    pub(super) active_identity: Option<Arc<ActiveRequestIdentity>>,
    pub(super) protocol: DownloadProtocol,
    pub(super) verify_hls_source: bool,
    pub(super) hls_discard: Option<CancellationToken>,
    pub(super) html_only: bool,
    pub(super) fresh_download: bool,
    /// `Some` = 从未起跑过：先跑启动序幕（探测/命名/文件已存在决策/dedup 预订）；
    /// `None` = 续传，名字已定，直接交给下载器。
    pub(super) prelude: Option<PreludeCtx>,
    pub(super) reserved_set: Arc<Mutex<HashSet<std::path::PathBuf>>>,
    pub(super) checksum_prelude: Option<ChecksumClaim>,
    pub(super) hls_http_fallback: bool,
    pub(super) done_tx: mpsc::Sender<TaskDone>,
    pub(super) spawn_gen: u64,
    pub(super) default_save_dir: String,
    pub(super) file_hash_gate: Arc<Semaphore>,
    pub(super) record_sha256: bool,
    /// resolver 下发的请求补丁；每次运行起跑前应用。
    pub(super) resolver_patch: Option<(String, crate::intercept::RequestPatch)>,
    /// 系统 PAC 路由（见 [`crate::pac_route`]）；每次运行起跑前按链接修正出口。
    pub(super) pac_routing: crate::pac_route::PacRouting,
}

/// 序幕判定跳过：「跳过」决定已随认领落库（任务采纳已有文件而不拥有它），按完成收尾。
fn skip_existing(params: &DownloadParams, size: i64) -> WorkerOutcome {
    log_info!(
        "[download] task {} skipped: file already exists ({})",
        params.task_id,
        params.file_name
    );
    WorkerOutcome::Completed(outcome::Completion {
        frame: existing_file_frame(
            &params.task_id,
            size,
            params.file_name.clone(),
            String::new(),
            false,
        ),
        after_commit: None,
    })
}

/// 起跑前的请求改写：resolver 补丁（失败即任务失败）→ `prepare` 阶段 → 镜像字段回填。
/// 有启动序幕（尚未定名）时允许改写文件名。
pub(super) async fn prepare_request(
    params: &mut DownloadParams,
    prelude: Option<PreludeCtx>,
    protocol: DownloadProtocol,
    resolver_patch: Option<(String, crate::intercept::RequestPatch)>,
    active_identity: Option<&ActiveRequestIdentity>,
) -> Result<(), String> {
    use crate::intercept::{drive, wants};
    use crate::intercept_port::InterceptStage;
    use crate::url_kind::protocol_kind_for_source;
    if protocol == DownloadProtocol::Hls
        && let Some(ctx) = prelude
        && (params.file_name.is_empty() || ctx.origin == StartOrigin::Restored)
    {
        // 先区分占位名和已定名，再应用 resolver / prepare 的显式改名。
        let (stored, inferred) = params
            .db
            .load_task_name(&params.task_id)
            .await
            .map_err(|e| e.to_string())?;
        if params.file_name.is_empty() || params.file_name == stored {
            params.file_name = if inferred { String::new() } else { stored };
        }
    }
    let run_prepare = wants(params.interceptor.as_ref(), InterceptStage::Prepare);
    if resolver_patch.is_some() || run_prepare {
        let interceptor = Arc::clone(&params.interceptor);
        let cancel = params.cancel_token.clone();
        let run_meta = params.run_meta.clone();
        let auto_max = params.auto_max_connections;
        let has_audio_track = params.audio_url.is_some();
        let kind = protocol_kind_for_source(
            &params.url,
            has_audio_track,
            protocol == DownloadProtocol::Hls,
        );
        let task_ctx = crate::intercept::ctx::task_ctx(params, kind);
        let notes = crate::intercept::ActivityNotes::of(params);
        let is_resume = params.is_resume;
        let mut target = crate::intercept::RequestTarget {
            url: &mut params.url,
            spec: &mut params.spec,
            file_name: prelude.is_some().then_some(&mut params.file_name),
            segment_count: Some(&mut params.segment_count),
            connection_cap: Some(&mut params.connection_cap),
            hint_file_size: Some(&mut params.hint_file_size),
            range_verified: Some(&mut params.range_verified),
            is_resume,
            kind,
            has_audio_track,
        };
        if let Some((identity, patch)) = &resolver_patch {
            drive::apply_resolver_patch(&notes, identity, patch, &mut target).await?;
            if let Some(identity) = active_identity {
                identity.publish_spec(target.spec, Some(target.url.as_str()));
            }
        }
        if run_prepare {
            drive::run_prepare(
                interceptor.as_ref(),
                &notes,
                &cancel,
                &task_ctx,
                &run_meta,
                auto_max,
                &mut target,
            )
            .await
            .map_err(|abort| abort.to_string())?;
            if let Some(identity) = active_identity {
                identity.publish_spec(target.spec, Some(target.url.as_str()));
            }
        }
        params.sync_request_mirrors();
        // 续传声明 ephemeral 却未给大小：沿用库中已知大小，避免以「大小未知」续传。
        if params.is_resume && params.hint_file_size == -1 {
            match params.db.load_task_by_id(&params.task_id).await {
                Ok(Some(task)) if task.total_bytes > 0 => params.hint_file_size = task.total_bytes,
                Ok(_) => {}
                Err(e) => log_warn!(
                    "[intercept] task {} ephemeral resume: failed to load known size: {e}",
                    params.task_id
                ),
            }
        }
    }
    // 一次性/防探测链接（扩展未验证 hint / 插件 ephemeral）、非 GET 请求或重写后命中 ExitPinned：
    // 收紧为 SingleShot 单路径，清空备选出口，确保不并发探测、不跨出口试探、首连接永久保活。
    let rewritten_host = crate::conn_policy::extract_host(&params.url);
    let is_unverified_hint =
        params.hint_file_size < 0 || (params.hint_file_size > 0 && !params.range_verified);
    let is_exit_pinned = rewritten_host
        .as_deref()
        .is_some_and(crate::route_health::exit_pinned_active);
    if (is_unverified_hint || !params.spec.is_get_like() || is_exit_pinned)
        && let Some(ctx) = params.auto_proxy.as_ref()
        && (ctx.replay_safety != crate::auto_proxy::UrlReplaySafety::SingleShot
            || !ctx.alternates.is_empty())
    {
        params.auto_proxy = Some(Arc::new(crate::auto_proxy::AutoProxyCtx {
            host: rewritten_host.unwrap_or_else(|| ctx.host.clone()),
            user_agent: ctx.user_agent.clone(),
            start_route: ctx.start_route,
            start_prior_bps: ctx.start_prior_bps,
            start_label: ctx.start_label,
            alternates: Vec::new(),
            replay_safety: crate::auto_proxy::UrlReplaySafety::SingleShot,
        }));
    }
    Ok(())
}

/// 运行一轮下载并恰好交回一次结束回执；panic 按失败收尾。
pub(super) async fn run_http_family_task(run: HttpFamilyRun) {
    let task_id = run.params.task_id.clone();
    let generation = run.spawn_gen;
    let done_tx = run.done_tx.clone();
    let checksum_claim = run.checksum_prelude.clone();
    let phase = match std::panic::AssertUnwindSafe(run_http_family(run))
        .catch_unwind()
        .await
    {
        Ok(phase) => phase,
        Err(panic_info) => TaskDonePhase::Finished(worker_panicked(&task_id, &panic_info)),
    };
    finish_worker_reservation(checksum_claim.as_ref()).await;
    send_task_done(
        &done_tx,
        TaskDone {
            task_id,
            generation,
            phase,
        },
    )
    .await;
}

/// 上次已落名、收尾时被强杀的成品：不重下，直接接着收尾。
async fn finish_landed(
    mut params: crate::job::DownloadParams,
    protocol: DownloadProtocol,
    landed: crate::landed_output::Landed,
) -> WorkerOutcome {
    use crate::url_kind::ProtocolKind;
    log_info!(
        "[manager] task {} resumes finishing '{}'",
        params.task_id,
        landed.path.display()
    );
    let protocol = match protocol {
        DownloadProtocol::Ftp => ProtocolKind::Ftp,
        DownloadProtocol::Hls => ProtocolKind::Hls,
        DownloadProtocol::Dash => ProtocolKind::Dash,
        _ => ProtocolKind::Http,
    };
    // 收尾按任务行找成品；落名时改过的名字可能还没写进去。
    if let Err(error) = params
        .db
        .update_task_file_info(&params.task_id, &landed.name, landed.total)
        .await
    {
        return WorkerOutcome::failed(format!("database error: {error}"));
    }
    crate::landed_output::note(&params, &landed.path).await;
    params.file_name.clone_from(&landed.name);
    let path = crate::publication::ReusePublication::lock(&params.db)
        .await
        .protect_intermediate(landed.path);
    let result = async {
        let (total, path) = if matches!(protocol, ProtocolKind::Hls) {
            let (size, path) = hls_downloader::finish_landed(&params, path, landed.size).await?;
            (
                if size == landed.size {
                    landed.total
                } else {
                    size
                },
                path,
            )
        } else {
            (landed.total, path)
        };
        let name = crate::path_guard::file_name(&path)?.to_owned();
        let replaced =
            crate::category_route::finalize_output(&params, protocol, Some(path)).await?;
        Ok::<_, crate::error::DownloadError>(replaced.unwrap_or((name, total)))
    };
    match result.await {
        Ok((name, total)) => WorkerOutcome::completed(params.task_id, total, name),
        Err(error) => WorkerOutcome::from_transfer_error(&error),
    }
}

pub(super) async fn run_http_family(run: HttpFamilyRun) -> TaskDonePhase {
    let HttpFamilyRun {
        params,
        active_identity,
        protocol,
        verify_hls_source,
        mut hls_discard,
        html_only,
        fresh_download,
        mut prelude,
        reserved_set,
        checksum_prelude,
        hls_http_fallback,
        done_tx,
        spawn_gen,
        default_save_dir,
        file_hash_gate,
        record_sha256,
        resolver_patch,
        pac_routing,
    } = run;
    let task_id = params.task_id.clone();
    let use_ed2k = protocol == DownloadProtocol::Ed2k;
    let mut params = params;
    if params.unattended {
        let delivery = async {
            recover_offline_audio(&params.db, &task_id).await?;
            Ok::<_, crate::error::DownloadError>(params.db.load_offline_delivery(&task_id).await?)
        }
        .await;
        match delivery {
            Ok(sources) => {
                params.spec.offline_delivery = (!sources.is_empty()).then(|| Arc::from(sources));
            }
            Err(error) => {
                return TaskDonePhase::Finished(WorkerOutcome::failed(error.to_string()));
            }
        }
    }
    // 拦截阶段的插件请求跟随任务出口（Prepare 用起跑出口；改道 / PAC 后再同步一次）。
    crate::intercept::sync_egress(&params);
    if !html_only && !use_ed2k {
        match crate::landed_output::find(&params).await {
            Ok(Some(landed)) => {
                return TaskDonePhase::Finished(finish_landed(params, protocol, landed).await);
            }
            Ok(None) => {}
            Err(error) => {
                return TaskDonePhase::Finished(WorkerOutcome::from_transfer_error(&error));
            }
        }
    }
    // HTML saves replay the stored request, without resolver or Prepare patches.
    if !html_only
        && !use_ed2k
        && let Err(message) = prepare_request(
            &mut params,
            prelude,
            protocol,
            resolver_patch,
            active_identity.as_deref(),
        )
        .await
    {
        return TaskDonePhase::Finished(WorkerOutcome::failed(message));
    }
    if html_only {
        if !reqwest::Url::parse(&params.url)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
            || !crate::http_exchange::filename_looks_like_html(&params.file_name)
        {
            return TaskDonePhase::Finished(WorkerOutcome::failed(
                "saving a web page requires an HTTP(S) URL and an HTML file name",
            ));
        }
        // Fetch a fresh, full response. Old sizes and ranges do not describe this page.
        params.hint_file_size = -1;
        params.segment_count = 1;
        params.range_verified = false;
        params.is_resume = false;
    }
    // 系统 PAC：在 resolver 补丁定下最终链接之后、任何网络请求之前修正出口。
    // 被取消时直接放行，由下载器在自己的取消检查点走正常终态。
    // 站点规则：最终链接若命中另一条规则则整体改道，此时出口已由规则决定，不再套 PAC。
    let rule_decided = !use_ed2k && crate::rule_route::apply(&mut params).await;
    let pac_proxy = if use_ed2k || rule_decided {
        None
    } else {
        let cancel = params.cancel_token.clone();
        tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            used = crate::pac_route::apply(&mut params, pac_routing) => used,
        }
    };
    crate::intercept::sync_egress(&params);
    let mut allow_reuse = protocol == DownloadProtocol::Http
        && hls_discard.is_none()
        && !html_only
        && !fresh_download
        && params.audio_url.is_none()
        && params.spec.method == reqwest::Method::GET
        && params.spec.body.is_none()
        && !crate::intercept::wants(
            params.interceptor.as_ref(),
            crate::intercept_port::InterceptStage::Finalize,
        );
    if allow_reuse {
        allow_reuse = match params.db.can_search_reuse(&task_id).await {
            Ok(eligible) => eligible,
            Err(error) => {
                tracing::warn!(%error, "could not read file-exists decision for SHA-256 reuse");
                false
            }
        };
    }
    let starting = prelude.is_some();
    let mut hls_root = hls_downloader::RootRequest::Fetch(active_identity.as_ref());
    let start = async {
        if verify_hls_source {
            params.hint_file_size = 0;
            match hls_downloader::RootRequest::replacement(&mut params, active_identity.as_ref())
                .await
            {
                Ok(Some(root)) => hls_root = root,
                Ok(None) => {
                    hls_discard = None;
                    if let Some(ctx) = &mut prelude {
                        ctx.protocol = DownloadProtocol::Http;
                    }
                }
                Err(crate::error::DownloadError::Cancelled) => return StartPrelude::Cancelled,
                Err(error) => return StartPrelude::Failed { error },
            }
        }
        match prelude {
            Some(ctx) => {
                finalize_start_file_name(
                    &mut params,
                    &reserved_set,
                    ctx,
                    (fresh_download, &mut allow_reuse),
                    active_identity.as_deref(),
                    &mut hls_root,
                    (&done_tx, spawn_gen),
                )
                .await
            }
            None => StartPrelude::Proceed(None),
        }
    };
    let prelude = start.await;
    let mut reuse = None;
    if allow_reuse && matches!(&prelude, StartPrelude::Proceed(_)) {
        let digest = (!params.checksum.is_empty())
            .then(|| content_reuse::expected_sha256(&params.checksum))
            .flatten();
        let size_hint = u64::try_from(params.hint_file_size)
            .ok()
            .filter(|&size| size > 0);
        let probe_checksum = digest.filter(|_| size_hint.is_none() && starting);
        let session = crate::content_reuse::ReuseSession {
            backend: Box::new(content_reuse::ActorReuse {
                default_dir: default_save_dir,
                gate: file_hash_gate,
                done_tx: done_tx.clone(),
                generation: spawn_gen,
                reservation: match &prelude {
                    StartPrelude::Proceed(Some(lease)) => Some(lease.path.clone()),
                    _ => None,
                },
            }),
            checked_header: std::sync::atomic::AtomicBool::new(
                !starting || (!params.checksum.is_empty() && probe_checksum.is_none()),
            ),
            probe_checksum: probe_checksum.map(str::to_owned),
            record_sha256,
        };
        if starting && let Some(digest) = digest {
            match session
                .try_reuse(
                    &params.db,
                    &task_id,
                    &params.cancel_token,
                    digest,
                    size_hint,
                )
                .await
            {
                Ok(Some(output)) => {
                    return TaskDonePhase::Finished(adopted(
                        &task_id,
                        output.size,
                        output.file_name,
                        output.save_dir,
                        false,
                    ));
                }
                Ok(None) => {}
                Err(error) => {
                    return TaskDonePhase::Finished(WorkerOutcome::failed(error.to_string()));
                }
            }
        }
        reuse = Some(session);
    }
    let outcome = match prelude {
        StartPrelude::Cancelled => WorkerOutcome::Cancelled,
        StartPrelude::Failed { error } => {
            crate::logger::report_error("download-manager", "finalize start file name", &error);
            WorkerOutcome::failed(error.to_string())
        }
        StartPrelude::AdoptedExisting(output) => adopted(
            &task_id,
            output.size,
            output.file_name,
            output.save_dir,
            false,
        ),
        StartPrelude::SkipExisting { size } => {
            if params.cancel_token.is_cancelled() {
                WorkerOutcome::Cancelled
            } else {
                skip_existing(&params, size)
            }
        }
        StartPrelude::AwaitDecision(conflict) => {
            // 挂起期间不占着单 GET 探测保留的响应连接；答复后任务重新启动、重新探测。
            params.preprobed = None;
            // 让出并发槽后在同一 task 内等待答复；暂停/删除经取消令牌打断等待。
            if !send_task_done(
                &done_tx,
                TaskDone {
                    task_id: task_id.clone(),
                    generation: spawn_gen,
                    phase: TaskDonePhase::AwaitingDecision,
                },
            )
            .await
            {
                return TaskDonePhase::Finished(WorkerOutcome::Cancelled);
            }
            let answer = tokio::select! {
                _ = params.cancel_token.cancelled() => None,
                outcome = params
                    .selector
                    .select_file_exists(&task_id, &conflict, FILE_EXISTS_PROMPT_TIMEOUT) => Some(outcome),
            };
            return match answer {
                Some(outcome) if !params.cancel_token.is_cancelled() => {
                    use crate::selection::{FileExistsChoice, SelectionOutcome};
                    let choice = match outcome {
                        SelectionOutcome::UserChose(choice) => choice,
                        SelectionOutcome::TimedOutDefaulted(_)
                        | SelectionOutcome::NoSelectorConfigured(_) => FileExistsChoice::Rename,
                    };
                    TaskDonePhase::DecisionReady(choice)
                }
                _ => TaskDonePhase::Finished(WorkerOutcome::Cancelled),
            };
        }
        StartPrelude::Proceed(new_reservation) => {
            let mut reservation = new_reservation.and_then(|reservation| {
                claim_worker_reservation(checksum_prelude.as_ref(), reservation, hls_http_fallback)
            });
            let outcome = if protocol == DownloadProtocol::Ftp {
                ftp_downloader::run_ftp_download(params).await
            } else if let Some(discard) = &hls_discard {
                match hls_downloader::run_hls_download_with_root(params, discard, hls_root).await {
                    Ok(outcome) => outcome,
                    Err(mut fallback_params) => {
                        if let Some(identity) = active_identity.as_deref() {
                            identity
                                .publish_spec(&fallback_params.spec, Some(&fallback_params.url));
                        }
                        match reserve_non_hls_file_name(&mut fallback_params, &reserved_set).await {
                            Ok(fallback_reservation) => {
                                reservation = claim_worker_reservation(
                                    checksum_prelude.as_ref(),
                                    fallback_reservation,
                                    true,
                                );
                                downloader::run_http_download(
                                    *fallback_params,
                                    false,
                                    None,
                                    active_identity.as_ref(),
                                )
                                .await
                            }
                            Err(error) => WorkerOutcome::failed(format!(
                                "reserve HTTP fallback file name: {error}"
                            )),
                        }
                    }
                }
            } else if protocol == DownloadProtocol::Dash && !hls_http_fallback {
                dash_downloader::run_dash_download_with_identity(params, active_identity.as_ref())
                    .await
            } else if use_ed2k {
                #[cfg(feature = "ed2k")]
                {
                    crate::ed2k::run_ed2k_download(params).await
                }
                // 无 eD2K 后端：明确失败，绝不把 ed2k:// 当 HTTP 链接去请求。
                #[cfg(not(feature = "ed2k"))]
                {
                    drop(params);
                    WorkerOutcome::failed(super::UNSUPPORTED_PROTOCOL_MESSAGE)
                }
            } else {
                downloader::run_http_download(params, html_only, reuse, active_identity.as_ref())
                    .await
            };
            if let (Some(used), Some(message)) = (&pac_proxy, outcome.failure_message()) {
                crate::pac_route::report_failure(&task_id, message, used);
            }
            drop(reservation);
            outcome
        }
    };
    TaskDonePhase::Finished(outcome)
}
