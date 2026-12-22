//! Ordinary task creation with a permanent, output-scoped import receipt.
use super::import_receipt::Receipt;
use super::{CreateRejection, CreationAnnounce, DownloadManager, NewTaskSpec, PrepareOutcome};
use crate::db::{Db, DbError};
use crate::drop_input::DropItem;
use sqlx::{AssertSqlSafe, Row};
use std::collections::HashSet;

#[cfg(test)]
pub(super) mod tests;

/// Device-only consent. This never enters the synchronized settings catalogue.
#[derive(Default, Debug)]
pub struct Consent {
    pub identity: String,
    pub generation: i64,
    pub enabled: bool,
    pub bt_enabled: bool,
}

/// A single file's display label and original line numbers, never used as ledger keys.
pub struct DropPage {
    pub label: String,
    pub items: Vec<(u32, DropItem)>,
}

/// Stable keyset cursor and refusal identity. No input paths or URLs are stored.
pub struct Refusal {
    pub label: String,
    pub line: u32,
    pub seq: i64,
    pub task: String,
    pub revision: u64,
    pub code: &'static str,
}

impl Db {
    /// Read device consent independently of general settings and sync.
    pub async fn drop_consent(&self) -> Result<Consent, DbError> {
        let Some(row)=sqlx::query("SELECT identity,generation,enabled,bt_enabled FROM drop_folder_settings WHERE singleton=1").fetch_optional(self.pool()).await? else {return Ok(Consent::default())};
        Ok(Consent {
            identity: row.try_get("identity")?,
            generation: row.try_get("generation")?,
            enabled: row.try_get::<i32, _>("enabled")? == 1,
            bt_enabled: row.try_get::<i32, _>("bt_enabled")? == 1,
        })
    }

    /// Serialize authorization changes with the actor's import operations.
    pub async fn store_drop_consent(&self, consent: &Consent) -> Result<(), DbError> {
        sqlx::query("INSERT INTO drop_folder_settings(singleton,identity,generation,enabled,bt_enabled) VALUES(1,$1,$2,$3,$4) ON CONFLICT(singleton) DO UPDATE SET identity=excluded.identity,generation=excluded.generation,enabled=excluded.enabled,bt_enabled=excluded.bt_enabled")
            .bind(&consent.identity).bind(consent.generation).bind(i32::from(consent.enabled)).bind(i32::from(consent.bt_enabled)).execute(self.pool()).await?;
        Ok(())
    }

    #[cfg(feature = "plugins")]
    pub(super) async fn is_folder_import(&self, task: &str) -> Result<bool, DbError> {
        Ok(
            sqlx::query_scalar::<_, i64>("SELECT seq FROM drop_folder_receipts WHERE task_id=$1")
                .bind(task)
                .fetch_optional(self.pool())
                .await?
                .is_some(),
        )
    }

    async fn occupied_drop_slots(&self) -> Result<Vec<String>, DbError> {
        Ok(sqlx::query_scalar("SELECT t.id FROM tasks t WHERE t.status IN (0,1,2,5) AND EXISTS (SELECT 1 FROM drop_folder_receipts r WHERE r.task_id=t.id AND r.bt=1 AND r.conflict=0) LIMIT 4").fetch_all(self.pool()).await?)
    }

    /// System-deleted duplicate placeholders alone may be replaced on explicit retry.
    pub async fn drop_conflict(&self, target: &str, task: &str) -> Result<Option<String>, DbError> {
        Ok(sqlx::query_scalar("SELECT item FROM drop_folder_receipts r WHERE target=$1 AND task_id=$2 AND conflict=1 AND NOT EXISTS(SELECT 1 FROM tasks WHERE id=$2) AND EXISTS(SELECT 1 FROM drop_folder_keys k WHERE k.target=r.target AND k.item=r.item AND k.receipt=r.seq)").bind(target).bind(task).fetch_optional(self.pool()).await?)
    }

    async fn imported_keys(
        &self,
        target: &str,
        items: &[(u32, DropItem)],
    ) -> Result<HashSet<String>, DbError> {
        if items.is_empty() {
            return Ok(HashSet::new());
        }
        let count = items.len()
            + items
                .iter()
                .filter(|(_, i)| i.secondary_key.is_some())
                .count();
        let params = (2..=count + 1)
            .map(|i| format!("${i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql =
            format!("SELECT item FROM drop_folder_keys WHERE target=$1 AND item IN ({params})");
        let mut q = sqlx::query_scalar(AssertSqlSafe(sql)).bind(target);
        for (_, item) in items {
            q = q.bind(&item.key);
            if let Some(key) = &item.secondary_key {
                q = q.bind(key);
            }
        }
        Ok(q.fetch_all(self.pool()).await?.into_iter().collect())
    }
}

impl DownloadManager {
    async fn available_drop_slots(&self) -> Result<usize, DbError> {
        let occupied = self.db.occupied_drop_slots().await?;
        let mut free = 4 - occupied.len();
        if free == 0 {
            return Ok(0);
        }
        // Exclude counted IDs, not statuses: workers can move 4 ↔ 5 between reads.
        let pending: Vec<_> = self
            .retry_scheduled
            .keys()
            .chain(self.active_tasks.iter().filter_map(|(id, entry)| {
                (entry.is_bt && !self.retry_scheduled.contains_key(id)).then_some(id)
            }))
            .filter(|id| !occupied.contains(id))
            .collect();
        for ids in pending.chunks(256) {
            let params = (1..=ids.len())
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT COUNT(*) FROM tasks t WHERE t.status IN (0,1,2,4,5) AND t.id IN ({params}) AND EXISTS (SELECT 1 FROM drop_folder_receipts r WHERE r.task_id=t.id AND r.bt=1 AND r.conflict=0)"
            );
            let mut query = sqlx::query_scalar::<_, i64>(AssertSqlSafe(sql));
            for id in ids {
                query = query.bind(id.as_str());
            }
            let reserved = query.fetch_one(self.db.pool()).await?;
            free = free.saturating_sub(usize::try_from(reserved).unwrap_or(free));
            if free == 0 {
                break;
            }
        }
        Ok(free)
    }

    pub(super) async fn may_resume_drop(&self, id: &str) -> Result<bool, DbError> {
        let conflict = sqlx::query_scalar::<_, i32>(
            "SELECT conflict FROM drop_folder_receipts WHERE task_id=$1 AND bt=1",
        )
        .bind(id)
        .fetch_optional(self.db.pool())
        .await?;
        match conflict {
            None => Ok(true),
            Some(0) => Ok(self.retry_scheduled.contains_key(id)
                || self.active_tasks.contains_key(id)
                || self
                    .db
                    .occupied_drop_slots()
                    .await?
                    .iter()
                    .any(|task| task == id)
                || self.available_drop_slots().await? > 0),
            Some(_) => Ok(false),
        }
    }

    /// Page durable rejections, including duplicates whose placeholder was removed.
    pub async fn drop_refusals(
        &self,
        target: &str,
        before: Option<i64>,
    ) -> Result<Vec<Refusal>, DbError> {
        // Exclude permanent alias conflicts before paging, including a hybrid
        // that still owns its primary key but cannot claim the secondary key.
        let rows=sqlx::query("SELECT seq,task_id,conflict,source_label,source_line FROM drop_folder_receipts r WHERE target=$1 AND seq<$2 AND conflict IN (1,2) AND NOT EXISTS(SELECT 1 FROM drop_folder_keys k WHERE k.target=r.target AND k.item=r.item AND k.receipt<>r.seq) ORDER BY seq DESC LIMIT 21")
            .bind(target).bind(before.unwrap_or(i64::MAX)).fetch_all(self.db.pool()).await?;
        let mut out = Vec::new();
        for row in rows {
            let task: String = row.try_get("task_id")?;
            let seq = row.try_get("seq")?;
            let label: String = row.try_get("source_label")?;
            let line = u32::try_from(row.try_get::<i64, _>("source_line")?).unwrap_or_default();
            if row.try_get::<i32, _>("conflict")? == 1 {
                out.push(Refusal {
                    label,
                    line,
                    seq,
                    task,
                    revision: 0,
                    code: "duplicate_torrent",
                });
            } else {
                #[cfg(feature = "bt")]
                if let Some((revision, code)) = self.bt_rule_rejection(&task).await?
                    && code != "duplicate_torrent"
                {
                    out.push(Refusal {
                        label,
                        line,
                        seq,
                        task,
                        revision,
                        code,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Retry only a refusal belonging to this output, never an arbitrary task.
    #[cfg(feature = "bt")]
    pub async fn retry_drop_refusal(
        &mut self,
        target: &str,
        directory: &str,
        task: &str,
        revision: u64,
    ) -> Result<bool, DbError> {
        if self.rejects_new_bt_task("magnet:?", &[]) || self.available_drop_slots().await? == 0 {
            return Ok(false);
        }
        let owned=sqlx::query_scalar::<_,i64>("SELECT seq FROM drop_folder_receipts WHERE target=$1 AND task_id=$2 AND bt=1 AND conflict=2").bind(target).bind(task).fetch_optional(self.db.pool()).await?;
        if owned.is_none() {
            return Ok(false);
        }
        self.retry_import_in(task, revision, Some(directory)).await
    }

    /// Prepare once per page but commit each accepted line independently.
    pub async fn import_drop_page(
        &mut self,
        target: &str,
        directory: &str,
        queue: &str,
        page: DropPage,
        replacing: Option<&str>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Vec<&'static str>, DbError> {
        let DropPage { label, items } = page;
        if label.len() != 12 || !label.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(DbError::InvalidConfig("invalid drop source label".into()));
        }
        let mut seen = self.db.imported_keys(target, &items).await?;
        let mut slots = if items.iter().any(|(_, i)| i.bt) {
            self.available_drop_slots().await?
        } else {
            0
        };
        let (keys, specs): (Vec<_>, Vec<_>) = items
            .into_iter()
            .map(|(line, i)| {
                (
                    (line, i.key, i.secondary_key),
                    NewTaskSpec {
                        url: i.url,
                        torrent_file_bytes: i.torrent,
                        save_dir: directory.into(),
                        queue_id: queue.into(),
                        unattended_selection: i.bt,
                        bt_rule_import: i.bt,
                        ..Default::default()
                    },
                )
            })
            .unzip();
        let mut context = self.begin_create_context(&specs).await?;
        context.folder_import = true;
        let mut out = Vec::with_capacity(keys.len());
        for ((line, key, alias), spec) in keys.into_iter().zip(specs) {
            if cancel.is_cancelled() {
                break;
            }
            let bt = spec.bt_rule_import;
            if replacing.is_none()
                && (seen.contains(&key) || alias.as_ref().is_some_and(|a| seen.contains(a)))
            {
                out.push("duplicate");
                continue;
            }
            if bt && slots == 0 {
                out.push("capacity");
                continue;
            }
            // A magnet's extra claim is lookup-only until metainfo verifies both hashes.
            let alias = alias.filter(|_| !spec.torrent_file_bytes.is_empty());
            let task = match self.prepare_new_task(spec, &mut context, false).await {
                PrepareOutcome::Ready(t) => *t,
                PrepareOutcome::Deduped(_) => {
                    out.push("conflict");
                    continue;
                }
                PrepareOutcome::Rejected(reason) => {
                    out.push(match reason {
                        CreateRejection::BtDisabled => "bt_disabled",
                        CreateRejection::InvalidBtRule => "rules_disabled",
                        _ => "invalid",
                    });
                    continue;
                }
            };
            if cancel.is_cancelled() {
                break;
            }
            let receipt = Receipt {
                label: &label,
                line,
                target,
                item: &key,
                alias: alias.as_deref(),
                task: &task.task_id,
                bt,
                replacing,
            };
            match self
                .db
                .insert_with_drop_receipt(&[task.row()], None, Some(receipt))
                .await
            {
                Ok(tasks) => {
                    context.note_accepted(&task);
                    seen.insert(key);
                    seen.extend(alias);
                    if bt {
                        slots -= 1;
                    }
                    self.publish_created_tasks(vec![task], tasks, CreationAnnounce::Single)
                        .await;
                    out.push("created");
                }
                Err(error) => {
                    crate::logger::report_error("drop-folder", "commit import receipt", &error);
                    out.push("failed");
                }
            }
        }
        Ok(out)
    }
}
