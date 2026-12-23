macro_rules! select_cleanup_tasks {
    ($where_clause:literal) => {
        concat!(
            "SELECT id, save_dir, file_name, url, status, downloaded_bytes,
                    exists_decision, file_missing, http_partial_name, audio_partial_name, audio_output_name, ",
            resume_checkpoint_sql!("tasks.id"),
            " AS has_checkpoint FROM tasks ",
            $where_clause
        )
    };
}
// Keep deletion/restart and resume on the same task-ID-scoped checkpoint predicate.
/// `file_name` 不再只是候选名的条件；用于 `FROM tasks` 的查询。BT 到完成期才避开重名，
/// 之前的名字可能是别的任务的成品，已移出的文件由 `Db::pending_publications` 认领；
/// 其余协议起跑时就已避开重名。
macro_rules! task_has_run_sql {
    () => {
        concat!(
            "(status = 3 OR (LOWER(SUBSTR(url, 1, 8)) <> 'magnet:?'
              AND SUBSTR(url, 1, 15) <> 'torrent-file://'
              AND (status IN (1, 5) OR downloaded_bytes > 0 OR http_partial_name <> ''
              OR audio_partial_name <> '' OR audio_output_name <> '' OR ",
            resume_checkpoint_sql!("tasks.id"),
            " = 1)))"
        )
    };
}

macro_rules! resume_checkpoint_sql {
    ($id:literal) => {
        concat!(
            "CASE WHEN EXISTS (SELECT 1 FROM task_segments WHERE task_id = ",
            $id,
            ")
               OR EXISTS (SELECT 1 FROM ed2k_blocks WHERE task_id = ",
            $id,
            ")
               OR EXISTS (SELECT 1 FROM config WHERE key IN
                   ('hls_resume_' || ",
            $id,
            ", 'hls_audio_resume_' || ",
            $id,
            "))
             THEN 1 ELSE 0 END"
        )
    };
}
mod activity;
mod bt;
mod config;
mod create;
mod dash;
mod delete;
mod devices;
mod ed2k;
mod hls;
mod open;
#[cfg(feature = "plugins")]
mod plugins;
mod progress;
mod query;
mod queues;
mod rss;
mod schema;
mod segments;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
mod update;
mod webhook;

use crate::error::DbError;
use activity::TASK_ACTIVITY_MAX_AGE_MS;
use activity::TASK_ACTIVITY_MAX_ROWS;
use activity::prune_task_activity;
pub use config::ConfigPatchError;
pub use create::CreateBatchRecord;
pub use create::NewTaskRow;
pub(crate) use dash::DashPairVideoCheckpoint;
pub(crate) use dash::DashRawVideo;
pub(crate) use delete::DeletionFileOwners;
pub(crate) use delete::DeletionTask;
pub use devices::LinkDeviceRow;
use devices::link_device_from_row;
pub use open::EngineWriteGuard;
use open::SQLITE_PRAGMAS;
#[cfg(test)]
pub(crate) use open::sqlite_url;
use query::TASK_COLUMNS;
pub use queues::FissionSpec;
pub use queues::GroupDirFacts;
pub use queues::GroupSiblingSpec;
pub use segments::SegmentInfo;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
pub use update::OfflineRenewalTarget;
pub(crate) use update::SourceChange;

use sqlx::Any;
use sqlx::any::AnyPoolOptions;
use sqlx::pool::PoolConnection;
use sqlx::{AssertSqlSafe, Row};

mod bt_guard;
#[cfg(any(target_os = "ios", all(test, unix)))]
mod ios_paths;
pub use bt_guard::{
    BT_GUARD_EVENT_RING, BtGuardBatch, BtGuardEntryOp, BtGuardEntryQuery, BtGuardEntryRow,
    BtGuardEventQuery, BtGuardEventRow, BtGuardLedgerRow, BtGuardPrune, BtGuardStrikeRow,
};

#[cfg(test)]
mod startup_tests;

/// 启动矫正时未完成的任务 ID（JSON 数组），自动恢复收尾后删除。引擎内部状态，不进设置与同步。
const STARTUP_RESUME_KEY: &str = "startup_resume_pending";
/// 任务改名 / 换目录的日志键前缀，后接任务 ID；删除任务时一并清掉。
pub(crate) const EDIT_JOURNAL_PREFIX: &str = "task_edit_move_";
/// BT 搬移日志的键前缀，见 [`crate::bt_move`]。
pub(crate) const BT_MOVE_JOURNAL_PREFIX: &str = "bt_move_";
/// 已落名、收尾未完的成品，见 [`crate::landed_output`]。
pub(crate) const LANDED_OUTPUT_PREFIX: &str = "landed_output_";
/// 归档授权已消费、搬移日志还没写下的 BT 任务。
pub(crate) const BT_PENDING_ARCHIVE_PREFIX: &str = "bt_pending_archive_";

// A cancelled durable write must not return a differently configured SQLite
// connection to the pool.
pub(crate) struct DurableStorageWrite {
    connection: PoolConnection<Any>,
    backend: Backend,
    restored: bool,
}

impl Drop for DurableStorageWrite {
    fn drop(&mut self) {
        if !self.restored {
            self.connection.close_on_drop();
        }
    }
}

impl DurableStorageWrite {
    pub(crate) async fn begin(&mut self) -> Result<sqlx::Transaction<'_, Any>, sqlx::Error> {
        use sqlx::Connection as _;

        match self.backend {
            Backend::Sqlite => self.connection.begin_with("BEGIN IMMEDIATE").await,
            Backend::Postgres => {
                let mut tx = self.connection.begin().await?;
                sqlx::query("SET LOCAL synchronous_commit = on")
                    .execute(&mut *tx)
                    .await?;
                Ok(tx)
            }
        }
    }
}

async fn clear_hls_checkpoints(
    tx: &mut sqlx::Transaction<'_, Any>,
    id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM config WHERE key IN ($1, $2, $3, $4, $5)")
        .bind(format!("hls_resume_{id}"))
        .bind(format!("hls_audio_resume_{id}"))
        .bind(format!("hls_filter_{id}"))
        .bind(format!("hls_audio_filter_{id}"))
        .bind(format!("{LANDED_OUTPUT_PREFIX}{id}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Number of tasks per config cleanup statement (ten parameters each, under SQLite's 999 limit).
const CONFIG_KEY_TASKS_PER_STATEMENT: usize = 95;

/// `$1,$2,…,$n` 占位符列表（两后端共用的编号占位符）。
fn numbered_placeholders(n: usize) -> String {
    (1..=n)
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// 数据库后端类型，由连接 URL 的 scheme 决定。
///
/// 仅在**无法统一 SQL 文本**的少数分支处使用（DDL 方言差异、
/// `wal_checkpoint` 等 SQLite 专属操作）；常规查询两后端共用同一份
/// `$N` 占位符 SQL。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backend {
    Sqlite,
    Postgres,
}

impl Backend {
    fn from_url(url: &str) -> Result<Self, DbError> {
        let lower = url.trim_start().to_ascii_lowercase();
        if lower.starts_with("sqlite:") {
            Ok(Self::Sqlite)
        } else if lower.starts_with("postgres:") || lower.starts_with("postgresql:") {
            Ok(Self::Postgres)
        } else {
            Err(DbError::UnsupportedUrl(url.to_owned()))
        }
    }
}

#[derive(Clone)]
pub struct Db {
    pool: sqlx::AnyPool,
    backend: Backend,
    /// CDN 上传租约已知为空的内存缓存，空闲 peek 据此免读数据库。
    cdn_lease_known_empty: Arc<AtomicBool>,
    activity_lock: Arc<tokio::sync::Mutex<()>>,
    // Serializes a verified link with download finalizers that replace existing files.
    pub(crate) reuse_publication: Arc<tokio::sync::Mutex<()>>,
    pub(crate) intermediate_outputs: Arc<crate::path_guard::IntermediateOutputs>,
    pub(crate) moving_outputs: Arc<crate::path_guard::IntermediateOutputs>,
    /// 引擎开始停机：可省的长收尾（转封装）立即放弃，让已发布的成品赶在退出前记成完成。
    /// 每个 `DownloadManager` 各持一份。
    pub(crate) closing: tokio_util::sync::CancellationToken,
    #[cfg(feature = "plugins")]
    pub(crate) completion_hook_outputs: crate::write_leases::CompletionHookOutputs,
    /// 任务整表快照「读库 + 发出」与终态进度帧发出之间的顺序门，见
    /// [`Self::lock_event_order`]。
    event_order_gate: Arc<tokio::sync::Mutex<()>>,
    /// 下载中任务的速度历史（进度报告器与 daemon 查询共享），见 [`crate::speed_history`]。
    speed_history_live: Arc<crate::model::SpeedHistoryLive>,
}

/// 批量建任务幂等记录的保留期（秒）。过期记录在写入新记录的同一事务中清理，
/// 不设周期任务（空闲零唤醒）。
const CREATE_BATCH_RETENTION_SECS: i64 = 7 * 24 * 60 * 60;

/// 文件跟踪扫描的最小任务投影（[`Db::load_file_tracking_rows`]）。扫描只需
/// 要判定「目标路径是否被活跃任务占用」和「已完成任务的产物是否还在盘上」，
/// 走 [`TASK_COLUMNS`] 的全列反序列化在几万任务规模下是纯浪费。
#[derive(Debug, Clone)]
pub struct FileTrackingRow {
    pub task_id: String,
    pub save_dir: String,
    pub file_name: String,
    /// 库中当前的「文件已丢失」标志，用于只上报真正的边沿变化。
    pub file_missing: bool,
    pub is_directory: bool,
    /// 0/1/5 = 活跃（占用目标路径），3 = 已完成（待探测）。
    pub status: i32,
}

impl Db {
    /// 批量持久化源端活动：一个事务内按入参顺序逐条插入（ID 随之递增）、只裁剪一次。
    /// 返回与入参一一对应的结果：任务已删除（不产生孤儿行）的项为 `None`。
    /// 整个批次要么全部提交要么全部回滚。
    pub async fn append_task_activities(
        &self,
        activities: &[crate::model::TaskActivity],
    ) -> Result<Vec<Option<crate::model::TaskActivity>>, DbError> {
        self.append_task_activities_pruning(
            activities,
            crate::model::timestamp_ms() - TASK_ACTIVITY_MAX_AGE_MS,
            TASK_ACTIVITY_MAX_ROWS,
        )
        .await
    }

    /// [`Self::append_task_activities`] 的保留参数显式版本（测试用小容量覆盖裁剪边界）。
    async fn append_task_activities_pruning(
        &self,
        activities: &[crate::model::TaskActivity],
        cutoff_ms: i64,
        max_rows: i64,
    ) -> Result<Vec<Option<crate::model::TaskActivity>>, DbError> {
        if activities.is_empty() {
            return Ok(Vec::new());
        }
        let _guard = self.activity_lock.lock().await;
        let mut tx = self.pool.begin().await?;
        let mut saved = Vec::with_capacity(activities.len());
        let mut inserted_any = false;
        for activity in activities {
            let id: Option<i64> = sqlx::query_scalar(
                "INSERT INTO task_activity (task_id, timestamp_ms, kind, message, status) \
                 SELECT $1, $2, $3, $4, $5 WHERE EXISTS (SELECT 1 FROM tasks WHERE id = $1) RETURNING id",
            )
            .bind(&activity.task_id)
            .bind(activity.timestamp_ms)
            .bind(&activity.kind)
            .bind(&activity.message)
            .bind(activity.status)
            .fetch_optional(&mut *tx)
            .await?;
            inserted_any |= id.is_some();
            saved.push(id.map(|id| crate::model::TaskActivity {
                id,
                ..activity.clone()
            }));
        }
        if inserted_any {
            prune_task_activity(&mut tx, cutoff_ms, max_rows).await?;
        }
        tx.commit().await?;
        Ok(saved)
    }

    async fn connect_uninitialized(url: &str) -> Result<Self, DbError> {
        sqlx::any::install_default_drivers();
        let backend = Backend::from_url(url)?;
        let max_connections = if backend == Backend::Sqlite && url.contains(":memory:") {
            1
        } else {
            5
        };
        let mut options = AnyPoolOptions::new().max_connections(max_connections);
        if backend == Backend::Sqlite {
            // 常驻一条连接且不回收：最后一条连接关闭会触发 checkpoint 并删除
            // -wal/-shm，之后下次查询重建，空闲时周期性唤醒 NAS 硬盘。
            options = options
                .min_connections(1)
                .idle_timeout(None)
                .max_lifetime(None);
        }
        let pool = options
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    if conn.backend_name() == "SQLite" {
                        sqlx::raw_sql(SQLITE_PRAGMAS).execute(&mut *conn).await?;
                        let cache = format!(
                            "PRAGMA cache_size=-{};",
                            crate::mem_budget::current().sqlite_cache_kib
                        );
                        sqlx::raw_sql(AssertSqlSafe(cache))
                            .execute(&mut *conn)
                            .await?;
                    }
                    Ok(())
                })
            })
            .connect(url)
            .await?;
        Ok(Self {
            pool,
            backend,
            activity_lock: Arc::new(tokio::sync::Mutex::new(())),
            event_order_gate: Arc::new(tokio::sync::Mutex::new(())),
            reuse_publication: Arc::default(),
            intermediate_outputs: Arc::default(),
            moving_outputs: Arc::default(),
            closing: tokio_util::sync::CancellationToken::new(),
            #[cfg(feature = "plugins")]
            completion_hook_outputs: Default::default(),
            cdn_lease_known_empty: Arc::new(AtomicBool::new(false)),
            speed_history_live: Arc::default(),
        })
    }

    /// 空闲时归还 SQLite 连接池占着的内存，返回关闭的连接数（PostgreSQL 不处理，恒为 0）。
    ///
    /// 并发查询会把连接池撑到上限（5 条），之后这些连接一直常驻：每条各有一个 sqlx 工作线程、
    /// 预编译语句缓存和按需增长到 `cache_size` 的页缓存。这里关闭除一条之外的全部**空闲**连接，
    /// 再对留下的那条执行 `PRAGMA shrink_memory` 释放页缓存；正在使用的连接不受影响，下次并发
    /// 查询按需重建。全程不读写磁盘：WAL 模式下只有最后一条连接关闭才会 checkpoint 并删除
    /// `-wal` / `-shm`，因此始终留一条（与 `min_connections(1)` 的空闲静默约定一致）。
    ///
    /// # Errors
    ///
    /// 关闭连接或执行 `PRAGMA shrink_memory` 失败。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), fluxdown_engine::error::DbError> {
    /// use fluxdown_engine::db::Db;
    /// let db = Db::connect("sqlite::memory:").await?;
    /// let closed = db.release_idle_memory().await?;
    /// assert_eq!(closed, 0);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn release_idle_memory(&self) -> Result<usize, DbError> {
        if self.backend != Backend::Sqlite {
            return Ok(0);
        }
        // 先把空闲连接全部拿在手里（`try_acquire` 只取空闲连接、从不新建），再决定去留。
        let mut idle = Vec::new();
        while let Some(connection) = self.pool.try_acquire() {
            idle.push(connection);
        }
        let Some(mut kept) = idle.pop() else {
            return Ok(0);
        };
        let closed = idle.len();
        for connection in idle {
            connection.close().await?;
        }
        sqlx::raw_sql("PRAGMA shrink_memory;")
            .execute(&mut *kept)
            .await?;
        Ok(closed)
    }

    /// 供同 crate 的子系统模块（如 [`crate::speed_history`]）执行自有表的查询。
    pub(crate) fn pool(&self) -> &sqlx::AnyPool {
        &self.pool
    }

    /// 获取事件顺序门。同一数据库句柄（含所有克隆）共用一把门。
    ///
    /// 整表快照先读库、后发帧；任务完成则是先落库 `status=3`、后发终态进度帧。
    /// 两者并发时，读库早于落库的快照可能晚于终态帧发出，把已完成的行改回
    /// 「下载中」（该任务之后没有新快照时会永久停在旧状态）。
    ///
    /// 约定：快照在持门期间完成「读库 + 发出」；进度汇报器发非活跃态
    /// （完成 / 失败 / 暂停）帧前先取门；actor 之外先落库再读库发帧的路径
    /// （如做种状态帧）同样在持门期间「读库 + 发出」。这样落库发生在快照读取之后的任务，
    /// 其终态帧必然排在该快照之后；落库先于读取的任务，快照读到的已是新状态。
    /// 持门期间不得等待进度汇报器。
    pub async fn lock_event_order(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.event_order_gate.lock().await
    }

    pub(crate) async fn http_checksum_discard(
        &self,
        task_id: &str,
    ) -> Result<Option<crate::file_hash::PersistentFileVersion>, DbError> {
        let marker: String =
            sqlx::query_scalar("SELECT http_checksum_discard FROM tasks WHERE id = $1")
                .bind(task_id)
                .fetch_one(&self.pool)
                .await?;
        if marker.is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&marker)
            .map(Some)
            .map_err(|error| DbError::InvalidConfig(error.to_string()))
    }

    pub(crate) async fn begin_http_checksum_discard(
        &self,
        task_id: &str,
        version: &crate::file_hash::PersistentFileVersion,
    ) -> Result<(), DbError> {
        let marker = serde_json::to_string(version)
            .map_err(|error| DbError::InvalidConfig(error.to_string()))?;
        sqlx::query("UPDATE tasks SET http_checksum_discard = $1 WHERE id = $2")
            .bind(marker)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // 0 = present, 1 = unexpectedly missing, 2 = explicitly cleared,
    // 3 = explicit unlink pending. The scanner may only write states 0 and 1.
    pub(crate) async fn begin_task_file_clear(&self, id: &str) -> Result<bool, DbError> {
        let result = sqlx::query(
            "UPDATE tasks SET file_missing = 3 WHERE id = $1 AND status = 3 AND file_missing = 0",
        )
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub(crate) async fn pending_task_file_clears(
        &self,
    ) -> Result<Vec<(String, String, String)>, DbError> {
        let rows = sqlx::query(
            "SELECT id, save_dir, file_name FROM tasks WHERE status = 3 AND file_missing = 3",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)))
            .collect()
    }

    // Publish the reserved name before the downloader can create any resumable state.
    pub(crate) async fn bind_missing_task_restart(
        &self,
        id: &str,
        name: &str,
    ) -> Result<bool, DbError> {
        let mut tx = self.pool.begin().await?;
        let properties: Option<String> = sqlx::query_scalar(
            "UPDATE tasks SET file_name = $1, file_missing = 0 WHERE id = $2 AND file_missing = 4
             RETURNING edit_properties",
        )
        .bind(name)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(properties) = properties else {
            tx.rollback().await?;
            return Ok(false);
        };
        // Binding clears RestartPending; keep the new-copy intent for any later worker.
        let mut properties: crate::model::TaskProperties = serde_json::from_str(&properties)
            .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
        if !properties.fresh_download {
            properties.fresh_download = true;
            let properties = serde_json::to_string(&properties)
                .map_err(|_| DbError::InvalidConfig("task properties encoding failed".into()))?;
            sqlx::query("UPDATE tasks SET edit_properties = $1 WHERE id = $2")
                .bind(properties)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    #[cfg(feature = "bt")]
    fn decode_web_seeds(json: &str) -> Result<Vec<String>, DbError> {
        serde_json::from_str(json)
            .map_err(|error| DbError::InvalidConfig(format!("BT web seeds: {error}")))
    }

    /// 先读后写事务的入口。SQLite 的 deferred 事务在 SELECT 之后升级为写锁时，
    /// 若写锁被占或读快照已过期会立即返回 SQLITE_BUSY（不走 busy_timeout）；
    /// `BEGIN IMMEDIATE` 在开始时就拿写锁，冲突时按 busy_timeout 等待。
    /// PostgreSQL 的 READ COMMITTED 无此问题，沿用普通事务。
    async fn begin_write(&self) -> Result<sqlx::Transaction<'static, Any>, sqlx::Error> {
        match self.backend {
            Backend::Sqlite => self.pool.begin_with("BEGIN IMMEDIATE").await,
            Backend::Postgres => self.pool.begin().await,
        }
    }

    /// Recheck detached scan results before the actor removes task records.
    pub async fn unexpectedly_missing_task_ids(
        &self,
        ids: &[String],
    ) -> Result<Vec<String>, DbError> {
        let mut results = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let placeholders = (1..=chunk.len())
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT id FROM tasks WHERE status = 3 AND file_missing = 1 AND id IN ({placeholders})"
            );
            let mut query = sqlx::query_scalar::<Any, String>(AssertSqlSafe(sql));
            for id in chunk {
                query = query.bind(id.as_str());
            }
            results.extend(query.fetch_all(&self.pool).await?);
        }
        Ok(results)
    }

    // -----------------------------------------------------------------------
    // Task derived-artifact registry (plugin outputs, e.g. transcoded mp4)
    // -----------------------------------------------------------------------

    /// 登记任务的衍生产物文件名（同 `save_dir` 下的相对文件名，如插件转码
    /// 产物 `<stem>.mp4`）。删除任务且勾选删除文件时随任务文件一并删除。
    ///
    /// 幂等：重复登记同名产物为 no-op。
    pub async fn add_task_artifact(&self, task_id: &str, file_name: &str) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO task_artifacts (task_id, file_name) VALUES ($1, $2)
             ON CONFLICT (task_id, file_name) DO NOTHING",
        )
        .bind(task_id)
        .bind(file_name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Config KV store
    // -----------------------------------------------------------------------

    /// Get a single config value by key.
    const DASH_PAIR_VIDEO_PREFIX: &'static str = "dash-pair-video:";
    pub(crate) const DASH_FINALIZED_CHECKPOINT: &'static str = "dash-finalized";

    pub(crate) async fn durable_storage_write(&self) -> Result<DurableStorageWrite, DbError> {
        let mut write = DurableStorageWrite {
            connection: self.pool.acquire().await?,
            backend: self.backend,
            restored: self.backend != Backend::Sqlite,
        };
        if self.backend == Backend::Sqlite {
            // FULL syncs the WAL at commit. This checkout alone uses it.
            sqlx::query("PRAGMA synchronous=FULL")
                .execute(&mut *write.connection)
                .await?;
        }
        Ok(write)
    }

    /// 返回现有 CDN 上传租约，或原子写入新租约并清空旧 pending 快照。
    pub async fn lease_cdn_reports(&self, lease_json: &str) -> Result<String, DbError> {
        self.cdn_lease_known_empty.store(false, Ordering::Release);
        let mut transaction = self.begin_write().await?;
        let existing: Option<String> =
            sqlx::query_scalar("SELECT value FROM config WHERE key = 'cdn_report_lease'")
                .fetch_optional(&mut *transaction)
                .await?;
        if let Some(existing) = existing.filter(|value| !value.trim().is_empty()) {
            transaction.rollback().await?;
            return Ok(existing);
        }
        sqlx::query(
            "INSERT INTO config (key, value) VALUES ('cdn_report_lease', $1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(lease_json)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO config (key, value) VALUES ('cdn_pending_reports', '')
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(lease_json.to_owned())
    }

    /// 只在 batch ID 匹配当前租约时原子清空。
    pub async fn ack_cdn_report_lease(&self, batch_id: &str) -> Result<bool, DbError> {
        let mut transaction = self.pool.begin().await?;
        let existing: Option<String> =
            sqlx::query_scalar("SELECT value FROM config WHERE key = 'cdn_report_lease'")
                .fetch_optional(&mut *transaction)
                .await?;
        let matches = existing
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|value| {
                value
                    .get("batchId")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .is_some_and(|stored| stored == batch_id);
        if !matches {
            transaction.rollback().await?;
            return Ok(false);
        }
        sqlx::query("UPDATE config SET value = '' WHERE key = 'cdn_report_lease'")
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        self.cdn_lease_known_empty.store(true, Ordering::Release);
        Ok(true)
    }

    /// 读取当前 CDN 上传租约；已知为空时直接返回 None，不触碰数据库。
    pub async fn peek_cdn_report_lease(&self) -> Result<Option<String>, DbError> {
        if self.cdn_lease_known_empty.load(Ordering::Acquire) {
            return Ok(None);
        }
        let lease = self
            .get_config("cdn_report_lease")
            .await?
            .filter(|value| !value.trim().is_empty());
        if lease.is_none() {
            self.cdn_lease_known_empty.store(true, Ordering::Release);
        }
        Ok(lease)
    }

    /// CDN 加速网络关闭：抹掉待上传样本与未确认租约（值已为空时不写）。
    pub async fn discard_cdn_reports(&self) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE config SET value = '' \
             WHERE key IN ('cdn_pending_reports', 'cdn_report_lease') AND value <> ''",
        )
        .execute(&self.pool)
        .await?;
        self.cdn_lease_known_empty.store(true, Ordering::Release);
        Ok(())
    }

    pub(crate) async fn lock_reuse_publication(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.reuse_publication.lock().await
    }

    pub(crate) fn try_lock_reuse_publication(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Arc::clone(&self.reuse_publication).try_lock_owned().ok()
    }

    pub(crate) async fn can_search_reuse(&self, id: &str) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM tasks WHERE id = $1 AND exists_decision = ''
               AND group_id = '' AND resolver_item = '' AND manifest_singleton = 0",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .is_some())
    }

    pub(crate) async fn reuse_candidate_paths(
        &self,
        excluded: &str,
        digest: Option<&str>,
        size: Option<u64>,
    ) -> Result<Vec<(String, String)>, DbError> {
        // Probe the two indexes independently: ordering by a CASE over a union
        // would sort every completed download for every incoming file.
        let mut paths = Vec::new();
        if let Some(digest) = digest {
            let hash = crate::file_hash::hash_spec(crate::file_hash::HashAlgorithm::Sha256, digest);
            paths = sqlx::query_as(
                "SELECT save_dir, file_name FROM tasks WHERE status = 3 AND id <> $1
                 AND file_name <> '' AND file_missing NOT IN (2, 4) AND file_hash = $2
                 ORDER BY completed_at DESC LIMIT 16",
            )
            .bind(excluded)
            .bind(hash)
            .fetch_all(&self.pool)
            .await?;
        }
        if let Some(size) = size.and_then(|n| i64::try_from(n).ok()) {
            // Completed rows can still have the initial unknown size (0).
            // Only probe that bucket for an explicit digest. Each lookup stays
            // index-ordered, and check_file verifies actual length and SHA-256.
            let unknown = (digest.is_some() && size != 0).then_some(0);
            for bytes in std::iter::once(size).chain(unknown) {
                let candidates = sqlx::query_as::<_, (String, String)>(
                    "SELECT save_dir, file_name FROM tasks WHERE status = 3 AND id <> $1
                     AND file_name <> '' AND file_missing NOT IN (2, 4) AND total_bytes = $2
                     ORDER BY completed_at DESC LIMIT 32",
                )
                .bind(excluded)
                .bind(bytes)
                .fetch_all(&self.pool)
                .await?;
                let matched = paths.len();
                for path in candidates {
                    if !paths[..matched].contains(&path) {
                        paths.push(path);
                    }
                }
            }
            // Artifact sizes are not recorded. Bound the input *before* joining
            // rather than using the size of the parent as the artifact size.
            let artifacts = sqlx::query_as::<_, (String, String)>(
                "SELECT t.save_dir, a.file_name FROM
                 (SELECT task_id, file_name FROM task_artifacts LIMIT 16) a
                 JOIN tasks t ON t.id = a.task_id
                 WHERE t.status = 3 AND t.id <> $1 AND t.file_missing NOT IN (2, 4)",
            )
            .bind(excluded)
            .fetch_all(&self.pool)
            .await?;
            paths.extend(artifacts);
        }
        Ok(paths)
    }

    pub(crate) async fn reused_file_paths(&self) -> Result<Vec<(String, String, String)>, DbError> {
        Ok(sqlx::query_as(
            "SELECT id, save_dir, file_name FROM tasks WHERE status = 3 AND exists_decision = $1",
        )
        .bind(crate::file_exists::ExistsDecision::Reuse.as_db())
        .fetch_all(&self.pool)
        .await?)
    }

    /// 按「跳过」认领了已有文件的任务（正在起跑或已完成）的 `(save_dir, file_name)`。
    #[cfg(feature = "bt")]
    pub(crate) async fn skipped_file_paths(&self) -> Result<Vec<(String, String)>, DbError> {
        Ok(sqlx::query_as(
            "SELECT save_dir, file_name FROM tasks
             WHERE status IN (1, 3, 5) AND exists_decision = $1 AND file_missing = 0",
        )
        .bind(crate::file_exists::ExistsDecision::Skip.as_db())
        .fetch_all(&self.pool)
        .await?)
    }

    /// Atomically persist a segment split: upsert the new child segment **and**
    /// shrink the parent's `end_byte` in a single transaction.
    ///
    /// This prevents the scenario where the process crashes between the two
    /// operations, leaving overlapping byte ranges that `validate_coverage`
    /// would have to reset.
    #[allow(clippy::too_many_arguments)]
    pub async fn persist_split(
        &self,
        task_id: &str,
        child_index: i32,
        child_start: i64,
        child_end: i64,
        child_downloaded: i64,
        parent_index: i32,
        parent_new_end: i64,
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        // 1. Upsert child segment (DELETE + INSERT).
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1 AND segment_index = $2")
            .bind(task_id)
            .bind(child_index)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO task_segments (task_id, segment_index, start_byte, end_byte, downloaded_bytes)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(task_id)
        .bind(child_index)
        .bind(child_start)
        .bind(child_end)
        .bind(child_downloaded)
        .execute(&mut *tx)
        .await?;
        // 2. Shrink parent's end_byte.
        sqlx::query(
            "UPDATE task_segments SET end_byte = $1
             WHERE task_id = $2 AND segment_index = $3",
        )
        .bind(parent_new_end)
        .bind(task_id)
        .bind(parent_index)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 原子持久化【开放式首段合并】：延长父段 `end_byte` 并删除全部被吸收的
    /// Pending 段行，单事务提交（与 `persist_split` 对称——防止崩溃残留
    /// 重叠/缺口区间，否则 resume 时 `validate_coverage` 会整体重置进度）。
    pub async fn persist_merge(
        &self,
        task_id: &str,
        parent_index: i32,
        parent_new_end: i64,
        absorbed: &[i32],
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE task_segments SET end_byte = $1
             WHERE task_id = $2 AND segment_index = $3",
        )
        .bind(parent_new_end)
        .bind(task_id)
        .bind(parent_index)
        .execute(&mut *tx)
        .await?;
        for idx in absorbed {
            sqlx::query("DELETE FROM task_segments WHERE task_id = $1 AND segment_index = $2")
                .bind(task_id)
                .bind(*idx)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 单条目清单原地改写任务的落盘目标（外部无 UI 入口的自动裂变单条目
    /// 分支，D6）：不建组，仅覆盖 `save_dir`/`file_name`/`total_bytes`/
    /// `category_route`，`checksum` 清空（旧值针对改写前的下载目标，保留必致校验失败）。
    pub async fn rewrite_task_for_item(
        &self,
        id: &str,
        save_dir: &str,
        file_name: &str,
        total_bytes: i64,
        category_route: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET save_dir = $1, file_name = $2, total_bytes = $3, checksum = '', \
             category_route = $4 WHERE id = $5",
        )
        .bind(save_dir)
        .bind(file_name)
        .bind(total_bytes)
        .bind(category_route)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 读取旧版遗留的已配对设备名册（按最近活跃降序），仅供 daemon 向 agent
    /// 一次性迁移（`link_migration_export`）；互联状态现由 agent 自行持久化。
    pub async fn link_load_devices(&self) -> Result<Vec<LinkDeviceRow>, DbError> {
        let rows = sqlx::query(
            "SELECT fingerprint, identity_pub, name, platform, link_secret, candidates, paired_at, last_seen_at
             FROM link_devices ORDER BY last_seen_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(link_device_from_row)
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    fn decode_offline_delivery(
        stored: &str,
    ) -> Result<Vec<crate::model::OfflineDeliverySource>, DbError> {
        if stored.is_empty() {
            Ok(Vec::new())
        } else {
            serde_json::from_str(stored)
                .map_err(|_| DbError::InvalidConfig("invalid stored offline delivery".into()))
        }
    }

    pub async fn offline_renewal_target(
        &self,
        id: &str,
    ) -> Result<Option<OfflineRenewalTarget>, DbError> {
        let revision: Option<(i64, i32)> = sqlx::query_as(
            "SELECT offline_failure_revision, offline_failure_audio FROM tasks
             WHERE id = $1 AND status = 4 AND error_message <> ''
               AND unattended <> 0 AND offline_renewal_revoked = 0 AND offline_audio_cleanup = ''",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some((failure_revision, failure_audio)) = revision else {
            return Ok(None);
        };
        let audio_only = self.offline_audio_renewal_base(id).await?.is_some();
        // Legacy failures lack attribution. For those only, retain the old
        // checkpoint-based choice of which delivery domain to exclude.
        let failed_audio = failure_audio == 1 || (failure_audio == 0 && audio_only);
        // The source and error must still belong to the revision whose
        // retained-video checkpoint we inspected.
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT error_message, CASE WHEN $3 <> 0 THEN audio_url ELSE url END,
                    offline_delivery FROM tasks
             WHERE id = $1 AND status = 4 AND error_message <> '' AND offline_failure_revision = $2
               AND unattended <> 0 AND offline_renewal_revoked = 0 AND offline_audio_cleanup = ''",
        )
        .bind(id)
        .bind(failure_revision)
        .bind(i32::from(failed_audio))
        .fetch_optional(&self.pool)
        .await?;
        let Some((error_message, active_url, stored)) = row else {
            return Ok(None);
        };
        let domain = Self::decode_offline_delivery(&stored)?
            .into_iter()
            .find(|source| source.url == active_url)
            .and_then(|source| source.domain);
        Ok(Some(OfflineRenewalTarget {
            audio_only,
            failed_audio,
            failure_revision,
            error_message,
            domain,
        }))
    }
}

fn chrono_now() -> String {
    let now = std::time::SystemTime::now();
    let since_epoch = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}", since_epoch.as_secs())
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

pub(crate) async fn insert_inline_credential(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    profile: &crate::model::AuthProfile,
) -> Result<(), DbError> {
    let key = format!("plugin.{}.auth.{}", profile.plugin_id, profile.site);
    let value = serde_json::to_string(profile)
        .map_err(|_| DbError::InvalidConfig("task credentials encoding failed".into()))?;
    sqlx::query("INSERT INTO config (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
        .bind(key)
        .bind(value)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
