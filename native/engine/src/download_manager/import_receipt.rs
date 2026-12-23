//! Atomic task admission receipts shared by import sources and BT selection.
use crate::db::DbError;
#[cfg(feature = "bt")]
use sqlx::Row;
use sqlx::{Any, Transaction};

pub(crate) struct Receipt<'a> {
    pub(super) label: &'a str,
    pub(super) line: u32,
    pub(super) target: &'a str,
    pub(super) item: &'a str,
    pub(super) alias: Option<&'a str>,
    pub(super) task: &'a str,
    pub(super) bt: bool,
    pub(super) replacing: Option<&'a str>,
}

impl Receipt<'_> {
    pub(crate) async fn store(
        self,
        tx: &mut Transaction<'_, Any>,
        now: i64,
    ) -> Result<(), DbError> {
        if let Some(prior) = self.replacing {
            let changed = sqlx::query(
                "UPDATE drop_folder_receipts SET task_id=$1,conflict=0,created_at=$2,
                 source_label=$3,source_line=$4
                 WHERE target=$5 AND item=$6 AND task_id=$7 AND conflict=1
                 AND NOT EXISTS(SELECT 1 FROM tasks WHERE id=$7)",
            )
            .bind(self.task)
            .bind(now)
            .bind(self.label)
            .bind(i64::from(self.line))
            .bind(self.target)
            .bind(self.item)
            .bind(prior)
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

#[cfg(feature = "bt")]
pub(super) enum RuleConflict {
    None = 0,
    // 1 is reserved for a removed duplicate that can be replaced.
    Retryable = 2,
    Permanent = 3,
}

#[cfg(feature = "bt")]
pub(super) async fn set_rule_conflict(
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
pub(super) async fn verify_aliases(
    tx: &mut Transaction<'_, Any>,
    task: &str,
    v1: Option<&str>,
    v2: Option<&str>,
) -> Result<bool, DbError> {
    let Some(row) =
        sqlx::query("SELECT target,seq,item FROM drop_folder_receipts WHERE task_id=$1")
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
        hash.map(|h| {
            crate::drop_input::digest(format!("{kind}:{}", h.to_ascii_lowercase()).as_bytes())
        })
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
