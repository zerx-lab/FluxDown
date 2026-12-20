//! Commit provenance, permanent item receipt and FTP login binding before the scheduler sees a task.
use super::{
    CreateBatchContext, CreationAnnounce, DownloadManager, NewTaskSpec, PrepareOutcome,
    import_receipt::Receipt,
};
use crate::{db::DbError, drop_input::DropItem};
use crate::{
    rss::{
        RssDownloadPlan,
        model::{RssItemStatus, RssSourceInfo},
    },
    subscription_local::{Config, FOLDER, FolderBatch},
};

pub(crate) struct SubscriptionReceipt<'a> {
    task: &'a str,
    source: &'a RssSourceInfo,
    plan: &'a RssDownloadPlan,
    login: Option<&'a str>,
}
impl<'a> SubscriptionReceipt<'a> {
    pub(crate) fn feed(
        task: &'a str,
        source: &'a RssSourceInfo,
        plan: &'a RssDownloadPlan,
    ) -> Self {
        Self {
            task,
            source,
            plan,
            login: None,
        }
    }
}
impl SubscriptionReceipt<'_> {
    pub(crate) async fn store(
        self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    ) -> Result<(), DbError> {
        if self.source.provider_id == FOLDER {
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
        .bind(&self.plan.source_id)
        .bind(&self.plan.guid)
        .execute(&mut **tx)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(DbError::InvalidConfig("subscription item missing".into()));
        }
        sqlx::query("UPDATE tasks SET rss_source_id=$1 WHERE id=$2")
            .bind(&self.plan.source_id)
            .bind(self.task)
            .execute(&mut **tx)
            .await?;
        if crate::subscription_local::is_local(&self.source.provider_id)
            && self.source.provider_id != FOLDER
        {
            sqlx::query("INSERT INTO subscription_tasks(task_id,credential_ref,original_url,directory_url,version_id) VALUES($1,$2,$3,$4,$5)").bind(self.task).bind(self.login.unwrap_or_default()).bind(&self.plan.url).bind(&self.source.url).bind(&self.plan.guid).execute(&mut **tx).await?;
        }
        Ok(())
    }
}
impl DownloadManager {
    pub(in crate::download_manager) async fn finish_folder_batch(&mut self, batch: FolderBatch) {
        let FolderBatch {
            source,
            plans,
            items,
            manual,
        } = batch;
        let Some(current) = self.rss.source(&source.source_id) else {
            return;
        };
        if current.url != source.url
            || current.provider_id != FOLDER
            || current.provider_config != source.provider_config
            || current.save_dir != source.save_dir
            || current.updated_at != source.updated_at
            || current.enabled != source.enabled
        {
            return;
        }
        let mut titles = Vec::new();
        let mut items = match items {
            Ok(items) => items,
            Err(error) => {
                tracing::warn!(%error,"subscription read failed");
                return;
            }
        };
        // Describe the batch without copying torrent payloads. Load active URLs once
        // when dedup is enabled, and the current selection policy only for BT batches.
        let requirements = NewTaskSpec {
            url: items
                .values()
                .find(|item| item.torrent.is_empty() && !item.url.is_empty())
                .map(|item| item.url.clone())
                .unwrap_or_default(),
            bt_rule_import: items.values().any(|item| item.bt),
            unattended_selection: true,
            ..Default::default()
        };
        let mut context = match self.begin_create_context(&[requirements]).await {
            Ok(context) => context,
            Err(error) => {
                tracing::warn!(%error, "subscription batch preparation failed");
                return;
            }
        };
        for plan in plans {
            let row = match self.db.rss_item(&source.source_id, &plan.guid).await {
                Ok(Some(row)) => row,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(%error,"subscription status unavailable");
                    continue;
                }
            };
            if !manual
                && (row.status != RssItemStatus::New || !source.enabled || !source.auto_download)
            {
                continue;
            }
            let Some(item) = items.remove(&plan.guid) else {
                if row.status == RssItemStatus::New {
                    self.rss
                        .record_torrent_failure(&source.source_id, &plan.guid)
                        .await;
                }
                continue;
            };
            if row.status == RssItemStatus::Downloaded {
                #[cfg(feature = "bt")]
                if manual
                    && item.bt
                    && !row.task_id.is_empty()
                    && let Err(error) = self
                        .retry_subscription_bt(&source.save_dir, &row.task_id)
                        .await
                {
                    tracing::warn!(%error,"subscription retry failed")
                }
                continue;
            }
            if self
                .commit_subscription(&source, &plan, Some((item, &mut context)))
                .await
                && plan.notify
            {
                titles.push(plan.title)
            }
        }
        self.rss.broadcast_items(&source.source_id, titles).await;
        self.rss.broadcast_sources().await;
    }
    #[cfg(feature = "bt")]
    async fn retry_subscription_bt(&mut self, output: &str, task: &str) -> Result<(), DbError> {
        let path = tokio::fs::canonicalize(output).await?;
        let target = crate::drop_input::digest(path.as_os_str().as_encoded_bytes());
        if let Some((revision, _)) = self.bt_rule_rejection(task).await? {
            self.retry_drop_refusal(&target, task, revision).await?;
        }
        Ok(())
    }
    pub(in crate::download_manager) async fn commit_subscription(
        &mut self,
        source: &RssSourceInfo,
        plan: &RssDownloadPlan,
        item: Option<(DropItem, &mut CreateBatchContext)>,
    ) -> bool {
        match self.try_subscription(source, plan, item).await {
            Ok(true) => true,
            Ok(false) => {
                if let Err(error)=sqlx::query("UPDATE rss_items SET status=2,reason='duplicate' WHERE source_id=$1 AND guid=$2 AND status=0").bind(&source.source_id).bind(&plan.guid).execute(self.db.pool()).await{tracing::warn!(%error,"subscription duplicate status failed")}
                false
            }
            Err(error) => {
                tracing::warn!(%error,"subscription creation failed");
                self.rss
                    .record_torrent_failure(&source.source_id, &plan.guid)
                    .await;
                false
            }
        }
    }
    async fn try_subscription(
        &mut self,
        source: &RssSourceInfo,
        plan: &RssDownloadPlan,
        item: Option<(DropItem, &mut CreateBatchContext)>,
    ) -> Result<bool, DbError> {
        let config = Config::parse(&source.provider_config).map_err(DbError::InvalidConfig)?;
        let folder = source.provider_id == FOLDER;
        let mut spec = NewTaskSpec {
            url: plan.url.clone(),
            save_dir: self.resolve_rss_save_dir(&plan.save_dir, &plan.queue_id),
            queue_id: plan.queue_id.clone(),
            start_paused: plan.start_paused,
            unattended_selection: true,
            proxy_url: plan.proxy_url.clone(),
            category_route: if folder {
                None
            } else {
                self.rss_category_route(&plan.save_dir)
            },
            ..Default::default()
        };
        let target = if folder {
            let output = tokio::fs::canonicalize(&spec.save_dir).await?;
            crate::drop_input::digest(output.as_os_str().as_encoded_bytes())
        } else {
            String::new()
        };
        let mut key = None;
        let mut remote_context;
        let context = if let Some((item, context)) = item {
            let entries = [(0, item)];
            if !self.db.imported_keys(&target, &entries).await?.is_empty() {
                return Ok(false);
            }
            let [(_, item)] = entries;
            if item.bt && (!config.allow_bt || self.available_drop_slots().await? == 0) {
                return Err(DbError::InvalidConfig("BT import not available".into()));
            }
            spec.url = item.url;
            spec.bt_rule_import = item.bt;
            let alias = item.secondary_key.filter(|_| !item.torrent.is_empty());
            spec.torrent_file_bytes = item.torrent;
            key = Some((item.key, alias, item.bt));
            context
        } else {
            if folder
                || !crate::subscription_local::directory_child(
                    &source.url,
                    &plan.url,
                    config.recursive,
                )
            {
                return Err(DbError::InvalidConfig("source changed".into()));
            }
            // Remote revisions may share a URL but represent different bytes.
            remote_context = self.begin_create_context(&[]).await?;
            &mut remote_context
        };
        context.folder_import = true;
        let task = match self.prepare_new_task(spec, context, false).await {
            PrepareOutcome::Ready(task) => *task,
            PrepareOutcome::Deduped(_) => return Ok(false),
            PrepareOutcome::Rejected(_) => {
                return Err(DbError::InvalidConfig("subscription rejected".into()));
            }
        };
        let label = crate::drop_input::digest(source.url.as_bytes());
        let receipt = key.as_ref().map(|(item, alias, bt)| Receipt {
            label: label.get(..12).unwrap_or_default(),
            line: 0,
            target: &target,
            item,
            alias: alias.as_deref(),
            task: &task.task_id,
            bt: *bt,
            replacing: None,
        });
        let binding = SubscriptionReceipt {
            task: &task.task_id,
            source,
            plan,
            login: config.credential_ref.as_deref(),
        };
        let mut tasks = self
            .db
            .insert_with_drop_receipt(&[task.row()], None, receipt, Some(binding))
            .await?;
        context.note_accepted(&task);
        // The insert projects rows before the receipt sets their source in the same
        // transaction. Complete the creation fact without reloading unrelated tasks.
        for row in &mut tasks {
            row.rss_source_id.clone_from(&plan.source_id);
        }
        self.publish_created_tasks(vec![task], tasks, CreationAnnounce::Single)
            .await;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::Db,
        download_manager::{
            DownloadManagerConfig, EngineEvent, META_PROBE_WINDOW, tests::RecordingSink,
        },
        rss::model::RssItemInfo,
        subscription_local::FTP,
    };
    use std::sync::{Arc, atomic::Ordering};

    fn manager(db: &Db, dir: &tempfile::TempDir, sink: Arc<RecordingSink>) -> DownloadManager {
        let mut manager = DownloadManager::new(
            db.clone(),
            DownloadManagerConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir.path().to_string_lossy().into_owned(),
                app_data_dir: String::new(),
                data_dir: dir.path().to_owned(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
            },
            sink,
            Arc::new(crate::NoopSelection),
        )
        .expect("construct manager");
        manager.startup_reset_done = true;
        // Keep paused tasks offline while observing their creation events.
        manager
            .probes_outstanding
            .store(META_PROBE_WINDOW, Ordering::Relaxed);
        manager
    }

    #[tokio::test]
    async fn directory_batch_publishes_complete_facts_without_snapshots() -> Result<(), DbError> {
        let db = Db::connect("sqlite::memory:").await?;
        let dir = tempfile::tempdir()?;
        let source = RssSourceInfo {
            source_id: "ftp".into(),
            provider_id: FTP.into(),
            provider_config: "{}".into(),
            url: "ftp://example.org/files/".into(),
            save_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        db.insert_rss_source(&source).await?;
        let sink = Arc::new(RecordingSink::new());
        let mut manager = manager(&db, &dir, sink.clone());
        manager.rss.load().await;
        let mut plans = Vec::new();
        let guids = ["first", "second", "third"];
        for guid in guids {
            let url = format!("{}{guid}.txt", source.url);
            db.insert_rss_items(&[RssItemInfo {
                source_id: source.source_id.clone(),
                guid: guid.into(),
                enclosure_url: url.clone(),
                ..Default::default()
            }])
            .await?;
            plans.push(RssDownloadPlan {
                source_id: source.source_id.clone(),
                guid: guid.into(),
                url,
                save_dir: source.save_dir.clone(),
                start_paused: true,
                ..Default::default()
            });
        }
        manager.create_rss_tasks(plans, false).await;
        let events = sink.events();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, EngineEvent::TasksSnapshot(_)))
        );
        let mut created = events.iter().filter_map(|event| match event {
            EngineEvent::TaskChanged(task) => Some(task.as_ref()),
            _ => None,
        });
        for guid in guids {
            let item = db.rss_item(&source.source_id, guid).await?.expect("item");
            assert_eq!(item.status, RssItemStatus::Downloaded);
            let task = created.next().expect("creation fact");
            assert_eq!(task.task_id, item.task_id);
            assert_eq!(task.rss_source_id, source.source_id);
            let persisted = db.load_task_by_id(&item.task_id).await?.expect("task");
            assert_eq!(task, &persisted);
        }
        assert!(created.next().is_none());
        db.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn folder_batch_deduplicates_newly_committed_urls() -> Result<(), DbError> {
        let db = Db::connect("sqlite::memory:").await?;
        db.set_config("dedup_same_url", "true").await?;
        let dir = tempfile::tempdir()?;
        let save_dir = dir.path().to_string_lossy().into_owned();
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO subscription_folders(id,path,save_dir,identity,owner,expires) \
             VALUES($1,'input',$2,'','',0)",
        )
        .bind(&id)
        .bind(&save_dir)
        .execute(db.pool())
        .await?;
        let source = RssSourceInfo {
            source_id: "folder".into(),
            provider_id: FOLDER.into(),
            provider_config: "{}".into(),
            url: format!("folder://{id}"),
            save_dir,
            ..Default::default()
        };
        db.insert_rss_source(&source).await?;
        let sink = Arc::new(RecordingSink::new());
        let mut manager = manager(&db, &dir, sink.clone());
        manager.rss.load().await;
        let mut plans = Vec::new();
        let mut items = std::collections::HashMap::new();
        for guid in ["first", "alias"] {
            // Different permanent receipt keys, same normalized active URL.
            let url = format!("https://example.org/file.txt#{guid}");
            let item = crate::drop_input::parse(url.into_bytes(), false)
                .expect("drop input")
                .pop()
                .expect("line")
                .item
                .expect("valid URL");
            db.insert_rss_items(&[RssItemInfo {
                source_id: source.source_id.clone(),
                guid: guid.into(),
                enclosure_url: item.url.clone(),
                ..Default::default()
            }])
            .await?;
            items.insert(guid.into(), item);
            plans.push(RssDownloadPlan {
                source_id: source.source_id.clone(),
                guid: guid.into(),
                save_dir: source.save_dir.clone(),
                start_paused: true,
                ..Default::default()
            });
        }
        manager
            .finish_folder_batch(FolderBatch {
                source,
                plans,
                items: Ok(items),
                manual: true,
            })
            .await;
        let first = db.rss_item("folder", "first").await?.expect("first");
        let alias = db.rss_item("folder", "alias").await?.expect("alias");
        assert_eq!(first.status, RssItemStatus::Downloaded);
        assert_eq!(alias.reason, "duplicate");
        assert!(alias.task_id.is_empty());
        let tasks = db.load_all_tasks().await?;
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].task_id, first.task_id);
        assert_eq!(tasks[0].rss_source_id, "folder");
        assert!(
            !sink
                .events()
                .iter()
                .any(|e| matches!(e, EngineEvent::TasksSnapshot(_)))
        );
        db.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn failed_manual_child_retry_preserves_download_receipt() -> Result<(), DbError> {
        let db = Db::connect("sqlite::memory:").await?;
        let dir = tempfile::tempdir()?;
        let mut source = RssSourceInfo {
            source_id: "ftp".into(),
            provider_id: FTP.into(),
            provider_config: r#"{"recursive":true}"#.into(),
            url: "ftp://example.org/files/".into(),
            save_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        db.insert_rss_source(&source).await?;
        sqlx::query(
            "INSERT INTO rss_items (source_id, guid, enclosure_url, status, task_id) VALUES \
             ('ftp','done','ftp://example.org/files/sub/done.txt',1,'original'), \
             ('ftp','new','ftp://example.org/files/sub/new.txt',0,'')",
        )
        .execute(db.pool())
        .await?;
        source.provider_config = "{}".into();
        db.update_rss_source(&source, None).await?;
        let mut manager = manager(&db, &dir, Arc::new(RecordingSink::new()));
        manager.rss.load().await;
        manager.download_rss_item("ftp", "done").await;
        manager.download_rss_item("ftp", "new").await;
        let done = db.rss_item("ftp", "done").await?.expect("receipt");
        assert_eq!(done.status, RssItemStatus::Downloaded);
        assert_eq!(done.task_id, "original");
        assert!(done.reason.is_empty());
        let pending = db.rss_item("ftp", "new").await?.expect("pending child");
        assert_eq!(pending.status, RssItemStatus::New);
        assert!(!pending.reason.is_empty());
        db.close().await;
        Ok(())
    }
}
