//! BT 与做种状态。

use super::Db;
#[cfg(feature = "bt")]
use super::config::CONFIG_UPSERT;
use super::query::task_from_row;
use crate::db::TASK_COLUMNS;
use crate::error::DbError;
use crate::model::TaskInfo;
use sqlx::AssertSqlSafe;
use sqlx::Row;
use std::collections::HashSet;
use std::path::Path;

impl Db {
    /// 消费归档授权（改写分类路由），同一事务里记下待办：归档开始前退出时，下次启动补做。
    #[cfg(all(feature = "bt", feature = "plugins"))]
    pub(crate) async fn begin_bt_archive(
        &self,
        task_id: &str,
        consumed_route: &str,
        pending: &str,
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE tasks SET category_route = $1 WHERE id = $2")
            .bind(consumed_route)
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(CONFIG_UPSERT)
            .bind(format!("{}{task_id}", super::BT_PENDING_ARCHIVE_PREFIX))
            .bind(pending)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 更新任务完成时已上传字节数（BT 做种后分享率基准）。
    pub async fn update_task_uploaded_at_completion(
        &self,
        task_id: &str,
        uploaded_at_completion: i64,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET uploaded_at_completion = $1 WHERE id = $2")
            .bind(uploaded_at_completion)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 更新任务做种状态与辅助说明，并清空做种起始时间（用于停止/删除/重置）。
    pub async fn update_task_seeding_status(
        &self,
        task_id: &str,
        seeding_status: i32,
        message: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET seeding_status = $1, seeding_message = $2, seeding_started_at = 0 WHERE id = $3",
        )
        .bind(seeding_status)
        .bind(message)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 原子增加任务已上传字节数，并返回更新后的累计值（BT 做种增量累计）。
    pub async fn add_task_uploaded_bytes(&self, task_id: &str, delta: i64) -> Result<i64, DbError> {
        sqlx::query("UPDATE tasks SET uploaded_bytes = uploaded_bytes + $1 WHERE id = $2")
            .bind(delta)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        let total: i64 = sqlx::query_scalar("SELECT uploaded_bytes FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(&self.pool)
            .await?;
        Ok(total)
    }

    /// 做种 tick 的批量落库：单事务内累加各任务的上传增量、写入做种时长快照，
    /// 返回有增量的任务更新后的累计上传字节。N 个做种者一轮只付一次提交代价。
    pub async fn apply_seeding_tick(
        &self,
        uploaded_deltas: &[(String, i64)],
        seeding_times: &[(String, i64)],
    ) -> Result<Vec<(String, i64)>, DbError> {
        if uploaded_deltas.is_empty() && seeding_times.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.pool.begin().await?;
        let mut totals = Vec::with_capacity(uploaded_deltas.len());
        for (id, delta) in uploaded_deltas {
            sqlx::query("UPDATE tasks SET uploaded_bytes = uploaded_bytes + $1 WHERE id = $2")
                .bind(*delta)
                .bind(id.as_str())
                .execute(&mut *tx)
                .await?;
            let total: Option<i64> =
                sqlx::query_scalar("SELECT uploaded_bytes FROM tasks WHERE id = $1")
                    .bind(id.as_str())
                    .fetch_optional(&mut *tx)
                    .await?;
            if let Some(total) = total {
                totals.push((id.clone(), total));
            }
        }
        for (id, secs) in seeding_times {
            sqlx::query("UPDATE tasks SET seeding_time_secs = $1 WHERE id = $2")
                .bind(*secs)
                .bind(id.as_str())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(totals)
    }

    /// 激活做种状态并记录做种起始时间（unix 秒）。
    pub async fn set_task_seeding_active(
        &self,
        task_id: &str,
        started_at_unix: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET seeding_status = 1, seeding_message = '', seeding_started_at = $1 WHERE id = $2",
        )
        .bind(started_at_unix)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 重新挂载的校验通过后写回做种状态。校验期间任务被停止做种、重新下载或删除时不写，
    /// 返回 `false`。
    #[cfg(feature = "bt")]
    pub(crate) async fn confirm_reseed(
        &self,
        task_id: &str,
        seeding_status: i32,
        message: &str,
        started_at_unix: i64,
    ) -> Result<bool, DbError> {
        let updated = sqlx::query(
            "UPDATE tasks SET seeding_status = $1, seeding_message = $2, seeding_started_at = $3 \
             WHERE id = $4 AND status = 3 AND seeding_status IN ($5, $6)",
        )
        .bind(seeding_status)
        .bind(message)
        .bind(started_at_unix)
        .bind(task_id)
        .bind(crate::model::SEEDING_STATUS_ACTIVE)
        .bind(crate::model::SEEDING_STATUS_QUEUED)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() > 0)
    }

    /// 读取任务累计做种秒数（跨暂停/重启累计的基线）。
    pub async fn get_task_seeding_time(&self, task_id: &str) -> Result<i64, DbError> {
        let secs: i64 = sqlx::query_scalar("SELECT seeding_time_secs FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(&self.pool)
            .await?;
        Ok(secs)
    }

    /// 写入任务累计做种秒数（周期快照或停止时的最终结算值）。
    pub async fn set_task_seeding_time(&self, task_id: &str, secs: i64) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET seeding_time_secs = $1 WHERE id = $2")
            .bind(secs)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 停止做种时的最终结算：累计时长，加上还没落库的上传字节。
    pub async fn settle_seeding(
        &self,
        task_id: &str,
        secs: i64,
        unpersisted_upload: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET seeding_time_secs = $1, uploaded_bytes = uploaded_bytes + $2 WHERE id = $3",
        )
        .bind(secs)
        .bind(unpersisted_upload)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 写入任务级做种限制覆盖（哨兵：-2 跟随全局、-1 不限、>=0 自定义；
    /// 比率为千分比）。小于 -2 的入参钳到 -2。`upload_limit_bps` 为
    /// 任务级做种上传限速（B/s），0 = 无限制，负值钳到 0。
    pub async fn set_task_seed_limits(
        &self,
        task_id: &str,
        ratio_limit_milli: i64,
        post_ratio_limit_milli: i64,
        seed_time_limit_minutes: i64,
        inactive_time_limit_minutes: i64,
        upload_limit_bps: i64,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET seed_ratio_limit_milli = $1, seed_post_ratio_limit_milli = $2, \
             seed_time_limit_minutes = $3, seed_inactive_time_limit_minutes = $4, \
             seed_upload_limit_bps = $5 WHERE id = $6",
        )
        .bind(ratio_limit_milli.max(-2))
        .bind(post_ratio_limit_milli.max(-2))
        .bind(seed_time_limit_minutes.max(-2))
        .bind(inactive_time_limit_minutes.max(-2))
        .bind(upload_limit_bps.max(0))
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 写入任务的 BT 选片方式（`None` = 该项不变）。
    pub async fn set_task_piece_picking(
        &self,
        task_id: &str,
        sequential: Option<bool>,
        first_last_pieces_first: Option<bool>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET bt_sequential = COALESCE($1, bt_sequential), \
             bt_first_last_pieces_first = COALESCE($2, bt_first_last_pieces_first) WHERE id = $3",
        )
        .bind(sequential.map(i32::from))
        .bind(first_last_pieces_first.map(i32::from))
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 写入任务级 BT 限速（`None` = 该项不变；负值钳到 0 = 不限）。上传限速与做种限制
    /// 表单里的「上传限速」是同一列（`seed_upload_limit_bps`）。
    pub async fn set_task_bt_limits(
        &self,
        task_id: &str,
        download_limit_bps: Option<i64>,
        upload_limit_bps: Option<i64>,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET bt_download_limit_bps = COALESCE($1, bt_download_limit_bps), \
             seed_upload_limit_bps = COALESCE($2, seed_upload_limit_bps) WHERE id = $3",
        )
        .bind(download_limit_bps.map(|bps| bps.max(0)))
        .bind(upload_limit_bps.map(|bps| bps.max(0)))
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 写入任务的超级做种开关。
    pub async fn set_task_super_seeding(
        &self,
        task_id: &str,
        enabled: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET bt_super_seeding = $1 WHERE id = $2")
            .bind(i32::from(enabled))
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Loads only the persisted inputs needed by BT detail polling.
    #[cfg(feature = "bt")]
    pub(crate) async fn load_bt_status_inputs(
        &self,
        task_id: &str,
    ) -> Result<Option<(String, Option<Vec<u8>>, Vec<String>)>, DbError> {
        let row: Option<(String, Option<Vec<u8>>, String)> = sqlx::query_as(
            "SELECT tasks.url, torrent_files.file_bytes, tasks.bt_web_seeds
             FROM tasks LEFT JOIN torrent_files ON torrent_files.task_id = tasks.id
             WHERE tasks.id = $1",
        )
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|(url, bytes, json)| Ok((url, bytes, Self::decode_web_seeds(&json)?)))
            .transpose()
    }

    /// 任务落库的逐文件优先级与重命名表（原样返回两列文本，解析见
    /// `bt_task_files`）；任务不存在返回 `None`。
    pub async fn get_task_bt_file_state(
        &self,
        task_id: &str,
    ) -> Result<Option<(String, String)>, DbError> {
        let row =
            sqlx::query("SELECT bt_file_priorities, bt_file_renames FROM tasks WHERE id = $1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|row| {
            (
                row.try_get("bt_file_priorities").unwrap_or_default(),
                row.try_get("bt_file_renames").unwrap_or_default(),
            )
        }))
    }

    /// 写入逐文件优先级（[`Self::get_task_bt_file_state`] 的第一列）。
    pub async fn set_task_bt_file_priorities(
        &self,
        task_id: &str,
        priorities: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET bt_file_priorities = $1 WHERE id = $2")
            .bind(priorities)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 写入文件重命名表（[`Self::get_task_bt_file_state`] 的第二列）。
    pub async fn set_task_bt_file_renames(
        &self,
        task_id: &str,
        renames: &str,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET bt_file_renames = $1 WHERE id = $2")
            .bind(renames)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 标记 / 取消任务的做种限制豁免（手动恢复做种置 1，再次停止做种或重新下载完成时清 0）。
    pub async fn set_task_seed_limits_exempt(
        &self,
        task_id: &str,
        exempt: bool,
    ) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET seed_limits_exempt = $1 WHERE id = $2")
            .bind(i32::from(exempt))
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 所有带做种限制豁免标记的任务 ID（做种求值 tick 用）。
    pub async fn list_seed_limits_exempt_ids(&self) -> Result<HashSet<String>, DbError> {
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM tasks WHERE seed_limits_exempt = 1")
                .fetch_all(&self.pool)
                .await?;
        Ok(ids.into_iter().collect())
    }

    /// 查询所有残留做种态的任务（启动恢复/重置用）。
    pub async fn load_tasks_with_seeding_status(
        &self,
        status: i32,
    ) -> Result<Vec<TaskInfo>, DbError> {
        let sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE seeding_status = $1");
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(status)
            .fetch_all(&self.pool)
            .await?;
        let mut tasks = Vec::with_capacity(rows.len());
        for row in &rows {
            tasks.push(task_from_row(row)?);
        }
        Ok(tasks)
    }

    /// 读取任务已上传字节数。
    pub async fn get_task_uploaded_bytes(&self, task_id: &str) -> Result<i64, DbError> {
        let uploaded: i64 = sqlx::query_scalar("SELECT uploaded_bytes FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_one(&self.pool)
            .await?;
        Ok(uploaded)
    }

    #[cfg(feature = "bt")]
    pub(crate) async fn delete_duplicate_torrent_task(
        &self,
        id: &str,
    ) -> Result<Vec<String>, DbError> {
        self.delete_task_with_rss_reason(id, "duplicate_torrent")
            .await
    }

    // -----------------------------------------------------------------------
    // Torrent file bytes persistence
    // -----------------------------------------------------------------------

    /// Save raw .torrent file bytes for a task (for resume after restart).
    pub async fn save_torrent_file_bytes(
        &self,
        task_id: &str,
        file_bytes: &[u8],
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO torrent_files (task_id, file_bytes) VALUES ($1, $2)
             ON CONFLICT (task_id) DO UPDATE SET file_bytes = excluded.file_bytes",
        )
        .bind(task_id)
        .bind(file_bytes)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Persist the user's BT file selection so it survives app restart.
    ///
    /// DB encoding:
    ///   `""`        — never confirmed (default, will show dialog on next resume)
    ///   `"all"`     — user confirmed all files (skip dialog, no update_only_files)
    ///   `"0,2,5"`   — user selected a subset (skip dialog, apply update_only_files)
    pub async fn save_bt_selected_files(
        &self,
        task_id: &str,
        indices: &[i32],
        is_all: bool,
    ) -> Result<(), DbError> {
        let value = if is_all {
            "all".to_owned()
        } else {
            indices
                .iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        sqlx::query("UPDATE tasks SET bt_selected_files = $1 WHERE id = $2")
            .bind(value)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Load the persisted BT file selection for a task.
    ///
    /// Returns:
    ///   `None`           — never confirmed; caller should show the dialog.
    ///   `Some([])`       — user confirmed all files; skip dialog & update_only_files.
    ///   `Some([0,2,5])`  — user selected a subset; skip dialog, apply update_only_files.
    pub async fn load_bt_selected_files(&self, task_id: &str) -> Result<Option<Vec<i32>>, DbError> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT bt_selected_files FROM tasks WHERE id = $1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(value) = value else {
            return Ok(None);
        };
        if value.is_empty() {
            // Never confirmed — show the dialog.
            return Ok(None);
        }
        if value == "all" {
            // Confirmed: download all files.
            return Ok(Some(Vec::new()));
        }
        Ok(Some(Self::decode_bt_indices_lenient(&value)))
    }

    /// 普通 BT 任务的选择：写入端不校验，已有记录可能重复或夹杂非数字。跳过它们，
    /// 不能让任务因此无法恢复。
    pub(crate) fn decode_bt_indices_lenient(value: &str) -> Vec<i32> {
        let mut seen = std::collections::HashSet::new();
        value
            .split(',')
            .filter_map(|s| s.trim().parse::<i32>().ok())
            .filter(|&index| seen.insert(index))
            .collect()
    }

    /// 规则任务的选择由规则算出并已校验：任何不合法的值都说明状态损坏。
    #[cfg(feature = "bt")]
    pub(crate) fn decode_bt_indices(value: &str) -> Result<Vec<i32>, DbError> {
        let mut seen = std::collections::HashSet::new();
        value
            .split(',')
            .map(|s| {
                s.trim()
                    .parse::<i32>()
                    .ok()
                    .filter(|&index| index >= 0 && seen.insert(index))
                    .ok_or_else(|| DbError::InvalidConfig("invalid persisted BT selection".into()))
            })
            .collect()
    }

    /// Persist the user-specified BT custom name (rename target).
    /// This column is independent of `file_name` and is never overwritten
    /// by the download engine's Phase 1 (dn=) or Phase 3 (metadata) updates.
    pub async fn save_bt_custom_name(&self, id: &str, name: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET bt_custom_name = $1 WHERE id = $2")
            .bind(name)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Load the user-specified BT custom name.  Returns empty string when
    /// the user did not specify a custom name (or the task is absent).
    pub async fn load_bt_custom_name(&self, id: &str) -> Result<String, DbError> {
        let name: Option<String> =
            sqlx::query_scalar("SELECT bt_custom_name FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(name.unwrap_or_default())
    }

    /// 持有 `.torrent` 字节的任务 id 与以 `magnet:` 开头的任务 `(id, url, file_name)`；
    /// 本机做种创建前按 info hash 查重用（先取轻量清单，再逐个按需读字节）。
    pub async fn list_bt_task_refs(
        &self,
    ) -> Result<(Vec<(String, String)>, Vec<(String, String, String)>), DbError> {
        let torrents: Vec<(String, String)> = sqlx::query_as(
            "SELECT t.id, t.file_name FROM tasks t \
             WHERE EXISTS (SELECT 1 FROM torrent_files f WHERE f.task_id = t.id)",
        )
        .fetch_all(&self.pool)
        .await?;
        let magnets: Vec<(String, String, String)> =
            sqlx::query_as("SELECT id, url, file_name FROM tasks WHERE url LIKE 'magnet:%'")
                .fetch_all(&self.pool)
                .await?;
        Ok((torrents, magnets))
    }

    /// Load raw .torrent file bytes for a task (used when resuming).
    pub async fn load_torrent_file_bytes(&self, task_id: &str) -> Result<Option<Vec<u8>>, DbError> {
        let bytes: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT file_bytes FROM torrent_files WHERE task_id = $1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(bytes)
    }

    #[cfg(feature = "bt")]
    pub(crate) async fn lock_bt_publication(
        &self,
    ) -> std::io::Result<tokio::sync::MutexGuard<'_, ()>> {
        #[cfg(feature = "plugins")]
        return self
            .completion_hook_outputs
            .lock_for_move(&self.reuse_publication)
            .await;
        #[cfg(not(feature = "plugins"))]
        Ok(self.lock_reuse_publication().await)
    }

    /// A disk move is copying or committing this path (or overlaps a
    /// directory containing it). Mutators check under the publication gate.
    pub(crate) async fn is_bt_move_path(&self, path: &Path) -> bool {
        self.moving_outputs.overlaps(path).await
    }

    /// Commit a BT storage move (or discard a rolled-back move) while
    /// replacing its active proof with a cleanup-only record, if any.
    #[cfg(feature = "bt")]
    pub(crate) async fn commit_bt_move_journal(
        &self,
        task_id: &str,
        new_save_dir: Option<&str>,
        journal_key: &str,
        config_updates: &[(&str, &str)],
    ) -> Result<(), DbError> {
        let mut write = self.durable_storage_write().await?;
        let result = async {
            let mut tx = write.begin().await?;
            if let Some(save_dir) = new_save_dir {
                sqlx::query("UPDATE tasks SET save_dir = $1 WHERE id = $2")
                    .bind(save_dir)
                    .bind(task_id)
                    .execute(&mut *tx)
                    .await?;
            }
            for (key, value) in config_updates {
                sqlx::query(CONFIG_UPSERT)
                    .bind(*key)
                    .bind(*value)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query("DELETE FROM config WHERE key = $1")
                .bind(journal_key)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        }
        .await;
        write.finish(result).await
    }
}
