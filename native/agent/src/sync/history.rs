//! 变更记录(`agent.sync.history`)与撤销(`agent.sync.revert`)。
//!
//! 记录只含键、标签、来源设备与时间;撤销用的旧值只留在本机私有状态,永不下发。

use std::collections::BTreeMap;

use fluxdown_protocol::sync_collections::collection_scope_of;
use fluxdown_protocol::{
    AgentEvent, SyncHistoryEntryDto, SyncStatusDto, daemon_config_default,
    normalize_daemon_config_value, setting_spec, value_to_daemon_config,
};
use serde_json::{Map, Value};

use super::catalog::to_sync_wire;
use super::collections::{Mode, Outcome, PlanInput, collection, plan_restored_member};
use super::{SyncError, SyncOwner, SyncService};
use crate::state::{AgentState, HistoryRecord};

fn dto(record: &HistoryRecord) -> SyncHistoryEntryDto {
    SyncHistoryEntryDto {
        id: record.id.clone(),
        key: record.key.clone(),
        label: record.label.clone(),
        change: record.change.clone(),
        device_name: record.device_name.clone(),
        at_unix_ms: record.at_unix_ms,
        revertible: record.revertible,
    }
}

/// 撤销一条设置变更后的同步条目:`None` = 回到默认值(墓碑),其余为恢复的线上值;标脏等待推送。
fn mark_reverted(state: &mut AgentState, key: &str, wire: Option<Value>, edited_at: i64) {
    let entry = state.sync_entries.entry(key.to_owned()).or_default();
    entry.deleted = wire.is_none();
    entry.value = wire.unwrap_or(Value::Null);
    entry.dirty = true;
    entry.edited_at_ms = Some(edited_at);
    entry.last_device = None;
}

impl SyncService {
    /// 最近应用到本机的云端变更(最新在前)。
    pub async fn history(&self) -> Vec<SyncHistoryEntryDto> {
        self.state
            .lock()
            .await
            .sync_collections
            .history
            .iter()
            .map(dto)
            .collect()
    }

    /// 撤销一条变更:设置恢复变更前的本机值并作为本机编辑推送;被删的集合成员恢复共享字段(凭据需补填)。
    pub async fn revert(&self, id: &str) -> Result<SyncStatusDto, SyncError> {
        let _gate = self.gate.lock().await;
        let epoch = self.cloud.request_epoch();
        let record = {
            let state = self.cloud.lock_epoch(epoch).await?;
            state
                .sync_collections
                .history
                .iter()
                .find(|record| record.id == id && record.revertible)
                .cloned()
                .ok_or_else(|| SyncError::NotFound(id.to_owned()))?
        };
        if collection_scope_of(&record.key).is_some() {
            self.revert_member(epoch, &record).await?;
        } else {
            self.revert_setting(epoch, &record).await?;
        }
        let status = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if let Some(item) = state
                .sync_collections
                .history
                .iter_mut()
                .find(|item| item.id == record.id)
            {
                item.revertible = false;
                item.previous = None;
            }
            state.refresh_sync_projection();
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
            state.sync.clone()
        };
        self.persist().await?;
        self.wake.notify_one();
        Ok(status)
    }

    async fn revert_setting(
        &self,
        epoch: crate::cloud::RequestEpoch,
        record: &HistoryRecord,
    ) -> Result<(), SyncError> {
        let key = record.key.as_str();
        let spec = setting_spec(key)
            .filter(|spec| !matches!(spec.owner, SyncOwner::Excluded | SyncOwner::Collection))
            .ok_or_else(|| SyncError::UnknownKey(key.to_owned()))?;
        let edited_at = self.cloud.server_now_ms();
        let mut daemon_changes = BTreeMap::new();
        let (prefs_changed, entry_value) = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            let mut prefs_changed = false;
            let entry_value = match &record.previous {
                Some(previous) => {
                    let wire =
                        to_sync_wire(key, previous.clone()).map_err(SyncError::InvalidValue)?;
                    match spec.owner {
                        SyncOwner::Daemon => {
                            let raw = value_to_daemon_config(spec, previous)
                                .map_err(SyncError::InvalidValue)?;
                            let raw = normalize_daemon_config_value(spec.storage_key, &raw)
                                .map_err(|error| SyncError::InvalidValue(format!("{error}")))?;
                            daemon_changes.insert(spec.storage_key.to_owned(), raw);
                        }
                        _ => {
                            state
                                .preferences
                                .values
                                .insert(key.to_owned(), previous.clone());
                            prefs_changed = true;
                        }
                    }
                    Some(wire)
                }
                None => {
                    match spec.owner {
                        SyncOwner::Daemon => {
                            daemon_changes.insert(
                                spec.storage_key.to_owned(),
                                daemon_config_default(spec.storage_key).to_owned(),
                            );
                        }
                        _ => {
                            prefs_changed = state.preferences.values.remove(key).is_some();
                        }
                    }
                    None
                }
            };
            if prefs_changed {
                state.preferences.revision = state.preferences.revision.saturating_add(1);
                self.events
                    .publish(AgentEvent::PreferencesChanged(state.preferences.clone()));
            }
            if daemon_changes.is_empty() {
                mark_reverted(&mut state, key, entry_value.clone(), edited_at);
            }
            (prefs_changed, entry_value)
        };
        if !daemon_changes.is_empty() {
            // 先写 daemon,成功后才标脏推送:写失败时云端不会收到本机并未生效的值。
            self.patch_daemon(daemon_changes, epoch).await?;
            let mut state = self.cloud.lock_epoch(epoch).await?;
            mark_reverted(&mut state, key, entry_value, edited_at);
        }
        if prefs_changed {
            self.persist().await?;
        }
        Ok(())
    }

    /// 撤销「云端删除了这个成员」:本机重新创建它并把成员推回云端;缺凭据 / 缺插件时只留待补填草稿。
    async fn revert_member(
        &self,
        epoch: crate::cloud::RequestEpoch,
        record: &HistoryRecord,
    ) -> Result<(), SyncError> {
        let key = record.key.as_str();
        let scope =
            collection_scope_of(key).ok_or_else(|| SyncError::UnknownKey(key.to_owned()))?;
        let col = collection(scope).ok_or_else(|| SyncError::UnknownKey(key.to_owned()))?;
        let wire: Map<String, Value> = record
            .previous
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| SyncError::NotFound(record.id.clone()))?;
        let uid = self.current_uid().await?;
        let (policy, url_safe) = self.scope_settings(epoch, &uid, col.scope()).await?;
        let obs = col
            .observe(&self.ctx(policy, &url_safe))
            .await
            .map_err(|_| {
                SyncError::Protocol("this device cannot read the collection".to_owned())
            })?;
        let edited_at = self.cloud.server_now_ms();
        let ops = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid.as_str()) {
                return Err(SyncError::AccountChanged);
            }
            // 用户显式撤销:不再经「新成员先询问」闸门。
            state.sync_runtime.accepted.insert(key.to_owned());
            let entry = state.sync_entries.entry(key.to_owned()).or_default();
            entry.value = Value::Object(wire.clone());
            entry.deleted = false;
            entry.dirty = true;
            entry.edited_at_ms = Some(edited_at);
            plan_restored_member(
                &mut state,
                &PlanInput {
                    scope: col.scope(),
                    col,
                    obs: &obs,
                    policy,
                    edited_at,
                    mode: Mode::Normal,
                },
                key,
                wire,
            )
            .ops
        };
        let (outcomes, _) = self.run_ops(epoch, &uid, col, &ops).await?;
        // 重建失败时不能报成功(否则这条记录会失去「可撤销」):失败 / 本机不支持都按错误返回。
        for outcome in outcomes {
            match outcome {
                Outcome::Failed(reason) => return Err(SyncError::Protocol(reason)),
                Outcome::Unsupported(reason) => {
                    return Err(SyncError::InvalidValue(format!(
                        "this device cannot recreate the member: {reason}"
                    )));
                }
                Outcome::Applied { .. } | Outcome::ConsentPending | Outcome::Deferred => {}
            }
        }
        Ok(())
    }
}
