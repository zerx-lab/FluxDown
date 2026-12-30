//! 新建任务行。

use super::CREATE_BATCH_RETENTION_SECS;
use super::Db;
use super::chrono_now;
use super::insert_inline_credential;
use super::query::task_from_row;
use crate::db::TASK_COLUMNS;
use crate::error::DbError;
use crate::model::TaskInfo;
use sqlx::AssertSqlSafe;
use std::collections::HashMap;

/// 新建任务的完整落库行（[`Db::insert_new_tasks`]）。
///
/// 一行 INSERT 携带创建时已知的全部列，取代「INSERT + 多条 UPDATE」；
/// 字段全部借用调用方的准备结果，避免批量创建时逐字段复制。
#[derive(Default)]
pub struct NewTaskRow<'a> {
    pub id: &'a str,
    pub url: &'a str,
    pub file_name: &'a str,
    /// 文件名来源（见 `name_inferred` 迁移注释）。
    pub name_inferred: bool,
    pub(crate) manifest_singleton: bool,
    pub(crate) fresh_download: bool,
    pub name_explicit: bool,
    pub browser_source: Option<&'a crate::model::BrowserSource>,
    pub save_dir: &'a str,
    pub segments: i32,
    /// 初始状态：0 pending / 2 paused / 4 error（创建即失败）。
    pub status: i32,
    pub error_message: &'a str,
    pub proxy_url: &'a str,
    pub queue_id: &'a str,
    pub checksum: &'a str,
    pub ignore_tls_errors: bool,
    pub cookies: &'a str,
    pub referrer: &'a str,
    /// 请求头 JSON；空串 = 无。
    pub extra_headers_json: &'a str,
    pub origin_url: &'a str,
    pub audio_url: &'a str,
    pub resolver_plugin_id: &'a str,
    /// 多个插件同时匹配且站点无默认插件：首次起跑时询问用户（`resolver_choice_pending`）。
    pub resolver_choice_pending: bool,
    pub group_id: &'a str,
    pub resolver_item: &'a str,
    pub unattended: bool,
    /// `bt_selected_files` 列的编码值（`""` / `"all"` / `"0,2,5"`）。
    pub bt_selected_files: &'a str,
    /// Empty for legacy tasks, otherwise the immutable policy and its decision.
    pub bt_rule_state: &'a str,
    /// 分类目录路由列值（`CategoryRoute` JSON；空串 = 不路由）。
    pub category_route: &'a str,
    /// 浏览器捕获的非 GET 请求方法（`POST` 等）；空串 = GET。请求体不落库。
    pub request_method: &'a str,
    /// `.torrent` 字节；非空时同事务写入 `torrent_files`。
    pub torrent_file_bytes: &'a [u8],
    /// BT 选片（新任务按设置默认值落库）：按顺序下载 / 先下载首尾文件块。
    pub bt_sequential: bool,
    pub bt_first_last_pieces_first: bool,
    pub(crate) html_only: bool,
    pub(crate) hls_hint: bool,
    pub(crate) record_flv: bool,
    pub(crate) edit_properties: Option<&'a str>,
    pub(crate) inline_credentials: Option<&'a crate::model::AuthProfile>,
}

/// 批量建任务的幂等记录（[`Db::insert_new_tasks`] 与任务行同事务写入）。
pub struct CreateBatchRecord<'a> {
    pub batch_id: &'a str,
    /// 序列化后的逐项结果。
    pub results: &'a str,
}

impl Db {
    /// 插入新任务。`initial_status` 支持 0（pending，正常创建）与
    /// 2（paused，「稍后下载」——建任务不启动）；`queue_order` 自动追加
    /// 到目标队列末尾（现有最大值 +1）。
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_task(
        &self,
        id: &str,
        url: &str,
        file_name: &str,
        save_dir: &str,
        segments: i32,
        total_bytes: i64,
        proxy_url: &str,
        queue_id: &str,
        checksum: &str,
        initial_status: i32,
    ) -> Result<(), DbError> {
        self.insert_task_with_tls_policy(
            id,
            url,
            file_name,
            save_dir,
            segments,
            total_bytes,
            proxy_url,
            queue_id,
            checksum,
            false,
            initial_status,
        )
        .await
    }

    /// 插入带显式 TLS 证书策略的新任务。普通调用方使用 [`Self::insert_task`]，
    /// 默认严格验证；仅下载确认链路应传入 `ignore_tls_errors = true`。
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_task_with_tls_policy(
        &self,
        id: &str,
        url: &str,
        file_name: &str,
        save_dir: &str,
        segments: i32,
        total_bytes: i64,
        proxy_url: &str,
        queue_id: &str,
        checksum: &str,
        ignore_tls_errors: bool,
        initial_status: i32,
    ) -> Result<(), DbError> {
        let now = chrono_now();
        // 进程内建任务串行（单线程 actor）；跨进程并发（CLI --local 与 App
        // 同库）的罕见撞序由 (queue_order, created_at) 复合排序自然容忍。
        let next_order: i64 = sqlx::query_scalar(
            "SELECT CAST(COALESCE(MAX(queue_order), 0) + 1 AS BIGINT) FROM tasks WHERE queue_id = $1",
        )
        .bind(queue_id)
        .fetch_one(&self.pool)
        .await?;
        sqlx::query(
            "INSERT INTO tasks (id, url, file_name, save_dir, status, segments, total_bytes, created_at, proxy_url, queue_id, checksum, ignore_tls_errors, queue_order)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(id)
        .bind(url)
        .bind(file_name)
        .bind(save_dir)
        .bind(initial_status)
        .bind(segments)
        .bind(total_bytes)
        .bind(now)
        .bind(proxy_url)
        .bind(queue_id)
        .bind(checksum)
        .bind(i32::from(ignore_tls_errors))
        .bind(next_order as i32)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 单事务落库一批新任务（单个与批量创建共用同一路径）。
    ///
    /// - `queue_order`：每个目标队列只读一次 `MAX+1`，其后在内存递增；
    ///   与逐条追加得到的序列一致。
    /// - 每行一条携带全部列的 INSERT（不再 INSERT 后补 UPDATE），`.torrent`
    ///   字节同事务写入。
    /// - `batch` 非空时幂等记录与任务行同事务提交，并顺带清理过期记录；
    ///   `rows` 为空也会写入记录（全部被去重/拒绝的批次重放结果必须稳定）。
    /// - 返回与 `rows` 同序的持久化任务事实（事务内单次 `IN` 查询读回）。
    ///
    /// 任一步失败整个事务回滚，不留半成品。
    pub async fn insert_new_tasks(
        &self,
        rows: &[NewTaskRow<'_>],
        batch: Option<CreateBatchRecord<'_>>,
    ) -> Result<Vec<TaskInfo>, DbError> {
        self.insert_with_drop_receipt(rows, batch, None, None).await
    }

    pub(crate) async fn insert_with_drop_receipt(
        &self,
        rows: &[NewTaskRow<'_>],
        batch: Option<CreateBatchRecord<'_>>,
        receipt: Option<super::import_receipt::Receipt<'_>>,
        subscription: Option<super::import_receipt::SubscriptionReceipt<'_>>,
    ) -> Result<Vec<TaskInfo>, DbError> {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let created_at = now_secs.to_string();
        let explicit_properties = if rows.iter().any(|row| row.name_explicit) {
            Some(
                serde_json::to_string(&crate::model::TaskProperties {
                    name_explicit: true,
                    ..Default::default()
                })
                .map_err(|_| DbError::InvalidConfig("task properties encoding failed".into()))?,
            )
        } else {
            None
        };
        let mut tx = self.begin_write().await?;
        // 进程内建任务串行（单线程 actor）；跨进程并发（CLI --local 与 App
        // 同库）由 BEGIN IMMEDIATE 串行化写入，撞序仍由
        // (queue_order, created_at) 复合排序容忍。
        let mut next_order: HashMap<&str, i64> = HashMap::new();
        for row in rows {
            let order = match next_order.get_mut(row.queue_id) {
                Some(next) => {
                    let order = *next;
                    *next += 1;
                    order
                }
                None => {
                    let first: i64 = sqlx::query_scalar(
                        "SELECT CAST(COALESCE(MAX(queue_order), 0) + 1 AS BIGINT) FROM tasks WHERE queue_id = $1",
                    )
                    .bind(row.queue_id)
                    .fetch_one(&mut *tx)
                    .await?;
                    next_order.insert(row.queue_id, first + 1);
                    first
                }
            };
            let task_properties;
            let edit_properties = if row.fresh_download || row.browser_source.is_some() {
                let mut properties: crate::model::TaskProperties = match row.edit_properties {
                    Some(value) => serde_json::from_str(value).map_err(|error| {
                        DbError::InvalidConfig(format!("decode task properties: {error}"))
                    })?,
                    None => Default::default(),
                };
                properties.name_explicit |= row.name_explicit;
                properties.fresh_download |= row.fresh_download;
                if let Some(source) = row.browser_source {
                    properties.browser_source = Some(source.clone());
                }
                task_properties = serde_json::to_string(&properties).map_err(|_| {
                    DbError::InvalidConfig("task properties encoding failed".into())
                })?;
                task_properties.as_str()
            } else if let Some(properties) = row.edit_properties {
                properties
            } else if row.name_explicit {
                explicit_properties.as_deref().unwrap_or("{}")
            } else {
                "{}"
            };
            sqlx::query(
                "INSERT INTO tasks (id, url, file_name, name_inferred, save_dir, segments, status, error_message, \
                 created_at, proxy_url, queue_id, checksum, ignore_tls_errors, queue_order, cookies, referrer, \
                 extra_headers, origin_url, audio_url, resolver_plugin_id, group_id, resolver_item, unattended, \
                 bt_selected_files, resolver_choice_pending, category_route, request_method, \
                 bt_sequential, bt_first_last_pieces_first, html_only, edit_properties, hls_hint, manifest_singleton, record_flv, bt_rule_state) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, \
                 $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31, $32, $33, $34, $35)",
            )
            .bind(row.id)
            .bind(row.url)
            .bind(row.file_name)
            .bind(i32::from(row.name_inferred))
            .bind(row.save_dir)
            .bind(row.segments)
            .bind(row.status)
            .bind(row.error_message)
            .bind(created_at.as_str())
            .bind(row.proxy_url)
            .bind(row.queue_id)
            .bind(row.checksum)
            .bind(i32::from(row.ignore_tls_errors))
            .bind(order as i32)
            .bind(row.cookies)
            .bind(row.referrer)
            .bind(row.extra_headers_json)
            .bind(row.origin_url)
            .bind(row.audio_url)
            .bind(row.resolver_plugin_id)
            .bind(row.group_id)
            .bind(row.resolver_item)
            .bind(i32::from(row.unattended))
            .bind(row.bt_selected_files)
            .bind(i32::from(row.resolver_choice_pending))
            .bind(row.category_route)
            .bind(row.request_method)
            .bind(i32::from(row.bt_sequential))
            .bind(i32::from(row.bt_first_last_pieces_first))
            .bind(i32::from(row.html_only))
            .bind(edit_properties)
            .bind(i32::from(row.hls_hint))
            .bind(i32::from(row.manifest_singleton))
            .bind(i32::from(row.record_flv))
            .bind(row.bt_rule_state)
            .execute(&mut *tx)
            .await?;
            if let Some(profile) = row.inline_credentials {
                insert_inline_credential(&mut tx, profile).await?;
            }
            if !row.torrent_file_bytes.is_empty() {
                sqlx::query(
                    "INSERT INTO torrent_files (task_id, file_bytes) VALUES ($1, $2)
                     ON CONFLICT (task_id) DO UPDATE SET file_bytes = excluded.file_bytes",
                )
                .bind(row.id)
                .bind(row.torrent_file_bytes)
                .execute(&mut *tx)
                .await?;
            }
        }

        let mut loaded: HashMap<String, TaskInfo> = HashMap::with_capacity(rows.len());
        // SQLite 绑定变量上限 999；与 `load_tasks_by_ids` 同样分块。
        const CHUNK: usize = 500;
        for chunk in rows.chunks(CHUNK) {
            let placeholders: String = (1..=chunk.len())
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id IN ({placeholders})");
            let mut query = sqlx::query(AssertSqlSafe(sql));
            for row in chunk {
                query = query.bind(row.id);
            }
            let fetched = query.fetch_all(&mut *tx).await?;
            for fetched_row in &fetched {
                let task = task_from_row(fetched_row)?;
                loaded.insert(task.task_id.clone(), task);
            }
        }
        let mut tasks = Vec::with_capacity(rows.len());
        for row in rows {
            tasks.push(loaded.remove(row.id).ok_or(sqlx::Error::RowNotFound)?);
        }

        if let Some(receipt) = receipt {
            receipt
                .store(&mut tx, now_secs as i64, subscription.is_some())
                .await?;
        }
        if let Some(subscription) = subscription {
            subscription.store(&mut tx).await?;
        }
        if let Some(batch) = batch {
            sqlx::query(
                "INSERT INTO task_create_batches (batch_id, results, created_at) VALUES ($1, $2, $3)",
            )
            .bind(batch.batch_id)
            .bind(batch.results)
            .bind(now_secs as i64)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM task_create_batches WHERE created_at < $1")
                .bind(now_secs as i64 - CREATE_BATCH_RETENTION_SECS)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(tasks)
    }
}
