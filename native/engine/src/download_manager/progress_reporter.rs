//! 进度帧合并、测速与上报节流。

use crate::db::Db;
use crate::downloader;
use crate::events::EngineEvent;
use crate::events::EventSink;
use crate::job::FrameSource;
use crate::job::ProgressUpdate;
use crate::job::SegmentProgressInfo;
use crate::logger::log_info;
use crate::model::SEEDING_STATUS_ACTIVE;
use crate::model::SegmentDetail;
use crate::model::TaskRuntime;
use crate::speed_meter::CounterRate;
use crate::speed_meter::EMA_ALPHA;
use crate::speed_meter::SPEED_DECAY_FACTOR;
use crate::speed_meter::SPEED_SAMPLE_INTERVAL_MS;
use crate::speed_meter::SPEED_SEED_INTERVAL_MS;
use crate::speed_meter::SPEED_ZERO_FLOOR;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Per-task state tracked by the progress reporter for fixed-window speed
/// sampling.
///
/// Uses a fixed time window (`SPEED_SAMPLE_INTERVAL_MS`) instead of
/// per-update EMA: speed is computed once per window from the accumulated
/// byte delta, which naturally aggregates multi-segment updates and
/// eliminates noise from interleaved worker reports.
pub(super) struct TaskSpeedState {
    /// 已见到的最新一轮运行；只有无世代的帧时为 0。
    generation: u64,
    /// EMA-smoothed speed in bytes/sec.
    ema_speed: f64,
    /// Speed counter at the start of the current sampling window (see
    /// `speed_from_transfer`).
    sample_bytes: i64,
    /// Timestamp of the current sampling window start.
    sample_time: std::time::Instant,
    /// Latest speed counter seen (for non-monotonic detection).
    latest_speed_bytes: i64,
    /// 测速计数器是否为传输层接收字节（`ProgressUpdate::transfer_bytes`），否则为
    /// 落盘字节。两种计数不可相减：来源切换时重设测量基线。
    speed_from_transfer: bool,
    /// 最近一次观测到的 `transfer_bytes`（同一次运行内单调）。
    last_transfer_bytes: Option<i64>,
    /// 已观测、尚未随转发帧交给宿主（`EngineEvent::TaskTransferred`）的接收字节。
    unsent_transfer_bytes: i64,
    /// Staged transfer is in flight until a terminal frame re-anchors progress.
    staged_download: bool,
    /// Latest downloaded_bytes seen (transfer-baseline settlement).
    latest_bytes: i64,
    /// Resolved file_name (latched from the first non-empty update).
    file_name: String,
    /// Cached segment snapshot — updated on every incoming update that
    /// carries segment_details, regardless of rate-limiting.  This ensures
    /// the next send always has the latest segment data available.
    cached_segments: Option<Vec<SegmentProgressInfo>>,
    /// Latest observed transfer sample, retained until a terminal frame clears activity.
    cached_runtime: Option<TaskRuntime>,
    /// Last status sent to the host.  Used to detect status transitions so that
    /// they are always forwarded immediately (not rate-limited).
    last_sent_status: i32,
    /// Last raw status observed from downloader updates.
    last_raw_status: i32,
    /// 进入下载态后是否仍在等待第一个「有增长」的更新。该更新可能携带
    /// resume 基线跳变（先收 status=1/bytes=0，下一条直接跳到已恢复字节），
    /// 其 delta 不代表真实传输——只用作测量基线、不计入速度。取代旧的
    /// 「整窗 warmup 跳过」：首个速度值从 ~2s 提前到 <1s。
    awaiting_first_growth: bool,
    /// 本次下载态内是否已推送过非零速度。首个非零速度视同状态变更，
    /// 绕过 500ms 节流立即推送（UI 的速度与 ETA 即刻出现）。
    sent_nonzero_speed: bool,
    /// Whether the "no cached segments" anomaly has already been logged for
    /// this task — it indicates a real problem (segment visualization will
    /// be empty) but repeats on every update, so log it only once.
    logged_missing_segments: bool,
    /// 本次下载态内是否已得出过速度估计。只有第一个估计用种子短窗并直接采用；
    /// 停顿衰减到 0 后恢复仍走 1s 窗 + EMA，避免限速器空闲后的突发被短窗放大。
    has_estimate: bool,
    /// BT 上传显示速率：按 librqbit 会话计数器 `uploaded_bytes` 以与下载相同的口径折算，
    /// 不透传 librqbit 的 0.5s 窗瞬时值（见 [`crate::speed_meter`]）。
    upload_rate: CounterRate,
    /// Last raw `uploaded_bytes` snapshot from the downloader (librqbit
    /// session counter). Used to compute deltas for cumulative upload
    /// accounting across pause/resume and session rebuilds.
    last_uploaded_snapshot: i64,
    /// Cumulative uploaded bytes for BT tasks. Kept in memory so the UI
    /// never shows the librqbit counter reset to zero after pause/resume.
    cumulative_uploaded: i64,
}

/// Minimum interval between forwarding progress to the host (per task) to avoid
/// flooding the signal channel when many segments report simultaneously.
pub(super) const MIN_DART_INTERVAL_MS: u128 = 500;

/// 已结束的运行。只为挡住终态之后迟到的帧，留存一段时间即可。
#[derive(Default)]
pub(super) struct EndedRuns(HashMap<String, (u64, std::time::Instant)>);

pub async fn progress_reporter(
    mut rx: mpsc::Receiver<ProgressUpdate>,
    db: Db,
    sink: Arc<dyn EventSink>,
) {
    let mut states: HashMap<String, TaskSpeedState> = HashMap::new();
    // Track last time we forwarded progress to the host per task (rate limiting).
    let mut last_dart_send: HashMap<String, std::time::Instant> = HashMap::new();
    // Track last DB persistence per task (independent of host updates).
    let mut last_db_save: HashMap<String, std::time::Instant> = HashMap::new();
    // BT 数据完成通知去重:每个 task_id 只发一次 `EngineEvent::BtDataFinished`
    // (完成搬移失败后的重试路径可能再次进入 finished 分支)。
    let mut bt_finish_notified: HashSet<String> = HashSet::new();
    let mut ended_runs = EndedRuns::default();

    while let Some(update) = rx.recv().await {
        if !update.deleted_tasks.is_empty() {
            let deleted = update.deleted_tasks;
            for task_id in &deleted {
                states.remove(task_id);
                last_dart_send.remove(task_id);
                last_db_save.remove(task_id);
                bt_finish_notified.remove(task_id);
                ended_runs.end(task_id, u64::MAX);
            }
            crate::speed_history::forget(&db, &deleted).await;
            // 与终态帧同理：必须排在任何「删除前读库」的快照之后，否则快照会让已删任务复活。
            let _order = db.lock_event_order().await;
            sink.emit(EngineEvent::TasksDeleted(deleted));
            continue;
        }
        let generation = match update.source {
            FrameSource::Unbound => None,
            FrameSource::Run(generation) => Some(generation),
            FrameSource::RunEnd(generation) => Some(generation),
            FrameSource::Deleted => {
                ended_runs.end(&update.task_id, u64::MAX);
                None
            }
        };
        if let Some(generation) = generation {
            let superseded = ended_runs.covers(&update.task_id, generation)
                || states
                    .get(&update.task_id)
                    .is_some_and(|state| state.generation > generation);
            if superseded {
                continue;
            }
            if update.source == FrameSource::RunEnd(generation) {
                ended_runs.end(&update.task_id, generation);
            }
        }
        let now = std::time::Instant::now();
        let previous_downloaded_bytes = update
            .download_baseline
            .and_then(|_| states.get(&update.task_id).map(|state| state.latest_bytes));

        // 测速计数器：下载器上报了传输层接收字节时用它，否则用落盘字节。
        let speed_counter = update.transfer_bytes.unwrap_or(update.downloaded_bytes);
        let speed_from_transfer = update.transfer_bytes.is_some();

        // Latch file_name: once we get a non-empty name, remember it.
        let state = states.entry(update.task_id.clone()).or_insert_with(|| {
            TaskSpeedState {
                generation: generation.unwrap_or(0),
                ema_speed: 0.0,
                sample_bytes: speed_counter,
                sample_time: now,
                latest_speed_bytes: speed_counter,
                speed_from_transfer,
                last_transfer_bytes: None,
                unsent_transfer_bytes: 0,
                staged_download: false,
                latest_bytes: update.downloaded_bytes,
                file_name: String::new(),
                cached_segments: None,
                cached_runtime: None,
                last_sent_status: -1, // never sent yet
                last_raw_status: update.status,
                awaiting_first_growth: update.status == 1,
                sent_nonzero_speed: false,
                logged_missing_segments: false,
                has_estimate: false,
                upload_rate: CounterRate::default(),
                last_uploaded_snapshot: 0,
                cumulative_uploaded: 0,
            }
        });

        // 新一轮运行的接收计数从 0 起，首个样本可能已超过上一轮的末值。
        if let Some(generation) = generation
            && generation != state.generation
        {
            state.generation = generation;
            state.last_transfer_bytes = None;
        }

        // HLS writers enqueue their final checkpoint before TaskDone (pause) or
        // the failure update. Keep the FIFO order without re-emitting status 1.
        if update.cache_runtime_only {
            state.cached_runtime = update.runtime;
            continue;
        }

        // BT upload accounting: a newly created state has no baseline. Seed it
        // from the persisted DB value so pause/resume cycles (or reporter
        // restarts) don't briefly flash zero in the UI before the next delta.
        if state.cumulative_uploaded == 0
            && let Ok(db_total) = db.get_task_uploaded_bytes(&update.task_id).await
        {
            state.cumulative_uploaded = db_total;
        }

        if !update.file_name.is_empty() {
            state.file_name = update.file_name.clone();
        }

        // Always cache the latest segment snapshot, regardless of rate-limiting.
        if update.segment_details.is_some() {
            state.cached_segments = update.segment_details.clone();
        }
        if let Some(runtime) = update.runtime {
            state.cached_runtime = Some(runtime);
        }

        // 接收字节在同一次运行内单调；比上次小 = 新一轮运行的计数器（从 0 起）。
        // 未转发的部分攒着，随下一次转发的进度帧交给宿主统计流量。
        if let Some(transfer) = update.transfer_bytes {
            let fresh = match state.last_transfer_bytes {
                Some(previous) if transfer >= previous => transfer - previous,
                _ => transfer,
            };
            state.unsent_transfer_bytes = state.unsent_transfer_bytes.saturating_add(fresh.max(0));
            state.last_transfer_bytes = Some(transfer);
        }
        state.staged_download |= update.staged_download;

        // -----------------------------------------------------------------
        // Fixed-window speed calculation
        //
        // Instead of computing instant speed on every incoming update
        // (which is noisy for multi-segment downloads where dt can be as
        // short as 5 ms due to interleaved worker reports), we accumulate
        // bytes and compute speed once per SPEED_SAMPLE_INTERVAL_MS.
        //
        // Resume / status-transition handling:
        // - Entering downloading (5/2 -> 1) may carry baseline jumps.
        // - Some sources send an initial status=1 with downloaded=0, then
        //   quickly jump to resumed bytes on the next update.
        // - 首个「有增长」的更新被吸收为测量基线（awaiting_first_growth），
        //   之后的增量才计入速度——跳变永远进不了速度计算。
        // -----------------------------------------------------------------
        let entered_downloading = update.status == 1 && state.last_raw_status != 1;
        if entered_downloading {
            state.ema_speed = 0.0;
            state.sample_bytes = speed_counter;
            state.sample_time = now;
            state.awaiting_first_growth = true;
            state.sent_nonzero_speed = false;
            state.has_estimate = false;
        }

        if update.status == 1 {
            // Non-monotonic check (e.g. server reset, re-probe); switching
            // between written and received counters is a new baseline too.
            if speed_counter < state.latest_speed_bytes
                || speed_from_transfer != state.speed_from_transfer
            {
                state.ema_speed = 0.0;
                state.sample_bytes = speed_counter;
                state.sample_time = now;
                state.awaiting_first_growth = true;
                state.has_estimate = false;
            }

            state.latest_speed_bytes = speed_counter;
            state.speed_from_transfer = speed_from_transfer;

            // 首增长基线吸收：进入下载态后第一个「有增长」的更新可能携带
            // resume 基线跳变，其 delta 不代表真实传输。把它仅用作测量基线
            // （代价：丢弃至多一条更新 ≈ 200ms 的真实增量），后续增量即纯
            // 传输字节。
            if state.awaiting_first_growth && speed_counter > state.sample_bytes {
                state.awaiting_first_growth = false;
                state.sample_bytes = speed_counter;
                state.sample_time = now;
            }

            // Only compute speed when the sampling window expires.
            // 本次下载态尚无估计时用种子短窗尽快出第一个值并直接采用；之后一律
            // 1s 稳态窗 + EMA 平滑——包括停顿衰减到 0 后的恢复，否则限速器空闲期
            // 攒下的突发会被短窗直接显示成超限速度。
            let window_ms = if state.has_estimate {
                SPEED_SAMPLE_INTERVAL_MS
            } else {
                SPEED_SEED_INTERVAL_MS
            };
            let window_elapsed_ms = now.duration_since(state.sample_time).as_millis();
            if window_elapsed_ms >= window_ms {
                let dt = now.duration_since(state.sample_time).as_secs_f64();
                let delta = speed_counter - state.sample_bytes;

                if delta > 0 && dt > 0.01 {
                    let window_speed = delta as f64 / dt;
                    if state.has_estimate {
                        state.ema_speed =
                            EMA_ALPHA * window_speed + (1.0 - EMA_ALPHA) * state.ema_speed;
                    } else {
                        // First valid sample — adopt directly for instant feedback.
                        state.ema_speed = window_speed;
                        state.has_estimate = true;
                    }
                } else {
                    // No new bytes in this window — connection may be stalling.
                    // Decay aggressively so the UI reflects actual throughput.
                    state.ema_speed *= SPEED_DECAY_FACTOR;
                    if state.ema_speed < SPEED_ZERO_FLOOR {
                        state.ema_speed = 0.0;
                    }
                }

                // Advance sampling window baseline.
                state.sample_bytes = speed_counter;
                state.sample_time = now;
            }
            // Within the window: just accumulate bytes, no speed recalc.
        } else {
            // Non-downloading state: reset everything.
            state.ema_speed = 0.0;
            state.awaiting_first_growth = false;
            state.sent_nonzero_speed = false;
            state.has_estimate = false;
            state.sample_bytes = speed_counter;
            state.sample_time = now;
            state.latest_speed_bytes = speed_counter;
            state.speed_from_transfer = speed_from_transfer;
        }
        state.latest_bytes = update.downloaded_bytes;
        state.last_raw_status = update.status;
        state
            .upload_rate
            .observe(u64::try_from(update.uploaded_bytes).unwrap_or(0), now);

        // -----------------------------------------------------------------
        // BT upload cumulative accounting (download + seeding phases).
        //
        // librqbit's `stats.live.snapshot.uploaded_bytes` is a per-session
        // counter that resets to zero whenever the torrent is paused and
        // resumed (or the whole BT session is rebuilt). To keep the UI's
        // "uploaded bytes / ratio" correct across these resets, we delta-
        // accumulate against the DB column `tasks.uploaded_bytes`.
        //
        // A task is treated as a BT uploader once it has ever reported a
        // non-zero upload snapshot. On the first such
        // observation (or after a state reset on resume) we load the DB
        // baseline so we can continue from the previous cumulative value.
        // -----------------------------------------------------------------
        let mut cumulative_uploaded = update.uploaded_bytes;
        let is_bt_upload = update.uploaded_bytes > 0 || state.last_uploaded_snapshot > 0;
        if is_bt_upload {
            let snapshot = update.uploaded_bytes;
            if snapshot < state.last_uploaded_snapshot {
                // Counter reset (pause/resume or session rebuild): the new
                // counter starts from zero, so this sample is all new upload.
                state.last_uploaded_snapshot = 0;
            }
            let delta = snapshot - state.last_uploaded_snapshot;
            cumulative_uploaded = state.cumulative_uploaded.saturating_add(delta);
            if delta > 0 {
                match db.add_task_uploaded_bytes(&update.task_id, delta).await {
                    Ok(total) => {
                        state.last_uploaded_snapshot = snapshot;
                        state.cumulative_uploaded = total;
                        cumulative_uploaded = total;
                    }
                    // The snapshot stays put, so the next sample retries these bytes.
                    Err(e) => log_info!(
                        "[progress-reporter] add_task_uploaded_bytes error for {}: {:#}",
                        &update.task_id,
                        e
                    ),
                }
            }
        }

        // BT 数据下载完成标记:绕过节流立即上报(一次性事件,节流可能吞掉),
        // 按 task_id 去重。
        if update.bt_data_finished && bt_finish_notified.insert(update.task_id.clone()) {
            sink.emit(EngineEvent::BtDataFinished {
                task_id: update.task_id.clone(),
            });
        }

        let smoothed_speed = state.ema_speed as i64;
        // 任务速度曲线：下载态逐秒累计平滑速度（与界面显示同源），离开下载态落库。
        crate::speed_history::observe(
            &db,
            &update.task_id,
            update.status == 1,
            smoothed_speed,
            now,
        )
        .await;
        let resolved_name = state.file_name.clone();

        // For terminal states (completed / error / paused) always send immediately.
        // For downloading (status=1) and preparing (status=5), rate-limit to avoid flooding the host.
        // BT tasks that are actively seeding (status=3, seeding_status=1) are also
        // treated as live so the UI keeps receiving upload speed updates.
        let is_seeding = update.seeding_status == SEEDING_STATUS_ACTIVE;
        let is_terminal = update.status != 1 && update.status != 5 && !is_seeding;
        // Status transitions (e.g. preparing→downloading) must also be sent
        // immediately so the UI never skips an intermediate state.
        let is_status_change = update.status != state.last_sent_status;
        // 速度从 0 → 非零的首次转变（起步/恢复后的第一个速度估计）视同
        // 状态变更立即推送：不被 500ms 节流吞掉，速度与 ETA 即刻可见。
        let speed_now_visible =
            update.status == 1 && smoothed_speed > 0 && !state.sent_nonzero_speed;
        let should_send = is_terminal || is_status_change || speed_now_visible || {
            let last = last_dart_send.get(&update.task_id);
            last.is_none()
                || now.duration_since(*last.unwrap_or(&now)).as_millis() >= MIN_DART_INTERVAL_MS
        };

        // Always send if this update carries a newly resolved file_name.
        let has_new_name = !update.file_name.is_empty();

        if should_send
            || has_new_name
            || update.download_baseline.is_some()
            || update.end_transfer_measurement
        {
            // Terminal states (completed / error / paused) should report zero
            // speed so the UI doesn't show a stale EMA value. Active seeders keep
            // their upload speed so the list/detail panels remain accurate.
            let report_speed = if is_terminal { 0 } else { smoothed_speed };
            if report_speed > 0 {
                state.sent_nonzero_speed = true;
            }
            {
                // Terminal and authoritative baseline frames must follow any
                // snapshot whose DB read preceded this transfer boundary.
                let _order = if (update.status != 1 && update.status != 5)
                    || update.download_baseline.is_some()
                {
                    Some(db.lock_event_order().await)
                } else {
                    None
                };
                if let Some(downloaded_bytes) = update.download_baseline {
                    sink.emit(EngineEvent::TaskTransferBaseline {
                        task_id: update.task_id.clone(),
                        downloaded_bytes,
                        previous_downloaded_bytes,
                    });
                }
                if state.unsent_transfer_bytes > 0 {
                    sink.emit(EngineEvent::TaskTransferred {
                        task_id: update.task_id.clone(),
                        bytes: std::mem::take(&mut state.unsent_transfer_bytes),
                    });
                }
                if state.staged_download && matches!(update.status, 2..=4) {
                    // All staged traffic was accounted above. The terminal
                    // value may restore the old checkpoint, not represent I/O.
                    sink.emit(EngineEvent::TaskTransferBaseline {
                        task_id: update.task_id.clone(),
                        downloaded_bytes: update.downloaded_bytes,
                        previous_downloaded_bytes: None,
                    });
                }
                sink.emit(EngineEvent::TaskProgress {
                    task_id: update.task_id.clone(),
                    status: update.status,
                    downloaded_bytes: update.downloaded_bytes,
                    total_bytes: update.total_bytes,
                    speed: report_speed,
                    file_name: resolved_name,
                    save_dir: update.save_dir,
                    url: String::new(),
                    error_message: update.error_message.clone(),
                    upload_speed_bps: if is_terminal {
                        0
                    } else {
                        state.upload_rate.bps()
                    },
                    uploaded_bytes: cumulative_uploaded,
                    seeding_status: update.seeding_status,
                    seeding_message: update.seeding_message.clone(),
                    seeding_time_secs: update.seeding_time_secs,
                });
                if update.end_transfer_measurement {
                    sink.emit(EngineEvent::TaskTransferMeasurementEnded {
                        task_id: update.task_id.clone(),
                    });
                    state.last_transfer_bytes = None;
                }
            }
            if let Some(mut runtime) = state.cached_runtime.clone() {
                if is_terminal {
                    runtime.sampled_at_ms = chrono::Utc::now().timestamp_millis();
                    runtime.sample_sequence = crate::transfer_activity::next_sample_sequence();
                    if update.total_bytes > 0 {
                        runtime.total_bytes = update.total_bytes;
                    }
                    runtime.active_transfers = runtime.active_transfers.map(|_| 0);
                    for segment in &mut runtime.segments {
                        segment.active = segment.active.map(|_| false);
                        if update.status == 3 {
                            segment.downloaded_bytes = segment.end_byte - segment.start_byte + 1;
                        }
                    }
                }
                sink.emit(EngineEvent::TaskRuntimeChanged(runtime));
            }

            // Send segment-level progress for IDM-style visualization.
            // Use the cached snapshot (updated on every incoming update)
            // instead of the current update's segment_details, because
            // rate-limiting may cause the current update to lack details.
            if let Some(ref segs) = state.cached_segments {
                // When task is completed (status==3), fix up each segment's
                // downloaded_bytes to its full size so the detail panel
                // displays 100% even if the last segment update was stale
                // (e.g. download finished too fast for an intermediate update).
                let final_segs: Vec<SegmentDetail> = if update.status == 3 {
                    segs.iter()
                        .map(|s| {
                            let full_size = s.end_byte - s.start_byte + 1;
                            SegmentDetail {
                                index: s.index,
                                start_byte: s.start_byte,
                                end_byte: s.end_byte,
                                downloaded_bytes: full_size,
                            }
                        })
                        .collect()
                } else {
                    segs.iter()
                        .map(|s| SegmentDetail {
                            index: s.index,
                            start_byte: s.start_byte,
                            end_byte: s.end_byte,
                            downloaded_bytes: s.downloaded_bytes,
                        })
                        .collect()
                };

                // Routine per-send logging is intentionally omitted here:
                // this branch fires up to twice per second per task and the
                // resulting "sending SegmentProgress" lines carry no
                // diagnostic value while dominating the log volume.
                sink.emit(EngineEvent::SegmentProgress {
                    task_id: update.task_id.clone(),
                    total_bytes: update.total_bytes,
                    segment_count: segs.len() as i32,
                    segments: final_segs,
                });
                state.logged_missing_segments = false;
            } else if !state.logged_missing_segments {
                // Genuine anomaly (segment panel will stay empty), but it
                // repeats on every rate-limited send — log once per task
                // until segments appear again.
                log_info!(
                    "[seg-vis] NO cached segments for task {}, segment_details in update: {}",
                    update.task_id,
                    update.segment_details.is_some()
                );
                state.logged_missing_segments = true;
            }

            state.last_sent_status = update.status;
            last_dart_send.insert(update.task_id.clone(), now);
        }

        // Persist progress to DB periodically (per-task timer, matches
        // segment persistence interval for crash-recovery consistency).
        //
        // DB writes are fire-and-forget (spawned, not awaited) so they don't
        // block the progress consumption loop.  Under high throughput (many
        // HTTP segments + BT) the channel would back-pressure and stall BT
        // progress reporting if we awaited each DB write synchronously.
        if update.status == 1 && !update.staged_download {
            let task_last_save = last_db_save.entry(update.task_id.clone()).or_insert(now);
            if task_last_save.elapsed().as_secs() >= downloader::DB_SAVE_INTERVAL_SECS {
                let db_clone = db.clone();
                let tid = update.task_id.clone();
                let dl = update.downloaded_bytes;
                tokio::spawn(async move {
                    // F009：单调写入。fire-and-forget 的 status=1 进度写入与下方
                    // awaited 的 status=3 完成写入竞争同一把 DB Connection 锁，
                    // 落库顺序不确定。一个先发起、携带中途较小 downloaded_bytes
                    // 的后台写入可能在完成写入之后才抢到锁，把 100% 覆盖回中途值。
                    // 用 MAX 语义的单调写入彻底消除该顺序依赖（进度只前进不回退）。
                    if let Err(error) = db_clone.update_task_progress_monotonic(&tid, dl).await {
                        let span = tracing::error_span!("progress_persistence", task_id = %tid);
                        let _guard = span.enter();
                        crate::logger::report_error(
                            "download-manager",
                            "persist active progress",
                            &error,
                        );
                    }
                });
                *task_last_save = now;
            }
        }

        // When a task completes, persist final downloaded_bytes *and*
        // total_bytes to DB so that subsequent app restarts load correct
        // 100% progress.  For unknown-size downloads the total_bytes was 0
        // during transfer but gets resolved to the actual file size upon
        // completion — we must persist that final value too.
        // Completion writes are awaited (not fire-and-forget) to guarantee
        // the final values are persisted before we clean up state.
        if update.status == 3 {
            if update.downloaded_bytes > 0 {
                // F009：同样走单调写入。完成写入是该任务进度的最终权威值
                // （= 文件总大小），用 MAX 语义后，任何在其之后才落库的陈旧
                // status=1 后台写入（携带更小的中途值）都会被钳制为 no-op，
                // 不会把已显示的 100% 覆盖回中途进度。
                if let Err(error) = db
                    .update_task_progress_monotonic(&update.task_id, update.downloaded_bytes)
                    .await
                {
                    let span = tracing::error_span!(
                        "progress_persistence",
                        task_id = %update.task_id
                    );
                    let _guard = span.enter();
                    crate::logger::report_error(
                        "download-manager",
                        "persist completed progress",
                        &error,
                    );
                }
            }
            // Use total_bytes when available; fall back to downloaded_bytes
            // for unknown-size downloads where total_bytes may still be 0.
            let final_total = if update.total_bytes > 0 {
                update.total_bytes
            } else {
                update.downloaded_bytes
            };
            if final_total > 0
                && let Err(error) = db
                    .update_task_total_bytes(&update.task_id, final_total)
                    .await
            {
                let span = tracing::error_span!(
                    "progress_persistence",
                    task_id = %update.task_id
                );
                let _guard = span.enter();
                crate::logger::report_error(
                    "download-manager",
                    "persist completed total bytes",
                    &error,
                );
            }
        }

        // Clean up tasks that are no longer actively downloading.
        // Status 2 (paused): speed state is stale; a fresh one will be
        //   created via `or_insert_with` when the task resumes.
        // Status 3 (completed) / 4 (error/cancelled/deleted): terminal.
        // 做种期的实时上传统计不经 reporter（由 manager 直接 sink.emit），
        // 完成帧之后不会再有本任务的 ProgressUpdate，保留状态只会泄漏。
        let should_remove_state = update.status == 2 || update.status == 3 || update.status == 4;
        if should_remove_state {
            states.remove(&update.task_id);
            last_dart_send.remove(&update.task_id);
            last_db_save.remove(&update.task_id);
        }
    }
}

impl EndedRuns {
    const RETAIN: std::time::Duration = std::time::Duration::from_secs(60);
    const SWEEP_LEN: usize = 1024;

    fn end(&mut self, task_id: &str, generation: u64) {
        let now = std::time::Instant::now();
        if self.0.len() >= Self::SWEEP_LEN {
            self.0
                .retain(|_, (_, at)| now.duration_since(*at) < Self::RETAIN);
        }
        self.0.insert(task_id.to_owned(), (generation, now));
    }

    fn covers(&self, task_id: &str, generation: u64) -> bool {
        self.0
            .get(task_id)
            .is_some_and(|(ended, _)| generation <= *ended)
    }
}
