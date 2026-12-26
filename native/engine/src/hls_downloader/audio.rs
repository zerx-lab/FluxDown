//! 独立音轨的下载与续传。

use super::live::discard_recording_temps;
use super::packaging::MuxFailure;
use super::packaging::MuxPair;
use super::playlist::HlsSegment;
use super::playlist::HlsVariant;
use super::playlist::VariantId;
use super::resume;
use super::resume::ResumeTrack;
use super::resume::VodResume;
use super::resume::format_vod_checkpoint;
use super::segment::MapKey;
use super::segment::SegmentOutcome;
use super::segment::SegmentShared;
use super::segment::dispatch_segments;
use super::segment::prefetch_init_segments;
use super::segment::segment_jobs;
use super::segment::should_write_init;
use super::size_estimate::TrackProgress;
use super::transfer::CHECKPOINT_INTERVAL;
use super::transfer::ReorderWindow;
use super::transfer::append_segment;
use super::transfer::finish_checkpoint;
use super::transfer::hls_concurrency;
use super::transfer::save_checkpoint;
use super::write_failure;
use crate::error::DownloadError;
use crate::intercept::cap_connections;
use crate::job::DownloadParams;
use crate::logger::log_info;
use crate::output::claim_output_name_locked;
use crate::publication::ReusePublication;
use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// 独立音轨(EXT-X-MEDIA)
// ---------------------------------------------------------------------------

/// 音轨并发上限:音频分片小而密,不需要与视频同量级的连接数。
pub(super) const AUDIO_TRACK_MAX_CONCURRENCY: usize = 4;

/// 音轨标识:去 query 的 playlist path(签名 token 会过期,不能按完整 URI 比较),
/// 续传时据此确认磁盘上的前缀属于同一条音轨。
pub(super) fn audio_track_tag(playlist_url: &str) -> String {
    VariantId::of(&HlsVariant {
        bandwidth: 0,
        average_bandwidth: None,
        resolution: None,
        uri: playlist_url.to_owned(),
        audio_uri: None,
    })
    .encode()
}

/// 解析完成、待下载的独立音轨。
pub(super) struct AudioTrack {
    pub(super) segments: Vec<HlsSegment>,
    pub(super) media_sequence: u64,
    /// `Some(EXT-X-TARGETDURATION)` 表示该音轨是直播,与直播视频同步录制。
    pub(super) live_target: Option<u64>,
    pub(super) playlist_url: String,
    pub(super) temp_path: PathBuf,
    pub(super) resume_key: String,
    pub(super) tag: String,
    /// 播放列表原文(直播音轨的 `liveSegments` 上下文用)。
    pub(super) raw: bytes::Bytes,
    pub(super) filter: String,
    pub(super) filter_key: String,
}

/// 音轨下载所需的全部句柄(拥有所有权,供 `tokio::spawn`)。
pub(super) struct AudioRun {
    pub(super) track: AudioTrack,
    pub(super) shared: Arc<SegmentShared>,
    /// 音轨已落盘前缀(含续传前缀),调用方据此汇总任务进度与总大小估算。
    pub(super) written: Arc<TrackProgress>,
    pub(super) segment_limit: i32,
    /// 插件给出的连接上限(0 = 不限);独立音轨与视频轨各自受它约束。
    pub(super) connection_cap: i32,
}

pub(super) async fn prepare_audio_track(
    run: &AudioRun,
    is_resume: bool,
    replacing: bool,
) -> Result<VodResume, DownloadError> {
    let track = &run.track;
    let saved = if is_resume {
        run.shared.db.get_config(&track.resume_key).await?
    } else {
        None
    };
    let same_rendition = saved
        .as_deref()
        .and_then(resume::checkpoint_tag)
        .is_some_and(|tag| tag == track.tag);
    VodResume::validate(
        &run.shared,
        &track.resume_spec(),
        saved.as_deref(),
        replacing,
        !same_rendition,
    )
    .await
}

/// 下载并落盘一条独立音轨,返回音轨总字节数。
///
/// 与视频共用段下载 / 解密 / 重试 / 限速 / 乱序窗口路径;单一有序 writer 保证落盘顺序,
/// 检查点按已完整落盘的连续前缀推进,因此暂停 / 重启后可从同一字节边界续传。
pub(super) async fn run_audio_track(
    run: AudioRun,
    mut resume: VodResume,
    mut file: File,
) -> Result<i64, DownloadError> {
    let AudioRun {
        track,
        shared,
        written,
        segment_limit,
        connection_cap,
    } = run;
    let resume_track = track.resume_spec();
    let first_idx = resume.first_idx;
    let mut written_bytes = resume.bytes;
    let segment_count = track.segments.len();
    let SegmentShared {
        cancel,
        task_id,
        db,
        ..
    } = shared.as_ref();

    let remaining = segment_count.saturating_sub(first_idx);
    if remaining == 0 {
        file.flush().await?;
        return Ok(written_bytes);
    }
    let concurrency = cap_connections(
        hls_concurrency(segment_limit, remaining).min(AUDIO_TRACK_MAX_CONCURRENCY),
        connection_cap,
    );
    log_info!(
        "[hls-download] task {} downloading {} audio segment(s) with concurrency {}",
        task_id,
        remaining,
        concurrency
    );

    prefetch_init_segments(&shared, &track.segments[first_idx..], &mut resume.maps).await?;
    let map_bytes = resume.maps;
    let mut prefix_proof = resume.proof;
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let window = Arc::new(ReorderWindow::new(first_idx, concurrency));
    let (result_tx, mut result_rx) = mpsc::channel::<SegmentOutcome>(window.max_ahead);
    let dispatcher = tokio::spawn(dispatch_segments(
        segment_jobs(&track.segments, first_idx),
        Arc::clone(&shared),
        semaphore,
        Arc::clone(&window),
        result_tx,
    ));

    let mut pending: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let mut next_to_write = first_idx;
    let mut checkpointed = first_idx;
    // 同步失败后系统可能已丢弃脏页，再次同步成功也不能证明数据落盘。
    let mut checkpoint_failed = false;
    let mut last_checkpoint = std::time::Instant::now();
    let mut fatal: Option<DownloadError> = None;
    let mut last_written_map: Option<MapKey> = if first_idx == 0 {
        None
    } else {
        track
            .segments
            .get(first_idx - 1)
            .and_then(|s| s.map.as_ref())
            .map(|m| (m.uri.clone(), m.byte_range))
    };

    'writer: while next_to_write < segment_count {
        if cancel.is_cancelled() {
            fatal = Some(DownloadError::Cancelled);
            break;
        }
        while !pending.contains_key(&next_to_write) {
            match result_rx.recv().await {
                Some((idx, Ok(data))) => {
                    pending.insert(idx, data);
                }
                Some((idx, Err(e))) => {
                    log_info!(
                        "[hls-download] task {} audio segment {} failed: {}",
                        task_id,
                        idx,
                        e
                    );
                    cancel.cancel();
                    fatal = Some(e);
                    break 'writer;
                }
                None => {
                    fatal = Some(if cancel.is_cancelled() {
                        DownloadError::Cancelled
                    } else {
                        DownloadError::Other(format!(
                            "HLS audio segment workers exited unexpectedly before segment {}",
                            next_to_write
                        ))
                    });
                    break 'writer;
                }
            }
        }

        while let Some(data) = pending.remove(&next_to_write) {
            let seg_idx = next_to_write;
            if cancel.is_cancelled() {
                fatal = Some(DownloadError::Cancelled);
                break 'writer;
            }

            let current_map_key = track.segments[seg_idx]
                .map
                .as_ref()
                .map(|m| (m.uri.clone(), m.byte_range));
            let init_chunk: Option<&[u8]> =
                if should_write_init(last_written_map.as_ref(), current_map_key.as_ref()) {
                    match current_map_key.as_ref().and_then(|k| map_bytes.get(k)) {
                        Some(init) => Some(init.as_slice()),
                        None => {
                            fatal = Some(DownloadError::Other(format!(
                                "internal error: audio init segment for {:?} was not prefetched",
                                current_map_key
                            )));
                            break 'writer;
                        }
                    }
                } else {
                    None
                };

            // 写入失败时整体回退到本次迭代之前的长度,不留半截数据污染续传。
            let start_pos = written_bytes;
            let chunk_total = match append_segment(&mut file, init_chunk, &data).await {
                Ok(written) => written,
                Err(e) => {
                    if let Err(trunc_err) = file.set_len(start_pos as u64).await {
                        log_info!(
                            "[hls] task {} audio segment {} rollback set_len({}) failed: {}",
                            task_id,
                            seg_idx,
                            start_pos,
                            trunc_err
                        );
                    }
                    cancel.cancel();
                    fatal = Some(write_failure(e));
                    break 'writer;
                }
            };

            if init_chunk.is_some() {
                last_written_map = current_map_key;
            }
            written_bytes += chunk_total;
            next_to_write += 1;
            written.wrote(seg_idx, chunk_total, written_bytes);
            window.written(next_to_write, data.len());
            if last_checkpoint.elapsed() >= CHECKPOINT_INTERVAL {
                if let Err(error) = save_checkpoint(
                    &mut file,
                    &track.temp_path,
                    db,
                    &track.resume_key,
                    &format_vod_checkpoint(
                        &mut prefix_proof,
                        &resume_track,
                        &map_bytes,
                        next_to_write,
                        written_bytes,
                    ),
                )
                .await
                {
                    checkpoint_failed = true;
                    fatal = Some(error);
                    cancel.cancel();
                    break 'writer;
                }
                checkpointed = next_to_write;
                written.mark_checkpoint(checkpointed);
                last_checkpoint = std::time::Instant::now();
            }
        }
    }

    if fatal.is_some() {
        cancel.cancel();
    }
    // 先关闭接收端再等 dispatcher:出错/取消路径上 writer 已停止 recv,
    // 卡在 `send` 的生产者需要接收端关闭才能退出。
    drop(result_rx);
    match dispatcher.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            if matches!(fatal, None | Some(DownloadError::Cancelled)) {
                fatal = Some(error);
            } else {
                crate::logger::report_warning("hls-download", "join_audio_dispatcher", &error);
            }
        }
        Err(error) if error.is_cancelled() && cancel.is_cancelled() => {
            tracing::debug!("HLS audio dispatcher cancelled");
        }
        Err(error) => {
            crate::logger::report_error("hls-download", "join_audio_dispatcher", &error);
            if matches!(fatal, None | Some(DownloadError::Cancelled)) {
                fatal = Some(DownloadError::Other(format!(
                    "HLS audio dispatcher failed: {error}"
                )));
            }
        }
    }
    let checkpoint = (next_to_write > checkpointed && !checkpoint_failed).then(|| {
        format_vod_checkpoint(
            &mut prefix_proof,
            &resume_track,
            &map_bytes,
            next_to_write,
            written_bytes,
        )
    });
    if finish_checkpoint(
        &mut file,
        &track.temp_path,
        db,
        &track.resume_key,
        checkpoint.as_deref(),
        &mut fatal,
    )
    .await
        && !checkpoint_failed
    {
        written.mark_checkpoint(next_to_write);
    }
    match fatal {
        Some(error) => Err(error),
        None => Ok(written_bytes),
    }
}

/// 把视频与音轨的 temp 文件按输出方案用 ffmpeg 封装,占名落盘后清理两份 temp 与
/// 续传检查点,返回 `(受保护的产物路径, 产物字节数)`。
///
/// 产物先写临时名,再以不覆盖语义占名为 `<stem>.<ext>`。
/// 失败或取消时两份 temp 原样保留,由调用方按 [`MuxFailure`] 回退或结束。
pub(super) async fn mux_video_audio(
    p: &DownloadParams,
    pair: MuxPair<'_>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(Arc<Path>, i64), MuxFailure> {
    let save_dir = Path::new(&p.save_dir);
    let stem = Path::new(pair.actual_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let mux_cancel = cancel.child_token();
    let inputs = crate::media_output::MuxInputs {
        task_id: &p.task_id,
        video: pair.video_temp,
        audio: Some(pair.audio_temp),
        work_dir: save_dir,
        ffmpeg: Some(pair.ffmpeg),
        expected_bytes: u64::try_from(pair.expected_bytes).unwrap_or(0),
        cancel: &mux_cancel,
        workspace: pair.workspace,
    };
    let muxed = crate::media_output::abandon_on_shutdown(
        &p.db,
        &mux_cancel,
        crate::media_output::produce(&inputs, pair.steps),
    )
    .await;
    let (produced, fallback) = match muxed {
        // 停止录制后又遇到停机：来不及合并，分开保存两条轨。
        Err(DownloadError::Cancelled) if !cancel.is_cancelled() => {
            return Err(MuxFailure::Unmerged(DownloadError::Other(
                "应用正在退出".to_string(),
            )));
        }
        muxed => muxed?,
    };
    let crate::media_output::Produced::File { path: mux_tmp, ext } = produced else {
        return Err(
            DownloadError::Other("audio+video output produced no merged file".to_string()).into(),
        );
    };
    crate::media_output::sync_product(&mux_tmp)
        .await
        .map_err(|error| MuxFailure::Fatal(write_failure(error)))?;
    if let Some(message) = fallback {
        crate::media_output::record_warning(p, message).await;
    }
    let desired = format!("{stem}.{ext}");
    let publication = ReusePublication::lock(&p.db).await;
    let chosen = match claim_output_name_locked(
        &publication,
        &mux_tmp,
        save_dir,
        &desired,
        &p.overwrite,
        pair.avoid,
        false,
    )
    .await
    {
        Ok(name) => name,
        Err(e) => {
            if let Err(error) = tokio::fs::remove_file(&mux_tmp).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
            }
            return Err(e.into());
        }
    };
    let muxed_path = save_dir.join(&chosen);
    let muxed_size = tokio::fs::metadata(&muxed_path)
        .await
        .ok()
        .and_then(|m| i64::try_from(m.len()).ok())
        .unwrap_or(pair.expected_bytes);
    if let Err(e) =
        p.db.update_task_file_info(&p.task_id, &chosen, muxed_size)
            .await
    {
        // 任务记录仍指向 .ts,删除任务时不会清理这份产物:立即移除,temp 保留供重试。
        if let Err(error) = tokio::fs::remove_file(&muxed_path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
        }
        return Err(DownloadError::Db(e).into());
    }
    let muxed_path = publication.protect_intermediate(muxed_path);
    drop(publication);
    discard_recording_temps(
        p,
        pair.video_temp,
        Some(pair.audio_temp),
        pair.video_resume_key,
    )
    .await;
    Ok((muxed_path, muxed_size))
}

impl AudioTrack {
    pub(super) fn resume_spec(&self) -> ResumeTrack<'_> {
        ResumeTrack {
            segments: &self.segments,
            media_sequence: self.media_sequence,
            path: &self.temp_path,
            resume_key: &self.resume_key,
            tag: Some(&self.tag),
            filter_key: &self.filter_key,
            filter: &self.filter,
        }
    }
}
