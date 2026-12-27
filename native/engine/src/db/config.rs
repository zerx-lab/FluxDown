//! 键值配置。

#[cfg(feature = "bt")]
use super::Backend;
use super::Db;
use crate::error::DbError;
use sqlx::Any;
use sqlx::Row;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use thiserror::Error;

pub(super) const CONFIG_UPSERT: &str = "INSERT INTO config (key, value) VALUES ($1, $2)
    ON CONFLICT (key) DO UPDATE SET value = excluded.value";

/// 原子配置补丁失败。
#[derive(Error, Debug)]
pub enum ConfigPatchError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("config revision conflict: expected {expected}, current {current}")]
    RevisionConflict { expected: u64, current: u64 },
    #[error("config revision overflow")]
    RevisionOverflow,
    #[error("stored config revision is invalid: {0}")]
    InvalidStoredRevision(String),
}

impl Db {
    pub async fn get_config(&self, key: &str) -> Result<Option<String>, DbError> {
        let value: Option<String> = sqlx::query_scalar("SELECT value FROM config WHERE key = $1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(value)
    }

    /// Set a config value (insert or update).
    pub async fn set_config(&self, key: &str, value: &str) -> Result<(), DbError> {
        sqlx::query(CONFIG_UPSERT)
            .bind(key)
            .bind(value)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Commit a recovery record before the caller discards filesystem proof.
    #[cfg(feature = "bt")]
    pub(crate) async fn set_config_durable(&self, key: &str, value: &str) -> Result<(), DbError> {
        let mut write = self.durable_storage_write().await?;
        let query = sqlx::query(CONFIG_UPSERT).bind(key).bind(value);
        let result = match self.backend {
            Backend::Sqlite => query.execute(&mut *write.connection).await.map(|_| ()),
            Backend::Postgres => {
                async {
                    let mut tx = write.begin().await?;
                    query.execute(&mut *tx).await?;
                    tx.commit().await
                }
                .await
            }
        };
        write.finish(result).await
    }

    /// Commit a task journal and its independent cleanup proof together.
    #[cfg(all(feature = "bt", windows))]
    pub(crate) async fn commit_config_cleanup_handoff(
        &self,
        entries: [(&str, &str); 2],
    ) -> Result<(), DbError> {
        let mut write = self.durable_storage_write().await?;
        let result = async {
            let mut tx = write.begin().await?;
            for (key, value) in entries {
                sqlx::query(CONFIG_UPSERT)
                    .bind(key)
                    .bind(value)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await
        }
        .await;
        write.finish(result).await
    }

    /// 比较 revision 并在一个事务中提交全部配置值与下一 revision。
    pub async fn apply_config_patch_atomic(
        &self,
        expected_revision: u64,
        values: &BTreeMap<String, String>,
    ) -> Result<u64, ConfigPatchError> {
        let mut transaction = self.begin_write().await.map_err(DbError::from)?;
        let current = Self::stored_config_revision(&mut transaction).await?;
        if current != expected_revision {
            return Err(ConfigPatchError::RevisionConflict {
                expected: expected_revision,
                current,
            });
        }
        let next = current
            .checked_add(1)
            .ok_or(ConfigPatchError::RevisionOverflow)?;
        for (key, value) in values {
            sqlx::query(
                "INSERT INTO config (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )
            .bind(key)
            .bind(value)
            .execute(&mut *transaction)
            .await
            .map_err(DbError::from)?;
        }
        Self::store_config_revision(&mut transaction, next).await?;
        transaction.commit().await.map_err(DbError::from)?;
        Ok(next)
    }

    /// 事务内读取用户配置 revision（缺失 = 0）。
    pub(super) async fn stored_config_revision(
        transaction: &mut sqlx::Transaction<'static, Any>,
    ) -> Result<u64, ConfigPatchError> {
        let stored: Option<String> =
            sqlx::query_scalar("SELECT value FROM config WHERE key = 'daemon_config_revision'")
                .fetch_optional(&mut **transaction)
                .await
                .map_err(DbError::from)?;
        stored
            .as_deref()
            .unwrap_or("0")
            .parse::<u64>()
            .map_err(|error| ConfigPatchError::InvalidStoredRevision(error.to_string()))
    }

    /// 事务内写入用户配置 revision。
    pub(super) async fn store_config_revision(
        transaction: &mut sqlx::Transaction<'static, Any>,
        revision: u64,
    ) -> Result<(), ConfigPatchError> {
        sqlx::query(
            "INSERT INTO config (key, value) VALUES ('daemon_config_revision', $1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(revision.to_string())
        .execute(&mut **transaction)
        .await
        .map_err(DbError::from)?;
        Ok(())
    }

    /// 在一个事务中写入内部配置键，不改变用户配置 revision。
    pub async fn set_config_batch_atomic(
        &self,
        values: &BTreeMap<String, String>,
    ) -> Result<(), DbError> {
        let mut transaction = self.pool.begin().await?;
        for (key, value) in values {
            sqlx::query(
                "INSERT INTO config (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            )
            .bind(key)
            .bind(value)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// 改目录或 BT 搬移还没收拾完的任务：旧位置可能还有它的文件，只有这份日志记着。
    pub(crate) async fn unfinished_move_ids(&self) -> Result<HashSet<String>, DbError> {
        let mut ids = HashSet::new();
        for prefix in [super::EDIT_JOURNAL_PREFIX, super::BT_MOVE_JOURNAL_PREFIX] {
            let journals = self.list_config_with_prefix(prefix).await?;
            ids.extend(
                journals
                    .iter()
                    .filter_map(|(key, _)| key.strip_prefix(prefix))
                    .map(str::to_owned),
            );
        }
        Ok(ids)
    }

    /// List all config rows whose key starts with `prefix` (literal match).
    ///
    /// `prefix` 中的 LIKE 通配符(`%` / `_` / `\`)会被转义,保证按字面前缀
    /// 匹配。用于枚举任务级哨兵行(如 `bt_completion_top_<task_id>`——BT 完成
    /// 移动的 claim-aware dedup 需要看到其他任务已声明的顶层名)。
    pub async fn list_config_with_prefix(
        &self,
        prefix: &str,
    ) -> Result<Vec<(String, String)>, DbError> {
        let escaped = prefix
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let rows = sqlx::query("SELECT key, value FROM config WHERE key LIKE $1 ESCAPE '\\'")
            .bind(format!("{escaped}%"))
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push((row.try_get("key")?, row.try_get("value")?));
        }
        Ok(out)
    }

    /// Load all config entries as a HashMap.
    pub async fn get_all_config(&self) -> Result<HashMap<String, String>, DbError> {
        let rows = sqlx::query("SELECT key, value FROM config")
            .fetch_all(&self.pool)
            .await?;
        let mut map = HashMap::with_capacity(rows.len());
        for row in &rows {
            map.insert(row.try_get("key")?, row.try_get("value")?);
        }
        Ok(map)
    }
}
