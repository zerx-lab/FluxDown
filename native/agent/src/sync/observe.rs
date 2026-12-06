//! 观察 daemon 配置:任何写入路径的本机编辑都标脏。

use std::collections::BTreeMap;
use std::sync::Arc;

use fluxdown_protocol::{
    AgentEvent, DaemonEvent, ServiceEvent, WsServerMsg, daemon_config_default,
    daemon_config_to_value,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use super::catalog::to_sync_wire;
use super::reconcile::collections_fingerprint;
use super::{SyncOwner, SyncService};
use crate::event_hub::AgentEventHub;
use crate::state::AgentState;

impl SyncService {
    /// 观察 daemon 配置变化（任何写入路径），把同步目录 daemon 键的本机编辑标脏并唤醒推送。
    /// 就绪门：daemon 快照未载入（见 [`daemon_loaded`]）时不观察，避免把空快照当成编辑。
    pub(super) async fn observe_daemon(self: Arc<Self>, cancel: CancellationToken) {
        let mut events = self.events.subscribe();
        let mut last_fingerprint = None::<u64>;
        loop {
            if daemon_loaded(&self.events) {
                let values = daemon_config_values(&self.events);
                let edited_at = self.cloud.server_now_ms();
                let (dirtied, shadow_changed) = {
                    let mut state = self.state.lock().await;
                    let before = (
                        state.sync_daemon_shadow.clone(),
                        state.sync_data_epoch.clone(),
                    );
                    let dirtied = observe_daemon_config(&mut state, &values, edited_at);
                    if dirtied {
                        state.refresh_sync_projection();
                        self.events
                            .publish(AgentEvent::SyncChanged(state.sync.clone()));
                    }
                    let after = (
                        state.sync_daemon_shadow.clone(),
                        state.sync_data_epoch.clone(),
                    );
                    (dirtied, before != after)
                };
                if (dirtied || shadow_changed)
                    && let Err(error) = self.persist().await
                {
                    tracing::warn!(error = %error, "persisting observed daemon config failed");
                }
                if dirtied {
                    self.wake.notify_one();
                }
                // 集合(RSS 订阅 / 插件 / Webhook 端点)的本机编辑:指纹变化即唤醒一轮对账。第一次记录指纹
                // 也唤醒:daemon 快照载入前的那一轮同步不对账集合(也不会被其后的 SSE 首事件再次触发),
                // 载入后必须补一轮,否则云端新成员 / 停机期间的本机编辑要等到无关的变更才会落地。
                let fingerprint = collections_fingerprint(&self.events);
                if last_fingerprint.replace(fingerprint) != Some(fingerprint) {
                    self.wake.notify_one();
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                changed = next_daemon_config_change(&mut events) => {
                    if !changed {
                        return;
                    }
                }
            }
        }
    }
}

/// 等到下一次 daemon 配置可能变化（配置事件 / 快照替换 / 连上 daemon / 接收端滞后）；事件中心关闭时
/// 返回 `false`。
pub(super) async fn next_daemon_config_change(
    events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>,
) -> bool {
    loop {
        match events.recv().await {
            Ok(frame) => {
                if let ServiceEvent::Agent(event) = &frame.event
                    && matches!(
                        event,
                        AgentEvent::DaemonSnapshotReplaced(_)
                            | AgentEvent::DaemonConnectionChanged(true)
                            | AgentEvent::Daemon(
                                DaemonEvent::ConfigChanged(_)
                                    | DaemonEvent::PluginsChanged(_)
                                    | DaemonEvent::Engine(WsServerMsg::RssSourcesChanged { .. })
                            )
                    )
                {
                    return true;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => return true,
            Err(broadcast::error::RecvError::Closed) => return false,
        }
    }
}

/// daemon 配置里的只读数据纪元键(每个数据库生成一次)。
pub(super) const DATA_EPOCH_KEY: &str = "data_epoch";

/// 观察 daemon 配置：把同步目录 daemon 键的规范化投影与影子比较，差异即本机编辑（任何写入路径）。
///
/// - 影子为空（首次观察）只建立影子，不标脏，避免升级后把全部键当成编辑推送；
/// - daemon 数据纪元(`data_epoch`)变了(换库 / 重置数据目录):先丢弃影子再按首次观察处理,
///   重置后的默认值不会被当成本机编辑推到云端;
/// - 当前值经线上形态后等于同步条目（应用云端值后的回声、或经 `mark_local` 已记录）只更新影子；
/// - 本机不同步的键只跟踪影子，不产生条目。
///
/// 返回是否产生了新的脏条目。
pub(super) fn observe_daemon_config(
    state: &mut AgentState,
    values: &BTreeMap<String, String>,
    edited_at: i64,
) -> bool {
    state.adopt_data_epoch(values.get(DATA_EPOCH_KEY).map(String::as_str));
    let first = state.sync_daemon_shadow.is_empty();
    let mut dirtied = false;
    for spec in fluxdown_protocol::SYNC_SETTING_SPECS
        .iter()
        .filter(|spec| spec.owner == SyncOwner::Daemon)
    {
        let raw = values
            .get(spec.storage_key)
            .map_or_else(|| daemon_config_default(spec.storage_key), String::as_str);
        let Ok(current) = daemon_config_to_value(spec, raw) else {
            continue;
        };
        let previous = state
            .sync_daemon_shadow
            .insert(spec.key.to_owned(), current.clone());
        if first || previous.as_ref() == Some(&current) || state.sync_is_local(spec.key) {
            continue;
        }
        let Ok(wire) = to_sync_wire(spec.key, current) else {
            continue;
        };
        let entry = state.sync_entries.entry(spec.key.to_owned()).or_default();
        let is_echo = if entry.deleted {
            // 墓碑应用后 daemon 回到默认值：这是回声，不是把默认值作为编辑推送。
            daemon_config_to_value(spec, daemon_config_default(spec.storage_key))
                .is_ok_and(|default| to_sync_wire(spec.key, default).as_ref() == Ok(&wire))
        } else {
            entry.value == wire
        };
        if is_echo {
            continue;
        }
        entry.value = wire;
        entry.deleted = false;
        entry.dirty = true;
        entry.edited_at_ms = Some(edited_at);
        entry.last_device = None;
        dirtied = true;
    }
    dirtied
}

/// daemon 当前的数据纪元(`data_epoch` 配置);旧 daemon 没有该键,返回 `None`。
pub(super) fn daemon_data_epoch(events: &AgentEventHub) -> Option<String> {
    events.inspect(|snapshot| snapshot.daemon.config.values.get(DATA_EPOCH_KEY).cloned())
}

pub(super) fn daemon_config_values(events: &AgentEventHub) -> BTreeMap<String, String> {
    events.inspect(|snapshot| snapshot.daemon.config.values.clone())
}

/// daemon 快照已载入（连上 daemon 并收到其快照）。配置 `revision` 只计用户配置的写入次数，从没改过
/// 设置的设备一直是 0，不能当就绪信号。
pub(super) fn daemon_loaded(events: &AgentEventHub) -> bool {
    events.inspect(|snapshot| snapshot.daemon_connected)
}

pub(super) fn daemon_revision(events: &AgentEventHub) -> u64 {
    events.inspect(|snapshot| snapshot.daemon.config.revision)
}
