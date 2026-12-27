//! 任务活动日志与测速历史。

use super::Db;
use crate::error::DbError;
use sqlx::Any;
use sqlx::Row;

/// 全库最多保留五万条活动和七天历史，两条约束都在写事务内执行。
pub(super) const TASK_ACTIVITY_MAX_ROWS: i64 = 50_000;

pub(super) const TASK_ACTIVITY_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// 容量清理的滞回比例分母：行数超过 `max_rows + max_rows / 10` 才触发，
/// 触发后一次性清回 `max_rows`。避免到达上限后每条新增都付一次整表偏移扫描。
pub(super) const TASK_ACTIVITY_PRUNE_SLACK_DIVISOR: i64 = 10;

pub(super) async fn prune_task_activity(
    tx: &mut sqlx::Transaction<'_, Any>,
    cutoff_ms: i64,
    max_rows: i64,
) -> Result<(), DbError> {
    let high_water = max_rows.saturating_add(max_rows / TASK_ACTIVITY_PRUNE_SLACK_DIVISOR);
    // 容量阈值：0 表示不做容量清理（id 自增且 > 0，`id <= 0` 恒假）。
    // 行数 <= id 跨度 + 1，跨度未达高水位时必然未超限，省掉偏移扫描。
    // MAX 与 MIN 分成两个子查询：SQLite 只对单独的 min()/max() 走主键 O(log n)
    // 优化，写在同一个 SELECT 里会退化为整表扫描（每次追加都在写锁内付一次）。
    let (span, oldest_ms): (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT (SELECT MAX(id) FROM task_activity) - (SELECT MIN(id) FROM task_activity), \
         (SELECT MIN(timestamp_ms) FROM task_activity)",
    )
    .fetch_one(&mut **tx)
    .await?;
    let mut capacity_threshold = 0_i64;
    if span.is_some_and(|span| span >= high_water) {
        let over: Option<i64> =
            sqlx::query_scalar("SELECT id FROM task_activity ORDER BY id DESC LIMIT 1 OFFSET $1")
                .bind(high_water)
                .fetch_optional(&mut **tx)
                .await?;
        if over.is_some() {
            let keep_boundary: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM task_activity ORDER BY id DESC LIMIT 1 OFFSET $1",
            )
            .bind(max_rows)
            .fetch_optional(&mut **tx)
            .await?;
            capacity_threshold = keep_boundary.unwrap_or(0);
        }
    }
    // 既无过期行也未超容量：常见情形直接返回，不在写锁内跑带 OR 的聚合 / 删除扫描。
    if capacity_threshold == 0 && oldest_ms.is_none_or(|oldest| oldest >= cutoff_ms) {
        return Ok(());
    }
    // 先按 task_id 聚合记录被清理的最大 id，再删除；同一条件两处使用，保证一致。
    sqlx::query(
        "INSERT INTO task_activity_retention (task_id, pruned_through_id) \
         SELECT task_id, MAX(id) FROM task_activity \
         WHERE timestamp_ms < $1 OR id <= $2 GROUP BY task_id \
         ON CONFLICT(task_id) DO UPDATE SET pruned_through_id = \
         CASE WHEN excluded.pruned_through_id > task_activity_retention.pruned_through_id \
              THEN excluded.pruned_through_id ELSE task_activity_retention.pruned_through_id END",
    )
    .bind(cutoff_ms)
    .bind(capacity_threshold)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM task_activity WHERE timestamp_ms < $1 OR id <= $2")
        .bind(cutoff_ms)
        .bind(capacity_threshold)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

impl Db {
    /// 异步持久化一条源端活动；主键由数据库 sequence 分配，跨重启单调。
    /// 删除中的任务不会产生孤儿行。事务同时执行七日和全库容量清理。
    pub async fn append_task_activity(
        &self,
        activity: &crate::model::TaskActivity,
    ) -> Result<Option<crate::model::TaskActivity>, DbError> {
        Ok(self
            .append_task_activities(std::slice::from_ref(activity))
            .await?
            .pop()
            .flatten())
    }

    /// 按任务分页。最新页和 before 向前分页均先查 DESC 再升序返回；
    /// after 直接 ASC，断线补齐不会漏掉页内中间的活动。
    pub async fn query_task_activity(
        &self,
        query: &crate::model::TaskActivityQuery,
    ) -> Result<crate::model::TaskActivityPage, DbError> {
        use crate::model::{TaskActivity, TaskActivityPage};
        if query.before_id.is_some() && query.after_id.is_some() {
            return Err(DbError::InvalidActivityQuery(
                "beforeId and afterId are mutually exclusive",
            ));
        }
        if query.before_id.is_some_and(|id| id <= 0) || query.after_id.is_some_and(|id| id < 0) {
            return Err(DbError::InvalidActivityQuery(
                "cursor must be a positive ID (afterId may be zero)",
            ));
        }
        if query.task_id.is_empty() {
            return Err(DbError::InvalidActivityQuery("taskId is required"));
        }
        let limit = if query.limit == 0 {
            100
        } else {
            query.limit.min(500)
        } as i64;
        let _guard = self.activity_lock.lock().await;
        let mut tx = self.pool.begin().await?;
        prune_task_activity(
            &mut tx,
            crate::model::timestamp_ms() - TASK_ACTIVITY_MAX_AGE_MS,
            TASK_ACTIVITY_MAX_ROWS,
        )
        .await?;
        let (oldest_id, newest_id): (Option<i64>, Option<i64>) = {
            let row = sqlx::query(
                "SELECT MIN(id) AS oldest, MAX(id) AS newest FROM task_activity WHERE task_id = $1",
            )
            .bind(&query.task_id)
            .fetch_one(&mut *tx)
            .await?;
            (row.try_get("oldest")?, row.try_get("newest")?)
        };
        let pruned_through: Option<i64> = sqlx::query_scalar(
            "SELECT pruned_through_id FROM task_activity_retention WHERE task_id = $1",
        )
        .bind(&query.task_id)
        .fetch_optional(&mut *tx)
        .await?;
        let rows = if let Some(after) = query.after_id {
            sqlx::query("SELECT id, task_id, timestamp_ms, kind, message, status FROM task_activity WHERE task_id = $1 AND id > $2 ORDER BY id ASC LIMIT $3")
                .bind(&query.task_id).bind(after).bind(limit + 1).fetch_all(&mut *tx).await?
        } else {
            sqlx::query("SELECT id, task_id, timestamp_ms, kind, message, status FROM task_activity WHERE task_id = $1 AND id < $2 ORDER BY id DESC LIMIT $3")
                .bind(&query.task_id).bind(query.before_id.unwrap_or(i64::MAX)).bind(limit + 1).fetch_all(&mut *tx).await?
        };
        let has_more = rows.len() > limit as usize;
        let mut entries: Vec<TaskActivity> = rows
            .into_iter()
            .take(limit as usize)
            .map(|row| {
                Ok(TaskActivity {
                    id: row.try_get("id")?,
                    task_id: row.try_get("task_id")?,
                    timestamp_ms: row.try_get("timestamp_ms")?,
                    kind: row.try_get("kind")?,
                    message: row.try_get("message")?,
                    status: row.try_get("status")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()?;
        if query.after_id.is_none() {
            entries.reverse();
        }
        tx.commit().await?;
        Ok(TaskActivityPage {
            entries,
            has_more,
            oldest_id,
            newest_id,
            truncated: pruned_through.is_some(),
        })
    }

    pub(crate) fn speed_history_live(&self) -> &crate::model::SpeedHistoryLive {
        &self.speed_history_live
    }
}
