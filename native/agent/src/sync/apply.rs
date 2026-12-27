//! 把云端条目应用到本机状态(纯函数,不做 I/O)。

use std::collections::BTreeMap;

use fluxdown_protocol::proxy_rules::{
    PROXY_RULES_SYNC_KEY, merge_proxy_rules_from_wire, merge_url_from_wire,
};
use fluxdown_protocol::{
    CUSTOM_THEMES_KEY, SettingSpec, daemon_config_default, daemon_config_to_value,
    normalize_daemon_config_value, setting_spec, validate_value, value_to_daemon_config,
};
use serde_json::Value;

use super::catalog::{
    CREDENTIAL_URL_KEYS, CUSTOM_CATEGORIES_KEY, carries_local_credentials,
    merge_categories_from_wire, now_unix_ms,
};
use super::collections::{push_history, withhold_purging};
use super::{SyncItem, SyncOwner};
use crate::state::{AgentState, HistoryRecord, PersistedSyncEntry};

/// 拉取结果应用报告。
#[derive(Default)]
pub(super) struct PullReport {
    /// daemon 存储键 → 需要写入 daemon 的 wire 值。
    pub(super) daemon_changes: BTreeMap<String, String>,
    /// 这些 daemon 写入对应的变更记录:写入成功后才入账(写入失败按轮重试,不能每轮都留一条)。
    pub(super) daemon_history: Vec<HistoryRecord>,
    pub(super) prefs_changed: bool,
    /// 被跳过的（键，原因），仅用于日志与测试。
    pub(super) skipped: Vec<(String, &'static str)>,
}

/// 把一批云端条目应用到本机状态（纯函数，不做 I/O）。
///
/// - 目录外 / `Excluded` / 本机专属键：忽略（正在清凭据的集合成员例外，排一次去掉凭据的推送）；
/// - 集合成员键：只更新云端基线镜像（由集合引擎对账后写本机）；
/// - 本机回声：只确认版本与脏标记，不重复 patch daemon；
/// - 本机有未推送编辑（dirty）：本机值胜出；
/// - 毒值（校验 / 转换失败）：跳过并记录，水位照常前进；
/// - 墓碑：偏好移除，daemon 键回到其默认值。
///
/// 已有水位（非首次拉取）时，每个实际改变本机值的设置记一条变更记录（含私有旧值，供撤销）。
pub(super) fn apply_pull(
    state: &mut AgentState,
    local_device: &str,
    items: Vec<SyncItem>,
    current_daemon: &BTreeMap<String, String>,
) -> PullReport {
    let mut report = PullReport::default();
    for mut item in items {
        learn_device_name(state, &item);
        let Some(spec) = setting_spec(&item.key).filter(|spec| spec.owner != SyncOwner::Excluded)
        else {
            report.skipped.push((item.key, "outside the sync catalog"));
            continue;
        };
        if item.key == CUSTOM_THEMES_KEY {
            report.skipped.push((item.key, "collection scope key"));
            continue;
        }
        let withheld = withhold_purging(state, &mut item);
        if !withheld || !state.sync_is_local(&item.key) {
            state.sync_collections.purges.remove(&item.key);
        }
        if state.sync_is_local(&item.key) {
            if withheld {
                // 沿用原来的编辑时间：只去掉凭据，不能压过别的设备更新的改动。
                state.sync_collections.purges.insert(
                    item.key.clone(),
                    PersistedSyncEntry {
                        value: item.value,
                        version: item.version,
                        dirty: true,
                        deleted: false,
                        edited_at_ms: item.edited_at,
                        last_device: None,
                    },
                );
            }
            report.skipped.push((item.key, "local-only key"));
            continue;
        }
        if state
            .preferences
            .values
            .get(&item.key)
            .is_some_and(|local| fluxdown_protocol::is_device_value(&item.key, local))
        {
            // 本机值只对本设备有意义（如提示音文件路径）：云端值不覆盖它。
            report
                .skipped
                .push((item.key, "device-specific local value"));
            continue;
        }
        if !withheld && item.device_id == local_device && state.sync_entries.contains_key(&item.key)
        {
            let entry = state.sync_entries.entry(item.key).or_default();
            entry.version = entry.version.max(item.version);
            if entry.value == item.value && entry.deleted == item.deleted {
                entry.dirty = false;
                // 回声确认的是本机自己的编辑:来源不再是先前应用过的远端设备。
                entry.last_device = None;
            }
            continue;
        }
        if state
            .sync_entries
            .get(&item.key)
            .is_some_and(|entry| entry.dirty)
        {
            // 本机有未推送编辑：保持其 `version`（= 编辑所基于的云端版本），推送时云端按编辑时间裁决；
            // 不能在这里把版本抬到云端最新值，否则冲突永远被当成「已看到」而盲写覆盖。
            continue;
        }
        if spec.owner == SyncOwner::Collection {
            store_collection_item(state, item, withheld, &mut report);
            continue;
        }
        let applied = match prepare_remote_value(spec, &item, state, current_daemon) {
            Ok(applied) => applied,
            Err(reason) => {
                tracing::warn!(key = %item.key, reason = %reason, "skipping unusable synced value");
                state
                    .sync_entries
                    .entry(item.key.clone())
                    .or_default()
                    .version = item.version;
                report.skipped.push((item.key, "invalid value"));
                continue;
            }
        };
        let record_history = state.sync_pulled;
        let mut history_previous: Option<Option<Value>> = None;
        let mut daemon_history = false;
        match applied {
            Applied::Daemon(wire) => {
                let current = current_daemon.get(spec.storage_key);
                if current != Some(&wire) {
                    if record_history {
                        let raw = current.map_or_else(
                            || daemon_config_default(spec.storage_key),
                            String::as_str,
                        );
                        history_previous = Some(daemon_config_to_value(spec, raw).ok());
                        daemon_history = true;
                    }
                    report
                        .daemon_changes
                        .insert(spec.storage_key.to_owned(), wire);
                }
            }
            Applied::Preference(local_value) => {
                let previous = state.preferences.values.get(&item.key).cloned();
                if record_history && previous != local_value {
                    history_previous = Some(previous);
                }
                match local_value {
                    Some(local_value) => {
                        state
                            .preferences
                            .values
                            .insert(item.key.clone(), local_value);
                    }
                    None => {
                        state.preferences.values.remove(&item.key);
                    }
                }
                state.preferences.revision = state.preferences.revision.saturating_add(1);
                report.prefs_changed = true;
            }
        }
        if let Some(previous) = history_previous {
            let record = setting_change_record(state, &item, previous);
            if daemon_history {
                // daemon 写入成功后才记录:写入失败会在下一轮重试,不能每轮都留一条。
                report.daemon_history.push(record);
            } else {
                push_history(state, record);
            }
        }
        let entry = state.sync_entries.entry(item.key).or_default();
        entry.value = item.value;
        entry.deleted = item.deleted;
        entry.version = item.version;
        entry.edited_at_ms = item.edited_at;
        entry.last_device = remote_device(&item.device_id);
        entry.dirty = false;
    }
    report
}

fn remote_device(device_id: &str) -> Option<String> {
    (!device_id.is_empty()).then(|| device_id.to_owned())
}

/// 记住云端随条目附带的写入设备显示名(变更记录 / 待处理项显示来源;只存运行期)。
fn learn_device_name(state: &mut AgentState, item: &SyncItem) {
    if let Some(name) = item
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        && !item.device_id.is_empty()
    {
        state
            .sync_runtime
            .device_names
            .insert(item.device_id.clone(), name.to_owned());
    }
}

/// 集合成员条目:只更新云端基线镜像;值形状不合法按毒值记录版本,不阻塞水位。`withheld`:值里的
/// 凭据刚被去掉,要推回云端。
fn store_collection_item(
    state: &mut AgentState,
    item: SyncItem,
    withheld: bool,
    report: &mut PullReport,
) {
    if !item.deleted
        && let Err(reason) = validate_value(&item.key, &item.value)
    {
        tracing::warn!(key = %item.key, reason = %reason, "skipping unusable synced collection member");
        let entry = state.sync_entries.entry(item.key.clone()).or_default();
        entry.version = item.version;
        report.skipped.push((item.key, "invalid value"));
        return;
    }
    let entry = state.sync_entries.entry(item.key).or_default();
    entry.value = item.value;
    entry.deleted = item.deleted;
    entry.version = item.version;
    entry.edited_at_ms = item.edited_at;
    entry.last_device = remote_device(&item.device_id);
    entry.dirty = withheld;
}

/// 变更记录里保留的旧值上限;超过的(整份主题 / 大分类列表)只记「改了什么」,不留旧值、不可撤销。
const HISTORY_PREVIOUS_MAX_BYTES: usize = 4 * 1024;

/// 一个设置被云端值改写:构造一条可撤销的变更记录(旧值只留在本机私有状态)。
fn setting_change_record(
    state: &AgentState,
    item: &SyncItem,
    previous: Option<Value>,
) -> HistoryRecord {
    // 先按真实旧值判定「新增 / 修改」,再决定是否留存旧值。
    let change = if previous.is_none() {
        "added"
    } else {
        "changed"
    };
    // 站点代理规则 / 代理地址 / 组件镜像地址的本机值含代理账号密码:不留旧值,不可撤销;
    // 过大的旧值同样不留存,避免变更记录膨胀到数 MB。
    let keep_previous = !carries_local_credentials(&item.key)
        && previous.as_ref().is_none_or(|value| {
            serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= HISTORY_PREVIOUS_MAX_BYTES)
        });
    let device_name = state
        .sync_runtime
        .device_names
        .get(&item.device_id)
        .cloned();
    HistoryRecord {
        id: uuid::Uuid::new_v4().to_string(),
        key: item.key.clone(),
        label: item.key.clone(),
        change: change.to_owned(),
        device_name,
        at_unix_ms: now_unix_ms(),
        revertible: keep_previous,
        previous: previous.filter(|_| keep_previous),
    }
}

pub(super) enum Applied {
    /// 需要写入 daemon 的 wire 值。
    Daemon(String),
    /// 需要写入偏好的本机值；`None` = 移除（墓碑）。
    Preference(Option<Value>),
}

pub(super) fn prepare_remote_value(
    spec: &SettingSpec,
    item: &SyncItem,
    state: &AgentState,
    current_daemon: &BTreeMap<String, String>,
) -> Result<Applied, String> {
    match spec.owner {
        SyncOwner::Daemon => {
            let wire = if item.deleted {
                daemon_config_default(spec.storage_key).to_owned()
            } else {
                validate_value(spec.key, &item.value)?;
                let mut wire = value_to_daemon_config(spec, &item.value)?;
                if spec.key == PROXY_RULES_SYNC_KEY {
                    // 云端规则不带账号密码：按规则 id 回填本机同一代理端点的账号密码。
                    let local = current_daemon
                        .get(spec.storage_key)
                        .map_or("", String::as_str);
                    wire = merge_proxy_rules_from_wire(&wire, local)?;
                } else if CREDENTIAL_URL_KEYS.contains(&spec.key) {
                    // 云端地址不带账号密码：本机同一端点的地址保留其账号密码。
                    let local = current_daemon
                        .get(spec.storage_key)
                        .map_or("", String::as_str);
                    wire = merge_url_from_wire(&wire, local);
                }
                // daemon 用同一个函数校验补丁；提前剔除，避免一个毒值让整批补丁被拒。
                normalize_daemon_config_value(spec.storage_key, &wire)
                    .map_err(|error| format!("{error}"))?
            };
            Ok(Applied::Daemon(wire))
        }
        SyncOwner::Agent | SyncOwner::Preferences => {
            if item.deleted {
                return Ok(Applied::Preference(None));
            }
            validate_value(spec.key, &item.value)?;
            if spec.key == CUSTOM_CATEGORIES_KEY {
                Ok(Applied::Preference(Some(merge_categories_from_wire(
                    &item.value,
                    state.preferences.values.get(CUSTOM_CATEGORIES_KEY),
                )?)))
            } else {
                Ok(Applied::Preference(Some(item.value.clone())))
            }
        }
        SyncOwner::Collection | SyncOwner::Excluded => Err("not an applicable setting".to_owned()),
    }
}
