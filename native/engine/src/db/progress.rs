//! 任务状态、进度与终态提交。

use super::Backend;
use super::Db;
use super::DurableStorageWrite;
use super::STARTUP_RESUME_KEY;
use super::chrono_now;
use super::config::CONFIG_UPSERT;
use super::numbered_placeholders;
use crate::error::DbError;
use crate::model::SourceBytes;
use sqlx::Any;
use sqlx::AssertSqlSafe;
use sqlx::Row;
use std::collections::HashSet;
use std::path::Path;
use tokio_util::sync::CancellationToken;

impl DurableStorageWrite {
    pub(crate) async fn finish<T>(mut self, result: Result<T, sqlx::Error>) -> Result<T, DbError> {
        if self.backend == Backend::Sqlite {
            match sqlx::query("PRAGMA synchronous=NORMAL")
                .execute(&mut *self.connection)
                .await
            {
                Ok(_) => self.restored = true,
                Err(error) => {
                    // Drop discards the connection. A failed reset cannot
                    // turn an already committed move into a rollback.
                    tracing::warn!(%error, "discarding SQLite storage write connection");
                }
            }
        }
        result.map_err(Into::into)
    }
}

impl Db {
    /// 直接覆盖任务进度。`downloaded_bytes == 0` 表示进度复位（重下 / 清盘 /
    /// 多段转单流），同一条语句内清除单流断点与加速来源累计。
    pub async fn update_task_progress(
        &self,
        id: &str,
        downloaded_bytes: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET downloaded_bytes = $1,
                 src_cdn_bytes = CASE WHEN $2 = 0 THEN 0 ELSE src_cdn_bytes END,
                 src_proxy_bytes = CASE WHEN $3 = 0 THEN 0 ELSE src_proxy_bytes END,
                 src_nic_bytes = CASE WHEN $4 = 0 THEN 0 ELSE src_nic_bytes END,
                 src_peer_bytes = CASE WHEN $1 = 0 THEN 0 ELSE src_peer_bytes END,
                 http_single_resume_bytes = CASE WHEN $1 = 0 THEN 0 ELSE http_single_resume_bytes END
             WHERE id = $5",
        )
        .bind(downloaded_bytes)
        .bind(downloaded_bytes)
        .bind(downloaded_bytes)
        .bind(downloaded_bytes)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn http_single_resume_bytes(&self, task_id: &str) -> Result<i64, DbError> {
        Ok(sqlx::query_scalar(
            "SELECT http_single_resume_bytes FROM tasks
             WHERE id = $1 AND http_partial_name = file_name || $2",
        )
        .bind(task_id)
        .bind(crate::path_guard::TEMP_EXT)
        .fetch_optional(&self.pool)
        .await?
        .unwrap_or_default())
    }

    /// Only the single-stream writer calls this, after flushing and syncing
    /// the entire prefix. Live progress writers never update this offset.
    pub(crate) async fn commit_http_single_progress(
        &self,
        task_id: &str,
        downloaded: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET downloaded_bytes = $1, http_single_resume_bytes = $1 WHERE id = $2",
        )
        .bind(downloaded)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn finish_http_checksum_discard(&self, task_id: &str) -> Result<(), DbError> {
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE tasks SET http_checksum_discard = '', downloaded_bytes = 0,
                 http_single_resume_bytes = 0, http_resume_identity = '', source_changed = 0,
                 orig_etag = '', orig_last_modified = '', http_partial_name = '',
                 src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0 WHERE id = $1",
        )
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 读取任务持久化的加速来源累计字节；任务不存在按全 0 处理。
    pub async fn load_task_source_bytes(&self, task_id: &str) -> Result<SourceBytes, DbError> {
        let row = sqlx::query(
            "SELECT src_cdn_bytes, src_proxy_bytes, src_nic_bytes, src_peer_bytes
             FROM tasks WHERE id = $1",
        )
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map_or_else(SourceBytes::default, |r| SourceBytes {
            cdn: r.try_get("src_cdn_bytes").unwrap_or_default(),
            proxy: r.try_get("src_proxy_bytes").unwrap_or_default(),
            nic: r.try_get("src_nic_bytes").unwrap_or_default(),
            peer: r.try_get("src_peer_bytes").unwrap_or_default(),
        }))
    }

    /// 累加本次运行新增的加速来源字节。用 `segments_epoch` 守卫：被更新 spawn
    /// 夺权 / 复位后的旧 coordinator 迟到写入命中 0 行，不会复活已清零的计数。
    pub async fn add_task_source_bytes(
        &self,
        task_id: &str,
        epoch: i64,
        delta: SourceBytes,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET src_cdn_bytes = src_cdn_bytes + $1,
                 src_proxy_bytes = src_proxy_bytes + $2,
                 src_nic_bytes = src_nic_bytes + $3,
                 src_peer_bytes = src_peer_bytes + $4
             WHERE id = $5 AND segments_epoch = $6",
        )
        .bind(delta.cdn)
        .bind(delta.proxy)
        .bind(delta.nic)
        .bind(delta.peer)
        .bind(task_id)
        .bind(epoch)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 单调进度写入：`downloaded_bytes` 只增不减（SQL 用 `MAX` 钳制）。
    ///
    /// 与 [`update_task_progress`](Self::update_task_progress) 的唯一区别是 SQL
    /// 用 `MAX(downloaded_bytes, $1)` 而非直接赋值，因此 DB 中的进度只会前进、
    /// 永不回退。
    ///
    /// **动机（F009）**：`progress_reporter` 中 status=1 的进度写入是
    /// fire-and-forget（spawn 后不 await），与 [`complete_task`](Self::complete_task)
    /// 的最终写入并发竞争，落库先后顺序不确定。一个先发起、携带中途较小
    /// `downloaded_bytes` 的后台写入可能在完成写入之后才落库，把 DB 里的
    /// 100% 覆盖回中途值，导致重启后进度倒退。单调写入消除了这一顺序依赖。
    ///
    /// **不可替代 `update_task_progress`**：downloader / ftp_downloader 在切多段
    /// →单流重下、`File::create` 从头开始时会主动传入 `0` 复位进度；若把那条
    /// 路径也改成 `MAX`，复位会退化成 no-op、残留陈旧高值。因此这里必须是独立
    /// 的新方法，仅供 `progress_reporter` 这类“只前进”的场景使用。
    ///
    /// 注：`MAX(a, b)`（SQLite 标量 max）与 `GREATEST(a, b)`（pg）方言不同，
    /// 但 pg 无双参 `MAX` 标量函数，这里按后端分支。
    pub async fn update_task_progress_monotonic(
        &self,
        id: &str,
        downloaded_bytes: i64,
    ) -> Result<(), DbError> {
        let sql = match self.backend {
            Backend::Sqlite => {
                "UPDATE tasks SET downloaded_bytes = MAX(downloaded_bytes, $1) WHERE id = $2"
            }
            Backend::Postgres => {
                "UPDATE tasks SET downloaded_bytes = GREATEST(downloaded_bytes, $1) WHERE id = $2"
            }
        };
        sqlx::query(sql)
            .bind(downloaded_bytes)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 更新任务状态与错误信息，并同步维护 `completed_at`（任务结束时间）：
    /// - `status = 3`（下载完成）且尚未记录 → 写入当前 Unix 秒。此写入发生在
    ///   下载数据落盘完成之时，早于插件 onDone 等 hook 后处理，故结束时间
    ///   不含 hook 耗时；重复写 3（幂等竞态）不会覆盖首次记录。
    /// - `status ∈ {0, 1, 5}`（重新排队/下载/准备）→ 清空，重下后重新记录。
    /// - 其余状态（暂停/错误）保持不变。
    ///
    /// `file_hash` 描述的是上一次落盘的文件：同样在 `status ∈ {0, 1, 5}` 时清空。
    pub async fn update_task_status(
        &self,
        id: &str,
        status: i32,
        error_message: &str,
    ) -> Result<(), DbError> {
        self.write_task_status(id, status, error_message, None, false)
            .await
            .map(drop)
    }

    /// 完成：状态 3 与最终大小一起提交，之后读到的任务行即为最终值。传输期间大小可能未知
    /// （服务器不报），完成通知与任务行事件都取自这一行。
    ///
    /// `downloaded_bytes` 只增不减，见
    /// [`update_task_progress_monotonic`](Self::update_task_progress_monotonic)；`total_bytes`
    /// 不为正时保留原值。其余列的规则同 [`update_task_status`](Self::update_task_status)。
    pub(crate) async fn complete_task(
        &self,
        id: &str,
        downloaded_bytes: i64,
        total_bytes: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET status = 3, error_message = '', offline_failure_audio = 0,
                 downloaded_bytes = CASE WHEN downloaded_bytes < $1 THEN $1 ELSE downloaded_bytes END,
                 total_bytes = CASE WHEN $2 > 0 THEN $2 ELSE total_bytes END,
                 completed_at = CASE WHEN completed_at = '' THEN $3 ELSE completed_at END
             WHERE id = $4",
        )
        .bind(downloaded_bytes)
        .bind(total_bytes)
        .bind(chrono_now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// worker 进入运行阶段（准备中 5 / 下载中 1）。任务已不在运行态（被暂停、删除或已终态）时
    /// 不写并返回 `false`：取消与写库之间没有锁，迟到的 worker 不得把暂停改回「准备中」。
    ///
    /// 前提是 actor 起跑前已把状态认领为 5，否则从暂停 / 失败恢复的任务会被误判为已取消。
    pub(crate) async fn enter_run_phase(&self, id: &str, status: i32) -> Result<bool, DbError> {
        self.write_task_status(id, status, "", None, true).await
    }

    /// worker 未完成就退出：仍处于运行态的任务转为暂停，返回是否改动。
    pub(crate) async fn park_running_task(&self, id: &str) -> Result<bool, DbError> {
        self.write_task_status(id, 2, "", None, true).await
    }

    pub(super) async fn write_task_status(
        &self,
        id: &str,
        status: i32,
        error_message: &str,
        failed_audio: Option<bool>,
        only_running: bool,
    ) -> Result<bool, DbError> {
        // Store attribution with the terminal status, never as a live hint
        // that could outlast the failure revision. Zero means unattributed.
        let failure_audio = failed_audio.map_or(0_i32, |audio| if audio { 1 } else { -1 });
        let result = sqlx::query(
            "UPDATE tasks SET status = $1, error_message = $2,
                 offline_failure_revision = CASE
                     WHEN unattended <> 0 AND $1 = 4 AND (status <> 4 OR error_message <> $2
                         OR ($5 <> 0 AND offline_failure_audio <> $5))
                     THEN offline_failure_revision + 1 ELSE offline_failure_revision END,
                 offline_failure_audio = CASE
                     WHEN unattended = 0 OR $1 <> 4 THEN 0
                     WHEN $5 <> 0 THEN $5
                     WHEN status = 4 AND error_message = $2 THEN offline_failure_audio
                     ELSE 0 END,
                 completed_at = CASE
                     WHEN $1 = 3 AND completed_at = '' THEN $3
                     WHEN $1 IN (0, 1, 5) THEN ''
                     ELSE completed_at
                 END,
                 file_hash = CASE WHEN $1 IN (0, 1, 5) THEN '' ELSE file_hash END
             WHERE id = $4 AND ($6 = 0 OR status IN (0, 1, 5))",
        )
        .bind(status)
        .bind(error_message)
        .bind(chrono_now())
        .bind(id)
        .bind(failure_audio)
        .bind(i32::from(only_running))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// 批量更新任务状态（同一状态写入多任务），`error_message` 统一清空；
    /// `completed_at` / `file_hash` 维护规则与 [`Db::update_task_status`] 一致。批量操作
    /// （停止队列/批量暂停/批量恢复排队）专用：N 任务一条（分块）SQL，
    /// 取代逐任务 N 次 UPDATE。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), fluxdown_engine::error::DbError> {
    /// use fluxdown_engine::db::Db;
    /// let db = Db::connect("sqlite::memory:").await?;
    /// db.update_tasks_status_batch(&["a".to_string(), "b".to_string()], 2)
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn update_tasks_status_batch(
        &self,
        ids: &[String],
        status: i32,
    ) -> Result<(), DbError> {
        if ids.is_empty() {
            return Ok(());
        }
        // SQLite has a max variable limit of 999; chunk to stay safe
        // (same pattern as `load_tasks_by_ids`).  $1 = status, $2 = now.
        const CHUNK: usize = 500;
        for chunk in ids.chunks(CHUNK) {
            let placeholders: String = (3..chunk.len() + 3)
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "UPDATE tasks SET status = $1, error_message = '',
                     completed_at = CASE
                         WHEN $1 = 3 AND completed_at = '' THEN $2
                         WHEN $1 IN (0, 1, 5) THEN ''
                         ELSE completed_at
                     END,
                     file_hash = CASE WHEN $1 IN (0, 1, 5) THEN '' ELSE file_hash END
                 WHERE id IN ({placeholders})"
            );
            let mut query = sqlx::query(AssertSqlSafe(sql))
                .bind(status)
                .bind(chrono_now());
            for id in chunk {
                query = query.bind(id.as_str());
            }
            query.execute(&self.pool).await?;
        }
        Ok(())
    }

    pub(crate) async fn finish_task_file_clear(
        &self,
        id: &str,
        removed: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET file_missing = $1 WHERE id = $2 AND status = 3 AND file_missing = 3",
        )
        .bind(if removed { 2 } else { 0 })
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn quarantine_failed_rename(&self, id: &str) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE tasks SET file_missing = CASE WHEN status = 3 THEN 2 ELSE 4 END,
            exists_decision = '', http_partial_name = '', audio_partial_name = '', audio_output_name = ''
            WHERE id = $1").bind(id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM task_artifacts WHERE task_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 启动时将所有 downloading(1)、pending(0)、preparing(5) 的任务矫正为 paused(2)
    /// 因为重启后没有活跃的下载线程，这些任务实际上处于暂停状态。
    /// 返回被矫正的任务 ID（按队列内顺序排列），供 `auto_resume_on_start` 恢复，
    /// 避免把用户原本手动暂停的任务一并拉起。
    ///
    /// 名单与状态同事务落库：矫正之后、自动恢复之前崩溃，下次启动仍能认出这批任务。
    /// 恢复收尾后调用 [`Self::keep_startup_resume`]。
    pub async fn reset_incomplete_tasks_to_paused(&self) -> Result<Vec<String>, DbError> {
        let mut tx = self.begin_write().await?;
        let stored: Option<String> = sqlx::query_scalar("SELECT value FROM config WHERE key = $1")
            .bind(STARTUP_RESUME_KEY)
            .fetch_optional(&mut *tx)
            .await?;
        let interrupted: HashSet<String> = match stored.as_deref().map(serde_json::from_str) {
            Some(Ok(ids)) => ids,
            Some(Err(error)) => {
                crate::logger::report_warning("database", "parse startup resume list", &error);
                HashSet::new()
            }
            None => HashSet::new(),
        };
        // 上次名单里的任务此刻应是暂停态；已完成 / 失败的不再属于启动恢复。
        let rows: Vec<(String, i32)> = sqlx::query_as(
            "SELECT id, status FROM tasks WHERE status IN (0, 1, 2, 5) \
             ORDER BY queue_order ASC, created_at ASC, id ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let ids: Vec<String> = rows
            .into_iter()
            .filter(|(id, status)| *status != 2 || interrupted.contains(id))
            .map(|(id, _)| id)
            .collect();
        if !ids.is_empty() {
            let list = serde_json::to_string(&ids)
                .map_err(|error| DbError::InvalidConfig(error.to_string()))?;
            sqlx::query(CONFIG_UPSERT)
                .bind(STARTUP_RESUME_KEY)
                .bind(list)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE tasks SET status = 2 WHERE status IN (0, 1, 5)")
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(ids)
    }

    /// Only paused/failed tasks may be stopped by partial-only cleanup.
    pub(crate) async fn unfinished_cleanup_ids(
        &self,
        ids: &[String],
    ) -> Result<Vec<String>, DbError> {
        let mut eligible = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let placeholders = numbered_placeholders(chunk.len());
            let sql =
                format!("SELECT id FROM tasks WHERE status IN (2, 4) AND id IN ({placeholders})");
            let mut query = sqlx::query_scalar::<Any, String>(AssertSqlSafe(sql));
            for id in chunk {
                query = query.bind(id.as_str());
            }
            eligible.extend(query.fetch_all(&self.pool).await?);
        }
        Ok(eligible)
    }

    pub(crate) async fn complete_reused_file(
        &self,
        id: &str,
        destination: (&str, &str),
        size: i64,
        file_hash: &str,
        expected_decision: crate::file_exists::ExistsDecision,
        cancel: &CancellationToken,
    ) -> Result<bool, DbError> {
        let (save_dir, name) = destination;
        if cancel.is_cancelled() {
            return Ok(false);
        }
        let mut tx = self.pool.begin().await?;
        // Reusing elsewhere would remove a member from its manifest's directory layout.
        // RSS enclosure placement follows the subscription or its archive route;
        // a verified duplicate must not silently redirect it to another directory.
        // The actor claims status 5 before spawning, so a paused row means the
        // user stopped this run and it must not complete behind their back.
        let result = sqlx::query(
            "UPDATE tasks SET save_dir = $1, file_name = $2, total_bytes = $3, downloaded_bytes = $3,
                    file_hash = $4, completed_at = $5, exists_decision = $6, status = 3,
                    name_inferred = 0, file_missing = 0, is_directory = 0, error_message = ''
             WHERE id = $7 AND exists_decision = $8
               AND status IN (0, 1, 5)
               AND (save_dir = $1 OR (rss_source_id = '' AND NOT EXISTS
                    (SELECT 1 FROM drop_folder_receipts WHERE task_id = $7)))
               AND (($8 = '' AND group_id = '' AND resolver_item = '' AND manifest_singleton = 0)
                    OR (save_dir = $1 AND file_name = $2))",
        )
        .bind(save_dir)
        .bind(name)
        .bind(size)
        .bind(file_hash)
        .bind(chrono_now())
        .bind(crate::file_exists::ExistsDecision::Reuse.as_db())
        .bind(id)
        .bind(expected_decision.as_db())
        .execute(&mut *tx)
        .await?;
        // Cancellation may follow the initial check while the update waits for
        // another writer. Until commit the completed row is not yet published.
        if result.rows_affected() == 0 || cancel.is_cancelled() {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    /// 测试专用：直接写入 `completed_at`（正常路径只会写入当前时刻，无法造出「旧」记录）。
    #[cfg(test)]
    pub(crate) async fn set_completed_at_for_test(
        &self,
        id: &str,
        completed_at: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET completed_at = $1 WHERE id = $2")
            .bind(completed_at)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Update the total_bytes for a task.
    pub async fn update_task_total_bytes(&self, id: &str, total_bytes: i64) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET total_bytes = $1 WHERE id = $2")
            .bind(total_bytes)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Count tasks currently at the given status (e.g. `1` = downloading).
    pub async fn count_tasks_by_status(&self, status: i32) -> Result<i64, DbError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE status = $1")
            .bind(status)
            .fetch_one(&self.pool)
            .await?;
        Ok(count)
    }

    pub(crate) async fn validated_pair_video_bytes(
        &self,
        id: &str,
        path: &Path,
    ) -> Result<Option<i64>, DbError> {
        Ok(self
            .dash_pair_video_checkpoint(id)
            .await?
            .validated(path)
            .await?
            .map(|video| video.bytes))
    }
}
