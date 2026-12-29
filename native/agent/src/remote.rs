//! 跨设备任务投影（只含本设备发起或执行的任务）、本地执行路由与缺失宽限。
//!
//! 角色：
//! - 发起端：`dispatch` 经 FluxCloud 下发任务，`command` 控制远端任务；
//! - 执行端：SSE 收到 `task.dispatch` 后逐条接单建 daemon 任务，并上报状态 / 进度；
//!   收到 `task.command` 后映射到本机 daemon。
//!
//! 可见性按设备：FluxCloud 只把任务推给它的发起端与执行端，同账号的其它设备看不到；本机投影再按
//! `involves_device` 兜一层。设备身份（`AgentState::device_id`）跨登出 / 重新登录不变。
//!
//! 执行端的「云端任务 → 本机 daemon 任务」绑定持久化在 `AgentState::remote_bindings`，
//! 重启后不会为同一个云端任务重复建任务；登出 / 换号时按账号暂存，重新登录同一账号即恢复。
//! 绑定只来自接单，不按 URL / 文件名猜测：用户可能自己建过同一个下载，猜中会让云端指令删掉它。

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use fluxdown_protocol::{
    AgentEvent, CloudConnectionDto, CloudConnectionState, CloudDevice, CreateTaskRequest,
    DaemonCreateTaskParams, DaemonEvent, ErrorReason, RemoteCommandAction, RemoteCommandParams,
    RemoteDispatchParams, RemoteDispatchResult, RemoteTaskDto, RemoteTaskStatus, RpcErrorData,
    ServiceEvent, WsServerMsg,
};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use tokio_tungstenite::tungstenite::Message;

use crate::cloud::{CloudApi, CloudError, CloudRequestFailure, CloudSocket};
use crate::daemon_client::{DaemonCallFailure, DaemonClient};
use crate::event_hub::AgentEventHub;
use crate::link::{resolve_receive_dir, valid_file_name};
use crate::state::{AgentState, StateStore};

mod batch;
mod projection;

/// 执行端：绑定的本机任务不在 daemon 快照里，或任务没有绑定，连续这么多轮（每轮 1 秒）才判定消失。
const MISSING_GRACE_ROUNDS: u8 = 3;
const SSE_STABLE: Duration = Duration::from_secs(60);
const SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(75);
const SSE_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const REPORT_INTERVAL: Duration = Duration::from_secs(1);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);
/// WebSocket 握手被判定「不支持」后，直接走 SSE 的粘性时长。
const WS_FALLBACK_STICKY: Duration = Duration::from_secs(60 * 60);
/// 连续这么多次「握手成功但通道不可用」后进入粘性回退。
const WS_UNUSABLE_THRESHOLD: usize = 3;
/// 客户端 → 服务端心跳帧（线协议 `{"type":"ping"}`）。
const SOCKET_PING_FRAME: &str = r#"{"type":"ping"}"#;
/// 服务端 `error` 帧里 message 的展示上限。
const MAX_SOCKET_ERROR_CHARS: usize = 200;
/// 周期性重试接单：daemon 暂时不可用时任务保持 pending，就绪后自动接上。
const ACCEPT_RETRY_INTERVAL: Duration = Duration::from_secs(5);
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];
/// `resync` 后立即重连前的最短停顿，避免云端持续 lag 时空转。
const RESYNC_PAUSE: Duration = Duration::from_secs(1);
/// 已处理命令 id 的去重窗口（FIFO）。
const CONFIRMED_COMMAND_CAPACITY: usize = 512;
/// SSE 单行上限；超过说明流已损坏。
const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
// Preserve the existing per-event wire limit, but cap queued payloads at 16 MiB.
// Backpressure retains non-replayable commands instead of dropping them for a resync.
const SSE_QUEUE_CAPACITY: usize = 16;
/// 失败上报里的错误文本上限。
const MAX_REPORTED_ERROR_CHARS: usize = 512;
/// 在线设备名额已满（或本机被另一台设备踢下线）后的固定重试间隔；不走指数退避，
/// 用户手动让别的设备下线后可由 `request_reconnect` 立即重试。
const ONLINE_LIMIT_RETRY: Duration = Duration::from_secs(30);

/// 一次 SSE 会话结束的原因。
#[derive(Debug, Eq, PartialEq)]
enum SseEnd {
    Cancelled,
    // Internal business-loop signal: its sender closed and all accepted events were applied.
    Drained,
    /// 云端广播滞后：需要重新全量拉取后重连。
    Resync,
    /// 登录会话已结束（登出 / 撤销）。
    SessionEnded,
    /// 本机被同账号的另一台设备手动下线（`presence.kicked`）：断开 SSE，进入在线名额受限的等待。
    Kicked,
}

/// 一条已建立的任务实时通道：优先 WebSocket（心跳在连接内），回退 SSE + HTTP 心跳。
enum EventChannel {
    Socket(Box<CloudSocket>),
    Stream(reqwest::Response),
}

type TransportFuture<'a> =
    std::pin::Pin<Box<dyn Future<Output = Result<SseEnd, RemoteError>> + Send + 'a>>;

/// 有界 FIFO 去重集合。
#[derive(Default)]
struct BoundedIds {
    order: VecDeque<String>,
    set: HashSet<String>,
}

impl BoundedIds {
    fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }

    fn insert(&mut self, id: String) {
        if !self.set.insert(id.clone()) {
            return;
        }
        self.order.push_back(id);
        while self.order.len() > CONFIRMED_COMMAND_CAPACITY {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }
}

/// 只属于当前登录会话的运行期状态；登出时整体丢弃。
#[derive(Default)]
struct Runtime {
    local_missing_rounds: HashMap<String, u8>,
    reported_statuses: HashMap<String, RemoteTaskStatus>,
    /// 已随状态上报过的文件名，以及上报时是否已知总大小。
    reported_details: HashMap<String, (String, bool)>,
    confirmed_commands: BoundedIds,
    /// daemon 任务的实时速度（快照不携带，取自 `TaskProgress` 事件）。
    local_speeds: HashMap<String, i64>,
    /// 本进程内建立绑定的时刻。快照请求发出之后才建立的绑定不能凭「快照里没有」判定记录已删除
    /// （任务可能在该快照之后才下发）；没有条目 = 启动前持久化的旧绑定。
    bound_at: HashMap<String, Instant>,
    /// 已建立但还没落盘的绑定：落盘成功前不向云端上报任何状态，否则此时重启会丢掉已接单任务的绑定。
    unsaved_bindings: HashSet<String>,
    /// 投影行最近一次由本进程写入（下发 / 实时事件 / 指令落地）的时刻：快照请求发出之后写入的行
    /// 比该快照新，合并时以本地为准。每次快照合并后清掉早于该快照请求的条目。
    touched_at: HashMap<String, Instant>,
    /// 投影行被本进程移除（删除 / `task.removed` / 云端 404）的时刻：防止在途快照把它带回来。
    removed_at: HashMap<String, Instant>,
}

pub struct RemoteTaskService {
    cloud: CloudApi,
    daemon: Arc<DaemonClient>,
    events: AgentEventHub,
    state: Arc<Mutex<AgentState>>,
    store: Arc<StateStore>,
    sse_idle_timeout: Duration,
    sse_connect_timeout: Duration,
    heartbeat_interval: Duration,
    reconnect: Notify,
    /// WebSocket 握手被判定「不支持」后的粘性回退截止时刻；锁中毒时沿用内部值（只是个时间戳）。
    ws_fallback_until: std::sync::Mutex<Option<Instant>>,
    /// 连续「握手可达但通道不可用」的次数；收到 pong 清零，达到阈值进入粘性回退。
    ws_unusable_streak: AtomicUsize,
    /// 当前 WebSocket 会话是否已收到过 pong。
    ws_pong_seen: AtomicBool,
    /// 正处于 WebSocket 握手阶段（整体握手超时据此判断超时落在哪一段）。
    ws_handshaking: AtomicBool,
    /// 云端 SSE 里推送相关的事件（`notify.changed` / `notify.delivery` / 重连 / `resync`）转交云端推送模块。
    notify_feed: Option<crate::cloud_notify::NotifyFeed>,
    runtime: Mutex<Runtime>,
    /// The receiver processes one create at a time. Only a dropped, known-unsent
    /// attempt leaves recovery evidence here; the durable journal stays conservative.
    unsent_create: std::sync::Mutex<Option<(crate::cloud::RequestEpoch, String)>>,
    /// 云端没有批量指令端点（旧版 FluxCloud 回 404 / 405）：本进程内直接逐条下发。
    batch_unsupported: AtomicBool,
}

impl RemoteTaskService {
    #[must_use]
    pub fn new(
        cloud: CloudApi,
        daemon: Arc<DaemonClient>,
        events: AgentEventHub,
        state: Arc<Mutex<AgentState>>,
        store: Arc<StateStore>,
    ) -> Self {
        Self {
            cloud,
            daemon,
            events,
            state,
            store,
            sse_idle_timeout: SSE_IDLE_TIMEOUT,
            sse_connect_timeout: SSE_CONNECT_TIMEOUT,
            heartbeat_interval: HEARTBEAT_INTERVAL,
            reconnect: Notify::new(),
            ws_fallback_until: std::sync::Mutex::new(None),
            ws_unusable_streak: AtomicUsize::new(0),
            ws_pong_seen: AtomicBool::new(false),
            ws_handshaking: AtomicBool::new(false),
            notify_feed: None,
            runtime: Mutex::new(Runtime::default()),
            unsent_create: std::sync::Mutex::new(None),
            batch_unsupported: AtomicBool::new(false),
        }
    }

    /// 接入云端推送：收到 `notify.changed` 时唤醒其概览刷新。
    #[must_use]
    pub fn with_notify_feed(mut self, feed: crate::cloud_notify::NotifyFeed) -> Self {
        self.notify_feed = Some(feed);
        self
    }

    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut retry_attempt = 0_usize;
        // 上一轮因在线名额受限而等待：下一轮保留 `Reconnecting + OnlineDeviceLimit` 展示，不闪回空原因。
        let mut limit_shown = false;
        let (mut session_events, _) = self.events.subscribe_and_snapshot();
        let mut session_changes = self.cloud.session_changes();
        loop {
            session_changes.borrow_and_update();
            let keep_limit_state = std::mem::take(&mut limit_shown);
            if cancel.is_cancelled() {
                break;
            }
            let epoch = self.cloud.request_epoch();
            let Ok(state) = self.cloud.lock_epoch(epoch).await else {
                retry_attempt = 0;
                continue;
            };
            let authenticated = state.credentials.as_ref().is_some_and(|credentials| {
                !credentials.access_token.is_empty() && !credentials.refresh_token.is_empty()
            });
            let uid = state
                .credentials
                .as_ref()
                .and_then(|credentials| credentials.session.as_ref())
                .map(|session| session.user.id.clone());
            let device_id = state.device_id.clone();
            if !authenticated {
                self.connection(CloudConnectionState::Disconnected, None);
                *self.runtime.lock().await = Runtime::default();
                drop(state);
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {},
                    _ = wait_for_session(&mut session_events) => {},
                    changed = session_changes.changed() => {
                        if changed.is_err() { break; }
                    },
                    _ = self.reconnect.notified() => {},
                }
                continue;
            }
            if !keep_limit_state {
                self.connection(
                    if retry_attempt == 0 {
                        CloudConnectionState::Connecting
                    } else {
                        CloudConnectionState::Reconnecting
                    },
                    None,
                );
            }
            drop(state);
            let connected_at = Instant::now();
            // 外层监督覆盖请求响应头、业务 await 与退避；退出即丢弃所有借用 future，
            // 不遗留跨账号回写的 detached task。
            let attempt = async {
                let channel = tokio::time::timeout(
                    self.sse_connect_timeout,
                    self.open_event_channel(epoch, &device_id),
                )
                .await
                .map_err(|_| {
                    // 整体握手超时发生在 WebSocket 探测阶段：算一次「握手成功路径不可用」。
                    if self.ws_handshaking.swap(false, Ordering::Relaxed) {
                        self.note_ws_unusable("handshake response headers timed out");
                    }
                    RemoteError::Protocol(
                        "remote event channel response headers timeout".to_owned(),
                    )
                })??;
                // 通道已建立：重连期间错过的投递变化由第一页全量拉取纠正。
                if let Some(feed) = &self.notify_feed {
                    feed.connected();
                }
                let is_socket = matches!(channel, EventChannel::Socket(_));
                let (mut events, _) = self.events.subscribe_and_snapshot();
                let result = self
                    .consume_events_epoch(channel, &cancel, &mut events, epoch)
                    .await;
                // 101 成功却在收到第一个 pong 前就以读错误 / Close / 空闲超时结束：握手能通但通道不可用。
                // 服务端 error 帧、kicked、resync 等是有效应答，不算。
                if is_socket
                    && matches!(result, Err(RemoteError::Protocol(_)))
                    && !self.ws_pong_seen.load(Ordering::Relaxed)
                {
                    self.note_ws_unusable("session ended before the first pong");
                }
                result
            };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                changed = session_changes.changed() => {
                    if changed.is_err() { break; }
                    *self.runtime.lock().await = Runtime::default();
                    // 会话失效可能由被取消的 HTTP/流处理自己触发；完成最新状态的落盘，
                    // 不让取消停在 clear_session 的临时文件写入中途。
                    if let Err(error) = self.store.persist(&self.state).await {
                        tracing::error!(error = %format!("{error:#}"), "persisting changed remote session failed");
                    }
                    retry_attempt = 0;
                    continue;
                },
                _ = self.session_ended(&mut session_events, uid.as_deref(), epoch) => {
                    *self.runtime.lock().await = Runtime::default();
                    retry_attempt = 0;
                    continue;
                },
                _ = self.reconnect.notified() => {
                    retry_attempt = 0;
                    continue;
                },
                result = attempt => result,
            };
            let Ok(state) = self.cloud.lock_epoch(epoch).await else {
                retry_attempt = 0;
                continue;
            };
            let delay = match result {
                Ok(SseEnd::Cancelled) => break,
                Ok(SseEnd::SessionEnded) => continue,
                Ok(SseEnd::Resync | SseEnd::Drained) => {
                    self.connection(CloudConnectionState::Reconnecting, None);
                    RESYNC_PAUSE
                }
                Ok(SseEnd::Kicked) => {
                    tracing::warn!("this device was taken offline by another device");
                    self.connection(
                        CloudConnectionState::Reconnecting,
                        Some(&RemoteError::Kicked),
                    );
                    limit_shown = true;
                    retry_attempt = 0;
                    ONLINE_LIMIT_RETRY
                }
                Err(error) => {
                    tracing::warn!(error = %format!("{error:#}"), "remote task connection failed");
                    self.connection(CloudConnectionState::Reconnecting, Some(&error));
                    if error.is_online_limit() {
                        limit_shown = true;
                        retry_attempt = 0;
                        ONLINE_LIMIT_RETRY
                    } else {
                        if connected_at.elapsed() >= SSE_STABLE {
                            retry_attempt = 0;
                        }
                        RETRY_DELAYS[retry_attempt.min(RETRY_DELAYS.len() - 1)]
                    }
                }
            };
            drop(state);
            retry_attempt = retry_attempt.saturating_add(1);
            tokio::select! {
                _ = cancel.cancelled() => break,
                changed = session_changes.changed() => {
                    if changed.is_err() { break; }
                    *self.runtime.lock().await = Runtime::default();
                    retry_attempt = 0;
                },
                _ = self.session_ended(&mut session_events, uid.as_deref(), epoch) => {
                    retry_attempt = 0;
                },
                _ = self.reconnect.notified() => { retry_attempt = 0; },
                _ = tokio::time::sleep(delay) => {},
            }
        }
        let _state = self.state.lock().await;
        self.connection(CloudConnectionState::Disconnected, None);
    }

    /// 回退期内为 `true`；过期顺手清除。
    fn ws_fallback_active(&self) -> bool {
        let mut until = self
            .ws_fallback_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match *until {
            Some(deadline) if Instant::now() < deadline => true,
            Some(_) => {
                *until = None;
                false
            }
            None => false,
        }
    }

    /// 进入 1 小时粘性回退（SSE + HTTP 心跳）。
    fn start_ws_fallback(&self) {
        *self
            .ws_fallback_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Instant::now() + WS_FALLBACK_STICKY);
        self.ws_unusable_streak.store(0, Ordering::Relaxed);
    }

    /// 记一次「握手可达但通道不可用」；连续 `WS_UNUSABLE_THRESHOLD` 次进入粘性回退，收到 pong 清零。
    /// 网络连接错误与 401 / 403 / 429 / 5xx 不计入（这些 SSE 也会失败）。
    fn note_ws_unusable(&self, why: &str) {
        let streak = self.ws_unusable_streak.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::warn!(streak, why, "remote task WebSocket unusable");
        if streak >= WS_UNUSABLE_THRESHOLD {
            self.start_ws_fallback();
            tracing::info!(
                "remote task WebSocket repeatedly unusable on this network path; falling back to SSE for 1h"
            );
        }
    }

    /// 建立任务实时通道：未处于回退期先试 WebSocket；握手被判定「不支持」则记录粘性回退并在
    /// 同一次尝试内改走 SSE。其它错误（含 403 / 429 / 5xx / 网络错误）原样返回，不回退；
    /// 握手等响应头超时另记一次「不可用」。
    async fn open_event_channel(
        &self,
        epoch: crate::cloud::RequestEpoch,
        device_id: &str,
    ) -> Result<EventChannel, RemoteError> {
        let api = self.cloud.at_epoch(epoch);
        if !self.ws_fallback_active() {
            self.ws_handshaking.store(true, Ordering::Relaxed);
            let opened = api.remote_socket(device_id).await;
            self.ws_handshaking.store(false, Ordering::Relaxed);
            match opened {
                Ok(socket) => {
                    self.ws_pong_seen.store(false, Ordering::Relaxed);
                    return Ok(EventChannel::Socket(Box::new(socket)));
                }
                Err(error) if error.is_websocket_unsupported() => {
                    self.start_ws_fallback();
                    tracing::info!(
                        status = ?error.status,
                        reason = %error.message,
                        "remote task WebSocket unsupported on this network path; falling back to SSE for 1h"
                    );
                }
                Err(error) => {
                    if error.is_websocket_handshake_timeout() {
                        self.note_ws_unusable("handshake response headers timed out");
                    }
                    return Err(error.into());
                }
            }
        }
        Ok(EventChannel::Stream(api.remote_events(device_id).await?))
    }

    pub fn request_reconnect(&self) {
        self.reconnect.notify_one();
    }

    fn connection(&self, state: CloudConnectionState, error: Option<&RemoteError>) {
        let connection = CloudConnectionDto {
            state,
            last_error: error.map(|error| format!("{error:#}")),
            last_error_reason: error.map(|error| match error {
                RemoteError::Cloud(error) => {
                    error.reason().unwrap_or(ErrorReason::CloudUnreachable)
                }
                RemoteError::Kicked => ErrorReason::OnlineDeviceLimit,
                _ => ErrorReason::CloudUnreachable,
            }),
        };
        let unchanged = self
            .events
            .inspect(|snapshot| snapshot.cloud_connection == connection);
        if !unchanged {
            self.events
                .publish(AgentEvent::CloudConnectionChanged(connection));
        }
    }

    async fn session_ended(
        &self,
        events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>,
        uid: Option<&str>,
        epoch: crate::cloud::RequestEpoch,
    ) {
        loop {
            match events.recv().await {
                Ok(frame) => {
                    if self.observe_agent_event(&frame.event, uid, epoch).await {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let Ok(state) = self.cloud.lock_epoch(epoch).await else {
                        return;
                    };
                    let current_uid = state
                        .credentials
                        .as_ref()
                        .and_then(|credentials| credentials.session.as_ref())
                        .map(|session| session.user.id.as_str());
                    if current_uid != uid {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    #[cfg(test)]
    async fn consume_events(
        &self,
        response: reqwest::Response,
        cancel: &CancellationToken,
        agent_events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>,
    ) -> Result<SseEnd, RemoteError> {
        self.consume_events_epoch(
            EventChannel::Stream(response),
            cancel,
            agent_events,
            self.cloud.request_epoch(),
        )
        .await
    }

    async fn consume_events_epoch(
        &self,
        channel: EventChannel,
        cancel: &CancellationToken,
        agent_events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<SseEnd, RemoteError> {
        let (sender, receiver) = mpsc::channel(SSE_QUEUE_CAPACITY);
        let roster = Notify::new();
        let presence_ready = Notify::new();
        let transport_alive = AtomicBool::new(true);
        let uid = self
            .cloud
            .lock_epoch(epoch)
            .await?
            .credentials
            .as_ref()
            .and_then(|credentials| credentials.session.as_ref())
            .map(|session| session.user.id.clone());
        let business =
            self.business_loop(receiver, &roster, &presence_ready, epoch, &transport_alive);
        tokio::pin!(business);
        let stop_reading = CancellationToken::new();
        let fallback_until = *self
            .ws_fallback_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let transport = async {
            let (mut reader, heartbeat): (TransportFuture<'_>, TransportFuture<'_>) = match channel
            {
                EventChannel::Socket(socket) => {
                    let (sink, stream) = (*socket).split();
                    (
                        Box::pin(self.read_socket(
                            stream,
                            sender,
                            &roster,
                            &presence_ready,
                            epoch,
                            &stop_reading,
                        )),
                        Box::pin(self.socket_heartbeat_loop(sink)),
                    )
                }
                EventChannel::Stream(response) => (
                    Box::pin(self.read_stream(response, sender, &roster, epoch, &stop_reading)),
                    Box::pin(self.heartbeat_loop(&presence_ready, epoch, fallback_until)),
                ),
            };
            tokio::select! {
                result = &mut reader => result,
                result = heartbeat => {
                    transport_alive.store(false, Ordering::Relaxed);
                    {
                        let _state = self.cloud.lock_epoch(epoch).await?;
                        self.connection(CloudConnectionState::Reconnecting, result.as_ref().err());
                    }
                    // Finish enqueueing the chunk already received, including a pending send.
                    // The business future keeps running while the reader applies backpressure.
                    stop_reading.cancel();
                    match reader.await {
                        Ok(SseEnd::SessionEnded) => Ok(SseEnd::SessionEnded),
                        Ok(_) => result,
                        Err(error) => Err(error),
                    }
                },
            }
        };
        let transport_result = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(SseEnd::Cancelled),
            _ = self.session_ended(agent_events, uid.as_deref(), epoch) => return Ok(SseEnd::SessionEnded),
            result = transport => result,
            result = &mut business => return result,
        };
        if matches!(
            transport_result,
            Ok(SseEnd::Cancelled | SseEnd::SessionEnded)
        ) {
            return transport_result;
        }
        transport_alive.store(false, Ordering::Relaxed);
        {
            let _state = self.cloud.lock_epoch(epoch).await?;
            let kicked = RemoteError::Kicked;
            let error = match &transport_result {
                Err(error) => Some(error),
                Ok(SseEnd::Kicked) => Some(&kicked),
                Ok(_) => None,
            };
            self.connection(CloudConnectionState::Reconnecting, error);
        }
        // Transport dropped its sender. Drain accepted commands in FIFO order;
        // unlike task state, pause/resume and deleteFiles cannot be replayed by a snapshot.
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(SseEnd::Cancelled),
            _ = self.session_ended(agent_events, uid.as_deref(), epoch) => Ok(SseEnd::SessionEnded),
            result = &mut business => match result {
                Ok(SseEnd::Drained) => transport_result,
                other => other,
            },
        }
    }

    /// SSE 回退路径的 HTTP 心跳。名册不在此刷新：只在首次 presence 建立、`presence` /
    /// `device.updated` 事件与失败重试 tick 时拉取。`fallback_until` 是本连接建立时的
    /// WebSocket 粘性回退截止时刻：心跳成功后若已过期则返回 `Resync`，重连并重新探测 WebSocket。
    async fn heartbeat_loop(
        &self,
        ready: &Notify,
        epoch: crate::cloud::RequestEpoch,
        fallback_until: Option<Instant>,
    ) -> Result<SseEnd, RemoteError> {
        let mut heartbeat = tokio::time::interval(self.heartbeat_interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            heartbeat.tick().await;
            match self.cloud.at_epoch(epoch).ping_presence().await {
                Err(error)
                    if error.status == Some(409)
                        && error.code.as_deref() == Some("presence_connection_missing") =>
                {
                    return Ok(SseEnd::Resync);
                }
                result => {
                    result?;
                }
            }
            ready.notify_one();
            if fallback_until.is_some_and(|deadline| Instant::now() >= deadline) {
                tracing::info!(
                    "WebSocket fallback period elapsed; reconnecting to probe WebSocket again"
                );
                return Ok(SseEnd::Resync);
            }
        }
    }

    /// WebSocket 心跳：写半边独立循环，第一个 `ping` 立即发出，之后每 `heartbeat_interval` 一个。
    /// 应答 `pong` 由读半边转成 presence 就绪信号。
    async fn socket_heartbeat_loop(
        &self,
        mut sink: SplitSink<CloudSocket, Message>,
    ) -> Result<SseEnd, RemoteError> {
        let mut heartbeat = tokio::time::interval(self.heartbeat_interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            heartbeat.tick().await;
            sink.send(Message::text(SOCKET_PING_FRAME))
                .await
                .map_err(|error| {
                    RemoteError::Protocol(format!("remote socket ping failed: {error}"))
                })?;
        }
    }

    async fn business_loop(
        &self,
        mut payloads: mpsc::Receiver<Vec<u8>>,
        roster: &Notify,
        presence_ready: &Notify,
        epoch: crate::cloud::RequestEpoch,
        transport_alive: &AtomicBool,
    ) -> Result<SseEnd, RemoteError> {
        // 名册只在在线租约建立后抓取；首次成功前不把旧缓存标成实时连接。
        let mut presence_established = false;
        let mut snapshot_pending = true;
        let mut roster_pending = true;
        let mut retry = tokio::time::interval(ACCEPT_RETRY_INTERVAL);
        let mut report = tokio::time::interval(REPORT_INTERVAL);
        retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        report.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = presence_ready.notified(), if !presence_established && transport_alive.load(Ordering::Relaxed) => {
                    presence_established = true;
                    roster_pending = !self.refresh_connected_roster(epoch, transport_alive).await;
                }
                _ = retry.tick(), if transport_alive.load(Ordering::Relaxed) => {
                    if roster_pending && presence_established {
                        roster_pending = !self.refresh_connected_roster(epoch, transport_alive).await;
                    }
                    if snapshot_pending {
                        match self.refresh_snapshot_epoch(epoch).await {
                            Ok(_) => snapshot_pending = false,
                            Err(error) => tracing::warn!(error = %format!("{error:#}"), "remote task snapshot refresh failed; retry scheduled"),
                        }
                    }
                    self.accept_pending_dispatches_epoch(epoch).await;
                }
                _ = roster.notified(), if presence_established && transport_alive.load(Ordering::Relaxed) => {
                    roster_pending = !self.refresh_connected_roster(epoch, transport_alive).await;
                }
                _ = report.tick(), if transport_alive.load(Ordering::Relaxed) => {
                    if let Err(error) = self.report_local_progress_epoch(epoch).await {
                        tracing::warn!(error = %format!("{error:#}"), "remote progress report failed");
                    }
                }
                payload = payloads.recv() => {
                    let Some(payload) = payload else { return Ok(SseEnd::Drained); };
                    if let Some(end) = self.handle_event_payload(&payload, epoch).await {
                        return Ok(end);
                    }
                }
            }
        }
    }

    async fn refresh_connected_roster(
        &self,
        epoch: crate::cloud::RequestEpoch,
        transport_alive: &AtomicBool,
    ) -> bool {
        let result = self.refresh_devices_epoch(epoch).await;
        let _state = match self.cloud.lock_epoch(epoch).await {
            Ok(state) => state,
            Err(error) => {
                tracing::debug!(%error, "discarding stale roster connection status");
                return false;
            }
        };
        match result {
            Ok(()) => {
                if transport_alive.load(Ordering::Relaxed) {
                    self.connection(CloudConnectionState::Connected, None);
                }
                true
            }
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "cloud device roster refresh failed; retry scheduled");
                self.connection(CloudConnectionState::Reconnecting, Some(&error));
                false
            }
        }
    }

    async fn read_stream(
        &self,
        response: reqwest::Response,
        sender: mpsc::Sender<Vec<u8>>,
        roster: &Notify,
        epoch: crate::cloud::RequestEpoch,
        stop_reading: &CancellationToken,
    ) -> Result<SseEnd, RemoteError> {
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::<u8>::new();
        // 空闲看门狗：周期性定时器不重置截止时间。主动等业务队列排空时暂停读流，
        // 不把本机背压误报成网络静默；其间心跳与会话取消仍独立运行。
        let idle = tokio::time::sleep(self.sse_idle_timeout);
        tokio::pin!(idle);
        loop {
            tokio::select! {
                biased;
                _ = stop_reading.cancelled() => return Ok(SseEnd::Resync),
                () = &mut idle => {
                    return Err(RemoteError::Protocol("remote SSE idle timeout".to_owned()));
                }
                chunk = stream.next() => {
                    let chunk = chunk
                        .ok_or_else(|| RemoteError::Protocol("remote SSE disconnected".to_owned()))?
                        .map_err(|error| RemoteError::Protocol(format!("remote SSE read failed: {error:#}")))?;
                    idle.as_mut().reset(tokio::time::Instant::now() + self.sse_idle_timeout);
                    // Copy only one bounded line, not the entire remaining transport chunk.
                    for part in chunk.split_inclusive(|byte| *byte == b'\n') {
                        if buffer.len().saturating_add(part.len()) > MAX_SSE_LINE_BYTES {
                            return Err(RemoteError::Protocol("remote SSE line too long".to_owned()));
                        }
                        buffer.extend_from_slice(part);
                        if !buffer.ends_with(b"\n") {
                            continue;
                        }
                        let line = std::mem::take(&mut buffer);
                        let Some(payload) = line.strip_prefix(b"data:") else {
                            continue;
                        };
                        let payload = payload.trim_ascii().to_vec();
                        let event = serde_json::from_slice::<Value>(&payload).ok();
                        if let Some(end) = self
                            .route_event_payload(payload, event, &sender, roster, epoch)
                            .await?
                        {
                            return Ok(end);
                        }
                        // Time spent intentionally applying backpressure is not network silence.
                        idle.as_mut().reset(tokio::time::Instant::now() + self.sse_idle_timeout);
                    }
                }
            }
        }
    }

    /// WebSocket 读半边：空闲看门狗、背压与 `stop_reading` 语义与 [`Self::read_stream`] 一致。
    /// `pong` 即 presence 就绪；`error` 帧等价原 HTTP 心跳的 403 / 409。
    async fn read_socket(
        &self,
        mut stream: SplitStream<CloudSocket>,
        sender: mpsc::Sender<Vec<u8>>,
        roster: &Notify,
        ready: &Notify,
        epoch: crate::cloud::RequestEpoch,
        stop_reading: &CancellationToken,
    ) -> Result<SseEnd, RemoteError> {
        let idle = tokio::time::sleep(self.sse_idle_timeout);
        tokio::pin!(idle);
        loop {
            tokio::select! {
                biased;
                _ = stop_reading.cancelled() => return Ok(SseEnd::Resync),
                () = &mut idle => {
                    return Err(RemoteError::Protocol("remote socket idle timeout".to_owned()));
                }
                frame = stream.next() => {
                    let message = frame
                        .ok_or_else(|| RemoteError::Protocol("remote socket closed".to_owned()))?
                        .map_err(|error| RemoteError::Protocol(format!("remote socket read failed: {error}")))?;
                    idle.as_mut().reset(tokio::time::Instant::now() + self.sse_idle_timeout);
                    match message {
                        Message::Text(text) => {
                            let payload = text.as_str().as_bytes().to_vec();
                            let event = serde_json::from_slice::<Value>(&payload).ok();
                            let kind = event
                                .as_ref()
                                .and_then(|event| event.get("type"))
                                .and_then(Value::as_str);
                            if kind == Some("pong") {
                                self.ws_pong_seen.store(true, Ordering::Relaxed);
                                self.ws_unusable_streak.store(0, Ordering::Relaxed);
                                ready.notify_one();
                                continue;
                            }
                            if kind == Some("error")
                                && let Some(frame) = &event
                            {
                                return socket_error_end(frame);
                            }
                            if let Some(end) = self
                                .route_event_payload(payload, event, &sender, roster, epoch)
                                .await?
                            {
                                return Ok(end);
                            }
                            // Time spent intentionally applying backpressure is not network silence.
                            idle.as_mut().reset(tokio::time::Instant::now() + self.sse_idle_timeout);
                        }
                        Message::Close(frame) => {
                            return Err(RemoteError::Protocol(format!(
                                "remote socket closed by server: {frame:?}"
                            )));
                        }
                        // 二进制帧忽略；协议层 Ping / Pong 由库自动处理。
                        Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                    }
                }
            }
        }
    }

    /// 一条 JSON 事件的入口，SSE 与 WebSocket 共用（读取侧只解析一次，`event` 为已解析结果）：
    /// `presence` / `device.updated` 只触发名册刷新；`session.revoked` / `presence.kicked` 立即应用
    /// （可能直接结束连接）；其余事件把原始 `payload` 入业务队列。
    /// 业务队列满时读取在此暂停——pause / resume 等命令无法由任务快照重建，所以背压而不丢弃；
    /// 心跳与会话取消由调用方独立轮询。队列接收端已关闭返回 `Resync`。
    async fn route_event_payload(
        &self,
        payload: Vec<u8>,
        event: Option<Value>,
        sender: &mpsc::Sender<Vec<u8>>,
        roster: &Notify,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<Option<SseEnd>, RemoteError> {
        if let Some(event) = event {
            let kind = event.get("type").and_then(Value::as_str);
            let roster_only = matches!(kind, Some("presence" | "device.updated"));
            let apply_now = matches!(kind, Some("session.revoked" | "presence.kicked"));
            if roster_only {
                roster.notify_one();
                return Ok(None);
            }
            if apply_now && let Some(end) = self.apply_remote_event_epoch(event, epoch).await? {
                return Ok(Some(end));
            }
        }
        if sender.send(payload).await.is_err() {
            return Ok(Some(SseEnd::Resync));
        }
        Ok(None)
    }

    /// 观察 agent 事件：跟踪 daemon 任务的实时速度；返回 `true` 表示会话已结束或换成了别的账号。
    async fn observe_agent_event(
        &self,
        event: &ServiceEvent,
        stream_uid: Option<&str>,
        epoch: crate::cloud::RequestEpoch,
    ) -> bool {
        let Ok(_state) = self.cloud.lock_epoch(epoch).await else {
            return true;
        };
        let ServiceEvent::Agent(event) = event else {
            return false;
        };
        match event {
            AgentEvent::SessionChanged(session) => match &**session {
                None => true,
                Some(session) => stream_uid.is_some_and(|uid| uid != session.user.id),
            },
            AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id,
                status,
                speed,
                ..
            })) => {
                let mut runtime = self.runtime.lock().await;
                if matches!(*status, 1 | 5) {
                    runtime.local_speeds.insert(task_id.clone(), *speed);
                } else {
                    runtime.local_speeds.remove(task_id);
                }
                false
            }
            AgentEvent::DaemonConnectionChanged(true) => {
                self.runtime.lock().await.local_missing_rounds.clear();
                false
            }
            AgentEvent::Daemon(DaemonEvent::TaskDeleted { task_id }) => {
                self.runtime.lock().await.local_speeds.remove(task_id);
                false
            }
            AgentEvent::Daemon(DaemonEvent::TasksDeleted { task_ids }) => {
                let mut runtime = self.runtime.lock().await;
                for task_id in task_ids {
                    runtime.local_speeds.remove(task_id);
                }
                false
            }
            _ => false,
        }
    }

    /// 单个 JSON 事件的容错处理（SSE `data:` 与 WebSocket 文本帧共用）：
    /// 坏 UTF-8 / 非 JSON / 单个事件处理失败只记录，不拆整条通道。
    async fn handle_event_payload(
        &self,
        payload: &[u8],
        epoch: crate::cloud::RequestEpoch,
    ) -> Option<SseEnd> {
        let event = match serde_json::from_slice::<Value>(payload) {
            Ok(event) => event,
            Err(error) => {
                tracing::warn!(error = %error, "remote event is not JSON; skipped");
                return None;
            }
        };
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match self.apply_remote_event_epoch(event, epoch).await {
            Ok(end) => end,
            Err(error) => {
                tracing::warn!(event = %kind, error = %error, "remote event handling failed");
                None
            }
        }
    }

    #[cfg(test)]
    async fn apply_remote_event(&self, event: Value) -> Result<Option<SseEnd>, RemoteError> {
        self.apply_remote_event_epoch(event, self.cloud.request_epoch())
            .await
    }

    async fn apply_remote_event_epoch(
        &self,
        event: Value,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<Option<SseEnd>, RemoteError> {
        drop(self.cloud.lock_epoch(epoch).await?);
        match event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "task.dispatch" | "task.status" => {
                let task = serde_json::from_value::<RemoteTaskDto>(event)?;
                let local_device = self.local_device_id().await;
                if !involves_device(&task, &local_device) {
                    return Ok(None);
                }
                let canceled_here =
                    task.status == RemoteTaskStatus::Canceled && task.to_device == local_device;
                let remote_id = task.id.clone();
                self.upsert_task(task, epoch).await?;
                if canceled_here {
                    self.discard_local_task_epoch(&remote_id, epoch, Discard::Explicit)
                        .await;
                }
                self.accept_pending_dispatches_epoch(epoch).await;
            }
            "task.progress" => {
                let items = event
                    .get("items")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice);
                // 进度只合并进内存投影，不落盘（约 1 次 / 秒）。
                self.mutate_tasks(epoch, false, |tasks, _| apply_progress_items(tasks, items))
                    .await?;
            }
            "task.command" => {
                let target = event
                    .get("toDevice")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if target == self.local_device_id().await {
                    let command = IncomingCommand::from_event(&event)?;
                    self.execute_local_command(command, epoch).await?;
                }
            }
            "task.removed" => {
                // 记录被删除（任意状态）：从投影移除；本设备正在执行它时删除本机任务。
                if let Some(id) = event.get("taskId").and_then(Value::as_str) {
                    self.forget_tasks(&[id.to_owned()], epoch).await?;
                    self.discard_removed_task_epoch(id, epoch).await;
                }
            }
            "presence.kicked" => {
                // 同账号的另一台设备手动让某设备下线；只有指向本机时才结束 SSE，
                // 其余设备的下线由随后的 `presence` 事件刷新名册。
                let target = event.get("deviceId").and_then(Value::as_str);
                if target == Some(self.local_device_id().await.as_str()) {
                    return Ok(Some(SseEnd::Kicked));
                }
            }
            "presence" | "device.updated" => {
                if let Err(error) = self.refresh_devices_epoch(epoch).await {
                    tracing::warn!(error = %error, "cloud device roster refresh failed");
                }
            }
            "session.revoked" => {
                let target = event.get("deviceId").and_then(Value::as_str);
                let local = self.local_device_id().await;
                if target.is_none_or(|target| target == local) {
                    // 指向本设备（被删除 / 被替换）= 设备不再受信任；未指明设备（管理员撤销全部会话等）
                    // = 会话过期。`revoke_session` 先发 `SessionRevoked` 再投影 `SessionChanged(None)`。
                    let cause = event.get("reason").and_then(Value::as_str);
                    let password_changed = cause == Some("passwordChanged");
                    if cause == Some("accountDeleted")
                        && let Err(error) = self.cloud.forget_account_epoch(epoch).await
                    {
                        tracing::debug!(%error, "the deleted account already signed out");
                    }
                    let reason = if password_changed {
                        ErrorReason::PasswordChanged
                    } else if target.is_some() {
                        ErrorReason::DeviceUntrusted
                    } else {
                        ErrorReason::SessionExpired
                    };
                    if let Err(error) = self.cloud.revoke_session_epoch(reason, epoch).await {
                        tracing::warn!(error = %error, "clearing revoked session failed");
                    }
                }
            }
            "notify.changed" => {
                if let Some(feed) = &self.notify_feed {
                    feed.changed();
                }
                // 云端在套餐 / 用户能力变化后也发这条（后台改套餐或覆盖、代理商开通 / 撤销）：
                // 重读资料，让套餐徽标与权益（以及随之重拉的 AI 助手额度）不必等重启。
                if let Err(error) = self.cloud.refresh_profile(epoch).await {
                    tracing::warn!(error = %error, "account profile refresh after notify.changed failed");
                }
            }
            "notify.delivery" => {
                let items = event
                    .get("items")
                    .cloned()
                    .map(serde_json::from_value::<Vec<fluxdown_protocol::CloudNotifyDeliveryDto>>)
                    .transpose()?
                    .unwrap_or_default();
                if let Some(feed) = &self.notify_feed
                    && !items.is_empty()
                {
                    feed.deliveries(items, epoch);
                }
            }
            "resync" => {
                if let Some(feed) = &self.notify_feed {
                    feed.resync();
                }
                return Ok(Some(SseEnd::Resync));
            }
            _ => {}
        }
        Ok(None)
    }

    /// 在一次 `lock_epoch` 临界区内读改写任务投影（与 `Runtime` 一起），变化时发布；`persist`
    /// 为 `false` 时只更新内存。读改写不跨 await，并发的指令 / 下发 / 快照合并不会互相覆盖。
    async fn mutate_tasks<F>(
        &self,
        epoch: crate::cloud::RequestEpoch,
        persist: bool,
        mutate: F,
    ) -> Result<bool, RemoteError>
    where
        F: FnOnce(&mut Vec<RemoteTaskDto>, &mut Runtime) -> bool,
    {
        let changed = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            let mut runtime = self.runtime.lock().await;
            let changed = mutate(&mut state.remote_tasks, &mut runtime);
            drop(runtime);
            if changed {
                self.events
                    .publish(AgentEvent::RemoteTasksChanged(state.remote_tasks.clone()));
            }
            changed
        };
        if changed && persist {
            self.store.persist(&self.state).await?;
        }
        Ok(changed)
    }

    /// 替换任务投影；`persist` 为 `false` 时只更新内存并发布事件。
    #[cfg(test)]
    async fn replace_tasks(
        &self,
        tasks: Vec<RemoteTaskDto>,
        persist: bool,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        self.mutate_tasks(epoch, persist, |current, _| {
            *current = tasks;
            true
        })
        .await
        .map(drop)
    }

    /// 实时事件 / 下发结果写入投影；本进程已移除的记录（云端 id 不复用）不再被迟到事件带回。
    async fn upsert_task(
        &self,
        task: RemoteTaskDto,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        self.mutate_tasks(epoch, true, |tasks, runtime| {
            if runtime.removed_at.contains_key(&task.id) {
                return false;
            }
            runtime.touched_at.insert(task.id.clone(), Instant::now());
            projection::upsert(tasks, task);
            true
        })
        .await
        .map(drop)
    }

    /// 云端已没有（或刚被删除）的记录：从投影移除并记下移除时刻；返回实际移除的条数。
    async fn forget_tasks(
        &self,
        ids: &[String],
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<usize, RemoteError> {
        let mut removed = 0;
        self.mutate_tasks(epoch, true, |tasks, runtime| {
            let now = Instant::now();
            let gone = ids.iter().map(String::as_str).collect::<HashSet<_>>();
            for id in ids {
                runtime.removed_at.insert(id.clone(), now);
                runtime.touched_at.remove(id);
            }
            let before = tasks.len();
            tasks.retain(|task| !gone.contains(task.id.as_str()));
            removed = before - tasks.len();
            removed > 0
        })
        .await?;
        Ok(removed)
    }

    /// 取消已被云端受理：未结束的行立即置 `canceled`（云端对未终态任务的 cancel 必然落成
    /// `canceled`），不等实时事件回写——事件通道断开时也不会一直显示为进行中。
    async fn mark_canceled(
        &self,
        ids: &[String],
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        self.mutate_tasks(epoch, true, |tasks, runtime| {
            let targets = ids.iter().map(String::as_str).collect::<HashSet<_>>();
            let now = Instant::now();
            let mut changed = false;
            for task in tasks
                .iter_mut()
                .filter(|task| targets.contains(task.id.as_str()) && !task.status.is_terminal())
            {
                task.status = RemoteTaskStatus::Canceled;
                task.speed = 0;
                task.error = None;
                runtime.touched_at.insert(task.id.clone(), now);
                changed = true;
            }
            changed
        })
        .await
        .map(drop)
    }

    async fn binding(
        &self,
        remote_id: &str,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<Option<String>, RemoteError> {
        Ok(self
            .cloud
            .lock_epoch(epoch)
            .await?
            .remote_bindings
            .get(remote_id)
            .cloned())
    }

    /// 建立并落盘绑定；返回是否已落盘。未落盘的由 [`Self::save_unsaved_bindings`] 重试。
    async fn set_binding(
        &self,
        remote_id: &str,
        local_id: &str,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<bool, RemoteError> {
        let mut state = self.cloud.lock_epoch(epoch).await?;
        state
            .remote_bindings
            .insert(remote_id.to_owned(), local_id.to_owned());
        state.remote_pending_creates.remove(remote_id);
        {
            let mut runtime = self.runtime.lock().await;
            runtime
                .bound_at
                .insert(remote_id.to_owned(), Instant::now());
            runtime.unsaved_bindings.insert(remote_id.to_owned());
        }
        drop(state);
        self.save_unsaved_bindings(epoch).await
    }

    /// 落盘尚未保存的绑定；返回是否已全部落盘。
    async fn save_unsaved_bindings(
        &self,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<bool, RemoteError> {
        let unsaved = {
            let _state = self.cloud.lock_epoch(epoch).await?;
            self.runtime.lock().await.unsaved_bindings.clone()
        };
        if unsaved.is_empty() {
            return Ok(true);
        }
        if let Err(error) = self.store.persist(&self.state).await {
            tracing::warn!(error = %error, "persisting remote task binding failed; will retry before reporting");
            return Ok(false);
        }
        let _state = self.cloud.lock_epoch(epoch).await?;
        self.runtime
            .lock()
            .await
            .unsaved_bindings
            .retain(|remote_id| !unsaved.contains(remote_id));
        Ok(true)
    }

    async fn remove_binding_epoch(&self, remote_id: &str, epoch: crate::cloud::RequestEpoch) {
        let removed = {
            let mut state = match self.cloud.lock_epoch(epoch).await {
                Ok(state) => state,
                Err(error) => {
                    tracing::debug!(%error, "discarding stale binding removal");
                    return;
                }
            };
            let removed = state.remote_bindings.remove(remote_id).is_some();
            let mut runtime = self.runtime.lock().await;
            runtime.bound_at.remove(remote_id);
            runtime.unsaved_bindings.remove(remote_id);
            runtime.reported_details.remove(remote_id);
            removed
        };
        if removed && let Err(error) = self.store.persist(&self.state).await {
            tracing::warn!(error = %error, "persisting remote task binding removal failed");
        }
    }

    /// 云端已取消 / 删除本设备执行的任务：删除绑定的本机 daemon 任务并解除绑定。
    ///
    /// 除 [`Discard::WithFiles`] 外保留已下载文件，本机已完成的任务不动。
    /// [`Discard::SnapshotMissing`]（只凭「快照里没有」推断，可能是终态记录超出快照条数上限）
    /// 另外保留本机已失败的任务，只解除绑定。
    /// daemon 暂时不可用时保留绑定，由下一次状态上报（404 / 409）或快照对照重试。
    async fn discard_local_task_epoch(
        &self,
        remote_id: &str,
        epoch: crate::cloud::RequestEpoch,
        reason: Discard,
    ) {
        let local_id = match self.cloud.lock_epoch(epoch).await {
            Ok(state) => state.remote_bindings.get(remote_id).cloned(),
            Err(error) => {
                tracing::debug!(%error, "discarding stale local-task removal");
                return;
            }
        };
        let Some(local_id) = local_id else {
            return;
        };
        // daemon 状态 3 = 已完成，4 = 失败。
        let local_status = daemon_tasks(&self.events).and_then(|tasks| {
            tasks
                .iter()
                .find(|task| task.task_id == local_id)
                .map(|task| task.status)
        });
        let with_files = reason == Discard::WithFiles;
        let keep = !with_files
            && (local_status == Some(3)
                || (reason == Discard::SnapshotMissing && local_status == Some(4)));
        if !keep {
            tracing::info!(task = %remote_id, local = %local_id, "remote task was canceled or deleted in FluxCloud; removing the local task");
            if let Err(error) = self
                .daemon_task_call(
                    fluxdown_protocol::method::DAEMON_TASK_DELETE,
                    &local_id,
                    with_files,
                    epoch,
                )
                .await
            {
                if error.code == fluxdown_protocol::ApplicationErrorCode::Unavailable {
                    tracing::warn!(task = %remote_id, "daemon is unavailable; will retry removing the local task");
                    self.report_again(remote_id).await;
                    return;
                }
                tracing::warn!(task = %remote_id, error = ?error, "removing the local task of a canceled remote task failed");
            }
        }
        self.remove_binding_epoch(remote_id, epoch).await;
    }

    /// 下一轮进度上报重新向云端报告状态：状态没变时平常不再上报，也就得不到 404 / 409 来触发重试。
    async fn report_again(&self, remote_id: &str) {
        self.runtime
            .lock()
            .await
            .reported_statuses
            .remove(remote_id);
    }

    /// 云端已没有这条记录：删除绑定的本机任务。先向云端查明用户是否选了连文件一起删；
    /// 查不到时保留绑定，下一轮上报再试，不擅自按保留文件处理。
    async fn discard_removed_task_epoch(&self, remote_id: &str, epoch: crate::cloud::RequestEpoch) {
        match self.binding(remote_id, epoch).await {
            Ok(Some(_)) => {}
            Ok(None) => return,
            Err(error) => {
                tracing::debug!(%error, "discarding stale local-task removal");
                return;
            }
        }
        let value = match self.cloud.at_epoch(epoch).remote_tasks().await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(task = %remote_id, error = %error, "could not check whether files should be deleted; will retry");
                self.report_again(remote_id).await;
                return;
            }
        };
        let deletes = parse_pending_file_deletes(&value);
        let reason = if deletes.contains(remote_id) {
            Discard::WithFiles
        } else {
            Discard::Explicit
        };
        self.discard_local_task_epoch(remote_id, epoch, reason)
            .await;
        self.confirm_file_deletes(&deletes, epoch).await;
    }

    /// 已处理完的「连文件一起删」向云端确认，之后不再出现在快照里。仍有绑定的（本机任务还没删掉）
    /// 与正在接单的留待下次。
    async fn confirm_file_deletes(
        &self,
        deletes: &HashSet<String>,
        epoch: crate::cloud::RequestEpoch,
    ) {
        for remote_id in deletes {
            {
                let Ok(state) = self.cloud.lock_epoch(epoch).await else {
                    return;
                };
                if state.remote_bindings.contains_key(remote_id)
                    || state.remote_pending_creates.contains(remote_id)
                {
                    continue;
                }
            }
            match self
                .cloud
                .at_epoch(epoch)
                .report_remote_status(remote_id, &json!({"status": "canceled"}))
                .await
            {
                Ok(_) => {}
                // 记录已删除，云端以 404 答复，确认同样生效。
                Err(error) if error.status == Some(404) => {}
                Err(error) => {
                    tracing::warn!(task = %remote_id, error = %error, "confirming a remote delete failed; will retry after the next snapshot");
                    return;
                }
            }
        }
    }

    /// 接单：逐条容错，任何一条失败都不影响后面的任务，也不中断 SSE。
    #[cfg(test)]
    async fn accept_pending_dispatches(&self) {
        self.accept_pending_dispatches_epoch(self.cloud.request_epoch())
            .await;
    }

    async fn accept_pending_dispatches_epoch(&self, epoch: crate::cloud::RequestEpoch) {
        {
            let mut state = match self.cloud.lock_epoch(epoch).await {
                Ok(state) => state,
                Err(error) => {
                    tracing::debug!(%error, "discarding stale pending dispatches");
                    return;
                }
            };
            let unsent = self
                .unsent_create
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some((owner, id)) = unsent
                && owner == epoch
            {
                // The next create still has to persist its own journal entry.
                state.remote_pending_creates.remove(&id);
            }
        }
        if let Err(error) = self.save_unsaved_bindings(epoch).await {
            tracing::debug!(%error, "discarding stale binding save");
            return;
        }
        let local_device = self.local_device_id().await;
        let pending = self
            .tasks()
            .await
            .into_iter()
            .filter(|task| {
                task.to_device == local_device && task.status == RemoteTaskStatus::Pending
            })
            .collect::<Vec<_>>();
        for task in pending {
            let Ok(state) = self.cloud.lock_epoch(epoch).await else {
                return;
            };
            let bound = state.remote_bindings.contains_key(&task.id);
            let receipt_missing = state.remote_pending_creates.contains(&task.id);
            let cancel_unreported = state.remote_unreported_cancels.contains(&task.id);
            let canceled = self.runtime.lock().await.reported_statuses.get(&task.id)
                == Some(&RemoteTaskStatus::Canceled);
            drop(state);
            if cancel_unreported {
                self.retry_cancel_report(&task.id, epoch).await;
                continue;
            }
            // 已取消、投影还没更新：不能重新建任务。
            if bound || canceled {
                continue;
            }
            if receipt_missing {
                let reported = self.runtime.lock().await.reported_statuses.get(&task.id)
                    == Some(&RemoteTaskStatus::Failed);
                if !reported {
                    self.report_accept_failure_epoch(&task, UNCONFIRMED_LOCAL_CREATION, epoch)
                        .await;
                }
                continue;
            }
            self.accept_one(&task, epoch).await;
        }
    }

    /// 接单后随即在本机取消、但没能送达云端：补报 `canceled`，失败则留到下一轮。
    async fn retry_cancel_report(&self, remote_id: &str, epoch: crate::cloud::RequestEpoch) {
        if let Err(error) = self
            .report_status_epoch(remote_id, RemoteTaskStatus::Canceled, None, None, epoch)
            .await
        {
            tracing::warn!(task = %remote_id, %error, "reporting canceled status failed");
            return;
        }
        if let Err(error) = self.cancel_reported(remote_id, epoch).await {
            tracing::debug!(%error, "discarding stale cancel report");
        }
    }

    /// `canceled` 已有答复：撤下待补报标记并记为终态。云端回 403 / 404 / 409 时上报本身
    /// 不一定记下终态，投影更新前会被重新接单。
    async fn cancel_reported(
        &self,
        remote_id: &str,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            state.remote_unreported_cancels.remove(remote_id);
            let mut runtime = self.runtime.lock().await;
            let reported = runtime
                .reported_statuses
                .entry(remote_id.to_owned())
                .or_insert(RemoteTaskStatus::Canceled);
            if !reported.is_terminal() {
                *reported = RemoteTaskStatus::Canceled;
            }
        }
        // 没存上只会在重启后多补报一次。
        if let Err(error) = self.store.persist(&self.state).await {
            tracing::warn!(%error, "persisting delivered cancel failed");
        }
        Ok(())
    }

    async fn clear_pending_create(&self, attempt: &mut CreateAttempt<'_>) {
        let state = self.cloud.lock_epoch(attempt.epoch).await;
        attempt.known_unsent = false;
        if let Ok(mut state) = state {
            state.remote_pending_creates.remove(attempt.id);
            drop(state);
            if let Err(error) = self.store.persist(&self.state).await {
                tracing::warn!(%error, "persisting remote create refusal failed");
            }
        }
    }

    async fn accept_one(&self, task: &RemoteTaskDto, epoch: crate::cloud::RequestEpoch) {
        if task.url.trim().is_empty() {
            self.report_accept_failure_epoch(task, "dispatched task has no URL", epoch)
                .await;
            return;
        }
        let requested_dir = accept_save_dir(task.save_dir.as_deref());
        if requested_dir.is_none()
            && task
                .save_dir
                .as_deref()
                .is_some_and(|dir| !dir.trim().is_empty())
        {
            tracing::info!(
                task = %task.id,
                save_dir = ?task.save_dir,
                "dispatched save directory is not usable on this device; using the default directory"
            );
        }
        if !self.daemon.is_connected() {
            return;
        }
        // Persist before making a non-idempotent call. Only this process can
        // prove the attempt never reached the daemon queue and safely retry it.
        let Ok(mut state) = self.cloud.lock_epoch(epoch).await else {
            return;
        };
        if !state.remote_pending_creates.insert(task.id.clone()) {
            return;
        }
        let mut attempt = CreateAttempt {
            recovery: &self.unsent_create,
            id: &task.id,
            epoch,
            known_unsent: true,
        };
        drop(state);
        if let Err(error) = self.store.persist(&self.state).await {
            tracing::warn!(%error, "could not record remote create attempt before daemon call");
            self.clear_pending_create(&mut attempt).await;
            return;
        }
        let created = self
            .create_local_task(task, requested_dir, epoch, || attempt.known_unsent = false)
            .await;
        match created {
            Ok(local_id) => {
                // 先持久化绑定再上报：上报失败 / 进程重启都不会重复建任务。
                match self.set_binding(&task.id, &local_id, epoch).await {
                    Ok(true) => {}
                    // 云端保持 pending；重试落盘成功后由进度上报带上真实状态。
                    Ok(false) => return,
                    Err(error) => {
                        tracing::debug!(%error, "discarding stale accepted binding");
                        return;
                    }
                }
                match self
                    .cloud
                    .at_epoch(epoch)
                    .report_remote_status(&task.id, &json!({"status": "accepted"}))
                    .await
                {
                    Ok(_) => {
                        let _state = match self.cloud.lock_epoch(epoch).await {
                            Ok(state) => state,
                            Err(error) => {
                                tracing::debug!(%error, "discarding stale accepted status");
                                return;
                            }
                        };
                        self.runtime
                            .lock()
                            .await
                            .reported_statuses
                            .insert(task.id.clone(), RemoteTaskStatus::Accepted);
                    }
                    // 接单期间记录已被删除：删除刚建的本机任务。
                    Err(error) if error.status == Some(404) => {
                        tracing::info!(task = %task.id, "accepted task no longer exists in FluxCloud");
                        self.discard_removed_task_epoch(&task.id, epoch).await;
                    }
                    // 接单期间已被取消。
                    Err(error) if error.status == Some(409) => {
                        self.resolve_status_conflict_epoch(&task.id, epoch).await;
                    }
                    // 其余失败：下一轮进度上报会带上真实状态。
                    Err(error) => {
                        tracing::warn!(task = %task.id, error = %error, "reporting accepted status failed");
                    }
                }
            }
            Err(CreateFailure::NotSent) => {
                attempt.known_unsent = true;
                self.clear_pending_create(&mut attempt).await;
            }
            Err(CreateFailure::Refused(message)) => {
                attempt.known_unsent = true;
                self.clear_pending_create(&mut attempt).await;
                self.report_accept_failure_epoch(task, &message, epoch)
                    .await;
            }
            Err(CreateFailure::Uncertain) => {
                self.report_accept_failure_epoch(task, UNCONFIRMED_LOCAL_CREATION, epoch)
                    .await;
            }
        }
    }

    async fn create_local_task(
        &self,
        task: &RemoteTaskDto,
        save_dir: Option<String>,
        epoch: crate::cloud::RequestEpoch,
        mark_enqueued: impl FnOnce(),
    ) -> Result<String, CreateFailure> {
        drop(
            self.cloud
                .lock_epoch(epoch)
                .await
                .map_err(|_| CreateFailure::NotSent)?,
        );
        let mut request = json!({ "url": task.url });
        let explicit_name = task.file_name.trim();
        let (file_name, name_is_hint) = if explicit_name.is_empty() {
            task.file_name_hint
                .as_deref()
                .map(str::trim)
                // 建议名只供起名参考：不能用作文件名时按没有建议处理。
                .filter(|name| valid_file_name(name))
                .map_or(("", false), |name| (name, true))
        } else {
            (explicit_name, false)
        };
        if !file_name.is_empty() {
            if !valid_file_name(file_name) {
                return Err(CreateFailure::Refused(
                    "dispatched file name is not a plain file name".to_owned(),
                ));
            }
            request["fileName"] = json!(file_name);
        }
        // Fall back only before the daemon sees the creation request.
        let save_dir = match save_dir {
            Some(dir) => match tokio::fs::create_dir_all(&dir).await {
                Ok(()) => {
                    request["saveDir"] = json!(dir);
                    Some(dir)
                }
                Err(error) => {
                    tracing::warn!(%error, task = %task.id, "requested directory unavailable; using the default");
                    None
                }
            },
            None => None,
        };
        let request = serde_json::from_value::<CreateTaskRequest>(request)
            .map_err(|error| CreateFailure::Refused(format!("invalid dispatched task: {error}")))?;
        let category_route = if save_dir.is_none() {
            self.events.inspect(|snapshot| {
                crate::category_dir::category_route(&snapshot.preferences.values)
            })
        } else {
            None
        };
        let result = self
            .daemon
            .call_classified_before_enqueue::<_, Value, _>(
                fluxdown_protocol::method::DAEMON_TASK_CREATE,
                Some(DaemonCreateTaskParams {
                    request,
                    torrent_blob_id: None,
                    unattended: true,
                    fresh_download: false,
                    hint_file_size: None,
                    hls_hint: false,
                    name_hint: None,
                    name_is_hint,
                    browser_source: None,
                    category_route,
                }),
                async {
                    let state = self.cloud.lock_epoch(epoch).await.ok()?;
                    mark_enqueued();
                    Some(state)
                },
            )
            .await
            .map_err(|failure| match failure {
                DaemonCallFailure::NotSent(_) => CreateFailure::NotSent,
                DaemonCallFailure::Rejected(error)
                    if error.data.as_ref().is_some_and(|data| {
                        data.code == fluxdown_protocol::ApplicationErrorCode::InvalidArgument
                    }) =>
                {
                    CreateFailure::Refused(error.message)
                }
                failure => {
                    let error = failure.into_object();
                    tracing::warn!(task = %task.id, code = error.code, "local task receipt could not be verified");
                    CreateFailure::Uncertain
                }
            })?;
        result
            .get("taskId")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned)
            .ok_or(CreateFailure::Uncertain)
    }

    /// 接单失败：向云端上报 `failed` + 错误，让发起端看到原因而不是永远 pending。
    #[cfg(test)]
    async fn report_accept_failure(&self, task: &RemoteTaskDto, message: &str) {
        self.report_accept_failure_epoch(task, message, self.cloud.request_epoch())
            .await;
    }

    async fn report_accept_failure_epoch(
        &self,
        task: &RemoteTaskDto,
        message: &str,
        epoch: crate::cloud::RequestEpoch,
    ) {
        let error: String = message.chars().take(MAX_REPORTED_ERROR_CHARS).collect();
        match self
            .cloud
            .at_epoch(epoch)
            .report_remote_status(&task.id, &json!({"status": "failed", "error": error}))
            .await
        {
            Ok(_) => {
                let _state = match self.cloud.lock_epoch(epoch).await {
                    Ok(state) => state,
                    Err(error) => {
                        tracing::debug!(%error, "discarding stale failure report");
                        return;
                    }
                };
                self.runtime
                    .lock()
                    .await
                    .reported_statuses
                    .insert(task.id.clone(), RemoteTaskStatus::Failed);
            }
            Err(report_error) => {
                tracing::warn!(task = %task.id, error = %report_error, "reporting failed accept status failed");
            }
        }
    }

    #[cfg(test)]
    async fn report_local_progress(&self) -> Result<(), RemoteError> {
        self.report_local_progress_epoch(self.cloud.request_epoch())
            .await
    }

    async fn report_local_progress_epoch(
        &self,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        // daemon 冷启动时快照为空：此时判定「本机任务消失」会把仍在下载的任务误报为 failed。
        let Some(local_tasks) = daemon_tasks(&self.events) else {
            return Ok(());
        };
        let bindings = {
            let state = self.cloud.lock_epoch(epoch).await?;
            let runtime = self.runtime.lock().await;
            state
                .remote_bindings
                .iter()
                .filter(|(remote_id, _)| !runtime.unsaved_bindings.contains(*remote_id))
                .map(|(remote_id, local_id)| (remote_id.clone(), local_id.clone()))
                .collect::<Vec<_>>()
        };
        let mut progress = Vec::new();
        for (remote_id, local_id) in bindings {
            let Some(task) = local_tasks.iter().find(|task| task.task_id == local_id) else {
                let expired = {
                    let _state = self.cloud.lock_epoch(epoch).await?;
                    let mut runtime = self.runtime.lock().await;
                    let count = runtime
                        .local_missing_rounds
                        .entry(remote_id.clone())
                        .or_default();
                    *count = count.saturating_add(1);
                    *count >= MISSING_GRACE_ROUNDS
                };
                if expired {
                    self.report_status_epoch(
                        &remote_id,
                        RemoteTaskStatus::Failed,
                        Some("local task disappeared"),
                        None,
                        epoch,
                    )
                    .await?;
                    self.remove_binding_epoch(&remote_id, epoch).await;
                }
                continue;
            };
            let state = self.cloud.lock_epoch(epoch).await?;
            self.runtime
                .lock()
                .await
                .local_missing_rounds
                .remove(&remote_id);
            drop(state);
            let status = local_status(task.status);
            self.report_status_epoch(
                &remote_id,
                status,
                (!task.error_message.is_empty()).then_some(task.error_message.as_str()),
                Some(task),
                epoch,
            )
            .await?;
            if matches!(task.status, 1 | 5) {
                let speed = self
                    .runtime
                    .lock()
                    .await
                    .local_speeds
                    .get(&task.task_id)
                    .copied()
                    .unwrap_or(0);
                progress.push(progress_item(
                    &remote_id,
                    task.downloaded_bytes,
                    task.total_bytes,
                    speed,
                ));
            }
        }
        if !progress.is_empty() {
            self.cloud
                .at_epoch(epoch)
                .report_remote_progress(&json!({"items": progress}))
                .await?;
        }
        self.fail_unbound_tasks_epoch(epoch).await
    }

    /// 本机执行、未终态却没有绑定的任务：连续 [`MISSING_GRACE_ROUNDS`] 轮后上报 `failed`，
    /// 发起端不会永远停在「已接单」。本机取消而未送达的补报 `canceled`。不碰任何本机任务。
    async fn fail_unbound_tasks_epoch(
        &self,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        let expired = {
            let state = self.cloud.lock_epoch(epoch).await?;
            let mut runtime = self.runtime.lock().await;
            let Runtime {
                local_missing_rounds,
                reported_statuses,
                ..
            } = &mut *runtime;
            state
                .remote_tasks
                .iter()
                .filter(|task| {
                    task.to_device == state.device_id
                        && !matches!(
                            task.status,
                            RemoteTaskStatus::Pending | RemoteTaskStatus::Unknown
                        )
                        && !task.status.is_terminal()
                        && !state.remote_bindings.contains_key(&task.id)
                        && !reported_statuses
                            .get(&task.id)
                            .is_some_and(|status| status.is_terminal())
                })
                .filter(|task| {
                    let count = local_missing_rounds.entry(task.id.clone()).or_default();
                    *count = count.saturating_add(1);
                    *count >= MISSING_GRACE_ROUNDS
                })
                .map(|task| {
                    (
                        task.id.clone(),
                        state.remote_unreported_cancels.contains(&task.id),
                    )
                })
                .collect::<Vec<_>>()
        };
        for (remote_id, canceled) in expired {
            let (status, reason) = if canceled {
                (RemoteTaskStatus::Canceled, None)
            } else {
                (RemoteTaskStatus::Failed, Some(LOST_BINDING))
            };
            self.report_status_epoch(&remote_id, status, reason, None, epoch)
                .await?;
            if canceled {
                self.cancel_reported(&remote_id, epoch).await?;
                continue;
            }
            // 云端回 403 / 404 / 409 时上面不一定记下终态；投影行更新前不再每轮重发。
            let _state = self.cloud.lock_epoch(epoch).await?;
            let mut runtime = self.runtime.lock().await;
            let reported = runtime.reported_statuses.entry(remote_id).or_insert(status);
            if !reported.is_terminal() {
                *reported = status;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    async fn report_status_if_changed(
        &self,
        remote_id: &str,
        status: RemoteTaskStatus,
        error: Option<&str>,
        task: Option<&fluxdown_protocol::TaskDto>,
    ) -> Result<(), RemoteError> {
        let epoch = self.cloud.request_epoch();
        self.report_status_epoch(remote_id, status, error, task, epoch)
            .await
    }

    async fn report_status_epoch(
        &self,
        remote_id: &str,
        status: RemoteTaskStatus,
        error: Option<&str>,
        task: Option<&fluxdown_protocol::TaskDto>,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        {
            let runtime = self.runtime.lock().await;
            if runtime.reported_statuses.get(remote_id) == Some(&status)
                && !task.is_some_and(|task| {
                    details_changed(runtime.reported_details.get(remote_id), task)
                })
            {
                return Ok(());
            }
        }
        // `downloadedBytes`：云端在终态转换时冻结它（进度快照随终态回收），失败 / 取消的任务
        // 在发起端仍显示停在哪里；旧版云端忽略该字段。
        let body = json!({
            "status": remote_status_wire(status),
            "totalBytes": task.map(|task| task.total_bytes),
            "downloadedBytes": task.map(|task| task.downloaded_bytes.max(0)),
            "fileName": task.map(|task| task.file_name.clone()),
            "error": error,
        });
        match self
            .cloud
            .at_epoch(epoch)
            .report_remote_status(remote_id, &body)
            .await
        {
            Ok(_) => {
                let _state = self.cloud.lock_epoch(epoch).await?;
                let mut runtime = self.runtime.lock().await;
                runtime
                    .reported_statuses
                    .insert(remote_id.to_owned(), status);
                if let Some(task) = task {
                    runtime.reported_details.insert(
                        remote_id.to_owned(),
                        (task.file_name.clone(), task.total_bytes > 0),
                    );
                }
                drop(runtime);
                drop(_state);
                if status.is_terminal() {
                    self.remove_binding_epoch(remote_id, epoch).await;
                }
                Ok(())
            }
            Err(error) if error.status == Some(409) => {
                self.resolve_status_conflict_epoch(remote_id, epoch).await;
                Ok(())
            }
            Err(error) if error.status == Some(404) => {
                // 云端已删除该任务（离线期间被删除等）：删除本机任务并解除绑定。
                tracing::info!(task = %remote_id, "remote task no longer exists in FluxCloud");
                self.discard_removed_task_epoch(remote_id, epoch).await;
                Ok(())
            }
            Err(error) if error.status == Some(403) => {
                // 本设备不是它的目标：解除绑定，不再上报。
                tracing::info!(task = %remote_id, "remote task no longer accepts reports from this device");
                self.remove_binding_epoch(remote_id, epoch).await;
                Ok(())
            }
            Err(error) => Err(RemoteError::Cloud(error)),
        }
    }

    /// 上报状态遭遇 409：云端已经把任务终态化（例如被发起端取消）。云端为 `canceled` 或记录已
    /// 不存在时删除本机任务（保留已下载文件），其余终态只解除绑定。
    async fn resolve_status_conflict_epoch(
        &self,
        remote_id: &str,
        epoch: crate::cloud::RequestEpoch,
    ) {
        if let Err(error) = self.refresh_snapshot_epoch(epoch).await {
            tracing::warn!(task = %remote_id, error = %error, "refreshing tasks after a status conflict failed");
            return;
        }
        let cloud_status = self
            .tasks()
            .await
            .into_iter()
            .find(|task| task.id == remote_id)
            .map(|task| task.status);
        match cloud_status {
            Some(RemoteTaskStatus::Canceled) => {
                self.discard_local_task_epoch(remote_id, epoch, Discard::Explicit)
                    .await;
            }
            None => self.discard_removed_task_epoch(remote_id, epoch).await,
            Some(_) => self.remove_binding_epoch(remote_id, epoch).await,
        }
        // 之后不再重复上报同一状态。
        let _state = match self.cloud.lock_epoch(epoch).await {
            Ok(state) => state,
            Err(error) => {
                tracing::debug!(%error, "discarding stale status conflict");
                return;
            }
        };
        self.runtime.lock().await.reported_statuses.insert(
            remote_id.to_owned(),
            cloud_status.unwrap_or(RemoteTaskStatus::Canceled),
        );
    }

    /// 首次或重连后用完整 `/tasks/remote` 快照替换投影。
    ///
    /// 执行端同时据快照收敛本机任务：云端已 `canceled`，或快照请求发出前就已绑定、快照里却没有
    /// （记录已被删除；云端快照从不截断未终态任务）的，删除本机任务——目标离线期间被取消 / 删除的
    /// 任务在重连时收敛，不会继续在后台下载。快照另列出还没确认的「连文件一起删」，按它删除文件。
    pub async fn refresh_snapshot(&self) -> Result<Vec<RemoteTaskDto>, RemoteError> {
        let epoch = self.cloud.request_epoch();
        self.refresh_snapshot_epoch(epoch).await
    }

    async fn refresh_snapshot_epoch(
        &self,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<Vec<RemoteTaskDto>, RemoteError> {
        let requested_at = Instant::now();
        let value = self.cloud.at_epoch(epoch).remote_tasks().await?;
        drop(self.cloud.lock_epoch(epoch).await?);
        let local_device = self.local_device_id().await;
        let mut tasks = parse_task_list(&value);
        tasks.retain(|task| involves_device(task, &local_device));
        let deletes = parse_pending_file_deletes(&value);
        let stale = self
            .stale_bindings(&tasks, &deletes, requested_at, epoch)
            .await?;
        for (remote_id, reason) in &stale {
            self.discard_local_task_epoch(remote_id, epoch, *reason)
                .await;
        }
        let merged = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            let mut runtime = self.runtime.lock().await;
            // 合并与写回在同一临界区：快照请求期间落地的删除 / 下发 / 状态变化不会被覆盖。
            let merged = projection::merge_snapshot(
                tasks,
                &state.remote_tasks,
                &[&runtime.touched_at, &runtime.bound_at],
                &runtime.removed_at,
                requested_at,
            );
            state.remote_tasks.clone_from(&merged);
            // 已终态 / 已被云端删除的任务不再需要绑定；本机任务删除失败（daemon 暂不可用）的保留重试。
            let live = merged
                .iter()
                .filter(|task| !task.status.is_terminal())
                .map(|task| task.id.as_str())
                .chain(stale.iter().map(|(remote_id, _)| remote_id.as_str()))
                .collect::<HashSet<_>>();
            state
                .remote_bindings
                .retain(|remote_id, _| live.contains(remote_id.as_str()));
            state
                .remote_unreported_cancels
                .retain(|remote_id| live.contains(remote_id.as_str()));
            let bindings = &state.remote_bindings;
            runtime
                .bound_at
                .retain(|remote_id, _| bindings.contains_key(remote_id));
            // 早于本次快照请求的写入 / 移除已被快照覆盖，不再影响以后的合并。
            runtime.touched_at.retain(|_, at| *at > requested_at);
            runtime.removed_at.retain(|_, at| *at > requested_at);
            drop(runtime);
            self.events
                .publish(AgentEvent::RemoteTasksChanged(merged.clone()));
            merged
        };
        self.store.persist(&self.state).await?;
        self.confirm_file_deletes(&deletes, epoch).await;
        Ok(merged)
    }

    /// 快照对照本机绑定：返回需要处理本机任务的绑定及原因。云端已 `canceled` → 明确取消；
    /// 列在 `deletes` 里 → 连文件一起删；
    /// 快照请求发出前就已绑定、快照里却没有 → 凭缺失推断（未终态记录不会被快照截断，但离线期间
    /// 已终态的记录可能超出终态条数上限或已过期清理）。快照请求发出之后才建立的绑定不凭缺失判定。
    async fn stale_bindings(
        &self,
        snapshot: &[RemoteTaskDto],
        deletes: &HashSet<String>,
        requested_at: Instant,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<Vec<(String, Discard)>, RemoteError> {
        let state = self.cloud.lock_epoch(epoch).await?;
        let runtime = self.runtime.lock().await;
        let by_id = snapshot
            .iter()
            .map(|task| (task.id.as_str(), task.status))
            .collect::<HashMap<_, _>>();
        let mut stale = Vec::new();
        for remote_id in state.remote_bindings.keys() {
            match by_id.get(remote_id.as_str()) {
                Some(RemoteTaskStatus::Canceled) => {
                    stale.push((remote_id.clone(), Discard::Explicit));
                }
                Some(_) => {}
                None if deletes.contains(remote_id) => {
                    stale.push((remote_id.clone(), Discard::WithFiles));
                }
                None if runtime
                    .bound_at
                    .get(remote_id)
                    .is_none_or(|bound_at| *bound_at < requested_at) =>
                {
                    stale.push((remote_id.clone(), Discard::SnapshotMissing));
                }
                None => {}
            }
        }
        Ok(stale)
    }

    pub async fn local_device_id(&self) -> String {
        self.state.lock().await.device_id.clone()
    }

    /// 拉取受信任设备名册并投影 `CloudDevicesChanged`（会话建立后与 presence 事件共用）。
    pub async fn refresh_devices(&self) -> Result<(), RemoteError> {
        let epoch = self.cloud.request_epoch();
        self.refresh_devices_epoch(epoch).await
    }

    async fn refresh_devices_epoch(
        &self,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        let value = self
            .cloud
            .at_epoch(epoch)
            .devices(&self.local_device_id().await)
            .await?;
        let devices = parse_device_list(&value);
        let _state = self.cloud.lock_epoch(epoch).await?;
        self.events
            .publish(AgentEvent::CloudDevicesChanged(devices));
        Ok(())
    }

    pub async fn tasks(&self) -> Vec<RemoteTaskDto> {
        self.state.lock().await.remote_tasks.clone()
    }

    /// 经 FluxCloud 把下载下发到本账号的另一台设备。
    ///
    /// `save_dir` 省略 = 目标设备的默认目录；给出时必须是目标设备路径风格下的绝对路径。
    pub async fn dispatch(
        &self,
        params: RemoteDispatchParams,
    ) -> Result<RemoteDispatchResult, RemoteError> {
        self.dispatch_with_delivery(params, None).await
    }

    pub(crate) async fn dispatch_with_delivery(
        &self,
        params: RemoteDispatchParams,
        may_have_sent: Option<&mut bool>,
    ) -> Result<RemoteDispatchResult, RemoteError> {
        let epoch = self.cloud.request_epoch();
        let local_device = self.local_device_id().await;
        if params.to_device == local_device {
            return Err(RemoteError::InvalidArgument {
                field: "toDevice",
                reason: None,
                message: "cannot dispatch a download to this device".to_owned(),
            });
        }
        if params.url.trim().is_empty() {
            return Err(RemoteError::InvalidArgument {
                field: "url",
                reason: None,
                message: "url is empty".to_owned(),
            });
        }
        let save_dir = params
            .save_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(str::to_owned);
        if let Some(dir) = &save_dir {
            let target = self.events.inspect(|snapshot| {
                snapshot
                    .cloud_devices
                    .iter()
                    .find(|device| device.device_id == params.to_device)
                    .cloned()
            });
            validate_target_save_dir(target.as_ref(), dir)?;
        }
        let file_name = params
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let (file_name, file_name_hint) = if params.name_is_hint {
            (None, file_name)
        } else {
            (file_name, None)
        };
        let mut body = json!({
            "deviceId": local_device,
            "toDevice": params.to_device,
            "url": params.url,
            "fileName": file_name,
            "saveDir": save_dir,
        });
        // Old cloud servers may drop the hint; an old receiver must never mistake it for an override.
        if let Some(name) = file_name_hint {
            body["fileNameHint"] = json!(name);
        }
        let value = self
            .cloud
            .at_epoch(epoch)
            .dispatch_remote(body, may_have_sent)
            .await
            .map_err(|failure| match failure {
                CloudRequestFailure::NotDelivered(error) => RemoteError::Cloud(error),
                CloudRequestFailure::Uncertain(error) => {
                    RemoteError::Cloud(error).with_uncertain_delivery()
                }
            })?;
        let task_value = match value {
            Value::Object(mut object) => object.remove("task").unwrap_or(Value::Object(object)),
            value => value,
        };
        let task = serde_json::from_value::<RemoteTaskDto>(task_value)
            .map_err(|error| RemoteError::Json(error).with_uncertain_delivery())?;
        if task.id.trim().is_empty() {
            return Err(
                RemoteError::Protocol("empty task ID in dispatch receipt".to_owned())
                    .with_uncertain_delivery(),
            );
        }
        // Older cloud builds may omit these fields, but a contradictory receipt
        // does not confirm this dispatch.
        if (!task.to_device.is_empty() && task.to_device != params.to_device)
            || (!task.from_device.is_empty() && task.from_device != local_device)
        {
            return Err(
                RemoteError::Protocol("device mismatch in dispatch receipt".to_owned())
                    .with_uncertain_delivery(),
            );
        }
        // 立即进入投影：UI 不必等云端推送。
        match self.upsert_task(task.clone(), epoch).await {
            Ok(()) => {}
            // 已下发成功：本地落盘失败不让调用方误以为没有下发。
            Err(RemoteError::State(error)) => {
                tracing::warn!(error = %error, "persisting the dispatched task failed");
            }
            Err(error) => return Err(error.with_uncertain_delivery()),
        }
        Ok(RemoteDispatchResult { task })
    }

    /// 远程任务控制。
    ///
    /// - pause / resume：目标是本机时直接映射到 daemon；否则经云端转发（目标离线时云端 409）。
    /// - cancel / delete：目标是本机且已接单时先处理本机任务（delete 按 `delete_files`），再交给云端
    ///   落库。云端不依赖目标在线判定：cancel 置 `canceled`，delete 删除任何状态的记录；执行端据
    ///   持久态收敛本机任务。delete 成功后立即从投影移除该行，cancel 成功后立即置 `canceled`。
    /// - 云端已没有这条记录（404，或投影里也没有）：从投影移除；cancel / delete 的目标已达成，按成功
    ///   返回；pause / resume 返回 [`RemoteError::Gone`]（`notFound` + `remoteTaskGone`）。
    /// - `command_id` 缺省生成唯一值，同一动作可重复下发；相同 id 只执行一次。
    pub async fn command(&self, params: RemoteCommandParams) -> Result<(), RemoteError> {
        let epoch = self.cloud.request_epoch();
        let command_id = params
            .command_id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        if self
            .runtime
            .lock()
            .await
            .confirmed_commands
            .contains(&command_id)
        {
            return Ok(());
        }
        let finalizes = matches!(
            params.action,
            RemoteCommandAction::Cancel | RemoteCommandAction::Delete
        );
        let task_id = params.task_id.clone();
        let known = self
            .tasks()
            .await
            .into_iter()
            .find(|task| task.id == task_id);
        match &known {
            // 投影里没有：暂停 / 继续无从送达；取消 / 删除仍交给云端，已不存在即视为达成。
            None if !finalizes => return Err(RemoteError::Gone(task_id)),
            Some(task) if task.status == RemoteTaskStatus::Unknown => {
                return Err(RemoteError::TaskUnavailable(task_id));
            }
            _ => {}
        }
        let local_target = match &known {
            Some(task) => task.to_device == self.local_device_id().await,
            None => false,
        };
        let local_command = IncomingCommand {
            task_id: task_id.clone(),
            action: params.action,
            command_id: command_id.clone(),
            delete_files: params.delete_files,
        };
        match params.action {
            RemoteCommandAction::Pause | RemoteCommandAction::Resume if local_target => {
                return self.execute_local_command(local_command, epoch).await;
            }
            // 同一个 command id 已记入去重窗口：云端回显给本机的 `task.command` 不会再执行一次。
            RemoteCommandAction::Cancel | RemoteCommandAction::Delete if local_target => {
                self.execute_local_command(local_command, epoch).await?;
            }
            _ => {}
        }
        let sent = self
            .cloud
            .at_epoch(epoch)
            .command_remote(
                &task_id,
                &json!({
                    "action": action_wire(params.action),
                    "commandId": command_id,
                    "deleteFiles": params.delete_files,
                }),
            )
            .await
            .map_err(command_failure);
        let gone = match sent {
            Ok(_) => false,
            // 记录已被别的设备删除或过期清理。
            Err(RemoteError::Cloud(error)) if error.status == Some(404) => true,
            Err(error) => return Err(error),
        };
        if gone || params.action == RemoteCommandAction::Delete {
            self.forget_tasks(std::slice::from_ref(&task_id), epoch)
                .await?;
        } else if params.action == RemoteCommandAction::Cancel {
            self.mark_canceled(std::slice::from_ref(&task_id), epoch)
                .await?;
        }
        if gone && !finalizes {
            tracing::info!(task = %task_id, "remote task no longer exists in FluxCloud; removed from the projection");
            return Err(RemoteError::Gone(task_id));
        }
        let _state = self.cloud.lock_epoch(epoch).await?;
        self.runtime
            .lock()
            .await
            .confirmed_commands
            .insert(command_id);
        Ok(())
    }

    /// 执行端：把命令映射到本机 daemon；命令 id 只在执行成功后记入去重窗口。
    /// cancel / delete 遇到没有本机任务的远程任务（尚未接单 / 已处理过）直接成功：
    /// 云端记录由指令发起方落库，这里没有要删的东西。
    async fn execute_local_command(
        &self,
        command: IncomingCommand,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<(), RemoteError> {
        drop(self.cloud.lock_epoch(epoch).await?);
        if self
            .runtime
            .lock()
            .await
            .confirmed_commands
            .contains(&command.command_id)
        {
            return Ok(());
        }
        let finalizes = matches!(
            command.action,
            RemoteCommandAction::Cancel | RemoteCommandAction::Delete
        );
        match self.binding(&command.task_id, epoch).await? {
            Some(local_id) => {
                let (method, delete_files) = match command.action {
                    RemoteCommandAction::Pause => {
                        (fluxdown_protocol::method::DAEMON_TASK_PAUSE, false)
                    }
                    RemoteCommandAction::Resume => {
                        (fluxdown_protocol::method::DAEMON_TASK_RESUME, false)
                    }
                    RemoteCommandAction::Cancel => {
                        (fluxdown_protocol::method::DAEMON_TASK_DELETE, false)
                    }
                    RemoteCommandAction::Delete => (
                        fluxdown_protocol::method::DAEMON_TASK_DELETE,
                        command.delete_files,
                    ),
                };
                self.daemon_task_call(method, &local_id, delete_files, epoch)
                    .await
                    .map_err(RemoteError::Daemon)?;
                if finalizes {
                    self.cloud
                        .lock_epoch(epoch)
                        .await?
                        .remote_unreported_cancels
                        .insert(command.task_id.clone());
                    // 先解绑再上报：记录已被删除时上报得到 404，不会再去删一次本机任务。
                    // 标记随解绑一起落盘。
                    self.remove_binding_epoch(&command.task_id, epoch).await;
                    match self
                        .report_status_epoch(
                            &command.task_id,
                            RemoteTaskStatus::Canceled,
                            None,
                            None,
                            epoch,
                        )
                        .await
                    {
                        Ok(()) => self.cancel_reported(&command.task_id, epoch).await?,
                        // 留着标记：[`Self::fail_unbound_tasks_epoch`] 会补报 `canceled`。
                        Err(error) => {
                            tracing::warn!(task = %command.task_id, error = %error, "reporting canceled status failed");
                        }
                    }
                }
            }
            None if finalizes => {
                tracing::debug!(task = %command.task_id, "no local task to remove for this remote task");
            }
            None => {
                return Err(RemoteError::Protocol(format!(
                    "no local task is bound to remote task {}",
                    command.task_id
                )));
            }
        }
        let _state = self.cloud.lock_epoch(epoch).await?;
        self.runtime
            .lock()
            .await
            .confirmed_commands
            .insert(command.command_id);
        Ok(())
    }

    async fn daemon_task_call(
        &self,
        method: &str,
        local_id: &str,
        delete_files: bool,
        epoch: crate::cloud::RequestEpoch,
    ) -> Result<Value, RpcErrorData> {
        let _state = self.cloud.lock_epoch(epoch).await.map_err(|error| {
            tracing::debug!(%error, "discarding stale daemon command");
            RpcErrorData::new(fluxdown_protocol::ApplicationErrorCode::Unavailable, false)
        })?;
        drop(_state);
        let params = if method == fluxdown_protocol::method::DAEMON_TASK_DELETE {
            json!({ "taskId": local_id, "deleteFiles": delete_files })
        } else {
            json!({ "taskId": local_id })
        };
        self.daemon.call(method, Some(params)).await
    }
}

/// 执行端删除本机任务的依据。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Discard {
    /// 云端明确取消 / 删除了记录（`canceled`、`task.removed`、上报 404 等）。
    Explicit,
    /// 只凭「快照里没有」推断：可能是离线期间已终态的记录超出快照条数上限或已过期清理。
    SnapshotMissing,
    /// 记录已删除，用户还选了连文件一起删：本机已完成的任务同样删除。
    WithFiles,
}

/// 云端下发的命令（SSE `task.command` 或本机直接控制）。
struct IncomingCommand {
    task_id: String,
    action: RemoteCommandAction,
    command_id: String,
    delete_files: bool,
}

impl IncomingCommand {
    /// `commandId` 缺省时生成唯一值——不能用「任务:动作」作幂等键，否则同一动作第二次会被吞掉。
    fn from_event(event: &Value) -> Result<Self, RemoteError> {
        let task_id = event
            .get("taskId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if task_id.is_empty() {
            return Err(RemoteError::Protocol(
                "task.command without taskId".to_owned(),
            ));
        }
        let action = match event
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "pause" => RemoteCommandAction::Pause,
            "resume" => RemoteCommandAction::Resume,
            "cancel" => RemoteCommandAction::Cancel,
            "delete" => RemoteCommandAction::Delete,
            other => return Err(RemoteError::InvalidAction(other.to_owned())),
        };
        let command_id = event
            .get("commandId")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
        Ok(Self {
            task_id: task_id.to_owned(),
            action,
            command_id,
            delete_files: event
                .get("deleteFiles")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

/// 接单时使用的保存目录：与局域网互联入口共用 [`resolve_receive_dir`]（本机风格绝对路径，
/// 拒绝 `..`、UNC 与设备路径）；其余（缺省 / 对端风格 / 相对路径）一律用本机默认目录。
fn accept_save_dir(requested: Option<&str>) -> Option<String> {
    resolve_receive_dir(requested?)
}

const UNCONFIRMED_LOCAL_CREATION: &str =
    "Could not confirm task creation. Check the receiving device before sending again.";
const LOST_BINDING: &str = "The receiving device no longer tracks this task. Check the receiving device before sending again.";

struct CreateAttempt<'a> {
    recovery: &'a std::sync::Mutex<Option<(crate::cloud::RequestEpoch, String)>>,
    id: &'a str,
    epoch: crate::cloud::RequestEpoch,
    known_unsent: bool,
}

impl Drop for CreateAttempt<'_> {
    fn drop(&mut self) {
        if self.known_unsent {
            *self
                .recovery
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some((self.epoch, self.id.to_owned()));
        }
    }
}

#[derive(Debug)]
enum CreateFailure {
    NotSent,
    Refused(String),
    Uncertain,
}

/// 发起端校验：保存目录必须是目标设备路径风格下的绝对路径。
fn validate_target_save_dir(
    target: Option<&CloudDevice>,
    save_dir: &str,
) -> Result<(), RemoteError> {
    let Some(style) = target.and_then(CloudDevice::effective_path_style) else {
        // 目标未上报风格且平台未知：无法判断，交给云端与执行端兜底。
        return Ok(());
    };
    if style.is_absolute(save_dir) {
        Ok(())
    } else {
        Err(RemoteError::InvalidArgument {
            field: "saveDir",
            reason: Some(ErrorReason::SaveDirUnavailable),
            message: format!("saveDir must be an absolute {style:?} path on the target device"),
        })
    }
}

/// 把 `task.progress` 的 `items[]` 合并进任务列表；返回是否有任务变化。
/// 云端字段是 `taskId`（不是 `id`）；终态任务不被进度覆盖。
fn apply_progress_items(tasks: &mut [RemoteTaskDto], items: &[Value]) -> bool {
    let mut changed = false;
    for item in items {
        let Some(id) = item.get("taskId").and_then(Value::as_str) else {
            continue;
        };
        let Some(task) = tasks.iter_mut().find(|task| task.id == id) else {
            continue;
        };
        if task.status.is_terminal() || task.status == RemoteTaskStatus::Unknown {
            continue;
        }
        if task.status != RemoteTaskStatus::Downloading {
            task.status = RemoteTaskStatus::Downloading;
        }
        if let Some(value) = item.get("downloadedBytes").and_then(Value::as_i64) {
            task.downloaded_bytes = value.max(0);
        }
        if let Some(value) = item.get("speed").and_then(Value::as_i64) {
            task.speed = value.max(0);
        }
        if let Some(value) = item.get("progress").and_then(Value::as_f64) {
            task.progress = clamp_progress(value);
        }
        if let Some(value) = item.get("totalBytes").and_then(Value::as_i64) {
            task.total_bytes = Some(value.max(0));
        }
        changed = true;
    }
    changed
}

fn clamp_progress(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// 进度上报条目；`progress` 夹到 [0,1]（云端校验 `0..=1`，越界会拒绝整批）。
/// 状态没变也要补报的情况：文件名变了，或刚知道总大小（两者常在开始下载之后才确定）。
/// 总大小之后的变化不单独上报：部分协议会不断修正估计值，每次上报云端都要写库。
fn details_changed(reported: Option<&(String, bool)>, task: &fluxdown_protocol::TaskDto) -> bool {
    let (name, sized) = reported.map_or(("", false), |(name, sized)| (name.as_str(), *sized));
    (!task.file_name.is_empty() && task.file_name != name) || (task.total_bytes > 0 && !sized)
}

fn progress_item(remote_id: &str, downloaded: i64, total: i64, speed: i64) -> Value {
    let progress = if total > 0 {
        clamp_progress(downloaded as f64 / total as f64)
    } else {
        0.0
    };
    json!({
        "taskId": remote_id,
        "downloadedBytes": downloaded.max(0),
        "speed": speed.max(0),
        "progress": progress,
    })
}

/// daemon 任务快照；daemon 未连接时为 `None`——此时空列表不代表「任务不存在」。
fn daemon_tasks(events: &AgentEventHub) -> Option<Vec<fluxdown_protocol::TaskDto>> {
    match events.snapshot().body {
        fluxdown_protocol::SnapshotBody::Agent(snapshot) if snapshot.daemon_connected => {
            Some(snapshot.daemon.tasks)
        }
        _ => None,
    }
}

/// daemon 任务状态 → 云端状态：0 排队 → accepted，1 下载中 / 5 准备中 → downloading。
fn local_status(status: i32) -> RemoteTaskStatus {
    match status {
        1 | 5 => RemoteTaskStatus::Downloading,
        2 => RemoteTaskStatus::Paused,
        3 => RemoteTaskStatus::Completed,
        4 => RemoteTaskStatus::Failed,
        _ => RemoteTaskStatus::Accepted,
    }
}

fn remote_status_wire(status: RemoteTaskStatus) -> &'static str {
    match status {
        RemoteTaskStatus::Pending | RemoteTaskStatus::Unknown => "pending",
        RemoteTaskStatus::Accepted => "accepted",
        RemoteTaskStatus::Downloading => "downloading",
        RemoteTaskStatus::Paused => "paused",
        RemoteTaskStatus::Completed => "completed",
        RemoteTaskStatus::Failed => "failed",
        RemoteTaskStatus::Canceled => "canceled",
    }
}

fn action_wire(action: RemoteCommandAction) -> &'static str {
    match action {
        RemoteCommandAction::Pause => "pause",
        RemoteCommandAction::Resume => "resume",
        RemoteCommandAction::Cancel => "cancel",
        RemoteCommandAction::Delete => "delete",
    }
}

trait RemoteStatusExt {
    fn is_terminal(&self) -> bool;
}

impl RemoteStatusExt for RemoteTaskStatus {
    fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }
}

/// 逐条解析：单条畸形任务只被跳过并记录，不让整份快照（以及设备名册 / 接单 / SSE）停摆。
fn parse_task_list(value: &Value) -> Vec<RemoteTaskDto> {
    parse_list(value, &["tasks", "value"], "remote task")
}

/// 快照附带的「连文件一起删」：记录已删除、本设备还没确认的任务 id。旧版云端没有这个字段。
fn parse_pending_file_deletes(value: &Value) -> HashSet<String> {
    parse_list(value, &["pendingFileDeletes"], "pending file delete")
        .into_iter()
        .collect()
}

/// 指令请求失败：云端明确拒绝（4xx）或请求没有送出时原样返回；其余情况云端可能已经执行，标为结果不明。
fn command_failure(failure: CloudRequestFailure) -> RemoteError {
    match failure {
        CloudRequestFailure::Uncertain(error)
            if !error
                .status
                .is_some_and(|status| (400..500).contains(&status)) =>
        {
            RemoteError::Cloud(error).with_uncertain_delivery()
        }
        failure => RemoteError::Cloud(failure.into_error()),
    }
}

/// 任务属于本设备：本设备是它的发起端或执行端。同账号其它设备之间的任务不进本机投影——FluxCloud 已按
/// 设备过滤整拉与实时事件，这里再兜一层，旧版云端仍返回全账号任务时行为一致。本机身份缺失时不过滤。
fn involves_device(task: &RemoteTaskDto, local_device: &str) -> bool {
    local_device.is_empty() || task.from_device == local_device || task.to_device == local_device
}

fn parse_device_list(value: &Value) -> Vec<CloudDevice> {
    parse_list(value, &["devices", "value"], "cloud device")
}

fn parse_list<T: serde::de::DeserializeOwned>(value: &Value, keys: &[&str], what: &str) -> Vec<T> {
    let list = keys
        .iter()
        .find_map(|key| value.get(*key))
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    list.iter()
        .filter_map(|item| match serde_json::from_value::<T>(item.clone()) {
            Ok(parsed) => Some(parsed),
            Err(error) => {
                tracing::warn!(error = %error, item = %item, "skipping malformed {what}");
                None
            }
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    #[error(transparent)]
    Cloud(#[from] CloudError),
    #[error("remote dispatch delivery uncertain: {0}")]
    DispatchDeliveryUncertain(#[source] Box<Self>),
    #[error("daemon remote command failed: {0:?}")]
    Daemon(RpcErrorData),
    /// 本机被同账号的另一台设备手动下线（`presence.kicked`）。
    #[error("this device was taken offline by another device")]
    Kicked,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    State(#[from] crate::state::StateError),
    #[error("invalid remote action: {0}")]
    InvalidAction(String),
    #[error("remote task protocol error: {0}")]
    Protocol(String),
    /// FluxCloud 已没有这条记录（或本机投影里就没有）；投影已同步移除。
    #[error("remote task no longer exists: {0}")]
    Gone(String),
    /// 云端给出了本端不认识的任务状态，不可控制。
    #[error("remote task {0} is in a state this agent cannot control")]
    TaskUnavailable(String),
    #[error("invalid {field}: {message}")]
    InvalidArgument {
        field: &'static str,
        reason: Option<ErrorReason>,
        message: String,
    },
}

impl RemoteError {
    fn with_uncertain_delivery(self) -> Self {
        Self::DispatchDeliveryUncertain(Box::new(self))
    }

    /// 云端以 `online_device_limit` 拒绝（名额已满），或本机被手动下线：不是故障，30 秒后重试即可。
    fn is_online_limit(&self) -> bool {
        match self {
            Self::Kicked => true,
            Self::Cloud(error) => error.reason() == Some(ErrorReason::OnlineDeviceLimit),
            _ => false,
        }
    }

    /// 因前一个请求以本错误失败而不再发送的请求：结果不明的只限已经发出的那一个。
    fn unsent_rpc_error(&self) -> RpcErrorData {
        match self {
            Self::DispatchDeliveryUncertain(error) => error.unsent_rpc_error(),
            Self::Cloud(error) => error.to_rpc_error(),
            _ => RpcErrorData::new(fluxdown_protocol::ApplicationErrorCode::Unavailable, true),
        }
    }

    pub(crate) fn into_dispatch_rpc_error(self) -> RpcErrorData {
        self.into_rpc_error().confirm_dispatch_rejection()
    }

    /// 本机 RPC 错误详情（网关单指令与批量指令共用）；原始消息只进日志。
    pub(crate) fn into_rpc_error(self) -> RpcErrorData {
        use fluxdown_protocol::ApplicationErrorCode as Code;
        match self {
            Self::Daemon(error) => error,
            Self::DispatchDeliveryUncertain(error) => {
                tracing::warn!(error = %error, "remote dispatch delivery uncertain");
                RpcErrorData::new(Code::Unavailable, false)
                    .with_reason(ErrorReason::DispatchDeliveryUncertain)
            }
            Self::Cloud(error) => {
                tracing::debug!(status = ?error.status, code = ?error.code, message = %error.message, "FluxCloud request failed");
                error.to_rpc_error()
            }
            Self::Gone(_) => {
                RpcErrorData::new(Code::NotFound, false).with_reason(ErrorReason::RemoteTaskGone)
            }
            Self::TaskUnavailable(_) => {
                RpcErrorData::new(Code::Conflict, false).with_reason(ErrorReason::TaskStateConflict)
            }
            Self::InvalidArgument {
                field,
                reason,
                message,
            } => {
                tracing::debug!(field, %message, "remote RPC argument rejected");
                let mut data = RpcErrorData::new(Code::InvalidArgument, false);
                data.field = Some(field.to_owned());
                data.reason = reason;
                data
            }
            Self::InvalidAction(action) => {
                tracing::debug!(%action, "unknown remote task action");
                let mut data = RpcErrorData::new(Code::InvalidArgument, false);
                data.field = Some("action".to_owned());
                data
            }
            Self::Kicked => {
                RpcErrorData::new(Code::Conflict, false).with_reason(ErrorReason::OnlineDeviceLimit)
            }
            error @ (Self::Json(_) | Self::State(_) | Self::Protocol(_)) => {
                tracing::error!(error = %error, "remote task internal error");
                RpcErrorData::new(Code::Internal, false)
            }
        }
    }
}

/// 服务端 `error` 帧 → 连接结果：`online_device_limit` 等价原心跳 403（走 30s 名额等待），
/// `presence_connection_missing` 等价原 409（快速重连），其它码是协议错误。
fn socket_error_end(event: &Value) -> Result<SseEnd, RemoteError> {
    let code = event
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = event
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(MAX_SOCKET_ERROR_CHARS)
        .collect::<String>();
    match code {
        "online_device_limit" => Err(RemoteError::Cloud(CloudError {
            status: Some(403),
            code: Some(code.to_owned()),
            message: if message.is_empty() {
                "online device limit reached".to_owned()
            } else {
                message
            },
            retryable: false,
            unreachable: false,
            issues: None,
        })),
        "presence_connection_missing" => Ok(SseEnd::Resync),
        other => Err(RemoteError::Protocol(format!(
            "remote socket error {other}: {message}"
        ))),
    }
}

/// 等到下一条 `SessionChanged(Some)`；接收端 lag 时也返回，由调用方重新检查登录态。
async fn wait_for_session(events: &mut broadcast::Receiver<Arc<fluxdown_protocol::EventFrame>>) {
    loop {
        match events.recv().await {
            Ok(frame) => {
                if let fluxdown_protocol::ServiceEvent::Agent(AgentEvent::SessionChanged(session)) =
                    &frame.event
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
