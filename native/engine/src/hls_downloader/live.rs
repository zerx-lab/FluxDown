//! 直播录制：轮询播放列表、逐段落盘与结束判定。

use super::audio::AUDIO_TRACK_MAX_CONCURRENCY;
use super::audio::AudioTrack;
use super::audio::mux_video_audio;
use super::begin_hls_transfer;
use super::packaging::MuxFailure;
use super::packaging::MuxPair;
use super::packaging::convert_single;
use super::playlist::FetchedPlaylist;
use super::playlist::HlsSegment;
use super::playlist::M3u8Content;
use super::playlist::has_no_segments;
use super::playlist::reject_not_hls;
use super::playlist::retain_separate_audio;
use super::record_task_warning;
use super::segment::HlsRequestCtx;
use super::segment::KeyCache;
use super::segment::MAX_RETRIES;
use super::segment::MapKey;
use super::segment::RETRY_BASE_DELAY;
use super::segment::RequestFailure;
use super::segment::SegmentMeter;
use super::segment::SegmentShared;
use super::segment::audio_resume_key;
use super::segment::download_and_decrypt_segment;
use super::segment::download_segment_with_retry;
use super::segment::segment_items;
use super::segment::selected_segment_jobs;
use super::segment::should_write_init;
use super::send_output_frame;
use super::transfer::MAX_HLS_CONCURRENCY;
use super::transfer::ProgressSource;
use super::transfer::spawn_progress_sampler;
use super::transfer::{hls_concurrency, hls_runtime};
use super::write_failure;
use super::{Control, FinalizeInput, HlsOutput, Track, journal, live_resume};
use crate::downloader::DB_SAVE_INTERVAL_SECS;
use crate::error::DownloadError;
use crate::events::EventSink;
use crate::http_exchange::DownloadSpec;
use crate::intercept::ActivityNotes;
use crate::intercept::cap_connections;
use crate::intercept::ctx::SegmentTrack;
use crate::intercept::ctx::SegmentsHeader;
use crate::intercept::ctx::TaskCtx;
use crate::intercept::drive::SegmentDecision;
use crate::intercept::drive::run_segments;
use crate::intercept::wants;
use crate::intercept_port::InterceptStage;
use crate::intercept_port::TaskInterceptor;
use crate::job::DownloadParams;
use crate::job::ProgressUpdate;
use crate::logger::log_info;
use crate::media_output::sibling_avoid;
use crate::output;
use crate::output::claim_output_name_locked;
use crate::publication::ReusePublication;
use crate::url_kind::ProtocolKind;
use futures_util::StreamExt;
use reqwest::Client;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicI64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// 点播下载与直播录制共用的收尾:音轨 mux → 占名改名 → TS→MP4 remux,返回大小与受保护的成品路径。
///
/// 调用方必须已 flush 并关闭视频 temp 文件。`cancel` 只约束 ffmpeg mux / remux:
/// 点播沿用任务令牌(暂停/取消时保留 temp 供续传);直播被用户停止时任务令牌已
/// 取消,调用方传入独立令牌,使已录内容仍能定稿。
pub(super) async fn finalize_recording(
    p: &DownloadParams,
    input: FinalizeInput,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(i64, Arc<Path>), DownloadError> {
    let started = std::time::Instant::now();
    let result = finalize_recording_inner(p, input, cancel).await;
    tracing::info!(
        task_id = %p.task_id,
        outcome = match &result {
            Ok(_) => "completed",
            Err(DownloadError::Cancelled) => "cancelled",
            Err(_) => "failed",
        },
        elapsed_ms = started.elapsed().as_millis() as u64,
        "HLS recording finalization finished"
    );
    result
}

pub(super) async fn finalize_recording_inner(
    p: &DownloadParams,
    input: FinalizeInput,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(i64, Arc<Path>), DownloadError> {
    if input.resume_key.is_none() {
        return finalize_sealed_recording(p, input, cancel).await;
    }
    use crate::media_output::{StageInput, StageOutcome};
    use crate::media_plan::{OutputPlan, SourceFormat};

    let FinalizeInput {
        temp_path,
        dest_path,
        save_dir,
        audio_temp_path,
        ffmpeg,
        actual_name,
        resume_key: resume_seg_key,
        is_fmp4,
        downloaded_bytes,
        audio_bytes,
    } = input;

    let resume_seg_key = resume_seg_key.ok_or_else(live_resume::conflict)?;
    let _local_work = crate::transfer_activity::LocalWorkGuard::new(p.sink.clone());

    // Save final progress
    let total_written = downloaded_bytes + audio_bytes;
    p.db.update_task_progress(&p.task_id, total_written).await?;

    // fMP4/CMAF(#682):`.ts` 临时文件里装的已是分片 MP4;经典 HLS 认不出时按 TS 处理
    // (如 packed audio,转封装失败会原样保留 `.ts`)。
    let source = if is_fmp4 {
        SourceFormat::Mp4
    } else {
        match SourceFormat::sniff(&temp_path).await {
            SourceFormat::Unknown => SourceFormat::Ts,
            sniffed => sniffed,
        }
    };
    let global = OutputPlan::load(&p.db).await;
    let avoid = sibling_avoid(p).await;

    // 插件 remux 阶段:暂停/取消时 temp 与续传检查点原样保留。
    let stage_cancel = cancel.child_token();
    let stage = crate::media_output::plugin_stage(
        p,
        StageInput {
            protocol: crate::url_kind::ProtocolKind::Hls,
            save_dir: &save_dir,
            video: &temp_path,
            audio: audio_temp_path.as_deref(),
            source,
            file_name: &actual_name,
            total_bytes: total_written,
            ffmpeg_available: ffmpeg.is_some(),
        },
        &global,
        &stage_cancel,
    );
    let (plan, workspace) =
        match crate::media_output::abandon_on_shutdown(&p.db, &stage_cancel, stage).await {
            // 只有停机会走到这里：不等插件，按全局方案定稿。
            Err(DownloadError::Cancelled) if !cancel.is_cancelled() => (global.clone(), None),
            Err(error) => return Err(error),
            Ok(StageOutcome::Plan { plan, workspace }) => (plan, workspace),
            Ok(StageOutcome::Product(product)) => {
                let (path, size) =
                    crate::media_output::adopt_product(p, &save_dir, product, None, &avoid).await?;
                discard_recording_temps(
                    p,
                    &temp_path,
                    audio_temp_path.as_deref(),
                    Some(&resume_seg_key),
                )
                .await;
                send_output_frame(p, &path, size).await;
                return Ok((size, path));
            }
        };

    // 独立音轨:两份 temp 按输出方案直接 ffmpeg 封装,产物取代 .ts 输出。封装过程中
    // 暂停/取消时 temp 与两个续传检查点原样保留,恢复后只需重做封装。
    let mut separate_audio = None;
    if let Some(audio_temp) = audio_temp_path.as_deref()
        && let Some(ffmpeg_bin) = ffmpeg.as_deref()
    {
        let steps = crate::media_output::plan_steps(&plan, &global, source, true, true);
        match mux_video_audio(
            p,
            MuxPair {
                video_temp: &temp_path,
                audio_temp,
                actual_name: &actual_name,
                expected_bytes: total_written,
                ffmpeg: ffmpeg_bin,
                steps: &steps,
                workspace: workspace.as_ref(),
                video_resume_key: Some(&resume_seg_key),
                avoid: &avoid,
            },
            cancel,
        )
        .await
        {
            Ok((muxed_path, muxed_size)) => {
                log_info!(
                    "[hls-download] task {} video+audio muxed into {}",
                    p.task_id,
                    muxed_path.display()
                );
                send_output_frame(p, &muxed_path, muxed_size).await;
                return Ok((muxed_size, muxed_path));
            }
            Err(MuxFailure::Fatal(error)) => return Err(error),
            Err(MuxFailure::Unmerged(error)) => separate_audio = Some((audio_temp, error)),
        }
    } else if let Some(audio_temp) = audio_temp_path.as_deref() {
        // 录制期间还有 ffmpeg、恢复时没有了:音轨另存,不能悄悄丢掉。
        let missing = DownloadError::Other("ffmpeg is unavailable".into());
        separate_audio = Some((audio_temp, missing));
    }

    // 各轨全部落盘后才开始发布：失败时 temp 与检查点都在，重试只需重新收尾。
    output::sync_output(&temp_path)
        .await
        .map_err(write_failure)?;
    if let Some((audio_temp, _)) = &separate_audio {
        output::sync_output(audio_temp)
            .await
            .map_err(write_failure)?;
    }

    // 完成期占名:与 HTTP/ED2K 相同的 create_new 不覆盖语义。原名被占用时
    // dedup 换名(overwrite 策略只对原名删除旧文件),并把最终文件名写回 DB。
    let (chosen, dest_path) = {
        let publication = ReusePublication::lock(&p.db).await;
        let chosen = claim_output_name_locked(
            &publication,
            &temp_path,
            &save_dir,
            &actual_name,
            &p.overwrite,
            &avoid,
            separate_audio.is_some(),
        )
        .await
        .map_err(|e| {
            DownloadError::Other(format!(
                "failed to rename {} -> {}: {}",
                temp_path.display(),
                dest_path.display(),
                e
            ))
        })?;
        let path = if chosen == actual_name {
            dest_path
        } else {
            save_dir.join(&chosen)
        };
        if chosen != actual_name
            && let Err(error) = p.db.set_task_file_name(&p.task_id, &chosen).await
        {
            if let Err(rollback) = crate::output::claim_rename(&path, &temp_path).await {
                crate::logger::report_error(
                    "hls-download",
                    "roll back output publication",
                    &rollback,
                );
            }
            return Err(error.into());
        }
        // The actual TS name may differ from the startup reservation, and
        // resumed recordings need not have one at all. Protect only this
        // path while remux is in progress, not unrelated reuse candidates.
        (chosen, publication.protect_intermediate(path))
    };
    if let Err(error) = p.db.delete_config(&resume_seg_key).await {
        crate::logger::report_warning("hls-download", "remove_checkpoint", &error);
    }
    if chosen != actual_name {
        log_info!(
            "[hls-download] task {} destination '{}' is taken; finalized as '{}'",
            p.task_id,
            actual_name,
            chosen
        );
        if p.progress_tx
            .send(ProgressUpdate {
                task_id: p.task_id.clone(),
                downloaded_bytes,
                // 录制已结束,改名帧上的字节就是待定稿产物的实际大小,不能退回「未知」。
                total_bytes: downloaded_bytes,
                status: 1,
                error_message: String::new(),
                file_name: chosen.clone(),
                segment_details: None,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("download progress receiver closed");
        }
    }

    log_info!(
        "[hls-download] task {} renamed {} -> {}",
        p.task_id,
        temp_path.display(),
        dest_path.display()
    );

    // 单轨按输出方案转封装(默认 TS→MP4:ffmpeg 流复制,否则流式重封装;fMP4 只改名)。
    // 转封装失败、产物落盘失败或取消都保留 `.ts` 并按原名完成。
    let steps = crate::media_output::plan_steps(&plan, &global, source, false, ffmpeg.is_some());
    if let Some((out_size, path)) = remux_published(
        p,
        &dest_path,
        &steps,
        (workspace.as_ref(), ffmpeg.as_deref()),
        cancel,
        separate_audio.is_some(),
        &avoid,
        downloaded_bytes,
    )
    .await
    {
        if let Some((audio_temp, error)) = separate_audio {
            retain_separate_audio(p, audio_temp, &path, &avoid, error, true).await?;
        }
        return Ok((out_size, path));
    }

    if let Some((audio_temp, error)) = separate_audio {
        retain_separate_audio(p, audio_temp, &dest_path, &avoid, error, true).await?;
    }
    Ok((downloaded_bytes, dest_path))
}

async fn finalize_sealed_recording(
    p: &DownloadParams,
    input: FinalizeInput,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(i64, Arc<Path>), DownloadError> {
    use crate::media_output::{StageInput, StageOutcome};
    use crate::media_plan::{OutputPlan, SourceFormat};

    let FinalizeInput {
        temp_path,
        dest_path,
        save_dir,
        audio_temp_path,
        ffmpeg,
        actual_name,
        resume_key: resume_seg_key,
        is_fmp4,
        downloaded_bytes,
        audio_bytes,
    } = input;

    let _local_work = crate::transfer_activity::LocalWorkGuard::new(p.sink.clone());

    // Save final progress
    let total_written = downloaded_bytes
        .checked_add(audio_bytes)
        .ok_or_else(live_resume::conflict)?;
    p.db.update_task_progress(&p.task_id, total_written).await?;

    // fMP4/CMAF(#682):`.ts` 临时文件里装的已是分片 MP4;经典 HLS 认不出时按 TS 处理
    // (如 packed audio,转封装失败会原样保留 `.ts`)。
    let source = if is_fmp4 {
        SourceFormat::Mp4
    } else {
        match SourceFormat::sniff(&temp_path).await {
            SourceFormat::Unknown => SourceFormat::Ts,
            sniffed => sniffed,
        }
    };
    let global = OutputPlan::load(&p.db).await;
    let avoid = sibling_avoid(p).await;

    // 插件 remux 阶段:暂停/取消时 temp 与续传检查点原样保留。
    let stage_cancel = cancel.child_token();
    let stage = crate::media_output::plugin_stage(
        p,
        StageInput {
            protocol: crate::url_kind::ProtocolKind::Hls,
            save_dir: &save_dir,
            video: &temp_path,
            audio: audio_temp_path.as_deref(),
            source,
            file_name: &actual_name,
            total_bytes: total_written,
            ffmpeg_available: ffmpeg.is_some(),
        },
        &global,
        &stage_cancel,
    );
    let (plan, workspace) =
        match crate::media_output::abandon_on_shutdown(&p.db, &stage_cancel, stage).await {
            Err(DownloadError::Cancelled) if !cancel.is_cancelled() => (global.clone(), None),
            Err(error) => return Err(error),
            Ok(StageOutcome::Plan { plan, workspace }) => (plan, workspace),
            Ok(StageOutcome::Product(product)) => {
                let (path, size) =
                    crate::media_output::adopt_product(p, &save_dir, product, None, &avoid).await?;
                discard_recording_temps(
                    p,
                    &temp_path,
                    audio_temp_path.as_deref(),
                    resume_seg_key.as_deref(),
                )
                .await;
                send_output_frame(p, &path, size).await;
                return Ok((size, path));
            }
        };

    // 独立音轨:两份 temp 按输出方案直接 ffmpeg 封装,产物取代 .ts 输出。封装过程中
    // 暂停/取消时 temp 与两个续传检查点原样保留,恢复后只需重做封装。
    let mut separate_audio = None;
    if let Some(audio_temp) = audio_temp_path.as_deref()
        && let Some(ffmpeg_bin) = ffmpeg.as_deref()
    {
        let steps = crate::media_output::plan_steps(&plan, &global, source, true, true);
        match mux_video_audio(
            p,
            MuxPair {
                video_temp: &temp_path,
                audio_temp,
                actual_name: &actual_name,
                expected_bytes: total_written,
                ffmpeg: ffmpeg_bin,
                steps: &steps,
                workspace: workspace.as_ref(),
                video_resume_key: resume_seg_key.as_deref(),
                avoid: &avoid,
            },
            cancel,
        )
        .await
        {
            Ok((muxed_path, muxed_size)) => {
                log_info!(
                    "[hls-download] task {} video+audio muxed into {}",
                    p.task_id,
                    muxed_path.display()
                );
                send_output_frame(p, &muxed_path, muxed_size).await;
                return Ok((muxed_size, muxed_path));
            }
            Err(MuxFailure::Fatal(error)) => return Err(error),
            Err(MuxFailure::Unmerged(error)) => separate_audio = Some((audio_temp, error)),
        }
    } else if let Some(audio_temp) = audio_temp_path.as_deref() {
        separate_audio = Some((
            audio_temp,
            DownloadError::Other("ffmpeg is unavailable".into()),
        ));
    }

    // A separately published raw track must also satisfy the main output barrier.
    output::sync_output(&temp_path)
        .await
        .map_err(write_failure)?;
    if let Some((audio_temp, _)) = &separate_audio {
        output::sync_output(audio_temp)
            .await
            .map_err(write_failure)?;
    }

    // 完成期占名:与 HTTP/ED2K 相同的 create_new 不覆盖语义。原名被占用时
    // dedup 换名(overwrite 策略只对原名删除旧文件),并把最终文件名写回 DB。
    let (chosen, dest_path) = {
        let publication = ReusePublication::lock(&p.db).await;
        let chosen = claim_output_name_locked(
            &publication,
            &temp_path,
            &save_dir,
            &actual_name,
            &p.overwrite,
            &avoid,
            separate_audio.is_some(),
        )
        .await
        .map_err(|e| {
            DownloadError::Other(format!(
                "failed to rename {} -> {}: {}",
                temp_path.display(),
                dest_path.display(),
                e
            ))
        })?;
        let path = if chosen == actual_name {
            dest_path
        } else {
            save_dir.join(&chosen)
        };
        if chosen != actual_name
            && let Err(error) = p.db.set_task_file_name(&p.task_id, &chosen).await
        {
            if let Err(rollback) = crate::output::claim_rename(&path, &temp_path).await {
                crate::logger::report_error(
                    "hls-download",
                    "roll back output publication",
                    &rollback,
                );
            }
            return Err(error.into());
        }
        // The actual TS name may differ from the startup reservation, and
        // resumed recordings need not have one at all. Protect only this
        // path while remux is in progress, not unrelated reuse candidates.
        (chosen, publication.protect_intermediate(path))
    };
    if let Some(key) = &resume_seg_key
        && let Err(error) = p.db.delete_config(key).await
    {
        crate::logger::report_warning("hls-download", "remove_checkpoint", &error);
    }
    if chosen != actual_name {
        log_info!(
            "[hls-download] task {} destination '{}' is taken; finalized as '{}'",
            p.task_id,
            actual_name,
            chosen
        );
        if p.progress_tx
            .send(ProgressUpdate {
                task_id: p.task_id.clone(),
                downloaded_bytes,
                // 录制已结束,改名帧上的字节就是待定稿产物的实际大小,不能退回「未知」。
                total_bytes: downloaded_bytes,
                status: 1,
                error_message: String::new(),
                file_name: chosen.clone(),
                segment_details: None,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("download progress receiver closed");
        }
    }

    log_info!(
        "[hls-download] task {} renamed {} -> {}",
        p.task_id,
        temp_path.display(),
        dest_path.display()
    );

    // 单轨按输出方案转封装(默认 TS→MP4:ffmpeg 流复制,否则流式重封装;fMP4 只改名)。
    // 失败或取消都保留 `.ts` 并按原名完成。
    let steps = crate::media_output::plan_steps(&plan, &global, source, false, ffmpeg.is_some());
    if let Some(converted) = convert_single(
        p,
        &dest_path,
        &steps,
        (workspace.as_ref(), ffmpeg.as_deref()),
        cancel,
        separate_audio.is_some(),
        &avoid,
    )
    .await
    {
        let out_name = converted
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let out_size = tokio::fs::metadata(&converted.path)
            .await
            .ok()
            .and_then(|m| i64::try_from(m.len()).ok())
            .unwrap_or(downloaded_bytes);

        match p
            .db
            .update_task_file_info(&p.task_id, &out_name, out_size)
            .await
        {
            Ok(_) => {
                if !converted.moved_source
                    && let Err(error) = tokio::fs::remove_file(&dest_path).await
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
                }
                // 这里只更新最终文件名；外层持久化完成状态后才发终帧。
                send_output_frame(p, &converted.path, out_size).await;
                if let Some((audio_temp, error)) = separate_audio {
                    retain_separate_audio(
                        p,
                        audio_temp,
                        &converted.path,
                        &avoid,
                        error,
                        resume_seg_key.is_some(),
                    )
                    .await?;
                }
                return Ok((out_size, converted.path));
            }
            Err(e) => {
                log_info!(
                    "[hls] task {} DB update failed after remux: {}, reverting {}",
                    p.task_id,
                    e,
                    converted.path.display()
                );
                // 任务记录仍指向 .ts:delete_task 按 DB 文件名清理,转封装产物会成为孤儿。
                // 原样改名的产物改回原名,新产物直接移除。
                if converted.moved_source {
                    if let Err(error) = tokio::fs::rename(&converted.path, &dest_path).await {
                        crate::logger::report_warning(
                            "hls-download",
                            "restore_output_name",
                            &error,
                        );
                    }
                } else if let Err(error) = tokio::fs::remove_file(&converted.path).await
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
                }
            }
        }
    }

    if let Some((audio_temp, error)) = separate_audio {
        retain_separate_audio(
            p,
            audio_temp,
            &dest_path,
            &avoid,
            error,
            resume_seg_key.is_some(),
        )
        .await?;
    }
    Ok((downloaded_bytes, dest_path))
}

/// 转封装已落名的单轨成品并把新名字落库，返回 `(大小, 新路径)`；`None` = 保留原文件。
#[allow(clippy::too_many_arguments)]
async fn remux_published(
    p: &DownloadParams,
    dest_path: &Path,
    steps: &[crate::media_output::Step],
    tools: (
        Option<&Arc<crate::media_plan::RemuxWorkspace>>,
        Option<&Path>,
    ),
    cancel: &tokio_util::sync::CancellationToken,
    companion_audio: bool,
    avoid: &std::collections::HashSet<String>,
    downloaded_bytes: i64,
) -> Option<(i64, Arc<Path>)> {
    let converted =
        convert_single(p, dest_path, steps, tools, cancel, companion_audio, avoid).await?;
    let out_name = converted
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let out_size = tokio::fs::metadata(&converted.path)
        .await
        .ok()
        .and_then(|m| i64::try_from(m.len()).ok())
        .unwrap_or(downloaded_bytes);

    match p
        .db
        .update_task_file_info(&p.task_id, &out_name, out_size)
        .await
    {
        Ok(_) => {
            // 独立音轨还没发布时不能记：恢复只会接着收尾这一个文件。
            if !companion_audio {
                crate::landed_output::note(p, &converted.path).await;
            }
            if !converted.moved_source
                && let Err(error) = tokio::fs::remove_file(dest_path).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
            }
            // 这里只更新最终文件名；外层持久化完成状态后才发终帧。
            send_output_frame(p, &converted.path, out_size).await;
            return Some((out_size, converted.path));
        }
        Err(e) => {
            log_info!(
                "[hls] task {} DB update failed after remux: {}, reverting {}",
                p.task_id,
                e,
                converted.path.display()
            );
            // 任务记录仍指向 .ts:delete_task 按 DB 文件名清理,转封装产物会成为孤儿。
            // 原样改名的产物改回原名,新产物直接移除。
            if converted.moved_source {
                if let Err(error) = tokio::fs::rename(&converted.path, dest_path).await {
                    crate::logger::report_warning("hls-download", "restore_output_name", &error);
                }
            } else if let Err(error) = tokio::fs::remove_file(&converted.path).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
            }
        }
    }
    None
}

/// 上次落名后、转封装完成前被强杀：补做转封装。带独立音轨的成品保持原样。
pub(crate) async fn finish_landed(
    p: &DownloadParams,
    landed: Arc<Path>,
    size: i64,
) -> Result<(i64, Arc<Path>), DownloadError> {
    use crate::media_plan::{OutputPlan, SourceFormat};

    if !p.db.load_task_artifacts(&p.task_id).await?.is_empty() {
        return Ok((size, landed));
    }
    let sniffed = SourceFormat::sniff(&landed).await;
    // 不叫 `.ts` 也不是 TS 内容：已经转过，再转会多出「(1)」或改掉插件选的格式。
    // 用户给未完成的任务改过名时，TS 内容也可能叫 `.mp4`，仍要补转。
    if sniffed != SourceFormat::Ts && landed.extension().is_none_or(|ext| ext != "ts") {
        return Ok((size, landed));
    }
    let source = match sniffed {
        SourceFormat::Unknown => SourceFormat::Ts,
        known => known,
    };
    let global = OutputPlan::load(&p.db).await;
    let candidate = crate::media_output::effective_ffmpeg(p);
    let ffmpeg = crate::media_output::ffmpeg_usable(candidate)
        .await
        .then_some(candidate);
    let steps = crate::media_output::plan_steps(&global, &global, source, false, ffmpeg.is_some());
    let avoid = sibling_avoid(p).await;
    let cancel = &p.cancel_token;
    let remuxed = remux_published(
        p,
        &landed,
        &steps,
        (None, ffmpeg),
        cancel,
        false,
        &avoid,
        size,
    )
    .await;
    Ok(remuxed.unwrap_or((size, landed)))
}

/// 成品已定稿:删除视频 / 音轨 temp 与两个续传检查点。
pub(super) async fn discard_recording_temps(
    p: &DownloadParams,
    video_temp: &Path,
    audio_temp: Option<&Path>,
    video_resume_key: Option<&str>,
) {
    let Some(video_resume_key) = video_resume_key else {
        return;
    };
    if let Err(error) = tokio::fs::remove_file(video_temp).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
    }
    if let Some(audio_temp) = audio_temp
        && let Err(error) = output::remove_muxed_audio(&p.db, &p.task_id, audio_temp, true).await
    {
        crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
    }
    if let Err(error) = p.db.delete_config(video_resume_key).await {
        crate::logger::report_warning("hls-download", "remove_mux_checkpoint", &error);
    }
    if audio_temp.is_some()
        && let Err(error) = p.db.delete_config(&audio_resume_key(&p.task_id)).await
    {
        crate::logger::report_warning("hls-download", "remove_audio_checkpoint", &error);
    }
}

// ---------------------------------------------------------------------------
// 直播录制(播放列表无 EXT-X-ENDLIST)
// ---------------------------------------------------------------------------

/// 直播播放列表轮询间隔的上下限(秒):EXT-X-TARGETDURATION 夹在其间。
pub(super) const LIVE_POLL_MIN_SECS: u64 = 1;

pub(super) const LIVE_POLL_MAX_SECS: u64 = 10;

/// 一轮处理耗时已超过轮询间隔时,下次拉取前的最短等待,避免对源站连续猛拉。
pub(super) const LIVE_POLL_FLOOR: Duration = Duration::from_millis(250);

/// 视频轨因 EXT-X-ENDLIST 结束后,等待音轨拉完最后分片的宽限。
pub(super) const LIVE_AUDIO_GRACE: Duration = Duration::from_secs(30);

pub(super) fn live_poll_interval(target_duration: u64) -> Duration {
    Duration::from_secs(target_duration.clamp(LIVE_POLL_MIN_SECS, LIVE_POLL_MAX_SECS))
}

/// 某一时刻拉到的媒体播放列表快照。
pub(super) struct LivePlaylist {
    pub(super) segments: Vec<HlsSegment>,
    pub(super) media_sequence: u64,
    /// `false` = 已出现 EXT-X-ENDLIST,处理完本快照的新分片后录制结束。
    pub(super) live: bool,
    pub(super) target_duration: u64,
    /// 播放列表原文(`liveSegments` 上下文用)。
    pub(super) raw: bytes::Bytes,
}

impl LivePlaylist {
    pub(super) fn from_fetched(fetched: FetchedPlaylist) -> Result<Self, DownloadError> {
        match fetched.content {
            M3u8Content::Media {
                segments,
                media_sequence,
                live,
                target_duration,
                ..
            } => Ok(Self {
                segments,
                media_sequence,
                live,
                target_duration,
                raw: fetched.raw,
            }),
            M3u8Content::Master { .. } => Err(DownloadError::Other(
                "nested master playlist not supported".to_string(),
            )),
        }
    }
}

/// 一次轮询相对已录进度的分片取舍,见 [`plan_live_segments`]。
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LivePlan {
    /// 本快照中第一个需要下载的分片下标(此前的分片已录过)。
    pub(super) start_idx: usize,
    /// 已滚出播放列表窗口、永久错过的分片数(序号跳跃)。
    pub(super) missed: u64,
    /// 快照整体落后于已录进度(序号回退:源站重启,或 CDN 边缘返回了旧快照)。
    pub(super) regressed: bool,
}

/// 以"下一个期望序号"对账快照,保证按 media sequence 只追加新分片、不重复:
/// - 首次(`next_seq == None`)取整个当前窗口;
/// - 期望序号已被窗口滚过 → 记录错过的分片数,从窗口首段继续;
/// - 快照整体早于期望序号 → 标记回退,本轮不下载任何分片。
pub(super) fn plan_live_segments(
    next_seq: Option<u64>,
    media_sequence: u64,
    len: usize,
) -> LivePlan {
    let (covered, missed, regressed) =
        live_resume::live_window(next_seq, media_sequence, len as u64);
    LivePlan {
        // live_window bounds covered by the original slice length.
        start_idx: covered as usize,
        missed,
        regressed,
    }
}

/// 一条轨道独占一个写入端口；网络并发不改变写入顺序。
pub(super) struct LiveRun {
    /// 日志 / 活动里的轨道名("视频" / "音频")。
    pub(super) label: &'static str,
    pub(super) client: Client,
    /// 与本次运行其余请求共享的请求身份(含凭据刷新)。
    pub(super) spec: Arc<DownloadSpec>,
    /// 用户提交的清单 URL:Cookie 同源判定与凭据类请求头只属于它的源站。
    pub(super) header_origin_url: String,
    /// 本轨媒体播放列表 URL(每轮轮询重新拉取它)。
    pub(super) playlist_url: String,
    /// 已解析的首个快照。
    pub(super) playlist: LivePlaylist,
    /// 用户停止(暂停/取消)令牌:取消即"停止录制并保留已录内容"。
    pub(super) cancel: tokio_util::sync::CancellationToken,
    pub(super) task_id: String,
    pub(super) db: crate::db::Db,
    pub(super) sink: Arc<dyn EventSink>,
    pub(super) key_cache: KeyCache,
    /// 本次录制所有轨道共享的传输计量(测速与限速)。
    pub(super) meter: SegmentMeter,
    /// 本轨已落盘字节数,供进度采样器汇总。
    pub(super) written: Arc<AtomicI64>,
    pub(super) concurrency: usize,
    pub(super) temp: Track,
    /// `Some(另一轨字节数)`:本轨按 [`DB_SAVE_INTERVAL_SECS`] 把两轨合计字节数落库(视频轨负责)。
    pub(super) persist_with: Option<Arc<AtomicI64>>,
    /// 插件拦截器与 `liveSegments` 上下文所需的任务信息 / 轨道 / 活动记录。
    pub(super) interceptor: Arc<dyn TaskInterceptor>,
    pub(super) task: TaskCtx,
    pub(super) track: SegmentTrack,
    pub(super) notes: ActivityNotes,
}

/// 一条直播轨道录制结束的原因。
pub(super) enum LiveEnd {
    /// 播放列表出现 EXT-X-ENDLIST(流正常结束)。
    EndList,
    /// 用户暂停 / 取消。
    Stopped,
    /// 连续拉取播放列表或分片失败,放弃继续录制(附原因)。
    GaveUp(String),
}

pub(super) struct LiveOutcome {
    pub(super) bytes: i64,
    pub(super) units: u64,
    pub(super) end: LiveEnd,
}

/// 需要写入 `seg` 的 EXT-X-MAP init 段而缓存里没有时拉取并缓存(只保留最新一份)。
pub(super) async fn ensure_live_init(
    shared: &SegmentShared,
    seg: &HlsSegment,
    last_map: Option<&MapKey>,
    cache: &mut Option<(MapKey, Vec<u8>)>,
) -> Result<(), RequestFailure> {
    let Some(map) = &seg.map else {
        return Ok(());
    };
    let key: MapKey = (map.uri.clone(), map.byte_range);
    if !should_write_init(last_map, Some(&key)) || cache.as_ref().is_some_and(|(k, _)| *k == key) {
        return Ok(());
    }
    let data = download_segment_with_retry(
        &shared.client,
        &map.uri,
        map.byte_range,
        &shared.ctx(),
        &shared.cancel,
        &shared.task_id,
        usize::MAX,
        &shared.meter,
        &shared.db,
        shared.sink.as_ref(),
        None,
    )
    .await?;
    if data.is_empty() {
        return Err(RequestFailure::Fatal(DownloadError::Other(
            "Empty HLS initialization segment".into(),
        )));
    }
    *cache = Some((key, data));
    Ok(())
}

/// 重新拉取直播播放列表,按现有重试退避(`MAX_RETRIES` 次,指数延迟);用尽则放弃。
pub(super) async fn refetch_live_playlist(
    shared: &SegmentShared,
    root_ctx: &HlsRequestCtx<'_>,
    label: &str,
) -> Result<LivePlaylist, RequestFailure> {
    let mut attempts = 0u32;
    loop {
        let error = match root_ctx
            .fetch_small(&shared.client, &shared.playlist_url, &shared.cancel)
            .await
        {
            Ok(response) => match response.playlist().and_then(LivePlaylist::from_fetched) {
                Ok(playlist) => return Ok(playlist),
                // 已确认是直播的刷新偶尔收到网关 HTML / 非清单内容时，沿用
                // 拉取重试预算，耗尽后定稿已录内容；绝不退回普通 HTTP 下载。
                Err(error @ DownloadError::NotAnHlsPlaylist(_)) => reject_not_hls(error),
                // 源站重启或停播后会短暂返回没有分片的清单，同样重试后定稿。
                Err(error) if has_no_segments(&error) => error,
                // 语义上不支持的清单（如 EXT-X-SKIP）仍是致命错误。
                Err(error) => return Err(RequestFailure::Fatal(error)),
            },
            Err(RequestFailure::Retryable(error)) if !matches!(error, DownloadError::Cancelled) => {
                error
            }
            Err(error) => return Err(error),
        };
        attempts += 1;
        if attempts >= MAX_RETRIES {
            return Err(DownloadError::Other(format!(
                "HLS {label}直播播放列表连续 {MAX_RETRIES} 次拉取失败：{error}"
            ))
            .into());
        }
        log_info!(
            "[hls-download] task {} live {} playlist refresh attempt {}/{} failed: {}",
            shared.task_id,
            label,
            attempts,
            MAX_RETRIES,
            error
        );
        if let Err(journal_error) = crate::task_activity::record(
            &shared.db,
            shared.sink.as_ref(),
            &shared.task_id,
            "retry",
            format!(
                "HLS {label}直播播放列表第 {attempts}/{MAX_RETRIES} 次拉取失败，即将重试：{error}"
            ),
            None,
        )
        .await
        {
            crate::log_error!("[task-activity] failed to persist retry: {}", journal_error);
        }
        let delay = RETRY_BASE_DELAY * 2u32.saturating_pow(attempts - 1);
        tokio::select! {
            _ = shared.cancel.cancelled() => return Err(DownloadError::Cancelled.into()),
            _ = tokio::time::sleep(delay) => {}
        }
    }
}

/// 录制一条直播轨道直到:播放列表出现 EXT-X-ENDLIST、用户停止、或连续失败放弃。
///
/// 每一轮:对账快照 → 只下载序号 ≥ 期望序号的新分片(有界并发、按序号顺序落盘)→
/// 每段落盘后 flush 并写检查点 → 睡到下一个轮询点(只在任务运行期间轮询)→ 重新拉取
/// 播放列表。序号跳跃(分片滚出窗口)与单个分片下载失败都记 warning 后跳过,连续
/// `MAX_RETRIES` 个分片失败才放弃。格式、插件与持久化错误直接失败并保留可信前缀。
pub(super) async fn run_live_track(run: LiveRun) -> Result<LiveOutcome, DownloadError> {
    let LiveRun {
        label,
        client,
        spec,
        header_origin_url,
        playlist_url,
        playlist,
        cancel,
        task_id,
        db,
        sink,
        key_cache,
        meter,
        written,
        concurrency,
        mut temp,
        persist_with,
        interceptor,
        task,
        track,
        notes,
    } = run;
    written.store(temp.bytes(), Ordering::Relaxed);

    // 播放列表请求沿用首次解析时的上下文(以用户 URL 为源站基准)。
    let root_ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: &header_origin_url,
    };
    let shared = Arc::new(SegmentShared {
        client,
        spec: Arc::clone(&spec),
        playlist_url,
        header_origin_url: header_origin_url.clone(),
        cancel: cancel.clone(),
        task_id: task_id.clone(),
        key_cache,
        meter,
        db: db.clone(),
        sink: Arc::clone(&sink),
        // 直播没有总量可估。
        progress: None,
    });

    let mut playlist = playlist;
    let mut init_cache: Option<(MapKey, Vec<u8>)> = None;
    // 续传后磁盘上最后一份 init 段身份未知,保守地在首段前重写一份(重复 init 对播放器无害)。
    let mut last_map: Option<MapKey> = None;
    let mut regressions = 0u32;
    let mut failures = 0u32;
    // Exhausted requests are skipped for this run only. Until a later parent
    // commits, reopening the track must be able to retry the unavailable tail.
    let mut attempted_tail = None;
    let started = std::time::Instant::now();
    let mut last_db_save = started;

    let end = 'record: loop {
        let cycle_started = std::time::Instant::now();
        if cancel.is_cancelled() {
            break LiveEnd::Stopped;
        }

        let plan = plan_live_segments(
            attempted_tail.or_else(|| temp.next()),
            playlist.media_sequence,
            playlist.segments.len(),
        );
        if plan.regressed {
            regressions += 1;
            if regressions >= MAX_RETRIES || !playlist.live {
                // 不能把源站重启后复用的序号拼进旧检查点；连续回退
                // 或落后的 ENDLIST 视为流结束，封卷可信前缀并保留警告。
                break LiveEnd::GaveUp(format!(
                    "HLS {label}直播播放列表序号回退，无法确认是否为同一直播"
                ));
            }
        } else {
            regressions = 0;
        }
        if plan.missed > 0 {
            let first_missed = playlist.media_sequence - plan.missed;
            record_task_warning(
                &db,
                sink.as_ref(),
                &task_id,
                format!(
                    "HLS {label}直播播放列表序号跳跃：序号 {first_missed}–{} 共 {} 个分片已滚出播放列表，已跳过",
                    playlist.media_sequence - 1,
                    plan.missed
                ),
            )
            .await;
        }

        // 插件与 GAP 只影响请求；段的绝对序号和 AES IV 不变。
        let mut decision = SegmentDecision::default();
        let window_len = playlist.segments.len();
        if plan.start_idx < window_len && wants(interceptor.as_ref(), InterceptStage::LiveSegments)
        {
            let items = segment_items(
                &playlist.raw,
                &playlist.segments,
                plan.start_idx..window_len,
            );
            let (manifest_text, manifest_text_omitted) =
                crate::intercept::ctx::manifest_text(&playlist.raw);
            let header = SegmentsHeader {
                task: &task,
                format: "hls",
                track,
                playlist_url: shared.playlist_url.clone(),
                manifest_text,
                manifest_text_omitted,
                media_sequence: Some(playlist.media_sequence),
                target_duration: Some(playlist.target_duration as f64),
                period_index: None,
                representation_id: None,
            };
            decision = run_segments(
                interceptor.as_ref(),
                &notes,
                &cancel,
                InterceptStage::LiveSegments,
                &header,
                &items,
            )
            .await?;
        }
        let jobs = selected_segment_jobs(&playlist.segments, plan.start_idx, decision);
        // `buffered` 有界并发且按输入顺序产出,writer 因此按序号顺序落盘。每个 future 自带
        // 所有权(Arc + 分片任务),不借用循环局部变量。
        let mut results = std::pin::pin!(
            futures_util::stream::iter(jobs.into_iter().map(|job| {
                let shared = Arc::clone(&shared);
                async move {
                    let result = download_and_decrypt_segment(&shared, &job).await;
                    (job.idx, job.sequence, result)
                }
            }))
            .buffered(concurrency)
        );
        while let Some((seg_idx, sequence, result)) = results.next().await {
            let seg = &playlist.segments[seg_idx];
            let current_map: Option<MapKey> =
                seg.map.as_ref().map(|m| (m.uri.clone(), m.byte_range));

            let prepared = match result {
                // 空分片没有内容可写：像 GAP 一样只推进序号，由后续分片或本轮末尾提交。
                Ok(data) if data.is_empty() => {
                    failures = 0;
                    record_task_warning(
                        &db,
                        sink.as_ref(),
                        &task_id,
                        format!("HLS {label}直播分片（序号 {sequence}）内容为空，已跳过"),
                    )
                    .await;
                    continue;
                }
                Ok(data) => ensure_live_init(&shared, seg, last_map.as_ref(), &mut init_cache)
                    .await
                    .map(|()| data),
                Err(error) => Err(error),
            };
            let data = match prepared {
                Ok(data) => data,
                Err(RequestFailure::Fatal(error)) => return Err(error),
                Err(RequestFailure::Retryable(DownloadError::Cancelled)) => {
                    break 'record LiveEnd::Stopped;
                }
                Err(RequestFailure::Retryable(error)) => {
                    // 该分片(或其 init 段)重试用尽:跳过并继续,避免一个坏分片毁掉整场录制。
                    attempted_tail = Some(sequence + 1);
                    failures += 1;
                    record_task_warning(
                        &db,
                        sink.as_ref(),
                        &task_id,
                        format!("HLS {label}直播分片（序号 {sequence}）下载失败，已跳过：{error}"),
                    )
                    .await;
                    if failures >= MAX_RETRIES {
                        break 'record LiveEnd::GaveUp(format!(
                            "HLS {label}直播连续 {MAX_RETRIES} 个分片下载失败：{error}"
                        ));
                    }
                    continue;
                }
            };
            failures = 0;

            let init: Option<&[u8]> = if should_write_init(last_map.as_ref(), current_map.as_ref())
            {
                match &init_cache {
                    Some((key, bytes)) if Some(key) == current_map.as_ref() => {
                        Some(bytes.as_slice())
                    }
                    _ => {
                        return Err(DownloadError::Other(format!(
                            "internal error: live init segment for {current_map:?} was not fetched"
                        )));
                    }
                }
            } else {
                None
            };
            if cancel.is_cancelled() {
                break 'record LiveEnd::Stopped;
            }
            match temp
                .append(sequence + 1, init.unwrap_or_default(), &data)
                .await
            {
                Ok(()) => {}
                Err(DownloadError::Cancelled) => break 'record LiveEnd::Stopped,
                Err(error) => return Err(error),
            }
            attempted_tail = None;
            last_map = current_map;
            let written_bytes = temp.bytes();
            written.store(written_bytes, Ordering::Relaxed);
            if let Some(other) = &persist_with
                && last_db_save.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS
            {
                db.update_task_progress(
                    &task_id,
                    written_bytes.saturating_add(other.load(Ordering::Relaxed)),
                )
                .await?;
                last_db_save = std::time::Instant::now();
            }
            tracing::trace!(%task_id, track = label, sequence, written_bytes, "HLS live segment written");
        }

        // Trailing GAPs / plugin drops have no subsequent append to carry
        // their watermark. Do not advance an empty PART-only snapshot.
        if let Some(last) = playlist.segments.last() {
            match live_resume::tail_action(temp.next(), attempted_tail, last.sequence) {
                live_resume::TailAction::Unchanged => {}
                live_resume::TailAction::AttemptOnly => attempted_tail = Some(last.sequence + 1),
                live_resume::TailAction::CommitSkip => match temp.skip(last.sequence + 1).await {
                    Ok(()) => {}
                    Err(DownloadError::Cancelled) => break LiveEnd::Stopped,
                    Err(error) => return Err(error),
                },
            }
        }

        if !playlist.live {
            break LiveEnd::EndList;
        }
        let wait = live_poll_interval(playlist.target_duration)
            .saturating_sub(cycle_started.elapsed())
            .max(LIVE_POLL_FLOOR);
        tokio::select! {
            _ = cancel.cancelled() => break LiveEnd::Stopped,
            _ = tokio::time::sleep(wait) => {}
        }
        match refetch_live_playlist(&shared, &root_ctx, label).await {
            Ok(next) => playlist = next,
            Err(RequestFailure::Retryable(DownloadError::Cancelled)) => break LiveEnd::Stopped,
            Err(RequestFailure::Retryable(error)) => break LiveEnd::GaveUp(error.to_string()),
            Err(RequestFailure::Fatal(error)) => return Err(error),
        }
    };

    let recorded = temp.units();
    let written_bytes = temp.bytes();
    tracing::info!(
        %task_id,
        track = label,
        outcome = match &end {
            LiveEnd::EndList => "end_list",
            LiveEnd::Stopped => "stopped",
            LiveEnd::GaveUp(_) => "gave_up",
        },
        recorded,
        written_bytes,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "HLS live track recording ended"
    );
    Ok(LiveOutcome {
        bytes: written_bytes,
        units: recorded,
        end,
    })
}

pub(super) struct LiveRecording<'a> {
    pub(super) rolling: bool,
    pub(super) checkpoint: live_resume::Checkpoint<'a>,
    pub(super) audio_checkpoint: live_resume::Checkpoint<'a>,
    pub(super) segments: Vec<HlsSegment>,
    pub(super) media_sequence: u64,
    pub(super) target_duration: u64,
    pub(super) playlist_url: String,
    pub(super) is_fmp4: bool,
    pub(super) playlist_raw: bytes::Bytes,
    pub(super) variant_tag: Option<String>,
    pub(super) replacing: bool,
    pub(super) audio: Option<AudioTrack>,
    pub(super) ffmpeg: Option<PathBuf>,
    pub(super) temp_path: PathBuf,
    pub(super) dest_path: PathBuf,
    pub(super) actual_name: String,
    pub(super) save_dir: PathBuf,
    pub(super) resume_key: String,
    /// 本次运行的共享请求身份(解析阶段已在用,录制阶段沿用同一份)。
    pub(super) spec: Arc<DownloadSpec>,
}

/// 把停止前最后已知的两轨合计字节数落库(失败只告警,原始结果优先)。
pub(super) async fn persist_live_progress(p: &DownloadParams, bytes: i64) {
    if let Err(error) = p.db.update_task_progress(&p.task_id, bytes).await {
        crate::logger::report_warning("hls-download", "persist_failed_progress", &error);
    }
}

// Keep both writers scoped to the manager's worker. A timeout interrupts reads,
// not an in-flight commit. Neither track can outlive a dropped parent future.
async fn record_tracks(
    video: LiveRun,
    audio: Option<LiveRun>,
) -> Result<(LiveOutcome, Option<LiveOutcome>), DownloadError> {
    let Some(audio) = audio else {
        return Ok((run_live_track(video).await?, None));
    };
    let video_cancel = video.cancel.clone();
    let audio_cancel = audio.cancel.clone();
    let video = run_live_track(video);
    let audio = run_live_track(audio);
    tokio::pin!(video, audio);
    let (video, audio) = tokio::select! {
        result = &mut audio => {
            if result.is_err() {
                video_cancel.cancel();
            }
            (video.await, result)
        }
        result = &mut video => {
            if matches!(&result, Ok(v) if matches!(v.end, LiveEnd::EndList))
                && let Ok(ended) = tokio::time::timeout(LIVE_AUDIO_GRACE, &mut audio).await {
                return Ok((result?, Some(ended?)));
            }
            audio_cancel.cancel();
            (result, audio.await)
        }
    };
    Ok((video?, Some(audio?)))
}

/// Only natural completion, an explicit save, or salvage after a transport
/// outage may request a seal. Invalid media and storage failures retain both tracks.
pub(super) async fn run_live_recording(
    p: &mut DownloadParams,
    rec: LiveRecording<'_>,
    control: &Control,
) -> Result<HlsOutput, DownloadError> {
    let LiveRecording {
        rolling,
        checkpoint,
        audio_checkpoint,
        segments,
        media_sequence,
        target_duration,
        playlist_url,
        is_fmp4,
        playlist_raw,
        variant_tag,
        replacing,
        audio,
        ffmpeg,
        temp_path,
        dest_path,
        actual_name,
        save_dir,
        resume_key,
        spec,
    } = rec;
    log_info!(
        "[hls-download] task {} recording live stream, media_sequence={}, {} segment(s) in window",
        p.task_id,
        media_sequence,
        segments.len()
    );

    let concurrency = cap_connections(
        hls_concurrency(p.segment_count, MAX_HLS_CONCURRENCY),
        p.connection_cap,
    );
    let task_ctx = crate::intercept::ctx::task_ctx(p, ProtocolKind::Hls);
    let notes = ActivityNotes::of(p);
    let video_identity = live_resume::identity(
        &p.url,
        &playlist_url,
        variant_tag.as_deref(),
        audio.as_ref().map(|track| track.playlist_url.as_str()),
    );
    let video_temp = checkpoint
        .open(
            &p.db,
            control,
            &temp_path,
            &resume_key,
            &video_identity,
            variant_tag.as_deref(),
        )
        .await?;
    let audio_parts = match audio {
        Some(track) => {
            let identity =
                live_resume::identity(&p.url, &track.playlist_url, Some(&track.tag), None);
            let temp = audio_checkpoint
                .open(
                    &p.db,
                    control,
                    &track.temp_path,
                    &track.resume_key,
                    &identity,
                    Some(&track.tag),
                )
                .await?;
            Some((track, temp))
        }
        None => None,
    };
    let audio_temp_path = audio_parts.as_ref().map(|(t, _)| t.temp_path.clone());
    let audio_bytes = audio_parts.as_ref().map_or(0, |(_, temp)| temp.bytes());
    let retained = video_temp
        .bytes()
        .checked_add(audio_bytes)
        .ok_or_else(live_resume::conflict)?;
    let meter = SegmentMeter::new(p.speed_limiter.clone());
    begin_hls_transfer(
        p,
        &actual_name,
        replacing,
        retained,
        audio_parts.is_some(),
        Some(hls_runtime(
            &p.task_id,
            &meter.tracker,
            concurrency as u32,
            None,
        )),
    )
    .await?;

    let key_cache: KeyCache = Arc::new(Mutex::new(HashMap::new()));
    let video_written = Arc::new(AtomicI64::new(video_temp.bytes()));
    let audio_written = Arc::new(AtomicI64::new(audio_bytes));
    let mut sampler = spawn_progress_sampler(
        p.progress_tx.clone(),
        p.task_id.clone(),
        meter.clone(),
        ProgressSource::Live {
            video: Arc::clone(&video_written),
            audio: Arc::clone(&audio_written),
        },
        concurrency as u32,
    );

    let audio_run = audio_parts.map(|(track, temp)| LiveRun {
        label: "音频",
        client: p.client.clone(),
        spec: Arc::clone(&spec),
        header_origin_url: p.url.clone(),
        playlist_url: track.playlist_url,
        playlist: LivePlaylist {
            segments: track.segments,
            media_sequence: track.media_sequence,
            live: track.live_target.is_some(),
            target_duration: track.live_target.unwrap_or(target_duration),
            raw: track.raw,
        },
        cancel: p.cancel_token.child_token(),
        task_id: p.task_id.clone(),
        db: p.db.clone(),
        sink: p.sink.clone(),
        key_cache: key_cache.clone(),
        meter: meter.clone(),
        written: Arc::clone(&audio_written),
        concurrency: concurrency.min(AUDIO_TRACK_MAX_CONCURRENCY),
        temp,
        persist_with: None,
        interceptor: Arc::clone(&p.interceptor),
        task: task_ctx.clone(),
        track: SegmentTrack::Audio,
        notes: notes.clone(),
    });

    let video_run = LiveRun {
        label: "视频",
        client: p.client.clone(),
        spec,
        header_origin_url: p.url.clone(),
        playlist_url,
        playlist: LivePlaylist {
            segments,
            media_sequence,
            live: rolling,
            target_duration,
            raw: playlist_raw,
        },
        cancel: p.cancel_token.child_token(),
        task_id: p.task_id.clone(),
        db: p.db.clone(),
        sink: p.sink.clone(),
        key_cache,
        meter,
        written: Arc::clone(&video_written),
        concurrency,
        temp: video_temp,
        persist_with: Some(Arc::clone(&audio_written)),
        interceptor: Arc::clone(&p.interceptor),
        task: task_ctx,
        track: SegmentTrack::Video,
        notes,
    };
    let recorded = record_tracks(video_run, audio_run).await;
    sampler.abort();
    if let Err(error) = (&mut sampler.0).await
        && !error.is_cancelled()
    {
        crate::logger::report_error("hls-download", "join_progress_sampler", &error);
    }
    let total_so_far = video_written
        .load(Ordering::Relaxed)
        .saturating_add(audio_written.load(Ordering::Relaxed));
    let (video, audio_outcome) = match recorded {
        Ok(outcome) => outcome,
        Err(error) => {
            persist_live_progress(p, total_so_far).await;
            return Err(error);
        }
    };
    if (matches!(video.end, LiveEnd::Stopped) || p.cancel_token.is_cancelled())
        && !control.is_saving()
    {
        persist_live_progress(p, total_so_far).await;
        return Err(DownloadError::Cancelled);
    }
    if video.units == 0 {
        persist_live_progress(p, total_so_far).await;
        if let LiveEnd::GaveUp(message) = &video.end {
            return Err(DownloadError::Other(message.clone()));
        }
    }
    let seal = control.seal(video.units != 0)?;
    // No cancellation may revoke the seal, including during plugin finalization.
    p.cancel_token = CancellationToken::new();
    p.overwrite = crate::file_exists::OverwritePolicy::Never;
    let audio_has_media = audio_outcome.as_ref().is_some_and(|audio| audio.units != 0);
    let delivery = journal::begin(
        &p.db,
        &p.task_id,
        seal,
        &temp_path,
        audio_temp_path.as_deref().filter(|_| audio_has_media),
        &dest_path,
    )
    .await?;

    match &video.end {
        LiveEnd::GaveUp(message) => {
            record_task_warning(
                &p.db,
                p.sink.as_ref(),
                &p.task_id,
                format!("{message}；已按已录内容完成"),
            )
            .await;
        }
        LiveEnd::Stopped => log_info!(
            "[hls-download] task {} live recording stopped by user, finalizing {} bytes",
            p.task_id,
            video.bytes
        ),
        LiveEnd::EndList => {}
    }

    let (audio_bytes, audio_temp_path) = match (audio_outcome, audio_temp_path) {
        (Some(audio), Some(audio_temp)) => {
            if let LiveEnd::GaveUp(message) = &audio.end {
                record_task_warning(
                    &p.db,
                    p.sink.as_ref(),
                    &p.task_id,
                    format!("{message}；音频轨按已录内容合并"),
                )
                .await;
            }
            if audio_has_media {
                (audio.bytes, Some(audio_temp))
            } else {
                // 音轨一个分片都没录到:丢弃空音轨,只出视频并留下 warning 活动。
                record_task_warning(
                    &p.db,
                    p.sink.as_ref(),
                    &p.task_id,
                    "未能录到任何音频分片，输出仅含视频，输出文件可能没有声音",
                )
                .await;
                delivery.remove_empty_audio(&p.db, &audio_temp).await?;
                (0, None)
            }
        }
        _ => (0, None),
    };

    let (total, path) = finalize_recording(
        p,
        FinalizeInput {
            temp_path,
            dest_path,
            save_dir,
            audio_temp_path,
            ffmpeg,
            actual_name,
            resume_key: None,
            is_fmp4,
            downloaded_bytes: video.bytes,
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
