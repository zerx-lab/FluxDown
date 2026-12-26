//! 首次 / resync 播种、待推送条目与「以本机为准」标脏。

use std::collections::{BTreeMap, BTreeSet, HashSet};

use fluxdown_protocol::sync_collections::collection_scope_of;
use fluxdown_protocol::{
    CUSTOM_THEMES_KEY, custom_theme_id, daemon_config_default, daemon_config_to_value, setting_spec,
};
use serde_json::Value;

use super::catalog::{entry_too_large, owner_for_key, to_sync_wire};
use super::{SyncItem, SyncOwner};
use crate::state::{AgentState, PersistedSyncEntry};

/// 首次 / resync：目录里云端没有的键，用本机当前值播种（标脏重传）。
/// resync 时已有条目也重新标脏（云端可能已丢失它们）；`compacted`（云端只是压缩了墓碑）时自定义主题
/// 不重新标脏——云端已无的主题是被别处删除的，由 [`absent_theme_tombstones`] 处理。本机专属键不播种。
/// 自定义主题按成员键逐个播种（集合范围键本身不承载值）。
pub(super) fn seed_local_values(
    state: &mut AgentState,
    remote_keys: &HashSet<String>,
    current_daemon: &BTreeMap<String, String>,
    resync: bool,
    compacted: bool,
) {
    let theme_keys = state
        .preferences
        .values
        .keys()
        .chain(state.sync_entries.keys())
        .filter(|key| custom_theme_id(key).is_some())
        .cloned()
        .collect::<BTreeSet<_>>();
    let candidates = fluxdown_protocol::SYNC_SETTING_SPECS
        .iter()
        .filter(|spec| spec.key != CUSTOM_THEMES_KEY && spec.owner != SyncOwner::Collection)
        .map(|spec| spec.key.to_owned())
        .chain(theme_keys);
    for key in candidates {
        let Some(spec) = setting_spec(&key).filter(|spec| spec.owner != SyncOwner::Excluded) else {
            continue;
        };
        if remote_keys.contains(&key) || state.sync_is_local(&key) {
            continue;
        }
        if let Some(entry) = state.sync_entries.get_mut(&key) {
            if resync && !entry.deleted && !(compacted && custom_theme_id(&key).is_some()) {
                entry.dirty = true;
            }
            continue;
        }
        let local_value = match spec.owner {
            SyncOwner::Daemon => current_daemon.get(spec.storage_key).and_then(|wire| {
                match daemon_config_to_value(spec, wire) {
                    Ok(value) => Some(value),
                    Err(reason) => {
                        tracing::warn!(key = %spec.key, reason = %reason, "not seeding unusable daemon config value");
                        None
                    }
                }
            }),
            SyncOwner::Agent | SyncOwner::Preferences => state.preferences.values.get(&key).cloned(),
            SyncOwner::Collection | SyncOwner::Excluded => None,
        };
        let Some(local_value) =
            local_value.filter(|value| !fluxdown_protocol::is_device_value(&key, value))
        else {
            continue;
        };
        let wire = match to_sync_wire(&key, local_value) {
            Ok(wire) => wire,
            Err(reason) => {
                tracing::warn!(key = %key, reason = %reason, "not seeding unusable local setting");
                continue;
            }
        };
        state.sync_entries.insert(
            key,
            PersistedSyncEntry {
                value: wire,
                version: 0,
                dirty: true,
                deleted: false,
                edited_at_ms: None,
                last_device: None,
            },
        );
    }
}

/// resync 时集合成员的云端镜像对账(集合成员由集合引擎播种,这里只处理「云端已无」的基线):
///
/// - 云端已压缩墓碑(`compacted`):有基线、未脏、云端已无的成员视为远端删除(走批量闸门),不重新播种;
/// - 其余 resync(云端被清空 / 数据丢失):这些成员重新标脏,把本机基线推回云端。
pub(super) fn reconcile_collection_resync(
    state: &mut AgentState,
    remote_keys: &HashSet<String>,
    compacted: bool,
) {
    let local_only: Vec<String> = state
        .sync_entries
        .keys()
        .filter(|key| collection_scope_of(key).is_some() && !remote_keys.contains(*key))
        .cloned()
        .collect();
    for key in local_only {
        if state.sync_is_local(&key) {
            continue;
        }
        let Some(entry) = state.sync_entries.get_mut(&key) else {
            continue;
        };
        if entry.deleted || entry.dirty {
            continue;
        }
        if compacted {
            entry.value = Value::Null;
            entry.deleted = true;
        } else {
            entry.dirty = true;
        }
    }
}

/// 旧版本拉取集合成员时按范围键校验,把每个远端成员都当毒值:条目只留了版本、没有值,别的设备的
/// RSS 订阅 / Webhook / 插件永远落不到本机,水位又已越过它们。丢弃这些空基线并重置水位整拉一次,
/// 让它们按新成员重新走一遍。返回是否做了修复。
pub(super) fn repair_collection_baselines(state: &mut AgentState) -> bool {
    let before = state.sync_entries.len();
    state.sync_entries.retain(|key, entry| {
        collection_scope_of(key).is_none()
            || entry.deleted
            || entry.dirty
            || entry.value.is_object()
    });
    if state.sync_entries.len() == before {
        return false;
    }
    state.reset_sync_watermark();
    state.sync_pulled = false;
    true
}

/// 云端存活清单(`since == 0` 或 `compacted` 的整拉)里没有的自定义主题:有基线(版本 > 0)、未脏、
/// 未本机专属的,按远端删除处理——返回对应的墓碑条目,交给 [`super::apply::apply_pull`] 应用。
pub(super) fn absent_theme_tombstones(
    state: &AgentState,
    remote_keys: &HashSet<String>,
) -> Vec<SyncItem> {
    state
        .sync_entries
        .iter()
        .filter(|(key, entry)| {
            custom_theme_id(key).is_some()
                && !remote_keys.contains(*key)
                && !entry.deleted
                && !entry.dirty
                && entry.version > 0
                && !state.sync_is_local(key)
        })
        .map(|(key, entry)| SyncItem {
            key: key.clone(),
            value: Value::Null,
            deleted: true,
            version: entry.version,
            device_id: String::new(),
            edited_at: None,
            device_name: None,
        })
        .collect()
}

/// 待推送条目：仅目录内、非本机专属的脏键，加上仅为清掉云端凭据而推的本机专属成员。
pub(super) fn dirty_entries(state: &AgentState) -> BTreeMap<String, PersistedSyncEntry> {
    state
        .sync_entries
        .iter()
        .filter(|(key, entry)| {
            entry.dirty
                && owner_for_key(key) != SyncOwner::Excluded
                && !state.sync_is_local(key)
                && !fluxdown_protocol::is_device_value(key, &entry.value)
                && !entry_too_large(entry)
        })
        .chain(&state.sync_collections.purges)
        .map(|(key, entry)| (key.clone(), entry.clone()))
        .collect()
}

/// 同步目录键的本机当前值的线上形态(`mark_local_value` / 覆盖与恢复清单共用)。集合范围键、本机没有值、
/// 值不可同步(设备值 / 校验失败)的键为 `None`;daemon 快照未载入(`daemon` 为空)时 daemon 键也没有值——
/// 否则默认值会被当成本机值标脏,推上云覆盖所有设备。
pub(super) fn local_wire_value(
    state: &AgentState,
    key: &str,
    daemon: &BTreeMap<String, String>,
) -> Option<Value> {
    let spec = setting_spec(key).filter(|spec| spec.owner != SyncOwner::Excluded)?;
    if key == CUSTOM_THEMES_KEY || spec.owner == SyncOwner::Collection {
        return None;
    }
    let local = match spec.owner {
        SyncOwner::Daemon => {
            if daemon.is_empty() {
                return None;
            }
            let raw = daemon
                .get(spec.storage_key)
                .map_or_else(|| daemon_config_default(spec.storage_key), String::as_str);
            daemon_config_to_value(spec, raw).ok()
        }
        SyncOwner::Agent | SyncOwner::Preferences => state.preferences.values.get(key).cloned(),
        SyncOwner::Collection | SyncOwner::Excluded => None,
    }?;
    if fluxdown_protocol::is_device_value(key, &local) {
        return None;
    }
    to_sync_wire(key, local).ok()
}

/// 把同步目录键的本机当前值以 `edited_at` 标脏(「以本机为准」重新加入同步)。
/// 集合范围键、本机没有值、值不可同步(设备值 / 校验失败)的键跳过。
pub(super) fn mark_local_value(
    state: &mut AgentState,
    key: &str,
    daemon: &BTreeMap<String, String>,
    edited_at: i64,
) {
    if key == CUSTOM_THEMES_KEY {
        // 集合范围键本身不承载值:展开为本机现有的每个主题成员键。
        let members = state
            .preferences
            .values
            .keys()
            .filter(|member| custom_theme_id(member).is_some())
            .cloned()
            .collect::<Vec<_>>();
        for member in members {
            mark_local_value(state, &member, daemon, edited_at);
        }
        return;
    }
    let Some(wire) = local_wire_value(state, key, daemon) else {
        return;
    };
    let entry = state.sync_entries.entry(key.to_owned()).or_default();
    entry.value = wire;
    entry.deleted = false;
    entry.dirty = true;
    entry.edited_at_ms = Some(edited_at);
    entry.last_device = None;
}

/// 标量 / 偏好类同步键(含自定义主题成员键):覆盖与恢复清单的候选。集合范围键与集合成员不在内。
pub(super) fn setting_candidates(state: &AgentState) -> Vec<String> {
    let theme_keys = state
        .preferences
        .values
        .keys()
        .chain(state.sync_entries.keys())
        .filter(|key| custom_theme_id(key).is_some())
        .cloned()
        .collect::<BTreeSet<_>>();
    fluxdown_protocol::SYNC_SETTING_SPECS
        .iter()
        .filter(|spec| spec.key != CUSTOM_THEMES_KEY && spec.owner != SyncOwner::Collection)
        .map(|spec| spec.key.to_owned())
        .chain(theme_keys)
        .collect()
}
