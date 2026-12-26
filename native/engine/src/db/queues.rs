//! 命名队列、任务组与排队顺序。

use super::Db;
use super::STARTUP_RESUME_KEY;
use super::chrono_now;
use super::config::ConfigPatchError;
use crate::error::DbError;
use crate::model::GroupInfo;
use crate::model::MAIN_QUEUE_ID;
use crate::model::QueueInfo;
use sqlx::Row;
use sqlx::any::AnyRow;

/// 把 `AnyRow` 映射为 [`GroupInfo`]。
pub(super) fn group_from_row(row: &AnyRow) -> Result<GroupInfo, sqlx::Error> {
    Ok(GroupInfo {
        group_id: row.try_get("id")?,
        name: row.try_get("name")?,
        source_url: row.try_get("source_url").unwrap_or_default(),
        save_dir: row.try_get("save_dir").unwrap_or_default(),
        created_at: row.try_get("created_at")?,
    })
}

/// 任务组的目录事实（[`Db::load_group_dir_facts`]），供删除成员后的空目录清理使用。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupDirFacts {
    pub group_id: String,
    pub name: String,
    /// 组根目录。
    pub save_dir: String,
    /// 组根推导前的基础目录（用户选的 / 分类或归档结果）；空 = 旧版组。
    pub base_dir: String,
}

/// [`Db::fission_into_group`] 的单个兄弟任务描述（清单中母任务之外的条目）。
#[derive(Debug, Clone, Default)]
pub struct GroupSiblingSpec {
    pub id: String,
    pub file_name: String,
    pub save_dir: String,
    pub resolver_item: String,
    pub total_bytes: i64,
    /// 0=pending（正常裂变，随后按容量 start/入队）或 2=paused（清单总大小
    /// 超阈值静默转 paused，见 `FISSION_AUTO_START_MAX_TOTAL_BYTES`）。
    pub status: i32,
}

/// [`Db::fission_into_group`] 的裂变请求：组行字段 + 母任务改写字段 + 兄弟
/// 任务列表。母任务的队列/代理/TLS 策略/分段数/resolver 插件绑定/请求上下文
/// （cookies/referrer/extra_headers）和浏览器来源由 `fission_into_group`
/// 内部从 DB 读回并复制给每个兄弟任务，无需在此重复携带。
#[derive(Debug, Clone, Default)]
pub struct FissionSpec {
    pub group_id: String,
    pub group_name: String,
    pub group_save_dir: String,
    /// 组根推导前的基础目录（见 [`GroupDirFacts::base_dir`]）。
    pub group_base_dir: String,
    pub group_source_url: String,
    pub mother_task_id: String,
    pub mother_resolver_item: String,
    pub mother_file_name: String,
    pub mother_save_dir: String,
    pub mother_total_bytes: i64,
    pub mother_status: i32,
    pub siblings: Vec<GroupSiblingSpec>,
}

impl Db {
    /// 标记任务为排队做种（活动做种数达上限，等待槽位）。
    /// 不动 seeding_time_secs——排队期间不计时。
    pub async fn set_task_seeding_queued(&self, task_id: &str) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE tasks SET seeding_status = 8, seeding_message = $1, seeding_started_at = 0 WHERE id = $2",
        )
        .bind(crate::model::SEEDING_QUEUED_MESSAGE)
        .bind(task_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 启动恢复已收尾（或用户关闭了自动恢复）：名单只留 `waiting`，即等着数据收拾完再恢复的
    /// 任务。它们的恢复请求只在内存里，此时被强杀后下次启动仍要恢复。
    pub(crate) async fn keep_startup_resume(&self, waiting: &[String]) -> Result<(), DbError> {
        if waiting.is_empty() {
            return self.delete_config(STARTUP_RESUME_KEY).await;
        }
        let list = serde_json::to_string(waiting)
            .map_err(|error| DbError::InvalidConfig(error.to_string()))?;
        self.set_config(STARTUP_RESUME_KEY, &list).await
    }

    async fn load_startup_resume(&self) -> Result<Vec<String>, DbError> {
        match self.get_config(STARTUP_RESUME_KEY).await? {
            Some(text) => serde_json::from_str(&text)
                .map_err(|error| DbError::InvalidConfig(error.to_string())),
            None => Ok(Vec::new()),
        }
    }

    /// 任务为搬移或改属性停下、结束后要恢复：期间被强杀，下次启动仍要恢复。
    pub(crate) async fn add_startup_resume(&self, task_id: &str) -> Result<(), DbError> {
        let mut waiting = self.load_startup_resume().await?;
        if waiting.iter().any(|id| id == task_id) {
            return Ok(());
        }
        waiting.push(task_id.to_owned());
        self.keep_startup_resume(&waiting).await
    }

    /// 等待中的任务已恢复或不再需要恢复：移出名单。
    pub(crate) async fn drop_startup_resume(&self, task_id: &str) -> Result<(), DbError> {
        let mut waiting = self.load_startup_resume().await?;
        let before = waiting.len();
        waiting.retain(|id| id != task_id);
        if waiting.len() == before {
            return Ok(());
        }
        self.keep_startup_resume(&waiting).await
    }

    /// 设置项 `default_queue_id` 指向已不存在的队列时改回内置主队列，并与下一配置 revision
    /// 同事务提交。返回新的 revision；配置无需改动时为 `None`，不写库。
    ///
    /// 空值本就等同主队列，保持不动。删除队列后调用；启动时也调用一次，收敛旧版本删除队列后
    /// 留下的悬空值。
    pub async fn repair_default_queue(&self) -> Result<Option<u64>, ConfigPatchError> {
        macro_rules! on_dangling_default_queue {
            ($statement:literal) => {
                concat!(
                    $statement,
                    " WHERE key = 'default_queue_id' AND value <> ''",
                    " AND value NOT IN (SELECT id FROM queues)"
                )
            };
        }
        // 绝大多数调用配置有效：先用普通读判断，不为空操作去拿写锁。
        let dangling: Option<String> =
            sqlx::query_scalar(on_dangling_default_queue!("SELECT value FROM config"))
                .fetch_optional(&self.pool)
                .await
                .map_err(DbError::from)?;
        if dangling.is_none() {
            return Ok(None);
        }
        let mut transaction = self.begin_write().await.map_err(DbError::from)?;
        let repaired = sqlx::query(on_dangling_default_queue!("UPDATE config SET value = $1"))
            .bind(MAIN_QUEUE_ID)
            .execute(&mut *transaction)
            .await
            .map_err(DbError::from)?
            .rows_affected();
        if repaired == 0 {
            return Ok(None);
        }
        let next = Self::stored_config_revision(&mut transaction)
            .await?
            .checked_add(1)
            .ok_or(ConfigPatchError::RevisionOverflow)?;
        Self::store_config_revision(&mut transaction, next).await?;
        transaction.commit().await.map_err(DbError::from)?;
        Ok(Some(next))
    }

    // -----------------------------------------------------------------------
    // Named queue CRUD
    // -----------------------------------------------------------------------

    /// Insert a new named download queue.
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_queue(
        &self,
        id: &str,
        name: &str,
        speed_limit_kbps: i64,
        upload_limit_kbps: i64,
        max_concurrent: i32,
        default_save_dir: &str,
        position: i32,
        default_segments: i32,
        default_user_agent: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO queues (id, name, speed_limit_kbps, upload_limit_kbps, max_concurrent, default_save_dir, position, default_segments, default_user_agent)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id)
        .bind(name)
        .bind(speed_limit_kbps)
        .bind(upload_limit_kbps)
        .bind(max_concurrent)
        .bind(default_save_dir)
        .bind(position)
        .bind(default_segments)
        .bind(default_user_agent)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Update a queue's settings.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_queue(
        &self,
        id: &str,
        name: &str,
        speed_limit_kbps: i64,
        upload_limit_kbps: i64,
        max_concurrent: i32,
        default_save_dir: &str,
        default_segments: i32,
        default_user_agent: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE queues SET name = $1, speed_limit_kbps = $2, upload_limit_kbps = $3, max_concurrent = $4, \
             default_save_dir = $5, default_segments = $6, default_user_agent = $7 WHERE id = $8",
        )
        .bind(name)
        .bind(speed_limit_kbps)
        .bind(upload_limit_kbps)
        .bind(max_concurrent)
        .bind(default_save_dir)
        .bind(default_segments)
        .bind(default_user_agent)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Delete a queue; its tasks are reassigned to the builtin main queue
    /// (清除显式 `queue_order`，按 `created_at` 先来先启动)。返回原子迁移的任务 id，
    /// 供宿主发送定向任务归属增量，避免其物化快照继续引用已删除队列。
    pub async fn delete_queue(&self, id: &str) -> Result<Vec<String>, DbError> {
        let mut tx = self.pool.begin().await?;
        let moved_ids = sqlx::query_scalar(
            "UPDATE tasks SET queue_id = $1, queue_order = 0 WHERE queue_id = $2 RETURNING id",
        )
        .bind(MAIN_QUEUE_ID)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM queues WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(moved_ids)
    }

    /// Load all named queues ordered by position.
    pub async fn load_all_queues(&self) -> Result<Vec<QueueInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT id, name, speed_limit_kbps, upload_limit_kbps, max_concurrent, default_save_dir, position, default_segments, default_user_agent, is_running, schedule_enabled, schedule_start, schedule_stop, schedule_days
             FROM queues ORDER BY position ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut queues = Vec::with_capacity(rows.len());
        for row in &rows {
            queues.push(QueueInfo {
                queue_id: row.try_get("id")?,
                name: row.try_get("name")?,
                speed_limit_kbps: row.try_get("speed_limit_kbps")?,
                // 迁移新增列：旧库缺列时回退 0（不限）。
                upload_limit_kbps: row.try_get("upload_limit_kbps").unwrap_or(0),
                max_concurrent: row.try_get("max_concurrent")?,
                default_save_dir: row.try_get("default_save_dir")?,
                position: row.try_get("position")?,
                default_segments: row.try_get("default_segments")?,
                default_user_agent: row.try_get("default_user_agent")?,
                // 迁移新增列：与 task_from_row 同风格的防御性回退。
                is_running: row.try_get::<i32, _>("is_running").unwrap_or(1) != 0,
                schedule_enabled: row.try_get::<i32, _>("schedule_enabled").unwrap_or(0) != 0,
                schedule_start: row.try_get("schedule_start").unwrap_or_default(),
                schedule_stop: row.try_get("schedule_stop").unwrap_or_default(),
                schedule_days: row.try_get("schedule_days").unwrap_or(127),
            });
        }
        Ok(queues)
    }

    /// Move a task to a different queue, appending to the target queue's
    /// tail (`queue_order` = 目标队列现有最大值 +1)。
    pub async fn move_task_to_queue(&self, task_id: &str, queue_id: &str) -> Result<(), DbError> {
        let next_order: i64 = sqlx::query_scalar(
            "SELECT CAST(COALESCE(MAX(queue_order), 0) + 1 AS BIGINT) FROM tasks WHERE queue_id = $1",
        )
        .bind(queue_id)
        .fetch_one(&self.pool)
        .await?;
        sqlx::query("UPDATE tasks SET queue_id = $1, queue_order = $2 WHERE id = $3")
            .bind(queue_id)
            .bind(next_order as i32)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Count the number of rows currently in the queues table.
    pub async fn queue_count(&self) -> Result<i32, DbError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queues")
            .fetch_one(&self.pool)
            .await?;
        Ok(count as i32)
    }

    /// 更新队列运行状态（启动/停止队列的持久化半边）。
    pub async fn set_queue_running(&self, id: &str, running: bool) -> Result<(), DbError> {
        sqlx::query("UPDATE queues SET is_running = $1 WHERE id = $2")
            .bind(if running { 1i32 } else { 0i32 })
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 更新队列的每日定时计划。`start`/`stop` 为 `HH:MM`（空 = 不定时），
    /// `days` 为星期位掩码（bit0=周一 … bit6=周日）。
    pub async fn set_queue_schedule(
        &self,
        id: &str,
        enabled: bool,
        start: &str,
        stop: &str,
        days: i32,
    ) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE queues SET schedule_enabled = $1, schedule_start = $2, schedule_stop = $3, schedule_days = $4 WHERE id = $5",
        )
        .bind(if enabled { 1i32 } else { 0i32 })
        .bind(start)
        .bind(stop)
        .bind(days)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 队列启动时应恢复的任务 ID（status ∈ {0 pending, 2 paused}），按
    /// 队列内顺序（`queue_order` → `created_at` → `id`）排列。
    pub async fn queue_startable_task_ids(&self, queue_id: &str) -> Result<Vec<String>, DbError> {
        let rows = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE queue_id = $1 AND status IN (0, 2) ORDER BY queue_order ASC, created_at ASC, id ASC",
        )
        .bind(queue_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// 「全局恢复」候选：所有 paused 任务中排除**已停止队列**内的任务
    /// （停止队列由「启动队列」显式恢复；孤儿 queue_id 视作运行中）。
    pub async fn eligible_resume_task_ids(&self) -> Result<Vec<String>, DbError> {
        let rows = sqlx::query_scalar(
            "SELECT t.id FROM tasks t LEFT JOIN queues q ON t.queue_id = q.id \
             WHERE t.status = 2 AND COALESCE(q.is_running, 1) = 1 \
             AND COALESCE(t.request_method, '') = '' \
             ORDER BY t.queue_order ASC, t.created_at ASC, t.id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// 持久化队列内任务顺序：把 `ordered_ids` 依次写为 1..N 的
    /// `queue_order`（仅更新仍属于该队列的行，容忍并发移动竞态）。
    pub async fn reorder_queue_tasks(
        &self,
        queue_id: &str,
        ordered_ids: &[String],
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        for (i, id) in ordered_ids.iter().enumerate() {
            sqlx::query("UPDATE tasks SET queue_order = $1 WHERE id = $2 AND queue_id = $3")
                .bind((i + 1) as i32)
                .bind(id.as_str())
                .bind(queue_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 播种内置队列（幂等、进程间安全）：
    /// - `main` 主队列（恒运行，无限制）——未指定队列的任务的归属；
    /// - `later` 稍后下载（默认停止）——「稍后下载」的默认落点。
    ///
    /// 同时把存量 `queue_id = ''` 任务迁入主队列，并在 `default_queue_id`
    /// 配置缺失时设为主队列。以 config 键 `builtin_queues_seeded` 的原子
    /// `INSERT … DO NOTHING` 作跨进程互斥：抢不到该行写入的进程直接跳过。
    ///
    /// 每次调用（每次启动）还会把主队列收敛到「运行中、无定时」
    /// （[`crate::model::is_always_running_queue`]），迁移旧版本允许的停止 / 定时状态。
    pub async fn seed_builtin_queues(&self) -> Result<(), DbError> {
        self.seed_builtin_queue_rows().await?;
        self.normalize_main_queue().await
    }

    /// 主队列恒运行且无定时：只在状态不符时写这一行（`WHERE` 过滤），已收敛的库
    /// 启动时零行写入。暂停中的任务保持暂停，不在升级时自动开下。
    async fn normalize_main_queue(&self) -> Result<(), DbError> {
        sqlx::query(
            "UPDATE queues SET is_running = 1, schedule_enabled = 0, schedule_start = '', schedule_stop = '', schedule_days = 127 \
             WHERE id = $1 AND (is_running <> 1 OR schedule_enabled <> 0 OR schedule_start <> '' OR schedule_stop <> '' OR schedule_days <> 127)",
        )
        .bind(MAIN_QUEUE_ID)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn seed_builtin_queue_rows(&self) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        // 第一条语句即写入：SQLite 取得写锁、PostgreSQL 锁定冲突行，
        // 并发的第二个进程在此阻塞，提交后读到 rows_affected == 0 即退出。
        let claimed = sqlx::query(
            "INSERT INTO config (key, value) VALUES ('builtin_queues_seeded', '1') ON CONFLICT (key) DO NOTHING",
        )
        .execute(&mut *tx)
        .await?;
        if claimed.rows_affected() == 0 {
            return Ok(()); // 已播种（tx 随 drop 回滚，无写入）
        }
        // 已有自定义队列整体后移，内置队列固定占位 0/1。
        sqlx::query("UPDATE queues SET position = position + 2")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO queues (id, name, position, is_running) VALUES ($1, $2, 0, 1) ON CONFLICT (id) DO NOTHING",
        )
        .bind(MAIN_QUEUE_ID)
        .bind("Main Queue")
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO queues (id, name, position, is_running) VALUES ($1, $2, 1, 0) ON CONFLICT (id) DO NOTHING",
        )
        .bind(crate::model::LATER_QUEUE_ID)
        .bind("Download Later")
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE tasks SET queue_id = $1 WHERE queue_id = ''")
            .bind(MAIN_QUEUE_ID)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO config (key, value) VALUES ('default_queue_id', $1) ON CONFLICT (key) DO NOTHING",
        )
        .bind(MAIN_QUEUE_ID)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 插入任务组行。`created_at` 内部生成（Unix 秒字符串），与
    /// [`Self::insert_task_with_tls_policy`] 惯例一致，不暴露给调用方。
    /// `base_dir` 是组根推导前的基础目录（见 [`GroupDirFacts::base_dir`]）。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), fluxdown_engine::error::DbError> {
    /// use fluxdown_engine::db::Db;
    /// let db = Db::connect("sqlite::memory:").await?;
    /// db.insert_group("g1", "我的相册", "https://pan.example.com/s/x", "/tmp/我的相册", "/tmp")
    ///     .await?;
    /// assert_eq!(db.load_all_groups().await?.len(), 1);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn insert_group(
        &self,
        id: &str,
        name: &str,
        source_url: &str,
        save_dir: &str,
        base_dir: &str,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO task_groups (id, name, source_url, save_dir, base_dir, created_at) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(name)
        .bind(source_url)
        .bind(save_dir)
        .bind(base_dir)
        .bind(chrono_now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 全部任务组的目录事实（删除成员后的空目录清理用）。
    pub async fn load_group_dir_facts(&self) -> Result<Vec<GroupDirFacts>, DbError> {
        let rows = sqlx::query("SELECT id, name, save_dir, base_dir FROM task_groups")
            .fetch_all(&self.pool)
            .await?;
        let mut facts = Vec::with_capacity(rows.len());
        for row in &rows {
            facts.push(GroupDirFacts {
                group_id: row.try_get("id")?,
                name: row.try_get("name")?,
                save_dir: row.try_get("save_dir")?,
                base_dir: row.try_get("base_dir")?,
            });
        }
        Ok(facts)
    }

    /// 全部任务组，按创建时间倒序（新建的组排前面，与 [`Self::load_all_tasks`]
    /// 惯例一致）。
    pub async fn load_all_groups(&self) -> Result<Vec<GroupInfo>, DbError> {
        let rows = sqlx::query(
            "SELECT id, name, source_url, save_dir, created_at FROM task_groups ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut groups = Vec::with_capacity(rows.len());
        for row in &rows {
            groups.push(group_from_row(row)?);
        }
        Ok(groups)
    }

    /// 按 ID 读取单个任务组，不存在返回 `None`。
    pub async fn load_group_by_id(&self, id: &str) -> Result<Option<GroupInfo>, DbError> {
        let row = sqlx::query(
            "SELECT id, name, source_url, save_dir, created_at FROM task_groups WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(group_from_row).transpose()?)
    }

    /// 重命名任务组。空名校验由调用方负责
    /// （`DownloadManager::rename_group` 已 `trim` 拦截空名）。
    pub async fn rename_group(&self, id: &str, name: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE task_groups SET name = $1 WHERE id = $2")
            .bind(name)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 设置任务的 `group_id` 归属（空串 = 移出所有组）。
    pub async fn set_task_group(&self, task_id: &str, group_id: &str) -> Result<(), DbError> {
        sqlx::query("UPDATE tasks SET group_id = $1 WHERE id = $2")
            .bind(group_id)
            .bind(task_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 组内成员任务 ID，按启动顺序排列（`queue_order` → `created_at`）。
    pub async fn group_member_ids(&self, group_id: &str) -> Result<Vec<String>, DbError> {
        let rows = sqlx::query_scalar(
            "SELECT id FROM tasks WHERE group_id = $1 ORDER BY queue_order ASC, created_at ASC",
        )
        .bind(group_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// 回收无成员任务组（组生命周期 D8：末个成员删除时自动回收）。返回删除
    /// 的组行数，供调用方仅在真正发生回收时广播
    /// [`crate::events::EngineEvent::GroupsChanged`]。
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), fluxdown_engine::error::DbError> {
    /// use fluxdown_engine::db::Db;
    /// let db = Db::connect("sqlite::memory:").await?;
    /// let deleted = db.gc_empty_groups().await?;
    /// assert_eq!(deleted, 0); // 没有任务组时是无操作
    /// # Ok(())
    /// # }
    /// ```
    pub async fn gc_empty_groups(&self) -> Result<u64, DbError> {
        let result = sqlx::query(
            "DELETE FROM task_groups WHERE NOT EXISTS (SELECT 1 FROM tasks WHERE tasks.group_id = task_groups.id)",
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// 多条目清单裂变为任务组（外部无 UI 入口的自动裂变多条目分支，D6）：
    /// 单事务内建组行 + 改写母任务 + 批量插入兄弟任务（复制母行的队列/代理/
    /// TLS 策略/分段数/resolver 插件绑定/请求上下文列和重新下载标记），失败
    /// 整体回滚（RAII：任何 `?` 早返回时 Drop 自动 ROLLBACK，母任务保持改写前状态，
    /// 调用方据此按 status=4 兜底，见 `on_resolve_ready`）。
    pub async fn fission_into_group(&self, spec: &FissionSpec) -> Result<(), DbError> {
        let mut tx = self.begin_write().await?;
        let row = sqlx::query(
            "SELECT url, proxy_url, queue_id, ignore_tls_errors, segments, resolver_plugin_id, \
             cookies, referrer, extra_headers, queue_order, edit_properties FROM tasks WHERE id = $1",
        )
        .bind(&spec.mother_task_id)
        .fetch_one(&mut *tx)
        .await?;
        let url: String = row.try_get("url")?;
        let proxy_url: String = row.try_get("proxy_url").unwrap_or_default();
        let queue_id: String = row.try_get("queue_id").unwrap_or_default();
        let ignore_tls_errors: i32 = row.try_get::<i32, _>("ignore_tls_errors").unwrap_or(0);
        let segments: i32 = row.try_get("segments").unwrap_or(0);
        let resolver_plugin_id: String = row.try_get("resolver_plugin_id").unwrap_or_default();
        let cookies: String = row.try_get("cookies").unwrap_or_default();
        let referrer: String = row.try_get("referrer").unwrap_or_default();
        let extra_headers: String = row.try_get("extra_headers").unwrap_or_default();
        let base_order: i32 = row.try_get("queue_order").unwrap_or(0);
        let properties: crate::model::TaskProperties =
            serde_json::from_str(row.try_get::<&str, _>("edit_properties")?)
                .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
        // Share the new-copy intent, not task-specific overrides.
        let sibling_properties;
        let edit_properties = if properties.fresh_download || properties.browser_source.is_some() {
            sibling_properties = serde_json::to_string(&crate::model::TaskProperties {
                fresh_download: properties.fresh_download,
                browser_source: properties.browser_source,
                ..Default::default()
            })
            .map_err(|_| DbError::InvalidConfig("task properties encoding failed".into()))?;
            sibling_properties.as_str()
        } else {
            "{}"
        };

        let now = chrono_now();
        sqlx::query(
            "INSERT INTO task_groups (id, name, source_url, save_dir, base_dir, created_at) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&spec.group_id)
        .bind(&spec.group_name)
        .bind(&spec.group_source_url)
        .bind(&spec.group_save_dir)
        .bind(&spec.group_base_dir)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        // 母任务成为组成员：组以基准目录为根、成员保持组内结构，不再按分类路由。
        sqlx::query(
            "UPDATE tasks SET group_id = $1, resolver_item = $2, file_name = $3, save_dir = $4,
                 total_bytes = $5, checksum = '', status = $6, category_route = '' WHERE id = $7",
        )
        .bind(&spec.group_id)
        .bind(&spec.mother_resolver_item)
        .bind(&spec.mother_file_name)
        .bind(&spec.mother_save_dir)
        .bind(spec.mother_total_bytes)
        .bind(spec.mother_status)
        .bind(&spec.mother_task_id)
        .execute(&mut *tx)
        .await?;

        for (i, sib) in spec.siblings.iter().enumerate() {
            let queue_order = base_order + 1 + i as i32;
            sqlx::query(
                "INSERT INTO tasks (id, url, file_name, save_dir, status, segments, total_bytes, \
                 created_at, proxy_url, queue_id, checksum, ignore_tls_errors, queue_order, \
                 group_id, resolver_item, resolver_plugin_id, cookies, referrer, extra_headers, edit_properties) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, '', $11, $12, $13, $14, $15, $16, $17, $18, $19)",
            )
            .bind(&sib.id)
            .bind(&url)
            .bind(&sib.file_name)
            .bind(&sib.save_dir)
            .bind(sib.status)
            .bind(segments)
            .bind(sib.total_bytes)
            .bind(&now)
            .bind(&proxy_url)
            .bind(&queue_id)
            .bind(ignore_tls_errors)
            .bind(queue_order)
            .bind(&spec.group_id)
            .bind(&sib.resolver_item)
            .bind(&resolver_plugin_id)
            .bind(&cookies)
            .bind(&referrer)
            .bind(&extra_headers)
            .bind(edit_properties)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(())
    }
}
