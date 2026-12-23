//! A rule is captured once at admission. Only the actor may turn a pending
//! snapshot into a durable choice; the worker cannot start a live torrent first.
use crate::bt_file_rule::{KEY, Policy};
use crate::db::{Db, DbError};
use serde::{Deserialize, Serialize};

#[cfg(test)]
#[cfg(feature = "bt")]
mod interactive_tests;
#[cfg(all(test, feature = "bt"))]
mod probe_tests;
#[cfg(test)]
#[cfg(feature = "bt")]
mod storage_tests;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    v1: Option<String>,
    v2: Option<String>,
}

const fn snapshot_version() -> u32 {
    1
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    #[serde(rename = "formatVersion", default = "snapshot_version")]
    format_version: u32,
    policy: Policy,
    import: bool,
    revision: u64,
    verified: Option<Identity>,
    result: Outcome,
}

#[derive(Debug, Serialize, Deserialize)]
enum Outcome {
    Pending,
    // Written before network I/O. Missing bytes after an interrupted save
    // must never turn a potentially private torrent back into a bare magnet.
    Discovering,
    Selected,
    NoMatch,
    Changed,
    Duplicate,
}

#[cfg(feature = "bt")]
impl Outcome {
    fn rejection(&self) -> Option<&'static str> {
        match self {
            Self::NoMatch => Some("bt_rule_no_match"),
            Self::Changed => Some("bt_rule_changed"),
            Self::Duplicate => Some("duplicate_torrent"),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Interactive,
    FolderImport,
}

// Parse once per batch. A future document is not an absent/disabled policy,
// but it only invalidates items which actually need a rule.
pub(super) async fn current_policy(db: &Db) -> Result<Result<Policy, String>, DbError> {
    Ok(Policy::parse(
        db.get_config(KEY).await?.as_deref().unwrap_or_default(),
    ))
}

pub(super) fn select_policy(policy: &Policy, source: Source) -> Option<&Policy> {
    match source {
        Source::Interactive | Source::FolderImport => policy.enabled.then_some(policy),
    }
}

pub(super) fn new_state(
    policy: Option<&Policy>,
    import: bool,
) -> Result<String, serde_json::Error> {
    match policy {
        Some(policy) => serde_json::to_string(&Snapshot {
            format_version: snapshot_version(),
            policy: policy.clone(),
            import,
            revision: 1,
            verified: None,
            result: Outcome::Pending,
        }),
        None => Ok(String::new()),
    }
}

#[cfg(all(test, feature = "bt"))]
pub(super) use runtime::test_decision;
#[cfg(feature = "bt")]
pub(super) use runtime::{Admission, Decision, admission, run};

#[cfg(feature = "bt")]
mod runtime {
    use super::super::import_receipt::{RuleConflict, set_rule_conflict};
    use super::super::{
        DownloadManager, PendingPause, PendingStop, TaskDone, TaskDonePhase, publish_task_failure,
    };
    use super::{
        Db, DbError, Identity, KEY, Outcome, Policy, Snapshot, Source, current_policy,
        select_policy, snapshot_version,
    };
    use crate::bt_downloader::rule_discovery::{self, Discovery, Resolved};
    use crate::bt_downloader::{self, BtDownloadParams, TorrentSource};
    use crate::bt_rule_metadata::{Metadata, inspect, validate_magnet};
    use crate::downloader::DownloadError;
    use crate::selection::{BtFileChoice, SelectionOutcome};
    use std::sync::Mutex;
    use tokio::sync::{mpsc, oneshot};

    fn invalid(reason: impl ToString) -> DbError {
        DbError::InvalidConfig(reason.to_string())
    }

    fn decode(raw: &str) -> Result<Snapshot, DbError> {
        if !raw.trim_start().starts_with('{') {
            return Err(invalid("expected a BT rule snapshot object"));
        }
        let s: Snapshot = serde_json::from_str(raw).map_err(invalid)?;
        if s.format_version != snapshot_version() {
            return Err(invalid("unsupported BT snapshot formatVersion"));
        }
        if !s.policy.enabled || s.revision == 0 || (!s.import && s.result.rejection().is_some()) {
            return Err(invalid("invalid BT rule state"));
        }
        Ok(s)
    }

    pub(in crate::download_manager) struct Admission {
        pub(in crate::download_manager) indices: Vec<i32>,
        pub(in crate::download_manager) all: bool,
        pending: Option<(String, Snapshot)>,
        verified_magnet: Option<Vec<u8>>,
        cached_metadata: Option<crate::bt_rule_metadata::Metadata>,
    }

    impl Admission {
        pub(in crate::download_manager) fn source(
            &mut self,
            original: TorrentSource,
        ) -> TorrentSource {
            self.verified_magnet
                .take()
                .map_or(original, TorrentSource::TorrentFileBytes)
        }

        pub(in crate::download_manager) fn needs_decision(&self) -> bool {
            self.pending.is_some()
        }
    }

    pub(in crate::download_manager) async fn admission(
        db: &Db,
        id: &str,
    ) -> Result<Admission, DbError> {
        let (raw, value): (String, String) =
            sqlx::query_as("SELECT bt_rule_state, bt_selected_files FROM tasks WHERE id = $1")
                .bind(id)
                .fetch_one(db.pool())
                .await?;
        let mut verified_magnet = None;
        let mut cached_metadata = None;
        let pending = if raw.is_empty() {
            None
        } else {
            let snapshot = decode(&raw)?;
            if snapshot.result.rejection().is_none() {
                let url: String = sqlx::query_scalar("SELECT url FROM tasks WHERE id=$1")
                    .bind(id)
                    .fetch_one(db.pool())
                    .await?;
                if super::super::is_magnet(&url) {
                    if let Some(bytes) = db.load_torrent_file_bytes(id).await? {
                        let needs_files =
                            matches!(snapshot.result, Outcome::Pending | Outcome::Discovering);
                        let (bytes, metadata) = tokio::task::spawn_blocking(move || {
                            let metadata = if needs_files {
                                Some(inspect(&bytes, Some(&url))?)
                            } else {
                                validate_magnet(&bytes, &url)?;
                                None
                            };
                            Ok::<_, String>((bytes, metadata))
                        })
                        .await
                        .map_err(|error| DbError::Io(error.into()))?
                        .map_err(invalid)?;
                        verified_magnet = Some(bytes);
                        cached_metadata = metadata;
                    } else if snapshot.verified.is_some()
                        || matches!(snapshot.result, Outcome::Discovering)
                    {
                        return Err(invalid("missing verified magnet metadata"));
                    }
                }
            }
            match snapshot.result {
                Outcome::Pending if value.is_empty() => Some((raw, snapshot)),
                Outcome::Discovering if value.is_empty() && cached_metadata.is_some() => {
                    Some((raw, snapshot))
                }
                Outcome::Selected if !value.is_empty() => None,
                _ => {
                    return Err(invalid(
                        snapshot
                            .result
                            .rejection()
                            .unwrap_or("inconsistent BT rule state"),
                    ));
                }
            }
        };
        let all = value == "all";
        let indices = if all || value.is_empty() {
            Vec::new()
        } else {
            Db::decode_bt_indices(&value)?
        };
        Ok(Admission {
            indices,
            all,
            pending,
            verified_magnet,
            cached_metadata,
        })
    }

    /// The only acknowledgement allowing a metadata-only worker to start payload I/O.
    #[derive(Debug)]
    pub struct Decision {
        before: String,
        submission: Mutex<Option<Submission>>,
    }

    #[cfg(test)]
    pub(in crate::download_manager) fn test_decision() -> Box<Decision> {
        Box::new(Decision {
            before: String::new(),
            submission: Mutex::new(None),
        })
    }

    #[derive(Debug)]
    struct Submission {
        identity: Identity,
        choice: Option<BtFileChoice>,
        reply: oneshot::Sender<Result<Option<BtFileChoice>, DbError>>,
    }

    impl DownloadManager {
        pub(in crate::download_manager) async fn reseed_admission(
            &self,
            id: &str,
        ) -> Option<Admission> {
            match admission(&self.db, id).await {
                Ok(a) if !a.needs_decision() => Some(a),
                Ok(_) => None,
                Err(error) => {
                    crate::logger::report_error(
                        "download-manager",
                        "load reseed selection",
                        &error,
                    );
                    None
                }
            }
        }

        pub(in crate::download_manager) async fn bt_admission(
            &self,
            id: &str,
        ) -> Option<Admission> {
            match admission(&self.db, id).await {
                Ok(a) => Some(a),
                Err(error) => {
                    let message = match &error {
                        DbError::InvalidConfig(reason) => reason.clone(),
                        _ => format!("read BT selection: {error:#}"),
                    };
                    super::super::persist_task_failure(id, message, &self.db, &self.progress_tx)
                        .await;
                    None
                }
            }
        }

        /// Return the decision revision and stable rejection code for a folder import.
        pub async fn bt_rule_rejection(
            &self,
            id: &str,
        ) -> Result<Option<(u64, &'static str)>, DbError> {
            let Some(raw) = self.import_state(id).await? else {
                return Ok(None);
            };
            let state = decode(&raw)?;
            Ok(state
                .result
                .rejection()
                .map(|reason| (state.revision, reason)))
        }

        async fn import_state(&self, id: &str) -> Result<Option<String>, DbError> {
            Ok(sqlx::query_scalar(
                "SELECT bt_rule_state FROM tasks WHERE id = $1 AND bt_rule_state <> ''",
            )
            .bind(id)
            .fetch_optional(self.db.pool())
            .await?)
        }

        /// Explicitly reconsider a rejected import using today's enabled policy.
        /// A stale receipt cannot consume a later refusal or create a second task.
        pub async fn retry_bt_rule_import(
            &mut self,
            id: &str,
            expected_revision: u64,
        ) -> Result<bool, DbError> {
            self.retry_import_in(id, expected_revision, None).await
        }

        pub(in crate::download_manager) async fn retry_import_in(
            &mut self,
            id: &str,
            expected_revision: u64,
            directory: Option<&str>,
        ) -> Result<bool, DbError> {
            if self.bt_move_running(id)
                || self.bt_move_pending(id).await
                || self
                    .db
                    .get_config(&crate::task_edit::storage::MovePlan::journal_key(id))
                    .await?
                    .is_some()
                || self.pending_pauses.contains_key(id)
                || self
                    .active_tasks
                    .get(id)
                    .is_some_and(|entry| !entry.is_bt || entry.token.is_cancelled())
            {
                return Ok(false);
            }
            let Some(raw) = self.import_state(id).await? else {
                return Ok(false);
            };
            let mut s = decode(&raw)?;
            if !s.import
                || s.revision != expected_revision
                || !matches!(s.result, Outcome::NoMatch | Outcome::Changed)
            {
                return Ok(false);
            }
            let policy = current_policy(&self.db).await?.map_err(invalid)?;
            if select_policy(&policy, Source::FolderImport).is_none() {
                return Ok(false);
            }
            s.policy = policy;
            s.revision = s
                .revision
                .checked_add(1)
                .ok_or_else(|| invalid("BT decision revision overflow"))?;
            s.result = Outcome::Pending;
            let mut tx = self.db.begin_write().await?;
            let changed = sqlx::query("UPDATE tasks SET bt_rule_state=$1,status=2,error_message='' WHERE id=$2 AND bt_rule_state=$3 AND bt_selected_files='' AND status IN (2,4) AND save_dir=COALESCE($4,save_dir) AND NOT EXISTS(SELECT 1 FROM drop_folder_receipts r WHERE r.task_id=$2 AND NOT EXISTS(SELECT 1 FROM drop_folder_keys k WHERE k.receipt=r.seq AND k.target=r.target AND k.item=r.item))")
                .bind(serde_json::to_string(&s).map_err(invalid)?).bind(id).bind(raw).bind(directory)
                .execute(&mut *tx).await?.rows_affected();
            if changed != 1 {
                return Ok(false);
            }
            set_rule_conflict(&mut tx, id, RuleConflict::None).await?;
            tx.commit().await?;
            // A rejected decision is durable before Finished reaches the actor.
            // Only the winner of the receipt CAS can park that worker and queue
            // a resume; without a retry, normal failure notifications still run.
            self.park_bt_decision(id).await;
            self.resume_task(id).await;
            Ok(true)
        }

        async fn park_bt_decision(&mut self, id: &str) {
            let Some((key, entry)) = self.active_tasks.remove_entry(id) else {
                return;
            };
            self.pending_pauses.insert(
                key,
                PendingPause {
                    stop: PendingStop::Paused,
                    generation: entry.generation,
                    handle: entry.handle,
                    hls_discard: entry.hls_discard,
                    notify: false,
                    resume_requested: false,
                    queue_id: entry.queue_id,
                    is_bt: entry.is_bt,
                },
            );
            if self.priority_task_id.as_deref() == Some(id) {
                self.clear_priority().await;
            }
            self.sync_queue_occupancy();
        }

        pub(in crate::download_manager) async fn commit_bt_rule(
            &mut self,
            id: &str,
            generation: u64,
            decision: &Decision,
        ) {
            let Some(submission) = decision
                .submission
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            else {
                return;
            };
            let live = self
                .active_tasks
                .get(id)
                .is_some_and(|entry| entry.generation == generation && !entry.token.is_cancelled());
            let result = if live {
                let stored = self
                    .store_bt_rule(
                        id,
                        &decision.before,
                        submission.identity,
                        submission.choice.as_ref(),
                    )
                    .await;
                // The worker is waiting for this acknowledgement and cannot
                // write payload data. Transfer its join handle before replying;
                // Finished publishes the pause and replays any intervening resume.
                if stored.is_ok() && submission.choice.is_none() {
                    self.park_bt_decision(id).await;
                }
                stored.map(|accepted| if accepted { submission.choice } else { None })
            } else {
                Ok(None)
            };
            if submission.reply.send(result).is_err() {
                tracing::debug!("BT decision worker exited");
            }
        }

        pub(super) async fn store_bt_rule(
            &self,
            id: &str,
            before: &str,
            identity: Identity,
            choice: Option<&BtFileChoice>,
        ) -> Result<bool, DbError> {
            let mut state = decode(before)?;
            if state
                .verified
                .as_ref()
                .is_some_and(|prior| prior != &identity)
            {
                return Err(invalid("BT metadata identity changed since prior decision"));
            }
            state.verified = Some(identity);
            let Some(choice) = choice else {
                self.db.update_task_status(id, 2, "").await?;
                return Ok(false);
            };
            // Reserve the SQLite writer before reading the current rule. A
            // deferred read cannot upgrade if another writer commits meanwhile.
            let mut tx = self.db.begin_write().await?;
            let unchanged = if state.import {
                let raw: Option<String> =
                    sqlx::query_scalar("SELECT value FROM config WHERE key=$1")
                        .bind(KEY)
                        .fetch_optional(&mut *tx)
                        .await?;
                raw.is_some_and(|s| {
                    Policy::parse(&s).is_ok_and(|policy| {
                        select_policy(&policy, Source::FolderImport) == Some(&state.policy)
                    })
                })
            } else {
                true
            };
            let unique = if state.import
                && let Some(verified) = &state.verified
            {
                super::super::import_receipt::verify_aliases(
                    &mut tx,
                    id,
                    verified.v1.as_deref(),
                    verified.v2.as_deref(),
                )
                .await?
            } else {
                true
            };
            state.result = if !unique {
                Outcome::Duplicate
            } else if !unchanged {
                Outcome::Changed
            } else if choice.indices.is_empty() {
                Outcome::NoMatch
            } else {
                Outcome::Selected
            };
            let encoded = serde_json::to_string(&state).map_err(invalid)?;
            let changed = if let Some(code) = state.result.rejection() {
                sqlx::query("UPDATE tasks SET bt_rule_state=$1,status=4,error_message=$2 WHERE id=$3 AND bt_rule_state=$4 AND bt_selected_files='' AND status IN (0,1,5)")
                    .bind(encoded).bind(code).bind(id).bind(before).execute(&mut *tx).await?
            } else {
                let indices = choice
                    .indices
                    .iter()
                    .map(i32::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                sqlx::query("UPDATE tasks SET bt_rule_state=$1,bt_selected_files=$2,save_dir=COALESCE($3,save_dir),bt_custom_name=COALESCE($4,bt_custom_name) WHERE id=$5 AND bt_rule_state=$6 AND bt_selected_files='' AND status IN (0,1,5)")
                    .bind(encoded).bind(indices).bind(choice.save_dir.as_deref()).bind(choice.custom_name.as_deref())
                    .bind(id).bind(before).execute(&mut *tx).await?
            };
            if changed.rows_affected() != 1 {
                return Err(invalid("BT task changed before selection commit"));
            }
            if state.import && state.result.rejection().is_some() {
                // A policy edit cannot change the verified identity or free an alias.
                let conflict = if unique {
                    RuleConflict::Retryable
                } else {
                    RuleConflict::Permanent
                };
                set_rule_conflict(&mut tx, id, conflict).await?;
            }
            tx.commit().await?;
            if let Some(reason) = state.result.rejection() {
                publish_task_failure(id, reason.to_owned(), &self.progress_tx).await;
                return Ok(false);
            }
            if choice.save_dir.is_some() {
                bt_downloader::publish_bt_location(&self.db, self.sink.as_ref(), id).await;
            }
            Ok(true)
        }
    }

    pub(super) async fn transition_probe(
        db: &Db,
        id: &str,
        from: &str,
        to: &str,
    ) -> Result<(), DownloadError> {
        let changed = sqlx::query(
            "UPDATE tasks SET bt_rule_state=$1 WHERE id=$2 AND bt_rule_state=$3 AND bt_selected_files=''",
        )
        .bind(to)
        .bind(id)
        .bind(from)
        .execute(db.pool())
        .await
        .map_err(DbError::from)?
        .rows_affected();
        if changed != 1 {
            return Err(DownloadError::Cancelled);
        }
        Ok(())
    }

    pub(super) async fn persist_probe(
        db: &Db,
        id: &str,
        bytes: &[u8],
        metadata: Metadata,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Metadata, DownloadError> {
        // A completed lookup belongs to the task even if its run was paused.
        // Leave the guard in place on storage failure, including process death.
        db.save_torrent_file_bytes(id, bytes).await?;
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        Ok(metadata)
    }

    async fn resolve(
        p: &mut BtDownloadParams,
        cached: Option<Metadata>,
        before: &mut String,
        snapshot: &mut Snapshot,
    ) -> Result<Resolved, DownloadError> {
        p.db.update_task_status(&p.task_id, 5, "").await?;
        let (metadata, discovery) = match &mut p.torrent_source {
            TorrentSource::TorrentFileBytes(bytes) => {
                // BEP 9 may supply only info, already validated against the magnet.
                let metadata = if let Some(metadata) = cached {
                    metadata
                } else {
                    let owned = std::mem::take(bytes);
                    let (original, metadata) = tokio::task::spawn_blocking(move || {
                        let metadata = inspect(&owned, None)?;
                        Ok::<_, String>((owned, metadata))
                    })
                    .await
                    .map_err(|error| DbError::Io(error.into()))?
                    .map_err(DownloadError::Other)?;
                    *bytes = original;
                    metadata
                };
                (metadata, Discovery::default())
            }
            TorrentSource::Magnet(_) => {
                snapshot.result = Outcome::Discovering;
                let guarded = serde_json::to_string(snapshot).map_err(invalid)?;
                transition_probe(&p.db, &p.task_id, before, &guarded).await?;
                let (bytes, metadata, discovery) = match rule_discovery::discover(p).await {
                    Ok(result) => result,
                    Err(error) => {
                        transition_probe(&p.db, &p.task_id, &guarded, before).await?;
                        return Err(error);
                    }
                };
                let metadata =
                    persist_probe(&p.db, &p.task_id, &bytes, metadata, &p.cancel_token).await?;
                *before = guarded;
                p.torrent_source = TorrentSource::TorrentFileBytes(bytes);
                (metadata, discovery)
            }
        };
        rule_discovery::check_metadata(p, metadata, discovery).await
    }

    pub(in crate::download_manager) async fn run(
        mut p: BtDownloadParams,
        admission: Admission,
        done: &mpsc::Sender<TaskDone>,
        generation: u64,
        ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<(), DownloadError> {
        let Some((mut before, mut snapshot)) = admission.pending else {
            return bt_downloader::run_with_discovery(p, Default::default(), Some(ready)).await;
        };
        let resolved = resolve(
            &mut p,
            admission.cached_metadata,
            &mut before,
            &mut snapshot,
        )
        .await?;
        let (resolved, indices) = tokio::task::spawn_blocking(move || {
            let indices = snapshot.policy.suggested(&resolved.metadata.files);
            (resolved, indices)
        })
        .await
        .map_err(|error| DbError::Io(error.into()))?;
        if p.cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let files = &resolved.metadata.files;
        let choice = if snapshot.import {
            Some(BtFileChoice {
                indices,
                ..Default::default()
            })
        } else if files.len() == 1 {
            Some(BtFileChoice {
                indices: vec![files[0].index],
                ..Default::default()
            })
        } else {
            let outcome = tokio::select! {
                biased;
                () = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                value = p.selector.select_bt_files_with_rule(&p.task_id,files,&p.save_dir,&indices) => value,
            };
            match outcome {
                SelectionOutcome::UserChose(mut choice) if !choice.indices.is_empty() => {
                    let mut valid: std::collections::HashSet<_> =
                        files.iter().map(|f| f.index).collect();
                    if !choice.indices.iter().all(|index| valid.remove(index)) {
                        None
                    } else {
                        choice.custom_name =
                            bt_downloader::accepted_custom_name(choice.custom_name.as_deref());
                        if let Some(dir) = choice.save_dir.as_mut() {
                            if !std::path::Path::new(dir).is_absolute() || dir.contains('\0') {
                                return Err(DownloadError::Other(
                                    "invalid BT save directory".into(),
                                ));
                            }
                            *dir = bt_downloader::normalize_save_dir(dir);
                            if *dir == bt_downloader::normalize_save_dir(&p.save_dir) {
                                choice.save_dir = None;
                            } else {
                                let prepared = bt_downloader::prepare_selection_dir(
                                    &p.task_id,
                                    &p.save_dir,
                                    dir,
                                )
                                .await;
                                if p.cancel_token.is_cancelled() {
                                    return Err(DownloadError::Cancelled);
                                }
                                prepared?;
                            }
                        }
                        Some(choice)
                    }
                }
                _ => None,
            }
        };
        let (reply, rx) = oneshot::channel();
        let decision = Decision {
            before,
            submission: Mutex::new(Some(Submission {
                identity: Identity {
                    v1: resolved.metadata.v1,
                    v2: resolved.metadata.v2,
                },
                choice,
                reply,
            })),
        };
        let message = TaskDone {
            task_id: p.task_id.clone(),
            generation,
            phase: TaskDonePhase::BtRuleDecision(Box::new(decision)),
        };
        // Delete and shutdown join the worker on the actor itself. Neither a
        // full mailbox nor an outstanding acknowledgement may block that join.
        let choice = tokio::select! {
            biased;
            () = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
            result = async {
                done.send(message).await.map_err(|_| DownloadError::Cancelled)?;
                rx.await.map_err(|_| DownloadError::Cancelled)??
                    .ok_or(DownloadError::Cancelled)
            } => result?,
        };
        if p.cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        p.pre_selected_indices = choice.indices;
        if let Some(dir) = choice.save_dir {
            p.save_dir = dir;
        }
        if let Some(name) = choice.custom_name {
            p.custom_name = name;
        }
        bt_downloader::run_with_discovery(p, resolved.discovery, Some(ready)).await
    }
}
