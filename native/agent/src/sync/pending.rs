//! 待处理项:补填凭据、确认新成员、批量删除闸门(`agent.sync.pending` / `acceptPending` /
//! `dismissPending`)。

use fluxdown_protocol::sync_collections::{
    RSS_SOURCES_SCOPE, collection_scope_of, member_id_matches,
};
use fluxdown_protocol::{
    AgentEvent, ErrorReason, SyncAcceptPendingParams, SyncPendingDto, SyncPendingKind,
    SyncStatusDto,
};
use serde_json::Value;

use super::collections::{
    Collection, MemberStatus, Observation, Op, Outcome, bulk_pending_id, collection, credential,
    drop_pending, key_for, mark_deleted, text,
};
use super::{SyncError, SyncService};
use crate::state::{AgentState, PendingRecord};

/// `acceptPending` 的 `action`(`Credentials` + RSS):补填时声明「这个订阅地址不含凭据」,创建后地址
/// 随订阅正常上云。
const ACTION_URL_HAS_NO_CREDENTIALS: &str = "urlHasNoCredentials";

/// 批量删除闸门的 `action`。
const ACTION_FOLLOW: &str = "follow";
const ACTION_KEEP: &str = "keep";
const ACTION_RESTORE: &str = "restore";

fn dto(record: &PendingRecord) -> SyncPendingDto {
    SyncPendingDto {
        id: record.id.clone(),
        kind: record.kind,
        key: record.key.clone(),
        label: record.label.clone(),
        missing_fields: record.missing_fields.clone(),
        fields: record.fields.clone(),
        members: record.members.clone(),
        source_device: record.source_device.clone(),
    }
}

impl SyncService {
    /// 待处理项(不含凭据 / 线上完整值)。
    pub async fn pending(&self) -> Vec<SyncPendingDto> {
        self.state
            .lock()
            .await
            .sync_collections
            .pending
            .iter()
            .map(dto)
            .collect()
    }

    async fn find_pending(
        &self,
        epoch: crate::cloud::RequestEpoch,
        uid: &str,
        id: &str,
    ) -> Result<PendingRecord, SyncError> {
        let state = self.cloud.lock_epoch(epoch).await?;
        if state.account_uid.as_deref() != Some(uid) {
            return Err(SyncError::AccountChanged);
        }
        state
            .sync_collections
            .pending
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .ok_or_else(|| SyncError::NotFound(id.to_owned()))
    }

    /// 处理一条待处理项:
    ///
    /// - `Credentials`:用 `values` 补填凭据后以同一 id 创建成员;RSS 可带 `action = urlHasNoCredentials`;
    /// - `Incoming`:放行这个新成员,下一轮对账创建;
    /// - `Consent` / `NeedsPlugin`:由本机状态变化解除(授权 / 安装插件),这里只触发一轮对账重新评估;
    /// - `BulkDelete`:`action` 取 `follow` / `keep` / `restore`。
    pub async fn accept_pending(
        &self,
        params: SyncAcceptPendingParams,
    ) -> Result<SyncStatusDto, SyncError> {
        let _gate = self.gate.lock().await;
        let epoch = self.cloud.request_epoch();
        let uid = self.current_uid().await?;
        let record = self.find_pending(epoch, &uid, &params.id).await?;
        match record.kind {
            SyncPendingKind::Credentials => {
                self.accept_credentials(epoch, &uid, &record, &params)
                    .await?;
            }
            SyncPendingKind::Incoming => {
                let mut state = self.cloud.lock_epoch(epoch).await?;
                state.sync_runtime.accepted.insert(record.key.clone());
                drop_pending(&mut state, |item| item.id == record.id);
            }
            SyncPendingKind::Consent | SyncPendingKind::NeedsPlugin => {}
            SyncPendingKind::BulkDelete => {
                let action = params.action.as_deref().ok_or_else(|| {
                    SyncError::InvalidValue("a bulk delete needs an action".to_owned())
                })?;
                self.resolve_bulk_delete(epoch, &uid, &record, action)
                    .await?;
            }
        }
        self.finish_pending_change(epoch).await
    }

    /// 忽略一条待处理项:成员改为本机专属(不再同步)。批量删除按「保留在本机」处理。
    pub async fn dismiss_pending(&self, id: &str) -> Result<SyncStatusDto, SyncError> {
        let _gate = self.gate.lock().await;
        let epoch = self.cloud.request_epoch();
        let uid = self.current_uid().await?;
        let record = self.find_pending(epoch, &uid, id).await?;
        if record.kind == SyncPendingKind::BulkDelete {
            self.resolve_bulk_delete(epoch, &uid, &record, ACTION_KEEP)
                .await?;
        } else {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            state.sync_choices.insert(record.key.clone(), false);
            state.sync_runtime.members.remove(&record.key);
            drop_pending(&mut state, |item| item.id == record.id);
        }
        self.finish_pending_change(epoch).await
    }

    /// 待处理项变化后:刷新投影、发布状态、落盘并唤醒一轮对账。
    async fn finish_pending_change(
        &self,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<SyncStatusDto, SyncError> {
        let status = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            state.refresh_sync_projection();
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
            state.sync.clone()
        };
        self.persist().await?;
        self.wake.notify_one();
        Ok(status)
    }

    async fn accept_credentials(
        &self,
        epoch: crate::cloud::RequestEpoch,
        uid: &str,
        record: &PendingRecord,
        params: &SyncAcceptPendingParams,
    ) -> Result<(), SyncError> {
        let scope = collection_scope_of(&record.key)
            .ok_or_else(|| SyncError::UnknownKey(record.key.clone()))?;
        let col = collection(scope).ok_or_else(|| SyncError::UnknownKey(record.key.clone()))?;
        let mark_url_safe = match params.action.as_deref() {
            None => false,
            Some(ACTION_URL_HAS_NO_CREDENTIALS) if scope == RSS_SOURCES_SCOPE => true,
            Some(other) => {
                return Err(SyncError::InvalidValue(format!(
                    "unsupported action `{other}` for a credentials draft"
                )));
            }
        };
        // 用云端条目的当前值创建:草稿等待期间云端可能改了共享字段,甚至删了这个成员(草稿随之作废)。
        let wire = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid) {
                return Err(SyncError::AccountChanged);
            }
            let current = state
                .sync_entries
                .get(&record.key)
                .filter(|entry| !entry.deleted)
                .and_then(|entry| entry.value.as_object().cloned());
            if current.is_none() {
                drop_pending(&mut state, |item| item.id == record.id);
            }
            current
        };
        let Some(wire) = wire else {
            self.finish_pending_change(epoch).await?;
            return Err(SyncError::NotFound(record.key.clone()));
        };
        let id = col
            .member_id(&wire)
            .filter(|id| member_id_matches(&record.key, id))
            .ok_or_else(|| SyncError::InvalidValue("the synced id does not match".to_owned()))?;
        for name in col.required_credentials() {
            if text(&wire, name).is_empty() && credential(&params.values, name).is_none() {
                return Err(SyncError::Rejected {
                    reason: ErrorReason::SyncCredentialRequired,
                    field: Some((*name).to_owned()),
                });
            }
        }
        if mark_url_safe {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            state.sync_url_safe.insert(record.key.clone());
        }
        let op = Op::Upsert {
            key: record.key.clone(),
            id,
            wire,
            existing: false,
            credentials: params.values.clone(),
        };
        let (outcomes, _) = self.run_ops(epoch, uid, col, &[op]).await?;
        let result = match outcomes.into_iter().next() {
            Some(Outcome::Applied { .. } | Outcome::ConsentPending) => Ok(()),
            Some(Outcome::Failed(reason)) => Err(SyncError::Protocol(reason)),
            Some(Outcome::Unsupported("invalidHeaders")) => Err(SyncError::Rejected {
                reason: ErrorReason::SyncInvalidHeaders,
                field: Some("headers".to_owned()),
            }),
            Some(Outcome::Unsupported("featureMissing")) => Err(SyncError::Rejected {
                reason: ErrorReason::SyncFeatureMissing,
                field: None,
            }),
            Some(Outcome::Unsupported(reason)) => Err(SyncError::InvalidValue(format!(
                "this device cannot create the member: {reason}"
            ))),
            Some(Outcome::Deferred) | None => Err(SyncError::InvalidValue(
                "the member could not be created from the given values".to_owned(),
            )),
        };
        if mark_url_safe {
            let edited_at = self.cloud.server_now_ms();
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if result.is_ok() {
                // 地址正常上云:创建时云端值里没有地址(`needs` 含 `url`),这里把补填的地址并入云端条目,
                // 否则「采纳当前投影」的下一次观察不会产生推送,其它设备永远拿不到地址。
                publish_safe_url(
                    &mut state,
                    &record.key,
                    credential(&params.values, "url"),
                    edited_at,
                );
            } else {
                state.sync_url_safe.remove(&record.key);
            }
        }
        result
    }

    /// 批量删除闸门的三种处理。
    ///
    /// 出站(本机删了这些成员,等待推送):`follow` 推送删除 / `keep` 不推送并让这些成员改为本机专属 /
    /// `restore` 撤销本机删除,从云端恢复成员。
    /// 入站(云端删了这些成员,本机还有):`follow` 本机跟随删除 / `keep` 保留并改为本机专属 /
    /// `restore` 撤销云端删除,把本机成员重新推送。
    async fn resolve_bulk_delete(
        &self,
        epoch: crate::cloud::RequestEpoch,
        uid: &str,
        record: &PendingRecord,
        action: &str,
    ) -> Result<(), SyncError> {
        if !matches!(action, ACTION_FOLLOW | ACTION_KEEP | ACTION_RESTORE) {
            return Err(SyncError::InvalidValue(format!(
                "unsupported bulk delete action `{action}`"
            )));
        }
        let col =
            collection(&record.key).ok_or_else(|| SyncError::UnknownKey(record.key.clone()))?;
        let now = self.cloud.server_now_ms();
        // 入站(云端删了、本机还有)的跟随 / 恢复要知道本机成员的 id 与共享字段:「以云端恢复」模式下的
        // 本机独有成员没有对账影子,云端条目也已不存在,只能按最新观察取得。
        let observed = if !record.outbound && matches!(action, ACTION_FOLLOW | ACTION_RESTORE) {
            let (policy, url_safe) = self.scope_settings(epoch, uid, col.scope()).await?;
            Some(
                col.observe(&self.ctx(policy, &url_safe))
                    .await
                    .map_err(|_| SyncError::DaemonNotReady)?,
            )
        } else {
            None
        };
        let mut removals = Vec::new();
        {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid) {
                return Err(SyncError::AccountChanged);
            }
            drop_pending(&mut state, |item| {
                item.kind == SyncPendingKind::BulkDelete
                    && item.id == bulk_pending_id(&record.key, record.outbound)
            });
            for key in &record.member_keys {
                match (record.outbound, action) {
                    (true, ACTION_FOLLOW) => {
                        // 仍在本机出现的成员(用户已重新加回)不推删除。
                        if !state.sync_runtime.members.contains_key(key) {
                            mark_deleted(&mut state, key, now);
                        }
                    }
                    (true, ACTION_RESTORE) => {
                        state.sync_collections.members.remove(key);
                        state.sync_runtime.accepted.insert(key.clone());
                    }
                    (_, ACTION_KEEP) => {
                        state.sync_choices.insert(key.clone(), false);
                        state.sync_collections.members.remove(key);
                        state.sync_runtime.members.remove(key);
                    }
                    (false, ACTION_FOLLOW) => {
                        if let Some(member) = observed_member(observed.as_ref(), col, key)
                            && member.status == MemberStatus::Syncable
                        {
                            removals.push(Op::Remove {
                                key: key.clone(),
                                id: member.id.clone(),
                            });
                        }
                    }
                    (false, ACTION_RESTORE) => {
                        let shadow = state
                            .sync_collections
                            .members
                            .get(key)
                            .map(|record| record.shadow.clone())
                            .filter(Value::is_object)
                            .or_else(|| {
                                observed_member(observed.as_ref(), col, key)
                                    .filter(|member| member.status == MemberStatus::Syncable)
                                    .map(|member| Value::Object(member.shared.clone()))
                            });
                        if let Some(shadow) = shadow {
                            let entry = state.sync_entries.entry(key.clone()).or_default();
                            entry.value = shadow;
                            entry.deleted = false;
                            entry.dirty = true;
                            entry.edited_at_ms = Some(now);
                            entry.last_device = None;
                        } else {
                            state.sync_choices.insert(key.clone(), false);
                        }
                    }
                    _ => {}
                }
            }
        }
        if !removals.is_empty() {
            let (outcomes, _) = self.run_ops(epoch, uid, col, &removals).await?;
            if let Some(Outcome::Failed(reason)) = outcomes
                .into_iter()
                .find(|outcome| matches!(outcome, Outcome::Failed(_)))
            {
                return Err(SyncError::Protocol(reason));
            }
        }
        Ok(())
    }
}

/// 最新观察里键对应的本机成员。
fn observed_member<'a>(
    observed: Option<&'a Observation>,
    col: &dyn Collection,
    key: &str,
) -> Option<&'a super::collections::LocalMember> {
    observed?
        .members
        .iter()
        .find(|member| key_for(col.scope(), &member.id) == key)
}

/// 「地址不含凭据」的成员创建后:把补填的地址并入云端条目并去掉 `needs` 里的 `url`,标脏推送。
fn publish_safe_url(state: &mut AgentState, key: &str, url: Option<&str>, edited_at: i64) {
    let Some(entry) = state.sync_entries.get_mut(key) else {
        return;
    };
    let Some(object) = entry.value.as_object_mut() else {
        return;
    };
    if let Some(url) = url {
        object.insert("url".to_owned(), Value::String(url.to_owned()));
    }
    if let Some(needs) = object.get_mut("needs").and_then(Value::as_array_mut) {
        needs.retain(|name| name.as_str() != Some("url"));
    }
    entry.dirty = true;
    entry.edited_at_ms = Some(edited_at);
    entry.last_device = None;
}
