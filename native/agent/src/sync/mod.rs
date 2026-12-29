//! 配置同步：目录 ownership、pull-before-push、dirty/tombstone、self-echo 与「本机专属」状态机。
//!
//! 约束（契约 §3）：
//! - 只有同步目录（`fluxdown_protocol::SYNC_SETTING_SPECS`）内的键才会上云 / 被应用，目录外键
//!   是设备本地偏好；
//! - 逐项选择 `sync_choices` 设备本地持久化：不同步的键不推送、也不应用云端值；未选择的项按目录
//!   默认值决定（`state::sync_key_is_local`）；新版本扩展同步目录后下一轮先整盘拉取一次，无需确认；
//! - 登录后默认开启（除非用户曾显式关闭）；关闭在 SSE 存活期间立即生效；
//! - `sync_device_untrusted` → `halted`，停止自动重试；`online_device_limit`（在线名额已满）不 halt：
//!   记录原因、每 30 秒重试，本机任务通道连上时立即恢复；
//! - 冲突按编辑时间裁决：推送带 `baseVersion` + `editedAt`，云端判负的条目随 `conflicts` 回来，
//!   按云端拉取值应用；
//! - 水位与脏键按账号隔离（见 `AgentState::bind_account`）；
//! - 拉取到的单条毒值只跳过并记录，不阻塞水位前进；
//! - 首次 / resync 把目录里云端没有的本机值播种上云。

mod apply;
mod bulk;
mod catalog;
mod collections;
mod history;
mod observe;
mod pending;
mod reconcile;
mod scope;
mod seed;
mod versions;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use fluxdown_protocol::{
    APP_VERSION, AgentEvent, CloudConnectionState, DaemonConfigPatch, ErrorReason, RpcErrorData,
    ServiceEvent, SyncStatusDto, daemon_config_default, sync_scope_key,
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, Notify, broadcast};
use tokio_util::sync::CancellationToken;

use crate::cloud::{CloudApi, CloudError};
use crate::daemon_client::DaemonClient;
use crate::event_hub::AgentEventHub;
use crate::state::{AgentState, StateStore};
use fluxdown_protocol::CUSTOM_THEMES_KEY;
use fluxdown_protocol::{setting_spec, validate_value, value_to_daemon_config};

use apply::apply_pull;
use catalog::now_unix_ms;
use catalog::{parse_items, push_item, to_sync_wire};
use collections::{DaemonRpc, PrivateInstaller};
use observe::{daemon_config_values, daemon_loaded, daemon_revision, observe_daemon_config};
use seed::{
    absent_theme_tombstones, dirty_entries, mark_local_value, reconcile_collection_resync,
    repair_collection_baselines, seed_local_values,
};

pub use catalog::owner_for_key;
pub use fluxdown_protocol::SettingOwner as SyncOwner;

const SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(75);
const LOCAL_DEBOUNCE: Duration = Duration::from_millis(600);
const RESYNC_PAUSE: Duration = Duration::from_secs(1);
const SSE_STABLE: Duration = Duration::from_secs(60);
const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
    Duration::from_secs(300),
];
/// SSE 单行上限；超过说明流已损坏。
const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
/// 单次推送的条目上限，镜像 FluxCloud `sync::MAX_ITEMS_PER_PUSH`：自定义主题逐个成键，
/// 首次播种时脏键数可能超出，必须分批。
const MAX_ITEMS_PER_PUSH: usize = 128;
/// 在线设备名额已满后的固定重试间隔（不走指数退避）。
const ONLINE_LIMIT_RETRY: Duration = Duration::from_secs(30);
/// 集合成员应用失败后的重试间隔:从 30 秒起逐次退避,封顶 5 分钟(一直失败的成员不能让每 30 秒一整轮
/// 云端拉取 + daemon 读取 + 安装尝试永不停歇)。
const COLLECTION_RETRY_DELAYS: [Duration; 4] = [
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(300),
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullResult {
    revision: u64,
    #[serde(default)]
    resync: bool,
    /// `resync` 的原因:`compacted`(云端压缩了墓碑)/ `cleared`(云端被清空);旧云端不带。
    #[serde(default)]
    resync_reason: Option<String>,
    #[serde(default)]
    items: Vec<Value>,
}

fn parse_pull(value: Value) -> Result<PullResult, SyncError> {
    serde_json::from_value(value)
        .map_err(|error| SyncError::Protocol(format!("sync pull response: {error}")))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncItem {
    key: String,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    deleted: bool,
    version: u64,
    #[serde(default)]
    device_id: String,
    /// 云端记录该值的编辑时刻（unix 毫秒）；旧云端不带。
    #[serde(default)]
    edited_at: Option<i64>,
    /// 写入该值的设备显示名(云端按设备名册附带);旧云端不带。
    #[serde(default)]
    device_name: Option<String>,
}

/// 一次 SSE 会话的结束原因。
#[derive(Debug, Eq, PartialEq)]
enum SseEnd {
    Cancelled,
    /// 同步被关闭（或会话结束）：回到外层循环重新评估。
    Stopped,
    /// 云端广播滞后：需要全量重拉。
    Resync,
}

pub struct SyncService {
    cloud: CloudApi,
    daemon: Arc<DaemonClient>,
    events: AgentEventHub,
    state: Arc<Mutex<AgentState>>,
    store: Arc<StateStore>,
    gate: Mutex<()>,
    /// 本地变更 / 开关变化：唤醒等待中的循环。
    wake: Notify,
    /// 用户处理完 `halted` 原因后（重新启用 / 立即同步 / 重新登录）恢复自动同步。
    resume: Notify,
    /// 集合对账调用 daemon 的入口(生产为 `daemon`,测试可换脚本化实现)。
    rpc: Arc<dyn DaemonRpc>,
    /// FluxCloud 私有目录的安装入口(网关装配后才有;缺席时私有插件不自动安装)。
    private: OnceLock<Arc<dyn PrivateInstaller>>,
    /// 本机通知(自动安装插件后提醒用户)。
    notifier: OnceLock<Arc<crate::notification::Notifier>>,
    /// 上一轮集合对账有成员应用失败 / 被推迟:到点重试。
    reconcile_retry: AtomicBool,
    /// 本机产品版本(测试可换发布版号,本地构建的版本对插件门槛从宽放行)。
    app_version: &'static str,
}

impl SyncService {
    #[must_use]
    pub fn new(
        cloud: CloudApi,
        daemon: Arc<DaemonClient>,
        events: AgentEventHub,
        state: Arc<Mutex<AgentState>>,
        store: Arc<StateStore>,
    ) -> Self {
        let rpc: Arc<dyn DaemonRpc> = daemon.clone();
        Self {
            cloud,
            daemon,
            events,
            state,
            store,
            gate: Mutex::new(()),
            wake: Notify::new(),
            resume: Notify::new(),
            rpc,
            private: OnceLock::new(),
            notifier: OnceLock::new(),
            reconcile_retry: AtomicBool::new(false),
            app_version: APP_VERSION,
        }
    }

    #[must_use]
    pub async fn status(&self) -> SyncStatusDto {
        self.state.lock().await.sync.clone()
    }

    async fn persist(&self) -> Result<(), SyncError> {
        self.store.persist(&self.state).await?;
        Ok(())
    }

    /// 开 / 关同步；用户显式关闭会被记住（登录后不再自动开启）。
    pub async fn set_enabled(&self, enabled: bool) -> Result<(), SyncError> {
        let epoch = self.cloud.request_epoch();
        {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            state.sync.enabled = enabled;
            state.sync_user_disabled = !enabled;
            if enabled {
                state.sync.halted = false;
                state.sync.last_error = None;
                state.sync.last_error_reason = None;
            } else {
                state.sync.connected = false;
            }
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
        }
        self.persist().await?;
        if enabled {
            self.resume.notify_one();
        }
        self.wake.notify_one();
        Ok(())
    }

    /// 设置 / 取消「本机专属」：专属键不推送、不应用云端值。只接受同步目录内的精确键。
    ///
    /// 恢复同步时按 `prefer` 取向：`Cloud` 全量拉取让云端值落地；`Local` 把这些键的本机值以当前时刻
    /// 为编辑时间标脏推送，云端按编辑时间裁决时本机胜出。
    pub async fn set_local_only(
        &self,
        keys: &[String],
        local_only: bool,
        prefer: fluxdown_protocol::SyncPrefer,
    ) -> Result<SyncStatusDto, SyncError> {
        for key in keys {
            if owner_for_key(key) == SyncOwner::Excluded {
                return Err(SyncError::UnknownKey(key.clone()));
            }
        }
        // 与进行中的一轮同步串行:重置水位 / 标脏不能被它收尾时的写入覆盖。
        let _gate = self.gate.lock().await;
        let epoch = self.cloud.request_epoch();
        let daemon = daemon_config_values(&self.events);
        let edited_at = self.cloud.server_now_ms();
        let status = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            let mut rejoined = false;
            for key in keys {
                let was_local = state.sync_is_local(key);
                state.sync_choices.insert(key.clone(), !local_only);
                if local_only {
                    // 专属键（含集合下的全部成员键）不再推送本机的待上传编辑。
                    for (entry_key, entry) in &mut state.sync_entries {
                        if sync_scope_key(entry_key) == key {
                            entry.dirty = false;
                        }
                    }
                } else if was_local {
                    rejoined = true;
                    if prefer == fluxdown_protocol::SyncPrefer::Local {
                        if owner_for_key(key) == SyncOwner::Collection {
                            // 集合 / 集合成员:下一轮对账里本机字段胜出、标脏推送。
                            state.sync_collections.keep_local.insert(key.clone());
                        } else {
                            mark_local_value(&mut state, key, &daemon, edited_at);
                        }
                    }
                }
            }
            if rejoined {
                // 重新加入同步：下一轮全量拉取，让云端值落到这些键上，并播种云端缺失的键。
                // 以本机为准的键已标脏，拉取时跳过、推送时以更晚的编辑时间胜出。
                state.reset_sync_watermark();
                state.sync_pulled = false;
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

    /// 同步主循环与两个观察循环同在调用方的任务里：返回时三者都已结束，不留游离任务继续持有
    /// 状态存储（嵌入式宿主关停后要靠它释放 agent 数据目录锁）。
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        tokio::join!(
            self.clone().observe_daemon(cancel.clone()),
            self.clone().watch_peer_versions(cancel.clone()),
            self.sync_loop(cancel),
        );
    }

    async fn sync_loop(self: Arc<Self>, cancel: CancellationToken) {
        let mut retry_attempt = 0_usize;
        let (mut session_events, _) = self.events.subscribe_and_snapshot();
        loop {
            if cancel.is_cancelled() {
                return;
            }
            let epoch = self.cloud.request_epoch();
            if !self.cloud.is_authenticated().await {
                self.set_connected_epoch(false, epoch).await;
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = self.wake.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {},
                    _ = wait_for_session(&mut session_events) => {},
                }
                continue;
            }
            match self.enable_by_default(epoch).await {
                Ok(()) => {}
                Err(error) => {
                    tracing::warn!(error = %error, "enabling config sync after login failed")
                }
            }
            let (enabled, halted) = {
                let state = self.state.lock().await;
                (state.sync.enabled, state.sync.halted)
            };
            if !enabled {
                self.set_connected_epoch(false, epoch).await;
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = self.wake.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {},
                    _ = wait_for_session(&mut session_events) => {},
                }
                continue;
            }
            if halted {
                // 不可自动恢复：只在用户处理（重新启用 / 立即同步）或重新登录后继续。
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = self.resume.notified() => {},
                    _ = wait_for_session(&mut session_events) => {
                        self.clear_halt(epoch).await;
                    },
                }
                continue;
            }
            if let Err(error) = self.sync_once_epoch(epoch).await {
                self.record_error(&error, epoch).await;
                if error.halts() {
                    continue;
                }
                let limited = error.is_online_limit();
                let delay = if limited {
                    ONLINE_LIMIT_RETRY
                } else {
                    let delay = RETRY_DELAYS[retry_attempt.min(RETRY_DELAYS.len() - 1)];
                    retry_attempt = retry_attempt.saturating_add(1);
                    delay
                };
                if self
                    .wait_retry(&cancel, &mut session_events, delay, limited)
                    .await
                {
                    return;
                }
                continue;
            }
            let sync_started = std::time::Instant::now();
            let device_id = self.state.lock().await.device_id.clone();
            let limited = match self.cloud.at_epoch(epoch).sync_events(&device_id).await {
                Ok(response) => {
                    self.set_connected_epoch(true, epoch).await;
                    let outcome = self
                        .consume_events(response, &cancel, &mut session_events, epoch)
                        .await;
                    self.set_connected_epoch(false, epoch).await;
                    match outcome {
                        Ok(SseEnd::Cancelled) => return,
                        Ok(SseEnd::Stopped) => continue,
                        Ok(SseEnd::Resync) => {
                            // 广播滞后:按当前水位增量拉取即可补回漏掉的变更(含墓碑),不必整拉。
                            tracing::info!(
                                "sync SSE asked for resync; pulling from the current revision"
                            );
                            tokio::select! {
                                _ = cancel.cancelled() => return,
                                _ = tokio::time::sleep(RESYNC_PAUSE) => {},
                            }
                            continue;
                        }
                        Err(error) => {
                            self.record_error(&error, epoch).await;
                            if error.halts() {
                                continue;
                            }
                            error.is_online_limit()
                        }
                    }
                }
                Err(error) => {
                    let error = SyncError::Cloud(error);
                    self.record_error(&error, epoch).await;
                    if error.halts() {
                        continue;
                    }
                    error.is_online_limit()
                }
            };
            if sync_started.elapsed() >= SSE_STABLE {
                retry_attempt = 0;
            }
            let delay = if limited {
                ONLINE_LIMIT_RETRY
            } else {
                let delay = RETRY_DELAYS[retry_attempt.min(RETRY_DELAYS.len() - 1)];
                retry_attempt = retry_attempt.saturating_add(1);
                delay
            };
            if self
                .wait_retry(&cancel, &mut session_events, delay, limited)
                .await
            {
                return;
            }
        }
    }

    /// 装配 FluxCloud 私有目录的安装入口(网关构造时调用一次);缺席时私有来源插件不自动安装。
    pub fn attach_private_plugins(&self, service: crate::private_plugin::PrivatePluginService) {
        if self.private.set(Arc::new(service)).is_err() {
            tracing::debug!("private plugin installer was already attached to config sync");
        }
    }

    /// 装配本机通知(网关构造时调用一次):自动安装插件后提醒用户。
    pub fn attach_notifier(&self, notifier: Arc<crate::notification::Notifier>) {
        if self.notifier.set(notifier).is_err() {
            tracing::debug!("notifier was already attached to config sync");
        }
    }

    /// 测试用:替换集合对账调用 daemon 的入口。
    #[cfg(test)]
    #[must_use]
    fn with_rpc(mut self, rpc: Arc<dyn DaemonRpc>) -> Self {
        self.rpc = rpc;
        self
    }

    /// 立即结束当前重试等待并重新同步；在线名额被释放（手动让其它设备下线）后调用。
    pub fn request_reconnect(&self) {
        self.wake.notify_one();
    }

    /// 失败后的重试等待；返回 `true` 表示已取消。到点、本地变更唤醒即返回；在线名额受限时
    /// 本机任务通道连上（名额已让出）的瞬间也返回，不必等满 30 秒。
    async fn wait_retry(
        &self,
        cancel: &CancellationToken,
        session_events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>,
        delay: Duration,
        limited: bool,
    ) -> bool {
        tokio::select! {
            _ = cancel.cancelled() => true,
            _ = self.wake.notified() => false,
            _ = tokio::time::sleep(delay) => false,
            _ = self.wait_remote_connected(session_events), if limited => false,
        }
    }

    /// 等到本机任务通道变为 `connected`；接收端 lag 时以当前快照为准。
    async fn wait_remote_connected(
        &self,
        events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>,
    ) {
        loop {
            match events.recv().await {
                Ok(frame) => {
                    if matches!(
                        &frame.event,
                        ServiceEvent::Agent(AgentEvent::CloudConnectionChanged(connection))
                            if connection.state == CloudConnectionState::Connected
                    ) {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let connected = self.events.inspect(|snapshot| {
                        snapshot.cloud_connection.state == CloudConnectionState::Connected
                    });
                    if connected {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
    }

    /// 登录后默认开启同步；用户曾显式关闭则保持关闭。
    async fn enable_by_default(&self, epoch: crate::cloud::RequestEpoch) -> Result<(), SyncError> {
        {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.sync.enabled || state.sync_user_disabled {
                return Ok(());
            }
            state.sync.enabled = true;
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
        }
        self.persist().await?;
        Ok(())
    }

    async fn clear_halt(&self, epoch: crate::cloud::RequestEpoch) {
        {
            let mut state = match self.cloud.lock_epoch(epoch).await {
                Ok(state) => state,
                Err(error) => {
                    tracing::debug!(%error, "discarding stale sync resume");
                    return;
                }
            };
            if !state.sync.halted {
                return;
            }
            state.sync.halted = false;
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
        }
    }

    async fn set_connected_epoch(&self, connected: bool, epoch: crate::cloud::RequestEpoch) {
        {
            let mut state = match self.cloud.lock_epoch(epoch).await {
                Ok(state) => state,
                Err(error) => {
                    tracing::debug!(%error, "discarding stale sync connection state");
                    return;
                }
            };
            if state.sync.connected == connected {
                return;
            }
            state.sync.connected = connected;
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
        }
    }

    async fn consume_events(
        &self,
        response: reqwest::Response,
        cancel: &CancellationToken,
        session_events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<SseEnd, SyncError> {
        let stream_uid = self.cloud.current_user_id().await;
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::<u8>::new();
        // 空闲看门狗：截止时间在循环外，只有收到流数据才顺延。
        let idle = tokio::time::sleep(SSE_IDLE_TIMEOUT);
        tokio::pin!(idle);
        // 集合对账重试的截止时间:只在「需要重试」由假变真时设定,事件中心 / SSE 的其它活动不会把它推后
        // (否则下载进度事件会让它永远等不到);连续重试逐次退避,不再每 30 秒整轮重来。
        let mut retry_at = None::<tokio::time::Instant>;
        let mut retry_streak = 0_usize;
        loop {
            if self
                .reconcile_retry
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                retry_at.get_or_insert_with(|| {
                    tokio::time::Instant::now()
                        + COLLECTION_RETRY_DELAYS
                            [retry_streak.min(COLLECTION_RETRY_DELAYS.len() - 1)]
                });
            } else {
                retry_at = None;
                retry_streak = 0;
            }
            tokio::select! {
                _ = cancel.cancelled() => return Ok(SseEnd::Cancelled),
                () = &mut idle => {
                    return Err(SyncError::Protocol("sync SSE idle timeout".to_owned()));
                }
                frame = session_events.recv() => match frame {
                    Ok(frame) => {
                        if matches!(
                            &frame.event,
                            ServiceEvent::Agent(AgentEvent::SessionChanged(session))
                                if match &**session {
                                    None => true,
                                    Some(session) => stream_uid
                                        .as_deref()
                                        .is_some_and(|uid| uid != session.user.id),
                                }
                        ) {
                            return Ok(SseEnd::Stopped);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !self.cloud.is_authenticated().await {
                            return Ok(SseEnd::Stopped);
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(SyncError::Protocol("agent event hub closed".to_owned()));
                    }
                },
                () = sleep_until_or_pending(retry_at), if retry_at.is_some() => {
                    // 上一轮有集合成员应用失败 / 被推迟:到点重试。
                    retry_at = None;
                    retry_streak = retry_streak.saturating_add(1);
                    if !self.sync_allowed().await {
                        return Ok(SseEnd::Stopped);
                    }
                    self.sync_once_epoch(epoch).await?;
                }
                _ = self.wake.notified() => {
                    // 关闭 / 会话结束在 SSE 存活期间立即生效。
                    if !self.sync_allowed().await {
                        return Ok(SseEnd::Stopped);
                    }
                    tokio::time::sleep(LOCAL_DEBOUNCE).await;
                    if !self.sync_allowed().await {
                        return Ok(SseEnd::Stopped);
                    }
                    self.sync_once_epoch(epoch).await?;
                }
                chunk = stream.next() => {
                    let chunk = chunk
                        .ok_or_else(|| SyncError::Protocol("sync SSE disconnected".to_owned()))?
                        .map_err(|error| SyncError::Protocol(format!("sync SSE read failed: {error:#}")))?;
                    idle.as_mut().reset(tokio::time::Instant::now() + SSE_IDLE_TIMEOUT);
                    buffer.extend_from_slice(&chunk);
                    if buffer.len() > MAX_SSE_LINE_BYTES && !buffer.contains(&b'\n') {
                        return Err(SyncError::Protocol("sync SSE line too long".to_owned()));
                    }
                    while let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
                        let line = buffer.drain(..=newline).collect::<Vec<_>>();
                        if let Some(end) = self.handle_sse_line(&line, epoch).await? {
                            return Ok(end);
                        }
                    }
                }
            }
        }
    }

    /// 已启用且已登录且未 halted。
    async fn sync_allowed(&self) -> bool {
        let (enabled, halted) = {
            let state = self.state.lock().await;
            (state.sync.enabled, state.sync.halted)
        };
        enabled && !halted && self.cloud.is_authenticated().await
    }

    /// 单行 SSE：坏行只记录；`resync` 结束流；有新 revision 则同步。
    async fn handle_sse_line(
        &self,
        line: &[u8],
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<Option<SseEnd>, SyncError> {
        drop(self.cloud.lock_epoch(epoch).await?);
        let Ok(line) = std::str::from_utf8(line) else {
            tracing::warn!("sync SSE line is not UTF-8; skipped");
            return Ok(None);
        };
        let Some(payload) = line.trim().strip_prefix("data:") else {
            return Ok(None);
        };
        let event = match serde_json::from_str::<Value>(payload.trim()) {
            Ok(event) => event,
            Err(error) => {
                tracing::warn!(error = %error, "sync SSE event is not JSON; skipped");
                return Ok(None);
            }
        };
        if event.get("kind").and_then(Value::as_str) == Some("cdn_config") {
            return Ok(None);
        }
        if event.get("type").and_then(Value::as_str) == Some("resync") {
            return Ok(Some(SseEnd::Resync));
        }
        if let Some(revision) = event.get("revision").and_then(Value::as_u64) {
            let current = self.state.lock().await.sync.revision;
            if revision != current {
                if !self.sync_allowed().await {
                    return Ok(Some(SseEnd::Stopped));
                }
                self.sync_once_epoch(epoch).await?;
            }
        }
        Ok(None)
    }

    /// 只在内存里记录错误（不落盘：每次重试都写盘没有意义）；不可自动恢复的错误置 `halted`。
    async fn record_error(&self, error: &SyncError, epoch: crate::cloud::RequestEpoch) {
        tracing::warn!(error = %error, reason = ?error.reason(), "config sync failed");
        {
            let mut state = match self.cloud.lock_epoch(epoch).await {
                Ok(state) => state,
                Err(error) => {
                    tracing::debug!(%error, "discarding stale sync error");
                    return;
                }
            };
            state.sync.last_error = Some(error.to_string());
            state.sync.last_error_reason = error.reason();
            state.sync.connected = false;
            if error.halts() {
                state.sync.halted = true;
            }
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
        }
    }

    /// 用户显式「立即同步」：清除 `halted` 后执行一次同步；仍失败则重新 halted 并返回错误。
    pub async fn sync_now(&self) -> Result<(), SyncError> {
        let epoch = self.cloud.request_epoch();
        if !self.cloud.lock_epoch(epoch).await?.sync.enabled {
            return Err(SyncError::Disabled);
        }
        self.clear_halt(epoch).await;
        match self.sync_once_epoch(epoch).await {
            Ok(()) => {
                self.resume.notify_one();
                Ok(())
            }
            Err(error) => {
                self.record_error(&error, epoch).await;
                Err(error)
            }
        }
    }

    /// 执行一次严格 pull-before-push 同步。
    #[cfg(test)]
    async fn sync_once(&self) -> Result<(), SyncError> {
        let epoch = self.cloud.request_epoch();
        self.sync_once_epoch(epoch).await
    }

    async fn sync_once_epoch(&self, epoch: crate::cloud::RequestEpoch) -> Result<(), SyncError> {
        let _gate = self.gate.lock().await;
        drop(self.cloud.lock_epoch(epoch).await?);
        let uid = self
            .cloud
            .current_user_id()
            .await
            .ok_or_else(|| SyncError::Cloud(CloudError::unauthorized()))?;
        let (since, reset_from, device_id, first_sync) = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            // 账号维度的投影随切换清空：远程任务 / 设备名册必须同步发布，否则 UI 仍显示旧账号的行，
            // 对它们下发指令只会得到 `remoteTaskGone`。
            if state.bind_account(Some(&uid)) {
                self.events
                    .publish(AgentEvent::RemoteTasksChanged(Vec::new()));
                self.events
                    .publish(AgentEvent::CloudDevicesChanged(Vec::new()));
                self.events
                    .publish(AgentEvent::SyncChanged(state.sync.clone()));
            }
            // 每个进程(每个账号)只检查一次:真正的毒值整拉后仍是空基线,不能每轮都整拉。
            if !std::mem::replace(&mut state.sync_runtime.baselines_checked, true)
                && repair_collection_baselines(&mut state)
            {
                tracing::info!("re-pulling collection members dropped by an earlier version");
            }
            // 新版本扩展了同步目录：整盘拉取一次，让云端已有的新项落地、本机值随首次同步播种。
            if state.sync_ack_generation < fluxdown_protocol::SYNC_CATALOG_GENERATION {
                state.sync_ack_generation = fluxdown_protocol::SYNC_CATALOG_GENERATION;
                state.reset_sync_watermark();
                state.sync_pulled = false;
            }
            let since = state.sync.revision;
            (
                since,
                // 只有水位被重置过(而不是真正的首次同步)才有旧水位可探测。
                state.sync_reset_from.filter(|_| since == 0),
                state.device_id.clone(),
                since == 0 || !state.sync_pulled,
            )
        };
        let cloud = self.cloud.at_epoch(epoch);
        // 水位被重置后,整拉只返回存活条目,看不出「别处删除了」与「云端被清空」的区别。所以整拉之前先从旧水位
        // 增量探测一次:
        // - 云端要求 resync(墓碑已压缩 / 云端被清空 / 水位超前):响应本身就是整拉,按 resync 原因处理;
        // - 否则探测响应里的墓碑就是别处的删除,整拉的缺席不再代表删除。
        let mut pull = parse_pull(
            cloud
                .sync_pull(reset_from.unwrap_or(since), &device_id)
                .await?,
        )?;
        let mut probe_tombstones = Vec::new();
        if reset_from.is_some() && !pull.resync {
            probe_tombstones = parse_items(std::mem::take(&mut pull.items))
                .into_iter()
                .filter(|item| item.deleted)
                .collect::<Vec<_>>();
            pull = parse_pull(cloud.sync_pull(0, &device_id).await?)?;
        }
        let no_pulled_items = pull.items.is_empty();
        let items = parse_items(pull.items);

        let current_daemon = daemon_config_values(&self.events);
        let daemon_ready = daemon_loaded(&self.events);
        let observed_at = self.cloud.server_now_ms();
        let compacted = pull.resync && pull.resync_reason.as_deref() == Some("compacted");
        // 只有「墓碑已压缩」的 resync 整拉才能把云端的缺席当作删除:有基线、未脏、云端已无的条目已被删除。
        // 其余整拉(首次同步、重置后的整拉、云端被清空)的缺席都不代表删除,本机值照旧重新播种。
        let absent_means_deleted = compacted;
        let (daemon_changes, daemon_history, mut prefs_changed) = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid.as_str()) {
                return Err(SyncError::AccountChanged);
            }
            // 先在同一把锁内观察 daemon:其它写入路径(daemon.config.patch、停机期间的编辑)的本机编辑
            // 先标脏,云端值就不会盖掉它们。daemon 快照未载入时不观察。
            if daemon_ready && observe_daemon_config(&mut state, &current_daemon, observed_at) {
                state.refresh_sync_projection();
            }
            let remote_keys = items
                .iter()
                .map(|item| item.key.clone())
                .collect::<HashSet<_>>();
            let mut report = apply_pull(&mut state, &device_id, probe_tombstones, &current_daemon);
            let pulled = apply_pull(&mut state, &device_id, items, &current_daemon);
            report.daemon_changes.extend(pulled.daemon_changes);
            report.daemon_history.extend(pulled.daemon_history);
            report.prefs_changed |= pulled.prefs_changed;
            if first_sync || pull.resync {
                seed_local_values(
                    &mut state,
                    &remote_keys,
                    &current_daemon,
                    pull.resync,
                    compacted,
                );
            }
            if pull.resync {
                reconcile_collection_resync(&mut state, &remote_keys, compacted);
            } else if since == 0 {
                reconcile_collection_resync(&mut state, &remote_keys, absent_means_deleted);
            }
            if absent_means_deleted {
                let gone = absent_theme_tombstones(&state, &remote_keys);
                if !gone.is_empty() {
                    let removed = apply_pull(&mut state, &device_id, gone, &current_daemon);
                    report.daemon_changes.extend(removed.daemon_changes);
                    report.daemon_history.extend(removed.daemon_history);
                    report.prefs_changed |= removed.prefs_changed;
                }
            }
            (
                report.daemon_changes,
                report.daemon_history,
                report.prefs_changed,
            )
        };

        if !daemon_changes.is_empty() {
            self.patch_daemon(daemon_changes, epoch).await?;
            self.record_daemon_history(daemon_history, epoch).await?;
        }
        // 集合对账(RSS / Webhook / 插件):观察本机、标脏出站编辑、把入站成员写回本机;
        // 在推送之前完成,本轮产生的脏条目随这一轮推出。
        let collections = self.reconcile_collections(epoch, &uid).await?;
        self.reconcile_retry
            .store(collections.retry, std::sync::atomic::Ordering::Relaxed);
        let sent_entries = {
            let state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid.as_str()) {
                return Err(SyncError::AccountChanged);
            }
            dirty_entries(&state)
        };
        let mut idle = false;
        if !sent_entries.is_empty() {
            let sent_entries = sent_entries.into_iter().collect::<Vec<_>>();
            // 每批回包恰好是上一水位的下一个 revision（本批无实变时等于上一水位）才说明期间无他人
            // 写入；否则保持 pull 水位，让后续 SSE 触发的 pull 补回并发写入。
            let mut watermark = Some(pull.revision);
            for batch in sent_entries.chunks(MAX_ITEMS_PER_PUSH) {
                let payload = batch
                    .iter()
                    .map(|(key, entry)| push_item(key, entry))
                    .collect::<Vec<_>>();
                let response = self
                    .cloud
                    .at_epoch(epoch)
                    .sync_push(&serde_json::json!({
                        "deviceId": device_id,
                        "items": payload,
                    }))
                    .await?;
                let revision = response
                    .get("revision")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| {
                        SyncError::Protocol("sync push returned no revision".to_owned())
                    })?;
                let conflicts = parse_items(
                    response
                        .get("conflicts")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                );
                let conflict_collections = conflicts.iter().any(|item| {
                    fluxdown_protocol::sync_collections::collection_scope_of(&item.key).is_some()
                });
                let (conflict_daemon_changes, conflict_daemon_history) = {
                    let mut state = self.cloud.lock_epoch(epoch).await?;
                    if state.account_uid.as_deref() != Some(uid.as_str()) {
                        return Err(SyncError::AccountChanged);
                    }
                    // 这一批已被云端处理：被采纳的与被判负的都不再脏（判负的下面按云端值覆盖）。
                    for (key, sent) in batch {
                        if let Some(entry) = state.sync_entries.get_mut(key)
                            && entry.value == sent.value
                            && entry.deleted == sent.deleted
                            && entry.version == sent.version
                        {
                            entry.dirty = false;
                        }
                        let purges = &mut state.sync_collections.purges;
                        if purges.get(key).is_some_and(|purge| {
                            purge.version == sent.version && purge.value == sent.value
                        }) {
                            purges.remove(key);
                        }
                    }
                    if conflicts.is_empty() {
                        (BTreeMap::new(), Vec::new())
                    } else {
                        // 云端判负的条目：返回的是云端胜出的现值，按拉取值应用（非脏）。
                        let report = apply_pull(
                            &mut state,
                            &device_id,
                            conflicts,
                            &daemon_config_values(&self.events),
                        );
                        prefs_changed |= report.prefs_changed;
                        (report.daemon_changes, report.daemon_history)
                    }
                };
                if conflict_collections {
                    // 集合成员的云端胜出值只落到基线镜像里,下一轮对账才写本机。
                    self.wake.notify_one();
                }
                if !conflict_daemon_changes.is_empty() {
                    self.patch_daemon(conflict_daemon_changes, epoch).await?;
                    self.record_daemon_history(conflict_daemon_history, epoch)
                        .await?;
                }
                watermark = watermark
                    .filter(|current| revision == *current || revision == current.saturating_add(1))
                    .map(|_| revision);
            }
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid.as_str()) {
                return Err(SyncError::AccountChanged);
            }
            state.sync.revision = watermark.unwrap_or(pull.revision);
        } else {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid.as_str()) {
                return Err(SyncError::AccountChanged);
            }
            state.sync.revision = pull.revision;
            idle = no_pulled_items && !first_sync && pull.revision == since && !collections.changed;
        }

        {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            state.sync_reset_from = None;
            idle = idle && state.sync_pulled && state.sync.last_error.is_none();
            state.sync_pulled = true;
            // 整拉与推送都已完成:没有因冲突留待重推的集合就清完了凭据。
            let crate::state::SyncCollectionData {
                purging, purges, ..
            } = &mut state.sync_collections;
            purging.retain(|scope| {
                purges.keys().any(|key| {
                    fluxdown_protocol::sync_collections::collection_scope_of(key)
                        == Some(scope.as_str())
                })
            });
            state.refresh_sync_projection();
            state.sync.last_error = None;
            state.sync.last_error_reason = None;
            state.sync.halted = false;
            state.sync.last_synced_at_unix_ms = Some(now_unix_ms());
            if prefs_changed {
                self.events
                    .publish(AgentEvent::PreferencesChanged(state.preferences.clone()));
            }
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
        }
        if !idle {
            self.persist().await?;
        }
        Ok(())
    }

    /// 把云端值写进 daemon。`normalize` 已在 [`apply_pull`] 里剔除毒值；revision 冲突时按
    /// 错误里给出的最新 revision 重试一次。
    async fn patch_daemon(
        &self,
        values: BTreeMap<String, String>,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), SyncError> {
        let mut expected_revision = daemon_revision(&self.events);
        for attempt in 0..2 {
            drop(self.cloud.lock_epoch(epoch).await?);
            let result = self
                .daemon
                .call::<DaemonConfigPatch, Value>(
                    fluxdown_protocol::method::DAEMON_CONFIG_PATCH,
                    Some(DaemonConfigPatch {
                        expected_revision,
                        values: values.clone(),
                    }),
                )
                .await;
            match result {
                Ok(_) => return Ok(()),
                Err(error)
                    if attempt == 0
                        && error.code == fluxdown_protocol::ApplicationErrorCode::Conflict =>
                {
                    expected_revision = error
                        .revision
                        .unwrap_or_else(|| daemon_revision(&self.events));
                }
                Err(error) => return Err(SyncError::Daemon(error)),
            }
        }
        Err(SyncError::Protocol(
            "daemon config revision kept changing during sync".to_owned(),
        ))
    }

    /// daemon 写入成功后,把对应的云端变更记录入账。
    async fn record_daemon_history(
        &self,
        records: Vec<crate::state::HistoryRecord>,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), SyncError> {
        if records.is_empty() {
            return Ok(());
        }
        let mut state = self.cloud.lock_epoch(epoch).await?;
        for record in records {
            collections::push_history(&mut state, record);
        }
        Ok(())
    }

    /// 本地变更立即置 dirty；真正 push 等下一次 pull 成功后执行。
    ///
    /// 目录外键（设备本地偏好）与本机专属键：只在本机生效（写偏好 / 应用到 daemon），不产生同步条目。
    /// `deleted = true` 是墓碑（恢复默认）：本机移除该偏好 / daemon 键回到默认值，并把删除同步给云端。
    ///
    /// 返回写入落定后的偏好 revision（只落 daemon 的键不改变 revision，返回当前值）。
    pub async fn mark_local(
        &self,
        key: String,
        value: Value,
        deleted: bool,
    ) -> Result<u64, SyncError> {
        let epoch = self.cloud.request_epoch();
        if key == CUSTOM_THEMES_KEY {
            // 集合范围键只承载分组与本机专属开关；主题逐个写 `appearance.custom_themes.<id>`。
            return Err(SyncError::InvalidValue(format!(
                "{key} is a collection; write per-theme keys"
            )));
        }
        let Some(spec) = setting_spec(&key).filter(|spec| spec.owner != SyncOwner::Excluded) else {
            return self.set_local_preference(key, value, deleted).await;
        };
        if spec.owner == SyncOwner::Collection {
            // 集合成员由集合引擎对账写入:这里写墓碑会绕过「插件卸载记录」与批量删除闸门。
            return Err(SyncError::InvalidValue(format!(
                "{key} belongs to a synced collection; the collection engine writes its members"
            )));
        }
        if !deleted {
            validate_value(spec.key, &value).map_err(SyncError::InvalidValue)?;
        }
        let wire = if deleted {
            Value::Null
        } else {
            to_sync_wire(&key, value.clone()).map_err(SyncError::InvalidValue)?
        };
        if spec.owner == SyncOwner::Daemon {
            let daemon_value = if deleted {
                daemon_config_default(spec.storage_key).to_owned()
            } else {
                value_to_daemon_config(spec, &value).map_err(SyncError::InvalidValue)?
            };
            self.patch_daemon(
                BTreeMap::from([(spec.storage_key.to_owned(), daemon_value)]),
                epoch,
            )
            .await?;
        }
        let edited_at = self.cloud.server_now_ms();
        let revision = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if matches!(spec.owner, SyncOwner::Agent | SyncOwner::Preferences) {
                if deleted {
                    state.preferences.values.remove(&key);
                } else {
                    state.preferences.values.insert(key.clone(), value);
                }
                state.preferences.revision = state.preferences.revision.saturating_add(1);
            }
            if !state.sync_is_local(&key) {
                let entry = state.sync_entries.entry(key).or_default();
                entry.value = wire;
                entry.deleted = deleted;
                entry.dirty = true;
                entry.edited_at_ms = Some(edited_at);
                entry.last_device = None;
            }
            state.refresh_sync_projection();
            self.events
                .publish(AgentEvent::PreferencesChanged(state.preferences.clone()));
            self.events
                .publish(AgentEvent::SyncChanged(state.sync.clone()));
            state.preferences.revision
        };
        self.persist().await?;
        self.wake.notify_one();
        Ok(revision)
    }

    /// 只写本机偏好，不进入同步（设备本地偏好、目录外键）；返回写入后的偏好 revision。
    pub async fn set_local_preference(
        &self,
        key: String,
        value: Value,
        deleted: bool,
    ) -> Result<u64, SyncError> {
        let preferences = {
            let mut state = self.state.lock().await;
            if deleted {
                state.preferences.values.remove(&key);
            } else {
                state.preferences.values.insert(key, value);
            }
            state.preferences.revision = state.preferences.revision.saturating_add(1);
            state.preferences.clone()
        };
        let revision = preferences.revision;
        self.persist().await?;
        self.events
            .publish(AgentEvent::PreferencesChanged(preferences));
        Ok(revision)
    }

    /// Project a preference whose durable source is managed outside the sync store.
    pub(crate) async fn project_local_preference(&self, key: String, value: Value) -> u64 {
        let mut state = self.state.lock().await;
        state.preferences.values.insert(key, value);
        state.preferences.revision = state.preferences.revision.saturating_add(1);
        self.events
            .publish(AgentEvent::PreferencesChanged(state.preferences.clone()));
        state.preferences.revision
    }
}

/// 等到 `deadline`;没有截止时间时永不返回(配合 `select!` 的 `if` 守卫使用)。
async fn sleep_until_or_pending(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending::<()>().await,
    }
}

/// 等到下一条 `SessionChanged(Some)`；接收端 lag 时也返回，由调用方重新检查登录态。
async fn wait_for_session(events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>) {
    loop {
        match events.recv().await {
            Ok(frame) => {
                if let ServiceEvent::Agent(AgentEvent::SessionChanged(session)) = &frame.event
                    && session.is_some()
                {
                    return;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => return,
            Err(broadcast::error::RecvError::Closed) => std::future::pending::<()>().await,
        }
    }
}

fn daemon_summary(error: &RpcErrorData) -> String {
    format!("{:?}, retryable={}", error.code, error.retryable)
}

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Cloud(#[from] CloudError),
    #[error("daemon rejected the synced settings ({})", daemon_summary(.0))]
    Daemon(RpcErrorData),
    #[error("sync protocol error: {0}")]
    Protocol(String),
    #[error(transparent)]
    State(#[from] crate::state::StateError),
    /// 同步已被关闭。
    #[error("config sync is disabled")]
    Disabled,
    /// 同步期间登录账号发生变化，本轮结果作废。
    #[error("the signed-in account changed during sync")]
    AccountChanged,
    /// 调用方给出的偏好值不合法。
    #[error("invalid synced value: {0}")]
    InvalidValue(String),
    /// 调用方给出的值被拒绝，且有可本地化的细分原因（`field` 为相关字段名）。
    #[error("rejected synced value: {reason:?} {field:?}")]
    Rejected {
        reason: ErrorReason,
        field: Option<String>,
    },
    /// 不在同步目录内的键。
    #[error("`{0}` is not a synced setting")]
    UnknownKey(String),
    /// 待处理项 / 变更记录已不存在(已被处理或被新一轮对账替换)。
    #[error("sync item `{0}` was not found")]
    NotFound(String),
    /// 本机 daemon 尚未就绪(快照未载入 / 集合暂时读不到):稍后重试。
    #[error("the local download service is not ready")]
    DaemonNotReady,
}

impl SyncError {
    /// 细分失败原因（云端错误码 / 网络）；供 UI 本地化。
    #[must_use]
    pub fn reason(&self) -> Option<ErrorReason> {
        match self {
            Self::Cloud(error) => error.reason(),
            Self::Daemon(error) => error.reason,
            _ => None,
        }
    }

    /// 不可自动恢复：本设备不受信任，需要用户重新登录。在线名额已满不属于此类（见 [`Self::is_online_limit`]）。
    #[must_use]
    pub fn halts(&self) -> bool {
        self.reason() == Some(ErrorReason::DeviceUntrusted)
    }

    /// 在线设备名额已满：本设备保持登录，固定间隔重试，不 halt。
    #[must_use]
    pub fn is_online_limit(&self) -> bool {
        self.reason() == Some(ErrorReason::OnlineDeviceLimit)
    }
}
