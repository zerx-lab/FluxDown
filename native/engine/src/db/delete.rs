//! 删除任务与连带清理。

use super::CONFIG_KEY_TASKS_PER_STATEMENT;
use super::Db;
use super::numbered_placeholders;
use super::rss::RSS_TASK_REMOVED;
use crate::error::DbError;
use crate::model::FileClearState;
use crate::model::RssItemStatus;
use crate::model::TaskProperties;
use sqlx::Any;
use sqlx::AssertSqlSafe;
use sqlx::Row;
use sqlx::any::AnyRow;
use std::collections::HashMap;
use std::collections::HashSet;

/// Directory → registered filename → task IDs that claim it.
pub(crate) type DeletionFileOwners = HashMap<String, HashMap<String, Vec<String>>>;

/// [`Db::load_deletion_facts`] 的结果：批量删除决定逐任务删哪些文件所需的全部库内事实。
#[derive(Debug, Default)]
pub(crate) struct DeletionFacts {
    pub tasks: Vec<DeletionTask>,
    #[cfg(feature = "bt")]
    pub flat_journals: HashMap<String, String>,
    /// 任务 → 已登记的衍生产物文件名。
    pub artifacts: HashMap<String, Vec<String>>,
    pub file_owners: DeletionFileOwners,
}

/// 同一条数据库记录中的路径、运行状态与归属，不能分开读取。
#[derive(Debug)]
pub(crate) struct DeletionTask {
    pub task_id: String,
    pub save_dir: String,
    pub file_name: String,
    pub url: String,
    pub status: i32,
    pub downloaded_bytes: i64,
    pub has_checkpoint: bool,
    pub record_flv: bool,
    pub main_resume: Option<String>,
    pub audio_resume: Option<String>,
    pub file_clear_state: FileClearState,
    pub unowned_path: bool,
    pub http_partial_name: String,
    pub audio_partial_name: String,
    pub audio_output_name: String,
}

pub(crate) async fn delete_inline_credential(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    properties: &str,
) -> Result<(), DbError> {
    let properties: TaskProperties = serde_json::from_str(properties)
        .map_err(|_| DbError::InvalidConfig("invalid stored task properties".into()))?;
    if let Some((id, site)) = properties.credential_ref.split_once("::") {
        sqlx::query("DELETE FROM config WHERE key = $1")
            .bind(format!("plugin.{id}.auth.{site}"))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

impl DeletionTask {
    pub(super) fn from_row(row: AnyRow) -> Result<Self, sqlx::Error> {
        let decision: String = row.try_get("exists_decision")?;
        let http_partial_name = row.try_get("http_partial_name")?;
        Ok(Self {
            task_id: row.try_get("id")?,
            save_dir: row.try_get("save_dir")?,
            file_name: row.try_get("file_name")?,
            url: row.try_get("url")?,
            status: row.try_get("status")?,
            downloaded_bytes: row.try_get("downloaded_bytes")?,
            has_checkpoint: row.try_get::<i32, _>("has_checkpoint")? != 0,
            record_flv: row.try_get::<i32, _>("record_flv")? != 0,
            main_resume: row.try_get("main_resume")?,
            audio_resume: row.try_get("audio_resume")?,
            file_clear_state: match row.try_get::<i32, _>("file_missing")? {
                2 => FileClearState::Cleared,
                3 => FileClearState::Pending,
                4 => FileClearState::RestartPending,
                _ => FileClearState::None,
            },
            unowned_path: crate::file_exists::ExistsDecision::from_db(&decision).has_unowned_path(),
            http_partial_name,
            audio_partial_name: row.try_get("audio_partial_name")?,
            audio_output_name: row.try_get("audio_output_name")?,
        })
    }
}

impl Db {
    /// 删除任务及其 RSS 回链，返回状态/回链实际改变的订阅源 ID（去重）。
    pub async fn delete_task(&self, id: &str) -> Result<Vec<String>, DbError> {
        self.delete_task_with_rss_reason(id, RSS_TASK_REMOVED).await
    }

    /// Batch-delete multiple tasks in a single transaction.
    /// Uses chunked IN clauses to respect SQLite's 999 variable limit.
    /// 返回状态/回链实际改变的订阅源 ID（去重）。
    pub async fn delete_tasks_batch(&self, ids: &[String]) -> Result<Vec<String>, DbError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut affected_sources = HashSet::new();
        let mut tx = self.pool.begin().await?;
        let mut receipts = Vec::new();
        const CHUNK: usize = 500;
        for chunk in ids.chunks(CHUNK) {
            let placeholders: String = (1..=chunk.len())
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");

            for table in ["task_segments", "torrent_files", "task_artifacts"] {
                let sql = format!("DELETE FROM {table} WHERE task_id IN ({placeholders})");
                let mut query = sqlx::query(AssertSqlSafe(sql));
                for id in chunk {
                    query = query.bind(id.as_str());
                }
                query.execute(&mut *tx).await?;
            }

            // Clean up task-owned completion journals and HLS checkpoints.
            for keys_chunk in chunk.chunks(CONFIG_KEY_TASKS_PER_STATEMENT.min(999 / 11)) {
                let sql = format!(
                    "DELETE FROM config WHERE key IN ({})",
                    numbered_placeholders(keys_chunk.len() * 11)
                );
                let mut query = sqlx::query(AssertSqlSafe(sql));
                for id in keys_chunk {
                    query = query
                        .bind(format!("bt_completion_top_{id}"))
                        .bind(format!("{}{id}", super::LANDED_OUTPUT_PREFIX))
                        .bind(format!("{}{id}", super::BT_PENDING_ARCHIVE_PREFIX))
                        .bind(format!("bt_completion_flat_{id}"))
                        .bind(format!("{}{id}", super::BT_MOVE_JOURNAL_PREFIX))
                        .bind(format!("hls_resume_{id}"))
                        .bind(format!("hls_audio_resume_{id}"))
                        .bind(format!("hls_filter_{id}"))
                        .bind(format!("hls_audio_filter_{id}"))
                        .bind(format!("{}{id}", super::EDIT_JOURNAL_PREFIX))
                        .bind(super::recording::key(id));
                }
                query.execute(&mut *tx).await?;
            }
            let rss_sql = format!(
                "UPDATE rss_items SET status = CASE WHEN status = {downloaded} THEN {ignored} ELSE status END, \
                 reason = CASE WHEN status = {downloaded} THEN '{RSS_TASK_REMOVED}' ELSE reason END, \
                 task_id = '' WHERE task_id IN ({placeholders}) RETURNING source_id",
                downloaded = RssItemStatus::Downloaded.as_i32(),
                ignored = RssItemStatus::Ignored.as_i32(),
            );
            let mut rss_query = sqlx::query_scalar(AssertSqlSafe(rss_sql));
            for id in chunk {
                rss_query = rss_query.bind(id.as_str());
            }
            let sources: Vec<String> = rss_query.fetch_all(&mut *tx).await?;
            affected_sources.extend(sources);

            let sql = format!(
                "DELETE FROM tasks WHERE id IN ({placeholders}) RETURNING NULLIF(edit_properties, '{{}}')"
            );
            let mut query = sqlx::query_scalar(AssertSqlSafe(sql));
            for id in chunk {
                query = query.bind(id.as_str());
            }
            let clear = format!(
                "UPDATE drop_folder_receipts SET conflict=0 WHERE conflict=2 AND task_id IN ({placeholders})"
            );
            let mut refusals = sqlx::query(AssertSqlSafe(clear));
            for id in chunk {
                refusals = refusals.bind(id.as_str());
            }
            refusals.execute(&mut *tx).await?;
            let properties: Vec<Option<String>> = query.fetch_all(&mut *tx).await?;
            for properties in properties.into_iter().flatten() {
                delete_inline_credential(&mut tx, &properties).await?;
            }
            receipts.extend(self.remux_scratch_for_tasks(&mut tx, chunk).await?);
        }
        super::subscriptions::collect_logins(&mut tx).await?;
        tx.commit().await?;
        self.reclaim_remux_scratch(receipts).await;
        let mut affected_sources: Vec<_> = affected_sources.into_iter().collect();
        affected_sources.sort_unstable();
        Ok(affected_sources)
    }

    pub(super) async fn remux_scratch_for_tasks(
        &self,
        tx: &mut sqlx::Transaction<'_, Any>,
        ids: &[impl AsRef<str>],
    ) -> Result<Vec<(String, String)>, DbError> {
        let sql = format!(
            "SELECT key, value FROM config WHERE key IN ({})",
            numbered_placeholders(ids.len())
        );
        let mut query = sqlx::query_as(AssertSqlSafe(sql));
        for id in ids {
            query = query.bind(crate::remux_scratch::scratch_receipt_key(id.as_ref()));
        }
        Ok(query.fetch_all(&mut **tx).await?)
    }

    pub(crate) async fn recover_deleted_remux_scratch(&self) -> Result<(), DbError> {
        let receipts = sqlx::query_as(
            "SELECT key, value FROM config
             WHERE SUBSTR(key, 1, LENGTH($1)) = $1 AND NOT EXISTS (
                 SELECT 1 FROM tasks WHERE id = SUBSTR(config.key, LENGTH($1) + 1)
             )",
        )
        .bind(crate::remux_scratch::SCRATCH_RECEIPT_PREFIX)
        .fetch_all(&self.pool)
        .await?;
        self.reclaim_remux_scratch(receipts).await;
        Ok(())
    }

    pub(super) async fn reclaim_remux_scratch(&self, receipts: Vec<(String, String)>) {
        for (key, receipt) in receipts {
            if let Err(error) = crate::remux_scratch::reclaim_scratch_receipt(&receipt).await {
                tracing::warn!(%key, %error, "could not reclaim remux scratch; keeping ownership receipt");
            } else if let Err(error) =
                sqlx::query("DELETE FROM config WHERE key = $1 AND value = $2")
                    .bind(&key)
                    .bind(receipt)
                    .execute(&self.pool)
                    .await
            {
                tracing::warn!(%key, %error, "could not clear reclaimed remux scratch receipt");
            }
        }
    }

    /// 批量删除前一次读出整批任务的删除上下文，替代逐任务查询
    /// （`get_exists_decision` / `load_audio_url` / `load_task_artifacts` /
    /// `list_task_ids_by_file`）。
    ///
    /// 产物名归属索引只覆盖这些任务实际所在的保存目录。
    pub(crate) async fn load_deletion_facts(
        &self,
        ids: &[String],
    ) -> Result<DeletionFacts, DbError> {
        const CHUNK: usize = 500;
        let mut facts = DeletionFacts::default();
        for chunk in ids.chunks(CHUNK) {
            let placeholders = numbered_placeholders(chunk.len());
            let sql = format!(select_cleanup_tasks!("WHERE id IN ({})"), placeholders);
            let mut query = sqlx::query(AssertSqlSafe(sql));
            for id in chunk {
                query = query.bind(id.as_str());
            }
            for row in query.fetch_all(&self.pool).await? {
                facts.tasks.push(DeletionTask::from_row(row)?);
            }
            #[cfg(feature = "bt")]
            {
                let sql = format!(
                    "SELECT t.id, c.value FROM tasks t JOIN config c ON c.key = 'bt_completion_flat_' || t.id WHERE t.id IN ({placeholders})"
                );
                let mut query = sqlx::query(AssertSqlSafe(sql));
                for id in chunk {
                    query = query.bind(id.as_str());
                }
                for row in query.fetch_all(&self.pool).await? {
                    facts
                        .flat_journals
                        .insert(row.try_get("id")?, row.try_get("value")?);
                }
            }

            let sql = format!(
                "SELECT task_id, file_name FROM task_artifacts WHERE task_id IN ({placeholders})"
            );
            let mut query = sqlx::query(AssertSqlSafe(sql));
            for id in chunk {
                query = query.bind(id.as_str());
            }
            for row in query.fetch_all(&self.pool).await? {
                facts
                    .artifacts
                    .entry(row.try_get("task_id")?)
                    .or_default()
                    .push(row.try_get("file_name")?);
            }
        }
        let mut save_dirs: Vec<_> = facts
            .tasks
            .iter()
            .map(|task| task.save_dir.as_str())
            .collect();
        save_dirs.sort_unstable();
        save_dirs.dedup();
        for chunk in save_dirs.chunks(CHUNK) {
            let placeholders = numbered_placeholders(chunk.len());
            // Cleared and restart-pending rows retain historical names, not file claims.
            // A task that never ran only holds a candidate name.
            let sql = format!(
                concat!(
                    "SELECT id, save_dir, CASE WHEN ",
                    task_has_run_sql!(),
                    " THEN file_name ELSE '' END AS file_name,
                            audio_partial_name, audio_output_name,
                            CASE WHEN status <> 3 THEN http_partial_name ELSE '' END AS http_partial_name
                     FROM tasks WHERE save_dir IN ({placeholders}) AND file_missing NOT IN (2, 4)
                     UNION ALL
                     SELECT tasks.id, tasks.save_dir, task_artifacts.file_name, '', '', ''
                     FROM task_artifacts JOIN tasks ON tasks.id = task_artifacts.task_id
                     WHERE tasks.save_dir IN ({placeholders}) AND tasks.file_missing NOT IN (2, 4)"
                ),
                placeholders = placeholders
            );
            let mut query = sqlx::query(AssertSqlSafe(sql));
            for dir in chunk {
                query = query.bind(*dir);
            }
            for row in query.fetch_all(&self.pool).await? {
                let save_dir: String = row.try_get("save_dir")?;
                let id: String = row.try_get("id")?;
                let owners = facts.file_owners.entry(save_dir).or_default();
                for column in [
                    "file_name",
                    "audio_partial_name",
                    "audio_output_name",
                    "http_partial_name",
                ] {
                    let name: String = row.try_get(column)?;
                    if !name.is_empty() {
                        owners.entry(name).or_default().push(id.clone());
                    }
                }
            }
            for (id, save_dir, name) in self.pending_publications(chunk).await? {
                let owners = facts.file_owners.entry(save_dir).or_default();
                owners.entry(name).or_default().push(id);
            }
        }
        Ok(facts)
    }

    /// 未完成的 BT 任务已经（或正要）移到保存目录的名字：`(id, save_dir, 名字)`。
    ///
    /// 完成哨兵与平铺记录在移动文件之前写入，状态 3 落库之后才失效；续跑会把 `file_name`
    /// 写回种子原名，所以不能拿 `file_name` 判断。
    pub(super) async fn pending_publications(
        &self,
        save_dirs: &[&str],
    ) -> Result<Vec<(String, String, String)>, DbError> {
        #[derive(serde::Deserialize)]
        struct FlatNames {
            names: HashMap<String, String>,
        }

        let sql = format!(
            "SELECT tasks.id, tasks.save_dir, config.key, config.value
             FROM tasks JOIN config ON config.key IN
                 ('bt_completion_top_' || tasks.id, 'bt_completion_flat_' || tasks.id)
             WHERE tasks.save_dir IN ({}) AND tasks.status <> 3
               AND tasks.file_missing NOT IN (2, 4)",
            numbered_placeholders(save_dirs.len())
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for dir in save_dirs {
            query = query.bind(*dir);
        }
        let mut out = Vec::new();
        for row in query.fetch_all(&self.pool).await? {
            let id: String = row.try_get("id")?;
            let save_dir: String = row.try_get("save_dir")?;
            let key: String = row.try_get("key")?;
            let value: String = row.try_get("value")?;
            if key.starts_with("bt_completion_top_") {
                out.push((id, save_dir, value));
                continue;
            }
            match serde_json::from_str::<FlatNames>(&value) {
                Ok(flat) => out.extend(
                    flat.names
                        .into_values()
                        .map(|name| (id.clone(), save_dir.clone(), name)),
                ),
                Err(error) => {
                    crate::logger::report_warning("db", "read flat completion names", &error);
                }
            }
        }
        Ok(out)
    }

    /// Delete a config entry by key.
    pub async fn delete_config(&self, key: &str) -> Result<(), DbError> {
        sqlx::query("DELETE FROM config WHERE key = $1")
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 列出已超过保留期的「已完成」任务 id：`status = 3`、`completed_at` 非空且早于
    /// `cutoff_secs`（Unix 秒），并排除做种中 / 排队做种的任务。最多返回 `limit` 条，
    /// 按完成时间从旧到新。
    pub async fn list_expired_completed_task_ids(
        &self,
        cutoff_secs: i64,
        limit: i64,
    ) -> Result<Vec<String>, DbError> {
        let rows = self
            .list_expired_completed_task_ids_after(cutoff_secs, limit, None)
            .await?;
        Ok(rows.into_iter().map(|(id, _)| id).collect())
    }

    /// 同 [`Self::list_expired_completed_task_ids`]，但从 `(completed_at, id)` 之后继续。
    /// `after` 为 `None` 时从头开始。返回 `(id, completed_at)`，调用方据此推进游标，
    /// 以免本轮要跳过的 id 占满一页后反复选中同一批。
    pub(crate) async fn list_expired_completed_task_ids_after(
        &self,
        cutoff_secs: i64,
        limit: i64,
        after: Option<(&str, &str)>,
    ) -> Result<Vec<(String, String)>, DbError> {
        let (after_completed_at, after_id) = after.unwrap_or(("", ""));
        let sql = format!(
            "SELECT id, completed_at FROM tasks
             WHERE status = 3 AND completed_at <> ''
               AND seeding_status NOT IN ({active}, {queued})
               AND (CASE WHEN completed_at = '' THEN 0 ELSE CAST(completed_at AS BIGINT) END) < $1
               AND ($2 = '' OR completed_at > $2 OR (completed_at = $2 AND id > $3))
             ORDER BY completed_at ASC, id ASC
             LIMIT $4",
            active = crate::model::SEEDING_STATUS_ACTIVE,
            queued = crate::model::SEEDING_STATUS_QUEUED,
        );
        let rows = sqlx::query(AssertSqlSafe(sql))
            .bind(cutoff_secs)
            .bind(after_completed_at)
            .bind(after_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push((row.try_get("id")?, row.try_get("completed_at")?));
        }
        Ok(out)
    }

    /// Delete all segment rows for a task (used when total_bytes changes on resume).
    pub async fn delete_segments(&self, task_id: &str) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(task_id)
            .execute(&mut *tx)
            .await?;
        // Discard representation evidence with the bytes it described.
        sqlx::query(
            "UPDATE tasks SET downloaded_bytes = 0, http_single_resume_bytes = 0,
                 http_resume_identity = '', src_cdn_bytes = 0, src_proxy_bytes = 0, src_nic_bytes = 0, src_peer_bytes = 0
             WHERE id = $1",
        )
        .bind(task_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Retire an unwritten layout without discarding an independent single-stream prefix.
    pub(crate) async fn delete_unwritten_segment_plan(
        &self,
        task_id: &str,
    ) -> Result<bool, DbError> {
        let deleted = sqlx::query(
            "DELETE FROM task_segments WHERE task_id = $1 AND NOT EXISTS (
                 SELECT 1 FROM task_segments WHERE task_id = $1 AND downloaded_bytes > 0
             )",
        )
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(deleted.rows_affected() > 0)
    }
}
