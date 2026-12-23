//! 已完成记录的保留期清理。

use super::DownloadManager;
use crate::logger::log_info;
use std::collections::HashSet;
use tokio::sync::mpsc;

/// 已完成记录保留期清理的最短间隔：被动触发（任务完成 / 重扫）在此窗口内只执行一次；
/// 设置变更与进程启动不受限。
pub(super) const RETENTION_PURGE_DEBOUNCE: std::time::Duration =
    std::time::Duration::from_secs(10 * 60);

/// 保留期清理每轮删除的任务数上限（逐块调用 `delete_tasks_batch`，避免一次占住 actor 过久）。
pub(super) const RETENTION_PURGE_CHUNK: i64 = 200;

/// `-1` = 立即，`0` = 永不，正数夹到 3650 天。协议拒绝小于 -1 的值；这里把
/// 任何负数都收成立即，避免运行时把坏值当成「从不」。
pub(super) fn normalize_retention_days(days: i32) -> i32 {
    if days < 0 { -1 } else { days.clamp(0, 3650) }
}

/// 保留期截止的 Unix 秒。立即模式禁止用 `now - days * 86400`（`-1` 会下溢或
/// 变成「一天后」），截止点取现在之后，让 `completed_at < cutoff` 选中全部已完成记录。
pub(super) fn retention_cutoff_secs(days: i32, now_secs: u64) -> i64 {
    if days < 0 {
        return i64::try_from(now_secs.saturating_add(1)).unwrap_or(i64::MAX);
    }
    let age = u64::from(u32::try_from(days).unwrap_or(0)).saturating_mul(86_400);
    i64::try_from(now_secs.saturating_sub(age)).unwrap_or(i64::MAX)
}

/// 把「再清一次已完成记录」投给宿主。满 = 已有一次在排队；关闭 = 宿主没取接收端。
pub(super) fn request_retention_purge(tx: &mpsc::Sender<()>) {
    if let Err(error) = tx.try_send(()) {
        match error {
            mpsc::error::TrySendError::Full(()) => {
                tracing::debug!("retention purge already queued");
            }
            mpsc::error::TrySendError::Closed(()) => {
                log_info!("[manager] retention purge notify dropped: receiver closed");
            }
        }
    }
}

impl DownloadManager {
    /// 取出「再清一次已完成记录」的通知接收端（做种在 actor 外落入停止原因，或宽限
    /// 到期）。宿主 actor 收到后调用 [`Self::purge_requested_completed_records`]。
    /// 宿主不取时通道会被填满，通知侧记下失败——下一次完成 / 重扫仍会清理。
    pub(crate) fn take_retention_purge_rx(&mut self) -> Option<mpsc::Receiver<()>> {
        self.retention_purge_rx.take()
    }

    /// 更新已完成记录保留（config `completed_record_retention_days`）。
    /// `-1` = 成功后立刻只删记录，`0` = 永不，正数 = 天数（超过 3650 按 3650）。
    /// 同时清除去抖时刻，使随后的 [`DownloadManager::purge_expired_completed_records`]
    /// 立即生效。
    pub fn set_completed_record_retention_days(&mut self, days: i32) {
        self.completed_record_retention_days = normalize_retention_days(days);
        self.last_retention_purge = None;
    }

    /// 清理超过保留期的「已完成」任务**记录**（`completed_record_retention_days`）：
    /// 只删记录、永不删文件，做种中 / 排队做种的任务跳过。保留期为 0 时什么都不做；
    /// `-1` 的截止点取现在之后，因此全部已完成且非做种的记录都入选。
    /// 仍在 `active_tasks` 的任务一律跳过：下载器可能已经把 status 写成完成，
    /// 但完成通知和插件 onDone 还没跑；本任务自己的 `on_task_done` 在
    /// `handle_task_done` 里摘掉条目后，随后的清理仍会删它。
    /// `bt_archive_results` 里的 id 也跳过：分类授权已经消耗，搬完（结果移出
    /// map，且 `finish_bt_move` 已返回）之后的清理才删。
    /// 宽限内的 id（刚完成 / 刚停止做种，见 `retention_grace`）同样跳过，并安排一次
    /// 到期唤醒，宿主收到后经 [`Self::purge_requested_completed_records`] 再清。
    ///
    /// 无独立定时器：由进程启动、任务完成、`daemon.task.rescan`、设置变更，以及做种
    /// 落入停止原因后调用。`force = false` 时受 [`RETENTION_PURGE_DEBOUNCE`] 去抖；
    /// 设置变更、启动与立即模式的完成路径传 `true`。返回本次删除的记录数。
    /// 删除失败的记录留在库里，本轮不再重选。
    pub async fn purge_expired_completed_records(&mut self, force: bool) -> usize {
        self.purge_expired_completed_records_except(force, &[])
            .await
    }

    /// 同 [`Self::purge_expired_completed_records`]，但 `protect` 里的 id 本轮不删。
    /// 只用于排队做种没写上的 id。写上的由 `seeding_status = 8` 被查询排除，不靠这次参数。
    pub(super) async fn purge_expired_completed_records_except(
        &mut self,
        force: bool,
        protect: &[String],
    ) -> usize {
        let days = self.completed_record_retention_days;
        if days == 0 {
            return 0;
        }
        if !force
            && self
                .last_retention_purge
                .is_some_and(|at| at.elapsed() < RETENTION_PURGE_DEBOUNCE)
        {
            return 0;
        }
        self.last_retention_purge = Some(std::time::Instant::now());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let cutoff = retention_cutoff_secs(days, now);
        // 改目录没收拾完的任务要留着：删掉记录就再也找不到旧位置的文件。
        let moving = match self.db.unfinished_move_ids().await {
            Ok(ids) => ids,
            Err(error) => {
                crate::logger::report_error("download-manager", "list unfinished moves", &error);
                return 0;
            }
        };
        let archiving = self.in_flight_bt_archive_ids().await;
        let protected: HashSet<&str> = protect.iter().map(String::as_str).collect();
        let (in_grace, grace_release) = self.retention_grace.pending(std::time::Instant::now());
        let mut after_completed_at = String::new();
        let mut after_id = String::new();
        let mut paged = false;
        let mut purged = 0;
        loop {
            let after = paged.then_some((after_completed_at.as_str(), after_id.as_str()));
            let rows = match self
                .db
                .list_expired_completed_task_ids_after(cutoff, RETENTION_PURGE_CHUNK, after)
                .await
            {
                Ok(rows) => rows,
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "list expired completed records",
                        &error,
                    );
                    break;
                }
            };
            let Some((last_id, last_completed_at)) = rows.last() else {
                break;
            };
            after_id.clone_from(last_id);
            after_completed_at.clone_from(last_completed_at);
            paged = true;
            let ids: Vec<String> = rows
                .into_iter()
                .map(|(id, _)| id)
                .filter(|id| {
                    // 停止中的也算：停机时先记完成、后收尾，记录不能在两者之间删掉。
                    self.runs.generation(id).is_none()
                        && !protected.contains(id.as_str())
                        && !archiving.contains(id.as_str())
                        && !moving.contains(id.as_str())
                        && !in_grace.contains(id.as_str())
                })
                .collect();
            if ids.is_empty() {
                continue;
            }
            match self.delete_tasks_batch(&ids, false).await {
                Ok(outcome) => {
                    purged += outcome.deleted;
                    // 仍有保留下来的任务会被下一轮重新选中：直接结束，等下次触发再试。
                    if outcome.failed > 0 || outcome.deleted == 0 {
                        break;
                    }
                }
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "purge expired completed records",
                        &error,
                    );
                    break;
                }
            }
        }
        if purged > 0 {
            if days < 0 {
                log_info!("[manager] retention: purged {purged} completed record(s) immediately");
            } else {
                log_info!(
                    "[manager] retention: purged {purged} completed record(s) older than {days} day(s)"
                );
            }
        }
        if let Some(release) = grace_release {
            self.schedule_retention_wake(release);
        }
        purged
    }

    /// 刚完成 / 刚停止做种的记录进宽限：这段时间内清理不删它们。
    pub(super) fn hold_retention_grace<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        self.retention_grace.hold(ids, self.retention_grace_period);
    }

    /// 在 `release` 时刻经通道唤醒宿主再清一次。已有不晚于它、尚未到点的唤醒就不重复安排；
    /// 那次唤醒的清理会为剩下的宽限再安排下一次。
    fn schedule_retention_wake(&mut self, release: std::time::Instant) {
        let now = std::time::Instant::now();
        if self
            .retention_wake_at
            .is_some_and(|at| at > now && at <= release)
        {
            return;
        }
        self.retention_wake_at = Some(release);
        let tx = self.retention_purge_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(release)).await;
            request_retention_purge(&tx);
        });
    }

    /// 停止帧已发出的 `task_id` 进宽限，并通知宿主再清一次已完成记录。
    /// 接收端未取或已满时记下原因，不阻塞调用方。
    #[cfg(feature = "bt")]
    pub(super) fn notify_retention_purge(&self, task_id: &str) {
        self.hold_retention_grace([task_id]);
        if self.completed_record_retention_days == 0 {
            return;
        }
        request_retention_purge(&self.retention_purge_tx);
    }
}
