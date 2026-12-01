//! 以本机覆盖云端 / 以云端恢复本机(`agent.sync.overwriteCloud` / `restoreFromCloud`)。
//!
//! 两者都先 `dryRun` 返回将改 / 将删清单,确认后才执行。设置立即改写同步状态;集合在下一轮对账里
//! 以 [`Mode`] 执行,删除同样经批量删除闸门。

use std::collections::{BTreeMap, BTreeSet};

use fluxdown_protocol::sync_collections::collection_scope_of;
use fluxdown_protocol::{
    AgentEvent, SyncBulkChangeDto, SyncBulkPlanDto, SyncPendingKind, daemon_config_default,
    daemon_config_to_value, setting_spec,
};
use serde_json::Value;

use super::catalog::to_sync_wire;
use super::collections::{
    Collection, Mode, Observation, Op, PlanInput, all as all_collections, key_for, plan_scope,
};
use super::observe::{daemon_config_values, daemon_data_epoch};
use super::reconcile::Observed;
use super::seed::{local_wire_value, mark_local_value, setting_candidates};
use super::{SyncError, SyncOwner, SyncService};
use crate::state::AgentState;

fn change(key: &str, label: &str, action: &str) -> SyncBulkChangeDto {
    SyncBulkChangeDto {
        key: key.to_owned(),
        label: label.to_owned(),
        action: action.to_owned(),
    }
}

impl SyncService {
    /// 以本机覆盖云端。
    pub async fn overwrite_cloud(&self, dry_run: bool) -> Result<SyncBulkPlanDto, SyncError> {
        self.bulk(Mode::OverwriteCloud, dry_run).await
    }

    /// 以云端恢复本机。
    pub async fn restore_from_cloud(&self, dry_run: bool) -> Result<SyncBulkPlanDto, SyncError> {
        self.bulk(Mode::RestoreFromCloud, dry_run).await
    }

    async fn bulk(&self, mode: Mode, dry_run: bool) -> Result<SyncBulkPlanDto, SyncError> {
        let _gate = self.gate.lock().await;
        let epoch = self.cloud.request_epoch();
        let uid = self.current_uid().await?;
        let daemon = daemon_config_values(&self.events);
        // daemon 快照未载入时无法观察集合:清单只含设置,集合留给载入后的下一轮对账。
        let observed = if self.collections_ready() {
            self.observe_all(epoch, &uid).await?
        } else {
            Vec::new()
        };
        if !dry_run {
            // 集合没有全部观察到(daemon 未就绪 / 某个集合本轮读不到):清单没有列出它们的改动,而确认执行后
            // 下一轮对账会在这些集合里直接按模式删除成员,所以拒绝执行,等观察完整后重新预览。
            let state = self.cloud.lock_epoch(epoch).await?;
            let unobserved = all_collections().iter().any(|col| {
                !observed.iter().any(|item| item.col.scope() == col.scope())
                    && !state.sync_runtime.unsupported.contains(col.scope())
            });
            if unobserved {
                return Err(SyncError::DaemonNotReady);
            }
        }
        let edited_at = self.cloud.server_now_ms();
        let mut changes = Vec::new();
        let mut daemon_changes = BTreeMap::new();
        {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid.as_str()) {
                return Err(SyncError::AccountChanged);
            }
            state.adopt_data_epoch(daemon_data_epoch(&self.events).as_deref());
            changes.extend(setting_changes(&state, mode, &daemon));
            for Observed { col, obs, policy } in &observed {
                let mut scratch = state.clone();
                let plan = plan_scope(
                    &mut scratch,
                    &PlanInput {
                        scope: col.scope(),
                        col: *col,
                        obs,
                        policy: *policy,
                        edited_at,
                        mode,
                    },
                );
                changes.extend(collection_changes(
                    &state, &scratch, *col, obs, &plan.ops, mode,
                ));
            }
            if !dry_run && mode == Mode::RestoreFromCloud {
                // 云端已删除的设置:本机立即回到默认值(见下),daemon 键先在锁外写入。
                for item in setting_changes(&state, mode, &daemon) {
                    if cloud_deleted(&state, &item.key)
                        && let Some(spec) = setting_spec(&item.key)
                        && spec.owner == SyncOwner::Daemon
                    {
                        daemon_changes.insert(
                            spec.storage_key.to_owned(),
                            daemon_config_default(spec.storage_key).to_owned(),
                        );
                    }
                }
            }
        }
        if !dry_run {
            if !daemon_changes.is_empty() {
                self.patch_daemon(daemon_changes, epoch).await?;
            }
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid.as_str()) {
                return Err(SyncError::AccountChanged);
            }
            match mode {
                Mode::OverwriteCloud => {
                    for item in setting_changes(&state, mode, &daemon) {
                        if item.action == "upload" {
                            mark_local_value(&mut state, &item.key, &daemon, edited_at);
                        } else {
                            tombstone(&mut state, &item.key, edited_at);
                        }
                    }
                    state.sync_runtime.restore = false;
                    state.sync_runtime.overwrite = true;
                }
                Mode::RestoreFromCloud => {
                    let mut prefs_changed = false;
                    for item in setting_changes(&state, mode, &daemon) {
                        if cloud_deleted(&state, &item.key) {
                            // 云端已删除:本机回到默认值并保留这条干净的墓碑——全量拉取不返回墓碑,
                            // 丢掉它会让本机值被当成「云端缺失」重新播种上云,撤销了别处的删除。
                            prefs_changed |= reset_local_preference(&mut state, &item.key);
                        } else {
                            state.sync_entries.remove(&item.key);
                        }
                    }
                    if prefs_changed {
                        self.events
                            .publish(AgentEvent::PreferencesChanged(state.preferences.clone()));
                    }
                    // 全量拉取:云端值重新落到被丢弃基线的键上。
                    state.reset_sync_watermark();
                    state.sync_runtime.overwrite = false;
                    state.sync_runtime.restore = true;
                }
                Mode::Normal => {}
            }
            state.refresh_sync_projection();
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
            drop(state);
            self.persist().await?;
            self.wake.notify_one();
        }
        Ok(SyncBulkPlanDto {
            changes,
            applied: !dry_run,
        })
    }
}

fn tombstone(state: &mut AgentState, key: &str, edited_at: i64) {
    let entry = state.sync_entries.entry(key.to_owned()).or_default();
    entry.value = Value::Null;
    entry.deleted = true;
    entry.dirty = true;
    entry.edited_at_ms = Some(edited_at);
    entry.last_device = None;
}

/// 云端对这个键的现状是「已删除」(干净的墓碑,没有未推送的本机编辑)。
fn cloud_deleted(state: &AgentState, key: &str) -> bool {
    state
        .sync_entries
        .get(key)
        .is_some_and(|entry| entry.deleted && !entry.dirty)
}

/// 把偏好类键的本机值移除(daemon 键由调用方另行写回默认值);返回偏好是否有变化。
fn reset_local_preference(state: &mut AgentState, key: &str) -> bool {
    let is_preference = setting_spec(key)
        .is_some_and(|spec| matches!(spec.owner, SyncOwner::Agent | SyncOwner::Preferences));
    if is_preference && state.preferences.values.remove(key).is_some() {
        state.preferences.revision = state.preferences.revision.saturating_add(1);
        return true;
    }
    false
}

/// 本机值已经是 daemon 键的默认值(云端的删除不需要再改本机);偏好类键没有默认值,恒为 `false`。
fn at_default(key: &str, wire: &Value) -> bool {
    setting_spec(key)
        .filter(|spec| spec.owner == SyncOwner::Daemon)
        .and_then(|spec| daemon_config_to_value(spec, daemon_config_default(spec.storage_key)).ok())
        .and_then(|default| to_sync_wire(key, default).ok())
        .is_some_and(|default| &default == wire)
}

/// 标量 / 偏好类同步键的清单。覆盖:本机有值且与云端不同 → `upload`,本机没有偏好值而云端有 → `delete`;
/// 恢复:云端有值且本机不同(或本机有未推送编辑)→ `apply`。
fn setting_changes(
    state: &AgentState,
    mode: Mode,
    daemon: &BTreeMap<String, String>,
) -> Vec<SyncBulkChangeDto> {
    let mut changes = Vec::new();
    for key in setting_candidates(state) {
        if state.sync_is_local(&key) {
            continue;
        }
        let entry = state.sync_entries.get(&key);
        let local = local_wire_value(state, &key, daemon);
        match mode {
            Mode::OverwriteCloud => match (&local, entry) {
                (Some(wire), Some(entry)) => {
                    if entry.deleted || entry.dirty || &entry.value != wire {
                        changes.push(change(&key, &key, "upload"));
                    }
                }
                (Some(_), None) => changes.push(change(&key, &key, "upload")),
                (None, Some(entry)) if !entry.deleted => {
                    let absent = setting_spec(&key).is_some_and(|spec| {
                        matches!(spec.owner, SyncOwner::Agent | SyncOwner::Preferences)
                    }) && !state.preferences.values.contains_key(&key);
                    if absent {
                        changes.push(change(&key, &key, "delete"));
                    }
                }
                (None, _) => {}
            },
            Mode::RestoreFromCloud => {
                if let Some(entry) = entry
                    && entry.version > 0
                    && (entry.dirty
                        || (!entry.deleted && local.as_ref() != Some(&entry.value))
                        || (entry.deleted
                            && local.as_ref().is_some_and(|wire| !at_default(&key, wire))))
                {
                    changes.push(change(&key, &key, "apply"));
                }
            }
            Mode::Normal => {}
        }
    }
    changes
}

/// 集合的清单:对账规划在 `scratch`(状态副本)上试跑得到,不改真实状态。
fn collection_changes(
    state: &AgentState,
    scratch: &AgentState,
    col: &dyn Collection,
    obs: &Observation,
    ops: &[Op],
    mode: Mode,
) -> Vec<SyncBulkChangeDto> {
    let scope = col.scope();
    let label_of = |key: &str, wire: Option<&Value>| -> String {
        wire.and_then(Value::as_object)
            .map(|object| col.wire_label(object))
            .or_else(|| {
                state
                    .sync_runtime
                    .members
                    .get(key)
                    .map(|view| view.label.clone())
            })
            .unwrap_or_else(|| key.to_owned())
    };
    let mut changes = Vec::new();
    let mut listed = BTreeSet::new();
    match mode {
        Mode::OverwriteCloud => {
            for (key, entry) in &scratch.sync_entries {
                if collection_scope_of(key) != Some(scope) || !entry.dirty {
                    continue;
                }
                // 覆盖会把本机成员全部标脏:与云端已一致的成员不是变更,不列。
                let unchanged = state.sync_entries.get(key).is_some_and(|original| {
                    !original.dirty
                        && original.deleted == entry.deleted
                        && original.value == entry.value
                });
                if unchanged {
                    continue;
                }
                let action = if entry.deleted { "delete" } else { "upload" };
                changes.push(change(key, &label_of(key, Some(&entry.value)), action));
                listed.insert(key.clone());
            }
        }
        Mode::RestoreFromCloud => {
            for op in ops {
                let (key, wire, action) = match op {
                    Op::Upsert {
                        key,
                        wire,
                        existing,
                        ..
                    } => {
                        let wire = Value::Object(wire.clone());
                        // 恢复会把云端成员全量重新应用:本机已与云端值一致的成员不是变更,不列。
                        let unchanged = *existing
                            && obs.members.iter().any(|member| {
                                key_for(scope, &member.id) == *key
                                    && Value::Object(member.shared.clone()) == wire
                            });
                        if unchanged {
                            continue;
                        }
                        (key, Some(wire), "apply")
                    }
                    Op::Remove { key, .. } => (key, None, "delete"),
                };
                changes.push(change(key, &label_of(key, wire.as_ref()), action));
                listed.insert(key.clone());
            }
        }
        Mode::Normal => {}
    }
    // 被批量删除闸门拦下的成员:确认后才会真正删除。
    for record in &scratch.sync_collections.pending {
        if record.kind != SyncPendingKind::BulkDelete || record.key != scope {
            continue;
        }
        for (key, label) in record.member_keys.iter().zip(&record.members) {
            if listed.insert(key.clone()) {
                changes.push(change(key, label, "delete"));
            }
        }
    }
    changes
}
