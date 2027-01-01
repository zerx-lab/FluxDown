//! 任务行读取与列表查询。

use super::Db;
use super::FileTrackingRow;
use super::delete::DeletionTask;
use super::update::SourceChange;
use crate::error::DbError;
use crate::model::FileClearState;
use crate::model::SourceBytes;
use crate::model::TaskInfo;
use sqlx::AssertSqlSafe;
use sqlx::Row;
use sqlx::any::AnyRow;

/// 把 `AnyRow` 手动映射为 [`TaskInfo`]（列名 `id`→字段 `task_id`）。
///
/// 迁移新增列（`proxy_url`/`queue_id`/`checksum`/`file_missing`）用防御性
/// `unwrap_or_default`/`unwrap_or`，与既有字段风格一致；运行路径下这些列已由
/// `add_column_if_missing` 补齐。
pub(super) fn task_from_row(row: &AnyRow) -> Result<TaskInfo, sqlx::Error> {
    let file_state = row.try_get::<i32, _>("file_missing").unwrap_or_default();
    Ok(TaskInfo {
        task_id: row.try_get("id")?,
        url: row.try_get("url")?,
        file_name: row.try_get("file_name")?,
        save_dir: row.try_get("save_dir")?,
        status: row.try_get("status")?,
        downloaded_bytes: row.try_get("downloaded_bytes")?,
        total_bytes: row.try_get("total_bytes")?,
        error_message: row.try_get("error_message")?,
        offline_failure_revision: row.try_get("offline_failure_revision")?,
        created_at: row.try_get("created_at")?,
        proxy_url: row.try_get("proxy_url").unwrap_or_default(),
        queue_id: row.try_get("queue_id").unwrap_or_default(),
        checksum: row.try_get("checksum").unwrap_or_default(),
        ignore_tls_errors: row.try_get::<i32, _>("ignore_tls_errors").unwrap_or(0) != 0,
        file_missing: matches!(file_state, 1 | 2),
        file_clear_state: match file_state {
            2 => FileClearState::Cleared,
            3 => FileClearState::Pending,
            4 => FileClearState::RestartPending,
            _ => FileClearState::None,
        },
        is_directory: row.try_get::<i32, _>("is_directory")? != 0,
        duplicate_download: row.try_get::<i32, _>("status")? == 3
            && row.try_get::<&str, _>("exists_decision")?
                == crate::file_exists::ExistsDecision::Reuse.as_db(),
        completed_at: row.try_get("completed_at").unwrap_or_default(),
        file_hash: row.try_get("file_hash").unwrap_or_default(),
        segments: row.try_get("segments").unwrap_or(0),
        queue_order: row.try_get("queue_order").unwrap_or(0),
        uploaded_bytes: row.try_get("uploaded_bytes").unwrap_or_default(),
        uploaded_at_completion: row.try_get("uploaded_at_completion").unwrap_or_default(),
        seeding_status: row.try_get("seeding_status").unwrap_or_default(),
        seeding_message: row.try_get("seeding_message").unwrap_or_default(),
        seeding_time_secs: row.try_get("seeding_time_secs").unwrap_or_default(),
        seed_ratio_limit_milli: row.try_get("seed_ratio_limit_milli").unwrap_or(-2),
        seed_post_ratio_limit_milli: row.try_get("seed_post_ratio_limit_milli").unwrap_or(-2),
        seed_time_limit_minutes: row.try_get("seed_time_limit_minutes").unwrap_or(-2),
        seed_inactive_time_limit_minutes: row
            .try_get("seed_inactive_time_limit_minutes")
            .unwrap_or(-2),
        seed_upload_limit_bps: row.try_get("seed_upload_limit_bps").unwrap_or(0),
        bt_sequential: row.try_get::<i32, _>("bt_sequential").unwrap_or(0) != 0,
        bt_first_last_pieces_first: row
            .try_get::<i32, _>("bt_first_last_pieces_first")
            .unwrap_or(0)
            != 0,
        bt_download_limit_bps: row.try_get("bt_download_limit_bps").unwrap_or(0),
        bt_super_seeding: row.try_get::<i32, _>("bt_super_seeding").unwrap_or(0) != 0,
        referrer: row.try_get("referrer").unwrap_or_default(),
        group_id: row.try_get("group_id").unwrap_or_default(),
        rss_source_id: row.try_get("rss_source_id").unwrap_or_default(),
        origin_url: row.try_get("origin_url").unwrap_or_default(),
        auto_route: row.try_get("auto_route").unwrap_or_default(),
        source_bytes: SourceBytes {
            cdn: row.try_get("src_cdn_bytes").unwrap_or_default(),
            proxy: row.try_get("src_proxy_bytes").unwrap_or_default(),
            nic: row.try_get("src_nic_bytes").unwrap_or_default(),
            peer: row.try_get("src_peer_bytes").unwrap_or_default(),
        },
        properties: serde_json::from_str(row.try_get::<&str, _>("edit_properties")?)
            .map_err(|error| sqlx::Error::Decode(Box::new(error)))?,
        html_only: row.try_get::<i32, _>("html_only")? != 0,
        record_flv: row.try_get::<i32, _>("record_flv")? != 0,
        hls_hint: row.try_get::<i32, _>("hls_hint")? != 0,
        request_method: row.try_get("request_method").unwrap_or_default(),
    })
}

pub(super) const TASK_COLUMNS: &str = "id, url, file_name, save_dir, status, downloaded_bytes, total_bytes, error_message, created_at, proxy_url, queue_id, checksum, ignore_tls_errors, file_missing, is_directory, completed_at, file_hash, segments, queue_order, uploaded_bytes, uploaded_at_completion, seeding_status, seeding_message, seeding_time_secs, seed_ratio_limit_milli, seed_post_ratio_limit_milli, seed_time_limit_minutes, seed_inactive_time_limit_minutes, seed_upload_limit_bps, bt_sequential, bt_first_last_pieces_first, bt_download_limit_bps, bt_super_seeding, referrer, group_id, rss_source_id, origin_url, auto_route, src_cdn_bytes, src_proxy_bytes, src_nic_bytes, src_peer_bytes, edit_properties, html_only, hls_hint, record_flv, exists_decision, request_method, offline_failure_revision";

impl Db {
    /// 读取批量建任务的幂等记录；`None` = 该 `batch_id` 尚未提交过。
    pub async fn load_create_batch_results(
        &self,
        batch_id: &str,
    ) -> Result<Option<String>, DbError> {
        let results: Option<String> =
            sqlx::query_scalar("SELECT results FROM task_create_batches WHERE batch_id = $1")
                .bind(batch_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(results)
    }

    /// 读取任务的请求上下文，返回 `(cookies, referrer, extra_headers_json)`。
    /// 任务不存在返回 `None`；旧库缺列已由 init_schema 迁移兜底（列恒存在）。
    pub async fn load_task_request_context(
        &self,
        id: &str,
    ) -> Result<Option<(String, String, String)>, DbError> {
        let row = sqlx::query("SELECT cookies, referrer, extra_headers FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| {
            (
                r.try_get("cookies").unwrap_or_default(),
                r.try_get("referrer").unwrap_or_default(),
                r.try_get("extra_headers").unwrap_or_default(),
            )
        }))
    }

    /// User-added BEP 19 sources, separate from the original torrent or magnet.
    #[cfg(feature = "bt")]
    pub(crate) async fn task_web_seeds(&self, task_id: &str) -> Result<Vec<String>, DbError> {
        let json: Option<String> =
            sqlx::query_scalar("SELECT bt_web_seeds FROM tasks WHERE id = $1")
                .bind(task_id)
                .fetch_optional(&self.pool)
                .await?;
        json.as_deref()
            .map_or_else(|| Ok(Vec::new()), Self::decode_web_seeds)
    }

    pub async fn load_all_tasks(&self) -> Result<Vec<TaskInfo>, DbError> {
        let sql = format!("SELECT {TASK_COLUMNS} FROM tasks ORDER BY created_at DESC");
        let rows = sqlx::query(AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await?;
        let mut tasks = Vec::with_capacity(rows.len());
        for row in &rows {
            tasks.push(task_from_row(row)?);
        }
        Ok(tasks)
    }

    /// 「全部暂停」的持久化目标。等待重试和重连的任务由调度器从内存追加。
    ///
    /// # Errors
    /// 查询任务状态失败时返回数据库错误。
    pub async fn pause_all_task_ids(&self) -> Result<Vec<String>, DbError> {
        sqlx::query_scalar(
            "SELECT id FROM tasks WHERE status IN (0, 1, 5)
             OR (status = 3 AND seeding_status IN ($1, $2))",
        )
        .bind(crate::model::SEEDING_STATUS_ACTIVE)
        .bind(crate::model::SEEDING_STATUS_QUEUED)
        .fetch_all(&self.pool)
        .await
        .map_err(Into::into)
    }

    /// 加载文件跟踪扫描所需的最小投影：活跃（0/1/5，用于目标路径占用判定）
    /// 与已完成（3，待探测）的任务，只取必要列且不排序。相对
    /// [`Self::load_all_tasks`] 省掉全表全列反序列化与一次排序——扫描每 5 分钟
    /// （headless）或每次窗口获焦（桌面）跑一遍，几万任务时这是主要开销。
    pub async fn load_file_tracking_rows(&self) -> Result<Vec<FileTrackingRow>, DbError> {
        let rows = sqlx::query(
            "SELECT id, save_dir, file_name, file_missing, is_directory, status FROM tasks \
             WHERE status IN (0, 1, 3, 5) AND file_missing IN (0, 1)",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(FileTrackingRow {
                task_id: row.try_get("id")?,
                save_dir: row.try_get("save_dir").unwrap_or_default(),
                file_name: row.try_get("file_name").unwrap_or_default(),
                file_missing: row.try_get::<i32, _>("file_missing").unwrap_or(0) != 0,
                is_directory: row.try_get::<i32, _>("is_directory")? != 0,
                status: row.try_get("status")?,
            });
        }
        Ok(out)
    }

    pub async fn load_task_by_id(&self, id: &str) -> Result<Option<TaskInfo>, DbError> {
        Ok(self.load_task_for_resume(id).await?.map(|(task, _)| task))
    }

    pub(crate) async fn load_task_for_resume(
        &self,
        id: &str,
    ) -> Result<Option<(TaskInfo, SourceChange)>, DbError> {
        let sql = format!("SELECT {TASK_COLUMNS}, source_changed FROM tasks WHERE id = $1");
        let row = sqlx::query(AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(row) => Ok(Some((
                task_from_row(&row)?,
                SourceChange::from_db(row.try_get("source_changed")?),
            ))),
            None => Ok(None),
        }
    }

    /// URL 去重候选集：活跃/排队状态（pending/downloading/paused/preparing）
    /// 任务的 `(id, url, resolver_item)`。刻意不下推字符串比较到 SQL——`url` 列存的是原始
    /// 值（可能带 fragment），去重比较前需要先按 fragment 归一化，交给调用方
    /// 用同一套归一化规则处理。任务量通常是几十到几百条，一次性取回后在
    /// 内存比较比逐条查询更省 round-trip。
    /// 由链接解析成的磁力任务另给一条原链接，再次添加原链接时仍能认出它。
    pub async fn active_task_urls(&self) -> Result<Vec<(String, String, String)>, DbError> {
        let rows = sqlx::query(
            "SELECT id, url, resolver_item,
                 CASE WHEN LOWER(SUBSTR(url, 1, 8)) = 'magnet:?' THEN origin_url ELSE '' END
                     AS resolved_from
             FROM tasks WHERE status IN (0, 1, 2, 5) AND html_only = 0 AND record_flv = 0",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let id: String = row.try_get("id")?;
            let resolver_item: String = row.try_get("resolver_item")?;
            let resolved_from: String = row.try_get("resolved_from")?;
            if !resolved_from.is_empty() {
                // 新链接比较前已经解码，这里也给解码后的地址。
                let source =
                    crate::thunder::decode_thunder_url(&resolved_from).unwrap_or(resolved_from);
                out.push((id.clone(), source, resolver_item.clone()));
            }
            out.push((id, row.try_get("url")?, resolver_item));
        }
        Ok(out)
    }

    /// 全部任务的 `(id, save_dir)`；文件已清除的任务只留历史路径，不在其中。
    pub(crate) async fn task_save_dirs(&self) -> Result<Vec<(String, String)>, DbError> {
        let rows = sqlx::query("SELECT id, save_dir FROM tasks WHERE file_missing NOT IN (2, 4)")
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push((row.try_get("id")?, row.try_get("save_dir")?));
        }
        Ok(out)
    }

    /// 同 [`Self::list_task_ids_by_file`]，但不算没起跑过的任务：它们的 `file_name` 只是候选名，
    /// 磁盘上的同名文件不归它们。
    pub(crate) async fn list_file_owners(
        &self,
        save_dir: &str,
        file_name: &str,
    ) -> Result<Vec<String>, DbError> {
        let rows = sqlx::query(concat!(
            "SELECT id FROM tasks WHERE save_dir = $1 AND file_missing NOT IN (2, 4)
             AND ((file_name = $2 AND ",
            task_has_run_sql!(),
            ") OR audio_output_name = $2 OR audio_partial_name = $2
                  OR (status <> 3 AND http_partial_name = $2))
             UNION
             SELECT tasks.id FROM task_artifacts JOIN tasks ON tasks.id = task_artifacts.task_id
             WHERE tasks.save_dir = $1 AND tasks.file_missing NOT IN (2, 4)
               AND task_artifacts.file_name = $2"
        ))
        .bind(save_dir)
        .bind(file_name)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(row.try_get("id")?);
        }
        for (id, _, name) in self.pending_publications(&[save_dir]).await? {
            if name == file_name && !out.contains(&id) {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// Batch-load multiple tasks by ID with chunked IN clauses
    /// (same pattern as `delete_tasks_batch`).
    pub async fn load_tasks_by_ids(&self, ids: &[String]) -> Result<Vec<TaskInfo>, DbError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut results = Vec::with_capacity(ids.len());
        // SQLite has a max variable limit of 999; chunk to stay safe.
        const CHUNK: usize = 500;
        for chunk in ids.chunks(CHUNK) {
            let placeholders: String = (1..=chunk.len())
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id IN ({placeholders})");
            let mut query = sqlx::query(AssertSqlSafe(sql));
            for id in chunk {
                query = query.bind(id.as_str());
            }
            let rows = query.fetch_all(&self.pool).await?;
            for row in &rows {
                results.push(task_from_row(row)?);
            }
        }
        Ok(results)
    }

    /// 读取任务已登记的衍生产物文件名列表（可能为空）。
    pub async fn load_task_artifacts(&self, task_id: &str) -> Result<Vec<String>, DbError> {
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT file_name FROM task_artifacts WHERE task_id = $1")
                .bind(task_id)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows)
    }

    pub(crate) async fn has_other_task_artifacts(
        &self,
        task_id: &str,
        file_name: &str,
    ) -> Result<bool, DbError> {
        let row: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM task_artifacts WHERE task_id = $1 AND file_name <> $2 LIMIT 1",
        )
        .bind(task_id)
        .bind(file_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    pub(crate) async fn has_task_artifact(
        &self,
        task_id: &str,
        name: &str,
    ) -> Result<bool, DbError> {
        Ok(
            sqlx::query("SELECT 1 FROM task_artifacts WHERE task_id = $1 AND file_name = $2")
                .bind(task_id)
                .bind(name)
                .fetch_optional(&self.pool)
                .await?
                .is_some(),
        )
    }

    pub(crate) async fn has_registered_http_partial(
        &self,
        task_id: &str,
        name: &str,
    ) -> Result<bool, DbError> {
        let found: i32 = sqlx::query_scalar(
            "SELECT CASE WHEN EXISTS (
                 SELECT 1 FROM tasks WHERE id = $1 AND http_partial_name = $2
             ) THEN 1 ELSE 0 END",
        )
        .bind(task_id)
        .bind(name)
        .fetch_one(&self.pool)
        .await?;
        Ok(found != 0)
    }

    /// Read the path and evidence for named-file cleanup from one database snapshot.
    pub(crate) async fn load_cleanup_task(
        &self,
        id: &str,
    ) -> Result<Option<DeletionTask>, DbError> {
        let row = sqlx::query(select_cleanup_tasks!("WHERE id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(DeletionTask::from_row).transpose()?)
    }

    /// Task-bound progress or registered partials and media tracks can prove a
    /// worker started even before its first progress update was persisted.
    pub(crate) async fn has_resume_checkpoint(&self, task_id: &str) -> Result<bool, DbError> {
        let found: i32 = sqlx::query_scalar(concat!(
            "SELECT CASE WHEN EXISTS (
                 SELECT 1 FROM tasks WHERE id = $1 AND status <> 3 AND file_missing NOT IN (2, 4)
                   AND (http_partial_name = file_name || $2
                        OR (audio_url <> '' AND (audio_partial_name <> '' OR audio_output_name <> '')))
             ) THEN 1 ELSE ",
            resume_checkpoint_sql!("$1"),
            " END"
        ))
        .bind(task_id)
        .bind(crate::path_guard::TEMP_EXT)
        .fetch_one(&self.pool)
        .await?;
        Ok(found != 0)
    }

    /// 同一 `save_dir` 下其他**未完成**任务已登记的 `file_name` 列表。
    ///
    /// HTTP finalize 占名冲突时用作 dedup 避让集:兄弟任务在启动期已把
    /// dedup 后的最终名落库,但其 `.fdownloading` 临时文件可能尚未创建,
    /// 仅凭磁盘探测会把该名误判为空闲,造成两条任务 `file_name` 指向同一
    /// 磁盘名(误删其一即毁对方产物)。已完成任务(status=3)无需列出——
    /// 其产物在磁盘上,dedup 的磁盘探测自然避开。
    pub async fn list_active_sibling_file_names(
        &self,
        save_dir: &str,
        exclude_task_id: &str,
    ) -> Result<Vec<String>, DbError> {
        let rows = sqlx::query(
            "SELECT file_name FROM tasks
             WHERE save_dir = $1 AND id <> $2 AND status <> 3 AND file_name <> ''",
        )
        .bind(save_dir)
        .bind(exclude_task_id)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(row.try_get("file_name")?);
        }
        Ok(out)
    }

    /// 把 `save_dir` 下 `file_name` 登记为自己产物名的全部任务 id。
    ///
    /// 删除任务文件前用来确认该名字没有同时属于别的任务：两条任务的 `file_name`
    /// 指向同一磁盘名时，删除其一不得带走对方的产物。已清理（2）与待从零重下（4）的
    /// 记录只保留历史名，不算认领，与 `load_deletion_facts` 同口径。
    pub async fn list_task_ids_by_file(
        &self,
        save_dir: &str,
        file_name: &str,
    ) -> Result<Vec<String>, DbError> {
        let rows = sqlx::query(
            "SELECT id FROM tasks WHERE save_dir = $1 AND file_missing NOT IN (2, 4)
             AND (file_name = $2 OR audio_output_name = $2 OR audio_partial_name = $2
                  OR (status <> 3 AND http_partial_name = $2))
             UNION
             SELECT tasks.id FROM task_artifacts JOIN tasks ON tasks.id = task_artifacts.task_id
             WHERE tasks.save_dir = $1 AND tasks.file_missing NOT IN (2, 4)
               AND task_artifacts.file_name = $2",
        )
        .bind(save_dir)
        .bind(file_name)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(row.try_get("id")?);
        }
        Ok(out)
    }

    /// 读取首次下载记录的原始版本标识，返回 `(orig_etag, orig_last_modified)`。
    /// 旧任务（升级前创建、列为默认空）或服务器未提供时返回 `("", "")`。
    pub async fn get_task_validator(&self, id: &str) -> Result<(String, String), DbError> {
        let row = sqlx::query("SELECT orig_etag, orig_last_modified FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(row) => Ok((
                row.try_get("orig_etag").unwrap_or_default(),
                row.try_get("orig_last_modified").unwrap_or_default(),
            )),
            None => Ok((String::new(), String::new())),
        }
    }

    // 启动时同一快照读取名称和来源，避免在两次查询之间把用户改名当成占位名。
    pub(crate) async fn load_task_name(&self, id: &str) -> Result<(String, bool), DbError> {
        let row = sqlx::query("SELECT file_name, name_inferred FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        Ok((
            row.try_get("file_name")?,
            row.try_get::<i32, _>("name_inferred")? != 0,
        ))
    }

    /// 读取 `(name_inferred, resp_name, resp_mime)`；任务不存在时为「显式、无证据」，
    /// 完成期据此不做任何改名。
    pub async fn get_task_naming_state(&self, id: &str) -> Result<(bool, String, String), DbError> {
        let row =
            sqlx::query("SELECT name_inferred, resp_name, resp_mime FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        match row {
            Some(row) => Ok((
                row.try_get::<i32, _>("name_inferred")? != 0,
                row.try_get("resp_name")?,
                row.try_get("resp_mime")?,
            )),
            None => Ok((false, String::new(), String::new())),
        }
    }

    /// 任务是否仍待多插件选择（读不到 / 任务不存在按 false）。
    pub async fn is_task_resolver_choice_pending(&self, id: &str) -> Result<bool, DbError> {
        let row = sqlx::query("SELECT resolver_choice_pending FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .map(|r| r.try_get::<i32, _>("resolver_choice_pending").unwrap_or(0) != 0)
            .unwrap_or(false))
    }

    /// 读取任务的 resolver 插件 ID（空串 = 无）。
    pub async fn get_task_resolver(&self, id: &str) -> Result<String, DbError> {
        let row = sqlx::query("SELECT resolver_plugin_id FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .map(|r| {
                r.try_get::<String, _>("resolver_plugin_id")
                    .unwrap_or_default()
            })
            .unwrap_or_default())
    }

    /// 读取任务的二段解析标识（空串 = 无）。由链接解析成的磁力任务已解除插件绑定，不再需要
    /// 二段解析，也算无；磁力链接本身拆出的清单成员没有 `origin_url`，仍靠它区分条目。
    pub async fn get_task_resolver_item(&self, task_id: &str) -> Result<String, DbError> {
        let row = sqlx::query(
            "SELECT CASE WHEN LOWER(SUBSTR(url, 1, 8)) = 'magnet:?' AND origin_url <> ''
                 AND resolver_plugin_id = '' THEN '' ELSE resolver_item END
                 AS resolver_item FROM tasks WHERE id = $1",
        )
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row
            .map(|r| r.try_get::<String, _>("resolver_item").unwrap_or_default())
            .unwrap_or_default())
    }

    /// 任务是否为无人值守创建（读不到/任务不存在按 false 兜底）。
    pub async fn is_task_unattended(&self, task_id: &str) -> Result<bool, DbError> {
        let row = sqlx::query("SELECT unattended FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row
            .map(|r| r.try_get::<i32, _>("unattended").unwrap_or(0) != 0)
            .unwrap_or(false))
    }

    /// 读取逐任务「文件已存在」决定（'' / rename / overwrite / skip）；任务不存在按 '' 处理。
    pub async fn get_exists_decision(&self, task_id: &str) -> Result<String, DbError> {
        let row = sqlx::query("SELECT exists_decision FROM tasks WHERE id = $1")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await?;
        match row {
            Some(r) => Ok(r.try_get::<String, _>("exists_decision")?),
            None => Ok(String::new()),
        }
    }

    /// 任务的分类目录路由列值（空串 = 不路由 / 任务不存在）。
    pub async fn load_task_category_route(&self, id: &str) -> Result<String, DbError> {
        let route: Option<String> =
            sqlx::query_scalar("SELECT category_route FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(route.unwrap_or_default())
    }

    /// 任务落库的非 GET 请求方法（空串 = GET / 任务不存在）。
    pub async fn load_task_request_method(&self, id: &str) -> Result<String, DbError> {
        let method: Option<String> =
            sqlx::query_scalar("SELECT request_method FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(method.unwrap_or_default())
    }

    pub(crate) async fn has_http_download_checkpoint(
        &self,
        task_id: &str,
    ) -> Result<bool, DbError> {
        let found: i32 = sqlx::query_scalar(
            "SELECT CASE WHEN http_resume_identity <> '' OR http_partial_name = file_name || $2
                 THEN 1 ELSE 0 END FROM tasks WHERE id = $1",
        )
        .bind(task_id)
        .bind(crate::path_guard::TEMP_EXT)
        .fetch_one(&self.pool)
        .await?;
        Ok(found != 0)
    }

    pub(crate) async fn load_offline_delivery(
        &self,
        id: &str,
    ) -> Result<Vec<crate::model::OfflineDeliverySource>, DbError> {
        let stored: String = sqlx::query_scalar("SELECT offline_delivery FROM tasks WHERE id = $1")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        Self::decode_offline_delivery(&stored)
    }
}
