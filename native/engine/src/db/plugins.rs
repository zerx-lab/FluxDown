//! 插件的存储、来源与审计记录。

use super::Db;
use crate::error::DbError;
use sqlx::Row;

/// 插件审计保留策略：90 天与最近 2 万条两条约束同时生效。
#[cfg(feature = "plugins")]
pub(super) const PLUGIN_AUDIT_MAX_AGE_MS: i64 = 90 * 24 * 60 * 60 * 1000;

#[cfg(feature = "plugins")]
pub(super) const PLUGIN_AUDIT_MAX_ROWS: i64 = 20_000;

#[cfg(feature = "plugins")]
impl Db {
    /// 单事务批量写入插件审计行（`id` 由数据库分配，入参中的 `id` 被忽略）。
    pub async fn insert_plugin_audit(
        &self,
        rows: &[crate::model::PluginAuditRow],
    ) -> Result<(), DbError> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for row in rows {
            sqlx::query(
                "INSERT INTO plugin_audit (at_ms, plugin_id, origin, action, target, outcome, detail) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(row.at_ms)
            .bind(&row.plugin_id)
            .bind(&row.origin)
            .bind(&row.action)
            .bind(&row.target)
            .bind(&row.outcome)
            .bind(&row.detail)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// 按 id 降序分页读取审计；`plugin_id` 为空表示全部插件。
    pub async fn list_plugin_audit(
        &self,
        plugin_id: Option<&str>,
        before_id: Option<i64>,
        limit: u32,
    ) -> Result<Vec<crate::model::PluginAuditRow>, DbError> {
        let before = before_id.unwrap_or(i64::MAX);
        let limit = i64::from(limit);
        let rows = match plugin_id {
            Some(plugin_id) => {
                sqlx::query(
                    "SELECT id, at_ms, plugin_id, origin, action, target, outcome, detail \
                     FROM plugin_audit WHERE plugin_id = $1 AND id < $2 ORDER BY id DESC LIMIT $3",
                )
                .bind(plugin_id)
                .bind(before)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query(
                    "SELECT id, at_ms, plugin_id, origin, action, target, outcome, detail \
                     FROM plugin_audit WHERE id < $1 ORDER BY id DESC LIMIT $2",
                )
                .bind(before)
                .bind(limit)
                .fetch_all(&self.pool)
                .await?
            }
        };
        rows.into_iter()
            .map(|row| {
                Ok(crate::model::PluginAuditRow {
                    id: row.try_get("id")?,
                    at_ms: row.try_get("at_ms")?,
                    plugin_id: row.try_get("plugin_id")?,
                    origin: row.try_get("origin")?,
                    action: row.try_get("action")?,
                    target: row.try_get("target")?,
                    outcome: row.try_get("outcome")?,
                    detail: row.try_get("detail")?,
                })
            })
            .collect()
    }

    /// 清空审计；`plugin_id` 为空表示全部。
    pub async fn clear_plugin_audit(&self, plugin_id: Option<&str>) -> Result<(), DbError> {
        match plugin_id {
            Some(plugin_id) => {
                sqlx::query("DELETE FROM plugin_audit WHERE plugin_id = $1")
                    .bind(plugin_id)
                    .execute(&self.pool)
                    .await?;
            }
            None => {
                sqlx::query("DELETE FROM plugin_audit")
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }

    /// 删除 90 天前以及超出最近 2 万条的审计行。
    pub async fn prune_plugin_audit(&self, now_ms: i64) -> Result<(), DbError> {
        sqlx::query(
            "DELETE FROM plugin_audit WHERE at_ms < $1 OR id <= COALESCE(\
             (SELECT id FROM plugin_audit ORDER BY id DESC LIMIT 1 OFFSET $2), 0)",
        )
        .bind(now_ms - PLUGIN_AUDIT_MAX_AGE_MS)
        .bind(PLUGIN_AUDIT_MAX_ROWS)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
