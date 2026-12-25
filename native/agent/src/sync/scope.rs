//! 同步范围树(`agent.sync.scope`)与集合策略(`agent.sync.setCollectionPolicy`)。
//!
//! 范围树只含键、标签与状态,不含任何设置值(凭据 / 路径不经远端 `/rpc` 外流)。

use std::collections::BTreeMap;

use fluxdown_protocol::sync_collections::{
    PLUGIN_SETTINGS_SCOPE, RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE, collection_scope_of,
};
use fluxdown_protocol::{
    AgentEvent, CUSTOM_THEMES_KEY, SYNC_SETTING_SPECS, SettingOwner, SettingSpec,
    SyncCollectionPolicyDto, SyncGroup, SyncScopeDto, SyncScopeGroupDto, SyncScopeItemDto,
    SyncScopeItemKind, SyncScopeItemState, SyncStatusDto, sync_group,
};

use super::catalog::entry_too_large;
use super::collections::{is_collection_scope, purge_credentials};
use super::{SyncError, SyncService};
use crate::state::{AgentState, PersistedSyncEntry};

// 端上确认后才提交本机开关。未列入的集合（包括插件安装和未来新增集合）默认拒绝。
enum CredentialScope {
    Rss,
    Webhook,
    PluginSettings,
    Other,
}

fn credential_scope(key: &str) -> CredentialScope {
    match key {
        RSS_SOURCES_SCOPE => CredentialScope::Rss,
        WEBHOOK_ENDPOINTS_SCOPE => CredentialScope::Webhook,
        PLUGIN_SETTINGS_SCOPE => CredentialScope::PluginSettings,
        _ => CredentialScope::Other,
    }
}

fn credential_allowed(scope: CredentialScope, opted_in: bool) -> bool {
    match scope {
        CredentialScope::Rss | CredentialScope::Webhook | CredentialScope::PluginSettings => {
            opted_in
        }
        CredentialScope::Other => false,
    }
}

fn credential_step(scope: CredentialScope, previous: bool, requested: bool) -> (bool, bool) {
    let share = credential_allowed(scope, requested);
    (share, previous && !share)
}

pub(super) fn effective_policy(
    key: &str,
    mut policy: SyncCollectionPolicyDto,
) -> SyncCollectionPolicyDto {
    policy.sync_credentials = credential_allowed(credential_scope(key), policy.sync_credentials);
    policy
}

impl SyncService {
    /// 同步范围树。
    pub async fn scope(&self) -> SyncScopeDto {
        build_scope(&*self.state.lock().await)
    }

    /// 设置一个集合的入站 / 删除 / 凭据策略(设备本地);立即唤醒一轮对账,让新策略对已有待处理项生效。
    /// 关闭「同时同步凭据」时清除云端该集合已保存的凭据。
    pub async fn set_collection_policy(
        &self,
        collection: &str,
        policy: SyncCollectionPolicyDto,
    ) -> Result<SyncStatusDto, SyncError> {
        if !is_collection_scope(collection) {
            return Err(SyncError::UnknownKey(collection.to_owned()));
        }
        // 清凭据要重置水位,不能被进行中的一轮收尾时覆盖;其余策略不必等那一轮。
        let was_sharing = self
            .state
            .lock()
            .await
            .collection_policies
            .get(collection)
            .is_some_and(|current| current.sync_credentials);
        let _gate = if was_sharing && !policy.sync_credentials {
            Some(self.gate.lock().await)
        } else {
            None
        };
        let epoch = self.cloud.request_epoch();
        let edited_at = self.cloud.server_now_ms();
        let status = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            let current = state
                .collection_policies
                .entry(collection.to_owned())
                .or_default();
            let (sync_credentials, purge) = credential_step(
                credential_scope(collection),
                current.sync_credentials,
                policy.sync_credentials,
            );
            *current = SyncCollectionPolicyDto {
                sync_credentials,
                ..policy
            };
            if purge {
                purge_credentials(&mut state, collection, edited_at);
            } else if sync_credentials {
                // 又打开了:还没清完的不再清。
                state.sync_collections.purging.remove(collection);
                state
                    .sync_collections
                    .purges
                    .retain(|key, _| collection_scope_of(key) != Some(collection));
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
}

/// 设备 id → 设备显示名;不认识的设备不显示来源。
fn device_name(state: &AgentState, entry: Option<&PersistedSyncEntry>) -> Option<String> {
    entry
        .and_then(|entry| entry.last_device.as_deref())
        .and_then(|device| state.sync_runtime.device_names.get(device).cloned())
}

fn setting_item(state: &AgentState, spec: &SettingSpec) -> SyncScopeItemDto {
    let entry = state.sync_entries.get(spec.key);
    let local = state.sync_is_local(spec.key);
    let item_state = if local {
        SyncScopeItemState::Local
    } else {
        entry_state(entry)
    };
    SyncScopeItemDto {
        key: spec.key.to_owned(),
        kind: SyncScopeItemKind::Setting,
        label: spec.key.to_owned(),
        synced: !local,
        default_synced: spec.default_synced,
        overridden: state.sync_choices.contains_key(spec.key),
        state: item_state,
        reason: None,
        has_local_fields: false,
        last_device: device_name(state, entry),
        edited_at_unix_ms: entry.and_then(|entry| entry.edited_at_ms),
        children: Vec::new(),
        policy: None,
    }
}

/// 由条目得到的状态:本机有待推送编辑 / 值超限 / 已一致。
fn entry_state(entry: Option<&PersistedSyncEntry>) -> SyncScopeItemState {
    match entry {
        Some(entry) if entry.dirty && entry_too_large(entry) => SyncScopeItemState::TooLarge,
        Some(entry) if entry.dirty => SyncScopeItemState::Dirty,
        _ => SyncScopeItemState::Synced,
    }
}

/// 集合的成员行:来自最近一次对账的运行期视图。
fn member_items(state: &AgentState, scope: &str) -> Vec<SyncScopeItemDto> {
    let scope_synced = !state.sync_is_local(scope);
    let mut members: Vec<SyncScopeItemDto> = state
        .sync_runtime
        .members
        .iter()
        .filter(|(key, _)| collection_scope_of(key) == Some(scope))
        .map(|(key, view)| {
            let entry = state.sync_entries.get(key);
            let local = state.sync_is_local(key);
            let (item_state, reason) = if local {
                (SyncScopeItemState::Local, None)
            } else if view.state == SyncScopeItemState::Dirty && entry.is_some_and(entry_too_large)
            {
                (SyncScopeItemState::TooLarge, view.reason.clone())
            } else {
                (view.state, view.reason.clone())
            };
            SyncScopeItemDto {
                key: key.clone(),
                kind: SyncScopeItemKind::Member,
                label: view.label.clone(),
                synced: !local,
                default_synced: scope_synced,
                overridden: state.sync_choices.contains_key(key),
                state: item_state,
                reason,
                has_local_fields: view.has_local_fields,
                last_device: device_name(state, entry),
                edited_at_unix_ms: entry.and_then(|entry| entry.edited_at_ms),
                children: Vec::new(),
                policy: None,
            }
        })
        .collect();
    members.sort_by(|left, right| left.label.cmp(&right.label).then(left.key.cmp(&right.key)));
    members
}

/// 自定义主题的成员行:云端条目里存活的主题(主题本机值在偏好里,范围页只列同步条目)。
fn theme_items(state: &AgentState) -> Vec<SyncScopeItemDto> {
    let scope_synced = !state.sync_is_local(CUSTOM_THEMES_KEY);
    let mut members: Vec<SyncScopeItemDto> = state
        .sync_entries
        .iter()
        .filter(|(key, entry)| !entry.deleted && fluxdown_protocol::custom_theme_id(key).is_some())
        .map(|(key, entry)| {
            let local = state.sync_is_local(key);
            let id = fluxdown_protocol::custom_theme_id(key).unwrap_or_default();
            // 主题的线上值是主题文件原文(JSON 字符串),展示名在 `meta.name`;取不到时用 id。
            let label = entry
                .value
                .as_str()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                .and_then(|theme| {
                    theme
                        .pointer("/meta/name")
                        .and_then(serde_json::Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or(id);
            SyncScopeItemDto {
                key: key.clone(),
                kind: SyncScopeItemKind::Member,
                label,
                synced: !local,
                default_synced: scope_synced,
                overridden: state.sync_choices.contains_key(key),
                state: if local {
                    SyncScopeItemState::Local
                } else {
                    entry_state(Some(entry))
                },
                reason: None,
                has_local_fields: false,
                last_device: device_name(state, Some(entry)),
                edited_at_unix_ms: entry.edited_at_ms,
                children: Vec::new(),
                policy: None,
            }
        })
        .collect();
    members.sort_by(|left, right| left.label.cmp(&right.label).then(left.key.cmp(&right.key)));
    members
}

fn collection_item(state: &AgentState, spec: &SettingSpec) -> SyncScopeItemDto {
    let scope = spec.key;
    let is_themes = scope == CUSTOM_THEMES_KEY;
    let children = if is_themes {
        theme_items(state)
    } else {
        member_items(state, scope)
    };
    let local = state.sync_is_local(scope);
    let (item_state, reason) = if state.sync_runtime.unsupported.contains(scope) {
        (
            SyncScopeItemState::Unsupported,
            Some("featureMissing".to_owned()),
        )
    } else if local {
        (SyncScopeItemState::Local, None)
    } else if children
        .iter()
        .any(|child| child.state == SyncScopeItemState::Pending)
        || state
            .sync_collections
            .pending
            .iter()
            .any(|item| item.key == scope)
    {
        (SyncScopeItemState::Pending, None)
    } else if children
        .iter()
        .any(|child| child.state == SyncScopeItemState::TooLarge)
    {
        (SyncScopeItemState::TooLarge, None)
    } else if children
        .iter()
        .any(|child| child.state == SyncScopeItemState::Dirty)
    {
        (SyncScopeItemState::Dirty, None)
    } else {
        (SyncScopeItemState::Synced, None)
    };
    SyncScopeItemDto {
        key: scope.to_owned(),
        kind: SyncScopeItemKind::Collection,
        label: scope.to_owned(),
        synced: !local,
        default_synced: spec.default_synced,
        overridden: state.sync_choices.contains_key(scope),
        state: item_state,
        reason,
        has_local_fields: false,
        last_device: None,
        edited_at_unix_ms: None,
        children,
        policy: is_collection_scope(scope).then(|| {
            state
                .collection_policies
                .get(scope)
                .copied()
                .unwrap_or_default()
        }),
    }
}

/// 由状态构建范围树:按 [`SyncGroup`] 分组,组内按目录顺序;设置项、集合(含成员)。
pub(super) fn build_scope(state: &AgentState) -> SyncScopeDto {
    let mut groups: BTreeMap<SyncGroup, Vec<SyncScopeItemDto>> = BTreeMap::new();
    for spec in SYNC_SETTING_SPECS
        .iter()
        .filter(|spec| spec.owner != SettingOwner::Excluded)
    {
        let Some(group) = sync_group(spec.key) else {
            continue;
        };
        let item = if spec.owner == SettingOwner::Collection || spec.key == CUSTOM_THEMES_KEY {
            collection_item(state, spec)
        } else {
            setting_item(state, spec)
        };
        groups.entry(group).or_default().push(item);
    }
    SyncScopeDto {
        groups: groups
            .into_iter()
            .map(|(group, items)| SyncScopeGroupDto {
                id: group.id().to_owned(),
                items,
            })
            .collect(),
    }
}
