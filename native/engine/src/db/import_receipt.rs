//! Atomic task admission receipts shared by import sources and BT selection.
use super::Db;
use super::subscriptions::{FOLDER, is_local};
use crate::error::DbError;
use crate::file_hash::sha256_hex;
use crate::model::RssSourceInfo;
#[cfg(feature = "bt")]
use sqlx::Row;
use sqlx::{Any, AssertSqlSafe, Transaction};
use std::collections::HashSet;

pub(crate) struct Receipt<'a> {
    pub(crate) label: &'a str,
    pub(crate) line: u32,
    pub(crate) target: &'a str,
    pub(crate) item: &'a str,
    pub(crate) alias: Option<&'a str>,
    pub(crate) task: &'a str,
    pub(crate) bt: bool,
    pub(crate) replacing: Option<&'a str>,
}

impl Receipt<'_> {
    pub(crate) async fn store(
        self,
        tx: &mut Transaction<'_, Any>,
        now: i64,
        subscription: bool,
    ) -> Result<(), DbError> {
        if let Some(prior) = self.replacing {
            // The deduplication key moves, but a surviving task remains an import.
            // The receipt CAS below and this provenance transfer commit together.
            if subscription {
                sqlx::query("INSERT INTO previous_import_tasks(task_id,bt,receipt)
                    SELECT r.task_id,r.bt,r.seq FROM drop_folder_receipts r JOIN tasks t ON t.id=r.task_id
                    WHERE r.task_id=$1 AND t.status IN (3,4)",
                )
                .bind(prior)
                .execute(&mut **tx)
                .await?;
            }
            let changed = sqlx::query(
                "UPDATE drop_folder_receipts SET task_id=$1,conflict=0,created_at=$2,
                 source_label=$3,source_line=$4
                 WHERE target=$5 AND item=$6 AND task_id=$7
                 AND EXISTS(SELECT 1 FROM drop_folder_keys k WHERE k.target=$5 AND k.item=$6 AND k.receipt=drop_folder_receipts.seq)
                 AND ((conflict=1 AND NOT EXISTS(SELECT 1 FROM tasks WHERE id=$7))
                      OR ($8=1 AND NOT EXISTS(SELECT 1 FROM tasks WHERE id=$7 AND status NOT IN (3,4))))",
            )
            .bind(self.task)
            .bind(now)
            .bind(self.label)
            .bind(i64::from(self.line))
            .bind(self.target)
            .bind(self.item)
            .bind(prior)
            .bind(i32::from(subscription))
            .execute(&mut **tx)
            .await?;
            if changed.rows_affected() != 1 {
                return Err(DbError::InvalidConfig("stale duplicate receipt".into()));
            }
            return Ok(());
        }
        let seq: i64 = sqlx::query_scalar("INSERT INTO drop_folder_receipts(seq,task_id,target,item,created_at,bt,verified,source_label,source_line) SELECT COALESCE(MAX(seq),0)+1,$1,$2,$3,$4,$5,$6,$7,$8 FROM drop_folder_receipts RETURNING seq")
            .bind(self.task).bind(self.target).bind(self.item).bind(now).bind(i32::from(self.bt)).bind(i32::from(self.alias.is_some()))
            .bind(self.label).bind(i64::from(self.line)).fetch_one(&mut **tx).await?;
        for key in [Some(self.item), self.alias].into_iter().flatten() {
            sqlx::query("INSERT INTO drop_folder_keys(target,item,receipt) VALUES($1,$2,$3)")
                .bind(self.target)
                .bind(key)
                .bind(seq)
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }
}

/// 订阅条目与任务的绑定，和建任务同一事务写入。
pub(crate) struct SubscriptionReceipt<'a> {
    pub(crate) task: &'a str,
    pub(crate) source: &'a RssSourceInfo,
    /// 条目所属订阅与 GUID。
    pub(crate) item: (&'a str, &'a str),
    pub(crate) url: &'a str,
    pub(crate) login: Option<&'a str>,
}
impl SubscriptionReceipt<'_> {
    pub(crate) async fn store(
        self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    ) -> Result<(), DbError> {
        // 换地址前留下的条目是普通链接，不属于订阅现在的目录。
        let provider = if super::subscription_scope::is_archived(self.item.1) {
            crate::model::RSS_PROVIDER_ID
        } else {
            &self.source.provider_id
        };
        if provider == FOLDER {
            let id = self
                .source
                .url
                .strip_prefix("folder://")
                .ok_or_else(|| DbError::InvalidConfig("folder authorization missing".into()))?;
            let grant=sqlx::query("UPDATE subscription_folders SET expires=0 WHERE id=$1 AND owner='' AND save_dir=$2").bind(id).bind(&self.source.save_dir).execute(&mut **tx).await?;
            if grant.rows_affected() != 1 {
                return Err(DbError::InvalidConfig(
                    "folder authorization revoked".into(),
                ));
            }
        }
        let changed = sqlx::query(
            "UPDATE rss_items SET status=1,reason='',task_id=$1 WHERE source_id=$2 AND guid=$3",
        )
        .bind(self.task)
        .bind(self.item.0)
        .bind(self.item.1)
        .execute(&mut **tx)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(DbError::InvalidConfig("subscription item missing".into()));
        }
        sqlx::query("UPDATE tasks SET rss_source_id=$1 WHERE id=$2")
            .bind(self.item.0)
            .bind(self.task)
            .execute(&mut **tx)
            .await?;
        if is_local(provider) && provider != FOLDER {
            sqlx::query("INSERT INTO subscription_tasks(task_id,credential_ref,original_url,directory_url,version_id) VALUES($1,$2,$3,$4,$5)").bind(self.task).bind(self.login.unwrap_or_default()).bind(self.url).bind(&self.source.url).bind(self.item.1).execute(&mut **tx).await?;
        }
        Ok(())
    }
}

#[cfg(feature = "bt")]
pub(crate) enum RuleConflict {
    None = 0,
    // 1 is reserved for a removed duplicate that can be replaced.
    Retryable = 2,
    Permanent = 3,
}

#[cfg(feature = "bt")]
pub(crate) async fn set_rule_conflict(
    tx: &mut Transaction<'_, Any>,
    task: &str,
    conflict: RuleConflict,
) -> Result<(), DbError> {
    sqlx::query(
        "UPDATE drop_folder_receipts SET conflict=$1 WHERE task_id=$2 AND conflict IN (0,2)",
    )
    .bind(conflict as i32)
    .bind(task)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(feature = "bt")]
pub(crate) async fn verify_aliases(
    tx: &mut Transaction<'_, Any>,
    task: &str,
    v1: Option<&str>,
    v2: Option<&str>,
) -> Result<bool, DbError> {
    let Some(row) = sqlx::query(
        "SELECT target,seq,item FROM drop_folder_receipts WHERE task_id=$1
            OR seq=(SELECT receipt FROM previous_import_tasks WHERE task_id=$1)",
    )
    .bind(task)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(true);
    };
    let target: String = row.try_get("target")?;
    let seq: i64 = row.try_get("seq")?;
    let primary: String = row.try_get("item")?;
    let keys = [("v1", v1), ("v2", v2)].map(|(kind, hash)| {
        hash.map(|h| sha256_hex(format!("{kind}:{}", h.to_ascii_lowercase()).as_bytes()))
    });
    if !keys.iter().flatten().any(|key| key == &primary) {
        return Ok(false);
    }
    let owner: i64 =
        sqlx::query_scalar("SELECT receipt FROM drop_folder_keys WHERE target=$1 AND item=$2")
            .bind(&target)
            .bind(&primary)
            .fetch_one(&mut **tx)
            .await?;
    if owner != seq {
        return Ok(false);
    }
    for key in keys.iter().flatten() {
        if key == &primary {
            continue;
        }
        let changed = sqlx::query("INSERT INTO drop_folder_keys(target,item,receipt) VALUES($1,$2,$3) ON CONFLICT(target,item) DO NOTHING")
            .bind(&target).bind(key).bind(seq).execute(&mut **tx).await?;
        if changed.rows_affected() == 0 {
            let owner: i64 = sqlx::query_scalar(
                "SELECT receipt FROM drop_folder_keys WHERE target=$1 AND item=$2",
            )
            .bind(&target)
            .bind(key)
            .fetch_one(&mut **tx)
            .await?;
            if owner != seq {
                // Two magnets can arrive before either metadata probe finishes. Only a
                // live, still unverified placeholder can yield to the first verified pair.
                let moved = sqlx::query("UPDATE drop_folder_keys SET receipt=$1 WHERE target=$2 AND item=$3 AND receipt=$4 AND EXISTS (SELECT 1 FROM drop_folder_receipts r JOIN tasks t ON t.id=r.task_id WHERE r.seq=$4 AND r.verified=0 AND r.conflict=0 AND t.bt_selected_files='' AND t.bt_rule_state<>'')")
                    .bind(seq).bind(&target).bind(key).bind(owner).execute(&mut **tx).await?;
                if moved.rows_affected() != 1 {
                    return Ok(false);
                }
            }
        }
    }
    sqlx::query("UPDATE drop_folder_receipts SET verified=1 WHERE seq=$1")
        .bind(seq)
        .execute(&mut **tx)
        .await?;
    Ok(true)
}

impl Db {
    #[cfg(feature = "plugins")]
    pub(crate) async fn is_folder_import(&self, task: &str) -> Result<bool, DbError> {
        Ok(
            sqlx::query_scalar::<_, i64>("SELECT seq FROM drop_folder_receipts WHERE task_id=$1 UNION ALL SELECT CAST(1 AS BIGINT) FROM subscription_tasks WHERE task_id=$1 UNION ALL SELECT CAST(1 AS BIGINT) FROM previous_import_tasks WHERE task_id=$1 LIMIT 1")
                .bind(task)
                .fetch_optional(self.pool())
                .await?
                .is_some(),
        )
    }

    pub(crate) async fn occupied_drop_slots(&self) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar("SELECT t.id FROM tasks t WHERE t.status IN (0,1,2,5) AND EXISTS (SELECT 1 FROM drop_folder_receipts r WHERE r.task_id=t.id AND r.bt=1 AND r.conflict=0 UNION ALL SELECT 1 FROM previous_import_tasks p WHERE p.task_id=t.id AND p.bt=1) LIMIT 4").fetch_all(self.pool()).await?)
    }

    /// System-deleted duplicate placeholders alone may be replaced on explicit retry.
    pub async fn drop_conflict(&self, target: &str, task: &str) -> Result<Option<String>, DbError> {
        Ok(sqlx::query_scalar("SELECT item FROM drop_folder_receipts r WHERE target=$1 AND task_id=$2 AND conflict=1 AND NOT EXISTS(SELECT 1 FROM tasks WHERE id=$2) AND EXISTS(SELECT 1 FROM drop_folder_keys k WHERE k.target=r.target AND k.item=r.item AND k.receipt=r.seq)").bind(target).bind(task).fetch_optional(self.pool()).await?)
    }

    pub(crate) async fn imported_keys(
        &self,
        target: &str,
        keys: &[&str],
    ) -> Result<HashSet<String>, DbError> {
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        let count = keys.len();
        let params = (2..=count + 1)
            .map(|i| format!("${i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql =
            format!("SELECT item FROM drop_folder_keys WHERE target=$1 AND item IN ({params})");
        let mut q = sqlx::query_scalar(AssertSqlSafe(sql)).bind(target);
        for key in keys {
            q = q.bind(*key);
        }
        Ok(q.fetch_all(self.pool()).await?.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 订阅换成目录来源后，旧地址留下的条目仍是普通下载，不登记为目录任务。
    #[tokio::test]
    async fn archived_items_never_become_directory_tasks() -> Result<(), DbError> {
        let db = Db::connect("sqlite::memory:").await?;
        let guid = "urn:fluxdown:history:1:same".to_owned();
        db.insert_rss_source(&RssSourceInfo {
            source_id: "s".into(),
            ..Default::default()
        })
        .await?;
        sqlx::query("INSERT INTO rss_items (source_id,guid,status) VALUES ('s',$1,2)")
            .bind(&guid)
            .execute(db.pool())
            .await?;
        for (provider, url) in [
            (crate::db::subscriptions::FTP, "ftp://example.org/new/"),
            (FOLDER, "folder://not-granted"),
        ] {
            let source = RssSourceInfo {
                source_id: "s".into(),
                provider_id: provider.into(),
                url: url.into(),
                ..Default::default()
            };
            let mut tx = db.begin_write().await?;
            SubscriptionReceipt {
                task: "t",
                source: &source,
                item: ("s", &guid),
                url: "https://example.org/old.bin",
                login: None,
            }
            .store(&mut tx)
            .await?;
            tx.commit().await?;
        }
        let directory: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM subscription_tasks")
            .fetch_one(db.pool())
            .await?;
        assert_eq!(directory, 0);
        let item = db.rss_item("s", &guid).await?;
        assert_eq!(item.map(|item| item.task_id).as_deref(), Some("t"));
        db.close().await;
        Ok(())
    }
}
