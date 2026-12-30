//! GPUI composition root 唯一 agent JSON-RPC 会话。

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use fluxdown_protocol::error::RSS_IMAGE_PROXY_UNVERIFIABLE_HEADER;
use fluxdown_protocol::method;
use fluxdown_protocol::{
    AgentEvent, ApplicationErrorCode, CLOSE_REASON_CAPABILITIES_CHANGED, CLOSE_REASON_SERVICE_QUIT,
    CompletedTaskWindowResume, ErrorReason, EventFrame, FrameVerdict, QueueOrderEntryDto,
    RequestId, RpcErrorData, RpcNotification, RpcRequest, RpcResponse, ServiceEvent, ServiceHello,
    ServiceRole, Snapshot, SnapshotBody, TablePage, TableSync, TaskDto, TaskWindowLaunch,
    capture_link::{batch_urls, system_open_batch_outcome_unknown},
    judge_frame,
};
use fluxdown_ui_downloads::CaptureSendBoundary;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header};

use crate::agent_ipc::{AgentStream, IPC_RPC_URL};

use crate::preference_writes::PreferenceWrites;
use crate::service_bootstrap::{
    Blocked, EnsureOutcome, ListenerProbe, PROBE_TIMEOUT, ServiceBootstrap, connect_listener,
};
use crate::service_failure::ServiceFailure;

pub type AgentFuture<T> = Pin<Box<dyn Future<Output = Result<T, RpcErrorData>> + Send + 'static>>;

/// 握手期（订阅到拿到快照之间）缓冲的事件帧上限。大批量导入时这段窗口里可以积压上千帧；
/// 超限才放弃本次握手重连。
const HANDSHAKE_EVENT_BUFFER_LIMIT: usize = 65_536;

/// 等被替换的旧 agent 完全退出的上限。须大于 agent 自己的退出上限（在途捕获 24 秒 + 请求
/// daemon 关停 5 秒 + 另建连接重发 10 秒 + 等 daemon 释放租约 50 秒），否则会重新连上正在
/// 退出的旧 agent，随它一起退出。
const AGENT_EXIT_WAIT: Duration = Duration::from_secs(105);

/// 任务表分页载入里单页请求的超时：每收到一页即重新计时，所以载入总时长随表大小自然伸缩
/// （23 万任务约 115 页，不会被握手的 15s 总时限误杀），只有「一页迟迟不来」才判定失败并
/// 整体重连重新载入。
const TABLE_PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const UI_READY_ID: i64 = 3;

type Socket = WebSocketStream<AgentStream>;

pub enum AgentClientEvent {
    /// 握手里 agent 通告的能力（`system.hello.capabilities`）：先于同次连接的 `Snapshot` 到达。
    Capabilities(Vec<String>),
    /// 连接 / 重连后的全量快照（带 `epoch`/`sequence` 游标）。
    Snapshot {
        snapshot: Box<Snapshot>,
        pending_capture_reoffers: Vec<String>,
    },
    Event(Box<EventFrame>),
    Stale,
    /// Live task-window launches recovered while the projection was reloading.
    CaptureLaunches(Vec<TaskWindowLaunch>),
    /// Bootstrap owns task-window launches after readiness, even when the claim is empty.
    UiReady(Vec<TaskWindowLaunch>),
    /// 本进程刚拉起了 agent（后台服务冷启动）：首个快照要等 agent 装配完成。
    ServiceStarting,
    Fatal(RpcErrorData),
    /// agent 执行了完全退出（`system.shutdown`）：不再重连，界面随之退出。
    ServiceStopped,
    /// agent 无法被拉起或反复启动即退出：不再空转拉起，界面据此展示原因。成功连接后才会再次
    /// 报告新的失败。
    ServiceFailed(ServiceFailure),
    /// 分页载入完成：任务表 / 队列位置表已全部到齐，会话据此装入投影并广播完整快照。
    /// 载入期间的后续帧由连接循环缓冲，本事件之后才按序回放。
    TablesLoaded(Box<TablesLoaded>),
}

/// [`AgentClientEvent::TablesLoaded`] 载荷：页是基准帧 `sequence` 之后某时刻的状态，装入后由
/// 其后回放的帧收敛。
pub struct TablesLoaded {
    pub epoch: String,
    /// 基准帧序号（载入触发时的投影游标）。
    pub sequence: u64,
    /// Newest server cursor sampled by the installed task pages.
    pub tasks_sampled_through: u64,
    /// `Some` = 任务表已载入（按 id 升序）。
    pub tasks: Option<Vec<TaskDto>>,
    /// `Some` = 队列位置表已载入（按 `order` 升序）。
    pub queue: Option<Vec<QueueOrderEntryDto>>,
}

/// 一轮在途的表分页载入（握手后，或连接中收到 `reloads_tables()` 帧）。
struct TableLoad {
    sync: TableSync,
    tasks_sampled_through: u64,
    /// 在途页请求的 id；`None` = 尚未发出。
    request: Option<i64>,
    /// 在途页请求的超时时刻。
    deadline: tokio::time::Instant,
}

impl TableLoad {
    fn new(sync: TableSync) -> Self {
        Self {
            tasks_sampled_through: sync.base_sequence(),
            sync,
            request: None,
            deadline: tokio::time::Instant::now() + TABLE_PAGE_TIMEOUT,
        }
    }
}

#[derive(Clone)]
pub struct AgentClientConfig {
    pub rpc_url: Option<String>,
    pub bearer_path: PathBuf,
}

#[derive(Debug)]
pub(crate) enum CaptureReply {
    Rpc(Result<Value, RpcErrorData>),
    /// The sending connection did not advertise batches. No item reached the wire.
    Legacy(Vec<Value>),
}

impl CaptureReply {
    pub(crate) fn into_rpc_result(self) -> Result<Value, RpcErrorData> {
        match self {
            Self::Rpc(result) => result,
            Self::Legacy(_) => Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false)),
        }
    }
}

pub(crate) fn capture_rpc_outcome_unknown(error: &RpcErrorData, unreceipted_wrapper: bool) -> bool {
    // A single-request wrapper may have already created earlier URLs when a
    // later one fails; this RPC has no receipt for the URLs preceding the error.
    match error.reason {
        Some(ErrorReason::RpcReplyLost) => true,
        Some(ErrorReason::RpcRequestNotSubmitted | ErrorReason::RpcCapabilitiesRefreshing) => false,
        _ => unreceipted_wrapper,
    }
}

struct ClientCommand {
    // Classified before enqueueing; on a capable agent a mixed batch is indivisible.
    submission: SubmissionKind,
    method: String,
    params: Option<Value>,
    ack: oneshot::Sender<CaptureReply>,
    capture_boundary: Option<CaptureSendBoundary>,
}

impl ClientCommand {
    fn new(method: String, params: Option<Value>, ack: oneshot::Sender<CaptureReply>) -> Self {
        Self {
            submission: SubmissionKind::classify(&method, params.as_ref()),
            method,
            params,
            ack,
            capture_boundary: None,
        }
    }

    fn for_connection(mut self, capture_batch: bool) -> Option<Self> {
        if !capture_batch
            && self.method == method::AGENT_CAPTURE_SUBMIT
            && let Some(Value::Array(items)) = self
                .params
                .as_mut()
                .and_then(|params| params.get_mut("items"))
        {
            if self
                .ack
                .send(CaptureReply::Legacy(std::mem::take(items)))
                .is_err()
            {
                log::trace!("capture batch receiver already released");
            }
            None
        } else {
            Some(self)
        }
    }

    fn capture_confirmation(&self) -> Option<&Value> {
        self.params.as_ref().filter(|params| {
            self.method == method::AGENT_CAPTURE_RESOLVE
                && params.get("accepted").and_then(Value::as_bool) == Some(true)
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SubmissionKind {
    Ungated,
    Gated,
    InterruptOnUnknown,
}

impl SubmissionKind {
    fn classify(method_name: &str, params: Option<&Value>) -> Self {
        match method_name {
            method::DAEMON_TASK_CREATE
            | method::DAEMON_TASK_RECORD_FLV
            | method::DAEMON_TASK_CREATE_MANY
            | method::DAEMON_TASK_SEED_LOCAL
            | method::DAEMON_GROUP_CREATE
            | method::AGENT_CAPTURE_CREATE_GROUP
            | method::DAEMON_TASK_CREATE_FROM_TORRENT => Self::Gated,
            method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE => Self::InterruptOnUnknown,
            method::AGENT_CAPTURE_SUBMIT
                if params
                    .and_then(|params| params.get("items"))
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        items
                            .iter()
                            .any(|item| item.get("path").is_some_and(Value::is_string))
                    }) =>
            {
                Self::InterruptOnUnknown
            }
            method::AGENT_CAPTURE_RESOLVE
                if params.is_some_and(|params| {
                    params["accepted"].as_bool() == Some(true) && params["routeTarget"].is_null()
                }) =>
            {
                Self::InterruptOnUnknown
            }
            _ => Self::Ungated,
        }
    }
}

/// Unsent creates survive reconnect without becoming ambiguous requests.
struct SubmissionTransport {
    gate: Arc<crate::downloads_port::SubmissionGate>,
    unsent: VecDeque<ClientCommand>,
    capture_receipts_to_reconcile: Vec<String>,
}

impl SubmissionTransport {
    fn new(gate: Arc<crate::downloads_port::SubmissionGate>) -> Self {
        Self {
            gate,
            unsent: VecDeque::new(),
            capture_receipts_to_reconcile: Vec::new(),
        }
    }

    /// The new handshake snapshot determines which confirmations interrupted by
    /// reconnect are still pending. Only the UI may reoffer them.
    fn reconcile_capture_receipts(
        &mut self,
        snapshot: &fluxdown_protocol::AgentSnapshot,
    ) -> Vec<String> {
        let mut captures = std::mem::take(&mut self.capture_receipts_to_reconcile);
        captures.retain(|id| {
            snapshot
                .pending_captures
                .iter()
                .any(|row| &row.transaction_id == id)
        });
        captures
    }
}

struct PendingCommand {
    ack: oneshot::Sender<CaptureReply>,
    capture_id: Option<String>,
    dispatch: bool,
    record_flv: bool,
    torrent_import: bool,
    legacy_capture_receipt: bool,
    unreceipted_wrapper: bool,
    admission: Option<SubmissionAdmission>,
}

impl PendingCommand {
    fn finish(mut self, mut result: Result<Value, RpcErrorData>) {
        if self.record_flv {
            // A malformed success may still mean the recording has started.
            if let Ok(value) = &result
                && value["taskId"]
                    .as_str()
                    .is_none_or(|id| id.trim().is_empty())
            {
                result = Err(reply_lost_error());
            }
            if let Err(error) = &mut result
                && error.reason == Some(ErrorReason::RpcReplyLost)
            {
                error.retryable = false;
            }
        }
        // Older agents used the same untagged error for an unavailable daemon
        // and a lost daemon reply after submitting a URL or torrent.
        if self.legacy_capture_receipt
            && let Err(error) = &mut result
            && error.code == ApplicationErrorCode::Unavailable
            && error.retryable
            && error.reason.is_none()
            && !error.dispatch_not_delivered
        {
            error.reason = Some(ErrorReason::RpcReplyLost);
        }
        if let Some(admission) = &mut self.admission
            && admission.interrupt_on_drop.is_some()
        {
            let unknown = match &result {
                Ok(response) => {
                    system_open_batch_outcome_unknown(response)
                        || response["deliveryStatus"] == "uncertain"
                }
                Err(error) => match error.reason {
                    Some(
                        ErrorReason::RpcRequestNotSubmitted
                        | ErrorReason::RpcCapabilitiesRefreshing,
                    ) => false,
                    _ => {
                        capture_rpc_outcome_unknown(error, self.unreceipted_wrapper)
                            || (self.capture_id.is_some()
                                && !error.dispatch_not_delivered
                                && matches!(
                                    error.code,
                                    ApplicationErrorCode::Unavailable
                                        | ApplicationErrorCode::Timeout
                                ))
                    }
                },
            };
            if unknown {
                drop(self.admission.take());
            } else {
                admission.interrupt_on_drop = None;
            }
        }
        if self.ack.send(CaptureReply::Rpc(result)).is_err() {
            log::trace!("agent request response receiver already released");
        }
    }

    fn disconnected(self) {
        let error = if self.dispatch {
            RpcErrorData::dispatch_delivery_uncertain()
        } else {
            let mut error = reply_lost_error();
            if self.torrent_import {
                error.retryable = false;
            }
            error
        };
        self.finish(Err(error));
    }
}

struct SubmissionAdmission {
    _guard: tokio::sync::OwnedMutexGuard<()>,
    interrupt_on_drop: Option<SubmissionInterruption>,
}

struct SubmissionInterruption {
    gate: Arc<crate::downloads_port::SubmissionGate>,
    source: Option<String>,
}

impl Drop for SubmissionAdmission {
    fn drop(&mut self) {
        if let Some(SubmissionInterruption { gate, source }) = self.interrupt_on_drop.take() {
            // Pause before releasing admission, even if the caller was cancelled
            // or the connection exited without an RPC response.
            gate.interrupt(source);
        }
    }
}

pub struct AgentClient {
    commands: mpsc::Sender<ClientCommand>,
    runtime: Arc<tokio::runtime::Runtime>,
    bootstrap: Arc<ServiceBootstrap>,
    config: AgentClientConfig,
    pub(crate) submissions: Arc<crate::downloads_port::SubmissionGate>,
}

async fn request_plugin_feedback(
    identity: &str,
    report: Option<serde_json::Value>,
) -> Result<serde_json::Value, RpcErrorData> {
    const URL: &str = "https://fluxdown.com/api/feedback";
    static CLIENT: LazyLock<Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .build()
    });
    let client = CLIENT.as_ref().map_err(|_| unavailable_error())?;
    let request = match report {
        Some(body) => client
            .post(URL)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&body).map_err(|_| internal_error())?),
        None => client.get(URL).query(&[("pluginIdentity", identity)]),
    };
    let mut response = request.send().await.map_err(|_| unavailable_error())?;
    if !response.status().is_success() {
        return Ok(serde_json::json!({ "status": response.status().as_u16() }));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable_error())? {
        if chunk.len() > 4096 - body.len() {
            return Err(protocol_error());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| protocol_error())
}

impl AgentClient {
    pub fn start(
        config: AgentClientConfig,
        bootstrap: Arc<ServiceBootstrap>,
    ) -> Result<(Arc<Self>, mpsc::Receiver<AgentClientEvent>), AgentClientError> {
        if let Some(url) = config.rpc_url.as_deref() {
            validate_url(url)?;
        }
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("fluxdown-agent-client")
                .build()
                .map_err(AgentClientError::Runtime)?,
        );
        let (commands, command_rx) = mpsc::channel(64);
        let (events, event_rx) = mpsc::channel(1024);
        let submissions = Arc::new(crate::downloads_port::SubmissionGate::default());
        let image_config = config.clone();
        runtime.spawn(run_client(
            config,
            bootstrap.clone(),
            command_rx,
            events,
            submissions.clone(),
        ));
        Ok((
            Arc::new(Self {
                commands,
                runtime,
                bootstrap,
                config: image_config,
                submissions,
            }),
            event_rx,
        ))
    }

    /// 界面发起完全退出后调用：连接断开时不再拉起新的 agent。
    pub fn stop_service_bootstrap(&self) {
        self.bootstrap.stop();
    }

    pub fn call<P, R>(&self, method_name: &str, params: Option<P>) -> AgentFuture<R>
    where
        P: Serialize + Send + 'static,
        R: DeserializeOwned + Send + 'static,
    {
        self.call_with_capture_boundary(method_name, params, None)
    }

    pub(crate) fn call_with_capture_boundary<P, R>(
        &self,
        method_name: &str,
        params: Option<P>,
        capture_boundary: Option<CaptureSendBoundary>,
    ) -> AgentFuture<R>
    where
        P: Serialize + Send + 'static,
        R: DeserializeOwned + Send + 'static,
    {
        let commands = self.commands.clone();
        let method_name = method_name.to_owned();
        Box::pin(async move {
            let receipt = method::dispatch_task_id_pointer(&method_name);
            let params = params.map(serde_json::to_value).transpose().map_err(|_| {
                let error = internal_error().with_reason(ErrorReason::RpcRequestNotSubmitted);
                if receipt.is_some() {
                    error.confirm_dispatch_rejection()
                } else if error.code == ApplicationErrorCode::Unavailable {
                    RpcErrorData::not_dispatched()
                } else {
                    error
                }
            })?;
            let reply =
                enqueue_command(commands, method_name, params, false, capture_boundary).await;
            decode_reply(reply, receipt)
        })
    }

    pub(crate) async fn call_system_open(
        &self,
        method_name: &'static str,
        params: Value,
        gated: bool,
    ) -> CaptureReply {
        enqueue_command(
            self.commands.clone(),
            method_name.to_owned(),
            Some(params),
            gated,
            None,
        )
        .await
    }

    /// 在客户端自有 tokio 运行时上运行后台任务（单实例激活监听等）。
    pub fn spawn_background<F>(&self, future: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.runtime.spawn(future);
    }

    pub(crate) fn plugin_feedback(
        &self,
        identity: String,
        report: Option<serde_json::Value>,
    ) -> AgentFuture<serde_json::Value> {
        let (send, receive) = oneshot::channel();
        self.runtime.spawn(async move {
            let result = request_plugin_feedback(&identity, report).await;
            if send.send(result).is_err() {
                log::trace!("plugin feedback result receiver was dropped");
            }
        });
        Box::pin(async move { receive.await.map_err(|_| unavailable_error())? })
    }

    pub fn plugin_image(&self, session: String, id: String) -> AgentFuture<Vec<u8>> {
        let config = self.config.clone();
        let (send, receive) = oneshot::channel();
        self.runtime.spawn(async move {
            let result = fetch_plugin_image(&config, &session, &id).await;
            if send.send(result).is_err() {
                log::trace!("plugin image result receiver was dropped");
            }
        });
        Box::pin(async move { receive.await.map_err(|_| unavailable_error())? })
    }

    pub(crate) fn rss_image(
        &self,
        source_id: String,
        guid: String,
        index: usize,
    ) -> AgentFuture<Vec<u8>> {
        let config = self.config.clone();
        let (mut send, receive) = oneshot::channel();
        self.runtime.spawn(async move {
            let fetch = fetch_rss_image(&config, &source_id, &guid, index);
            tokio::select! {
                biased;
                () = send.closed() => {}
                result = fetch => {
                    if send.send(result).is_err() {
                        log::trace!("RSS image result receiver was dropped");
                    }
                }
            }
        });
        Box::pin(async move { receive.await.map_err(|_| unavailable_error())? })
    }

    /// 取回账户头像字节（FluxCloud 公开地址）；调用方丢弃 future 即取消请求。
    pub(crate) fn avatar_image(&self, url: String) -> AgentFuture<Vec<u8>> {
        let (mut send, receive) = oneshot::channel();
        self.runtime.spawn(async move {
            tokio::select! {
                biased;
                () = send.closed() => {}
                result = fetch_avatar_image(&url) => {
                    if send.send(result).is_err() {
                        log::trace!("avatar image result receiver was dropped");
                    }
                }
            }
        });
        Box::pin(async move { receive.await.map_err(|_| unavailable_error())? })
    }
}

async fn enqueue_command(
    commands: mpsc::Sender<ClientCommand>,
    method_name: String,
    params: Option<Value>,
    gated: bool,
    capture_boundary: Option<CaptureSendBoundary>,
) -> CaptureReply {
    let (ack, response) = oneshot::channel();
    let mut command = ClientCommand::new(method_name, params, ack);
    command.capture_boundary = capture_boundary;
    if gated {
        // All chunks and legacy fallbacks of a mixed open share the same gate.
        command.submission = SubmissionKind::InterruptOnUnknown;
    }
    if let Err(closed) = commands.send(command).await {
        let mut error = unavailable_error().with_reason(ErrorReason::RpcRequestNotSubmitted);
        if method::dispatch_task_id_pointer(&closed.0.method).is_some() {
            error = error.confirm_dispatch_rejection();
        }
        return CaptureReply::Rpc(Err(error));
    }
    response
        .await
        .unwrap_or_else(|_| CaptureReply::Rpc(Err(unavailable_error())))
}

fn decode_reply<R: DeserializeOwned>(
    reply: CaptureReply,
    receipt: Option<&str>,
) -> Result<R, RpcErrorData> {
    let value = reply.into_rpc_result().map_err(|error| {
        if receipt.is_some() && error.is_dispatch_delivery_uncertain() {
            RpcErrorData::dispatch_delivery_uncertain()
        } else {
            error
        }
    })?;
    if let Some(pointer) = receipt
        && !value
            .pointer(pointer)
            .and_then(Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
    {
        return Err(RpcErrorData::dispatch_delivery_uncertain());
    }
    serde_json::from_value(value).map_err(|_| {
        if receipt.is_some() {
            RpcErrorData::dispatch_delivery_uncertain()
        } else {
            internal_error()
        }
    })
}

async fn fetch_rss_image(
    config: &AgentClientConfig,
    source_id: &str,
    guid: &str,
    index: usize,
) -> Result<Vec<u8>, RpcErrorData> {
    let index = index.to_string();
    let query = [("sourceId", source_id), ("guid", guid), ("index", &index)];
    fetch_agent_png(config, "/api/web/rss-images", &query, 512 * 1024).await
}

/// 头像响应体上限；云端限制上传 ≤ 1 MiB，agent 另会缩到 ≤ 256px，这里留足余量。
const AVATAR_IMAGE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// 取回 FluxCloud 头像：公开的内容寻址地址，不带任何凭据，不跟随重定向。
async fn fetch_avatar_image(url: &str) -> Result<Vec<u8>, RpcErrorData> {
    static CLIENT: LazyLock<Result<reqwest::Client, ()>> = LazyLock::new(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|_| ())
    });
    let url = reqwest::Url::parse(url).map_err(|_| protocol_error())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(protocol_error());
    }
    let client = CLIENT.as_ref().map_err(|_| unavailable_error())?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|_| unavailable_error())?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > AVATAR_IMAGE_MAX_BYTES as u64)
    {
        return Err(protocol_error());
    }
    let mut body = Vec::with_capacity(
        response
            .content_length()
            .map_or(16 * 1024, |length| length as usize),
    );
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| unavailable_error())?;
        if body.len().saturating_add(chunk.len()) > AVATAR_IMAGE_MAX_BYTES {
            return Err(protocol_error());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn fetch_plugin_image(
    config: &AgentClientConfig,
    session: &str,
    id: &str,
) -> Result<Vec<u8>, RpcErrorData> {
    if session.is_empty()
        || !id_is_canonical_uuid(id)
        || session
            .bytes()
            .any(|byte| !byte.is_ascii_alphanumeric() && byte != b'-')
    {
        return Err(internal_error());
    }
    fetch_agent_png(
        config,
        &format!("/api/web/plugin-images/{session}/{id}"),
        &[],
        4 * 1024 * 1024,
    )
    .await
}

async fn fetch_agent_png(
    config: &AgentClientConfig,
    path: &str,
    query: &[(&str, &str)],
    max_bytes: usize,
) -> Result<Vec<u8>, RpcErrorData> {
    let rpc_url =
        crate::agent_endpoint::discover_rpc_url(config.rpc_url.as_deref(), &config.bearer_path)
            .await
            .map_err(|_| unavailable_error())?;
    let uri = rpc_url
        .parse::<tokio_tungstenite::tungstenite::http::Uri>()
        .map_err(|_| unavailable_error())?;
    let scheme = match uri.scheme_str() {
        Some("ws") => "http",
        Some("wss") => "https",
        _ => return Err(unavailable_error()),
    };
    let authority = uri.authority().ok_or_else(unavailable_error)?;
    let image_url = format!("{scheme}://{authority}{path}");
    let token = tokio::fs::read_to_string(&config.bearer_path)
        .await
        .map_err(|_| unavailable_error())?;
    let token = token.trim();
    if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(unavailable_error());
    }
    static CLIENT: LazyLock<Result<reqwest::Client, ()>> = LazyLock::new(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .tls_built_in_root_certs(false)
            .build()
            .map_err(|_| ())
    });
    let client = CLIENT.as_ref().map_err(|_| unavailable_error())?;
    let response = client
        .get(image_url)
        .query(query)
        .bearer_auth(token)
        .header(reqwest::header::ACCEPT, "image/png")
        .header(reqwest::header::CACHE_CONTROL, "no-store")
        .send()
        .await
        .map_err(|_| unavailable_error())?;
    if response.status() == reqwest::StatusCode::FORBIDDEN
        && response
            .headers()
            .get(RSS_IMAGE_PROXY_UNVERIFIABLE_HEADER)
            .is_some_and(|value| value == "1")
    {
        return Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
            .with_reason(fluxdown_protocol::ErrorReason::RssImageProxyUnverifiable));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .ok_or_else(protocol_error)?
        .to_str()
        .map_err(|_| protocol_error())?;
    if !response.status().is_success()
        || !content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("image/png")
        || response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(protocol_error());
    }
    let mut body = Vec::with_capacity(response.content_length().unwrap_or(16 * 1024) as usize);
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| unavailable_error())?;
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(protocol_error());
        }
        body.extend_from_slice(&chunk);
    }
    if !body.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(protocol_error());
    }
    Ok(body)
}

fn id_is_canonical_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && [8, 13, 18, 23].iter().all(|&index| bytes[index] == b'-')
        && bytes.iter().enumerate().all(|(index, byte)| {
            [8, 13, 18, 23].contains(&index)
                || byte.is_ascii_digit()
                || matches!(*byte, b'a'..=b'f')
        })
}

async fn run_client(
    config: AgentClientConfig,
    bootstrap: Arc<ServiceBootstrap>,
    mut commands: mpsc::Receiver<ClientCommand>,
    events: mpsc::Sender<AgentClientEvent>,
    submissions: Arc<crate::downloads_port::SubmissionGate>,
) {
    let mut attempt = 0_usize;
    // 每个桌面进程只尝试替换一次协议不兼容的 agent，避免同目录二进制错配时反复互杀。
    let mut replaced_incompatible = false;
    // 同理只替换一次「应用版本旧于本桌面」的 agent：例如 macOS App Translocation 只读副本里
    // 残留的旧版 agent，被 /Applications 里的新桌面复用会显示错误的更新状态、无法拉起界面。
    let mut replaced_outdated = false;
    let mut link_log = ConnectionLog::default();
    let mut submission_transport = SubmissionTransport::new(submissions.clone());
    let mut connect_timeout = ConnectTimeout::new();
    let mut no_bearer = NoBearerGrace::default();
    // 同一失败期只通知一次，成功连接后复位。
    let mut failure_reported = false;
    let mut next_http_upgrade_launch = Instant::now();
    loop {
        submissions.set_ready(false);
        let rpc_url = match crate::agent_endpoint::discover_rpc_url(
            config.rpc_url.as_deref(),
            &config.bearer_path,
        )
        .await
        {
            Ok(url) => url,
            Err(error) => {
                log::error!("could not discover local agent endpoint: {error}");
                if events
                    .send(AgentClientEvent::Fatal(internal_error()))
                    .await
                    .is_err()
                {
                    log::debug!("agent event receiver closed during desktop shutdown");
                }
                return;
            }
        };
        let result = connect(
            &config,
            &rpc_url,
            connect_timeout.current(),
            HANDSHAKE_TIMEOUT,
            !replaced_outdated,
        )
        .await;
        connect_timeout.observe(result.as_ref().err());
        if !matches!(result, Err(ConnectError::NoBearer)) {
            no_bearer.reset();
        }
        match result {
            Ok((socket, snapshot, buffered, capabilities)) => {
                attempt = 0;
                failure_reported = false;
                next_http_upgrade_launch = Instant::now();
                link_log.connected();
                bootstrap.note_connected().await;
                let cursor = (snapshot.epoch.clone(), snapshot.sequence);
                let (preferences_revision, tables, pending_capture_reoffers) = match &snapshot.body
                {
                    SnapshotBody::Agent(body) => (
                        body.preferences.revision,
                        TableSync::for_snapshot(
                            snapshot.epoch.clone(),
                            snapshot.sequence,
                            &body.daemon,
                        ),
                        submission_transport.reconcile_capture_receipts(body),
                    ),
                    SnapshotBody::Daemon(_) => (0, None, Vec::new()),
                };
                let create_from_torrent = capabilities
                    .iter()
                    .any(|capability| capability == method::CAPABILITY_DAEMON_CREATE_FROM_TORRENT);
                let acknowledge_ui_ready = capabilities
                    .iter()
                    .any(|capability| capability == method::CAPABILITY_CLIENT_UI_READY);
                let capture_batch = capabilities
                    .iter()
                    .any(|capability| capability == method::CAPABILITY_AGENT_SYSTEM_OPEN_BATCH);
                if events
                    .send(AgentClientEvent::Capabilities(capabilities))
                    .await
                    .is_err()
                {
                    return;
                }
                if events
                    .send(AgentClientEvent::Snapshot {
                        snapshot: Box::new(snapshot),
                        pending_capture_reoffers,
                    })
                    .await
                    .is_err()
                {
                    return;
                }
                match run_connected(
                    socket,
                    &mut commands,
                    &events,
                    Bootstrap {
                        cursor,
                        buffered,
                        tables,
                        create_from_torrent,
                        acknowledge_ui_ready,
                        capture_batch,
                    },
                    PreferenceWrites::new(preferences_revision),
                    &mut submission_transport,
                )
                .await
                {
                    Ok(SessionEnd::ClientDropped) => return,
                    Ok(SessionEnd::ServiceQuit) => {
                        log::info!("agent closed the connection with service-quit (full shutdown)");
                        bootstrap.stop();
                        if events.send(AgentClientEvent::ServiceStopped).await.is_err() {
                            log::debug!("agent event receiver closed during desktop shutdown");
                        }
                        return;
                    }
                    Err(()) => {
                        log::warn!("agent connection lost; reconnecting");
                        if events.send(AgentClientEvent::Stale).await.is_err() {
                            return;
                        }
                    }
                }
            }
            Err(
                error
                @ (ConnectError::NoBearer | ConnectError::Refused | ConnectError::TimedOut(_)),
            ) => {
                // 尚无 bearer 时端口可能已被另一桌面进程 / 直接启动的 agent / 其他用户的 agent
                // 监听：宽限内先探测、有人监听就不拉起；宽限后无条件拉起。被拒与超时都按「可能
                // 无人监听」走冷启动路径（Windows 对未监听回环端口约 2s 才返回拒绝）。
                let probe_listener = matches!(error, ConnectError::NoBearer)
                    && no_bearer.within_grace(Instant::now());
                link_log.failed(&error);
                if spawn_agent_if_needed(
                    &bootstrap,
                    &config,
                    &rpc_url,
                    probe_listener,
                    &mut failure_reported,
                    &events,
                )
                .await
                .is_err()
                {
                    return;
                }
            }
            Err(error @ ConnectError::Unauthorized) => {
                // 监听者不是本用户的 agent：拉起本用户的 agent（端口被占用时它回退到系统分配
                // 端口并重新发布端点），下一轮重读端点与 bearer 即可连上。
                link_log.failed(&error);
                if spawn_agent_if_needed(
                    &bootstrap,
                    &config,
                    &rpc_url,
                    false,
                    &mut failure_reported,
                    &events,
                )
                .await
                .is_err()
                    || events.send(AgentClientEvent::Stale).await.is_err()
                {
                    return;
                }
            }
            Err(ConnectError::Outdated(version)) => {
                replaced_outdated = true;
                log::warn!(
                    "running agent is v{version}, older than this desktop (v{}); asking it to shut down",
                    fluxdown_protocol::APP_VERSION
                );
                if request_shutdown(&config, &rpc_url).await {
                    crate::service_bootstrap::wait_until_stopped(&rpc_url, AGENT_EXIT_WAIT).await;
                }
                // 关停失败也照常重连：下一轮不再比较版本，沿用正在运行的 agent。
                attempt = 0;
                continue;
            }
            Err(ConnectError::Incompatible) if !replaced_incompatible => {
                replaced_incompatible = true;
                log::warn!("running agent speaks an incompatible protocol; asking it to shut down");
                if request_shutdown(&config, &rpc_url).await {
                    // 旧 agent 关停 daemon 后退出；连接被拒时由 bootstrap 拉起同级新版本。
                    crate::service_bootstrap::wait_until_stopped(&rpc_url, AGENT_EXIT_WAIT).await;
                    attempt = 0;
                    continue;
                }
                log::error!("incompatible agent refused to shut down; giving up");
                if events
                    .send(AgentClientEvent::Fatal(protocol_error()))
                    .await
                    .is_err()
                {
                    log::debug!("agent event receiver closed during desktop shutdown");
                }
                return;
            }
            Err(ConnectError::Incompatible) => {
                log::error!("agent protocol still incompatible after replacement; giving up");
                if events
                    .send(AgentClientEvent::Fatal(protocol_error()))
                    .await
                    .is_err()
                {
                    log::debug!("agent event receiver closed during desktop shutdown");
                }
                return;
            }
            Err(ConnectError::Fatal(error)) => {
                log::error!("fatal agent connection error: {:?}", error.code);
                if events.send(AgentClientEvent::Fatal(error)).await.is_err() {
                    log::debug!("agent event receiver closed during desktop shutdown");
                }
                return;
            }
            Err(error @ (ConnectError::NotWebSocket(_) | ConnectError::Transient(_))) => {
                link_log.failed(&error);
                // 旧端点可能已被普通 HTTP 服务复用。只有自动发现能在本机 agent 拉起后
                // 切换到它发布的新端口；显式 URL 仍由调用者负责。
                if matches!(error, ConnectError::NotWebSocket(_)) && config.rpc_url.is_none() {
                    let now = Instant::now();
                    if now >= next_http_upgrade_launch {
                        // Launch Services 的 open 很快就会返回，不能按握手重试频率反复拉起。
                        next_http_upgrade_launch = now + HTTP_UPGRADE_LAUNCH_INTERVAL;
                        if spawn_agent_if_needed(
                            &bootstrap,
                            &config,
                            &rpc_url,
                            false,
                            &mut failure_reported,
                            &events,
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                }
                if events.send(AgentClientEvent::Stale).await.is_err() {
                    return;
                }
            }
        }
        tokio::time::sleep(retry_delay(attempt)).await;
        attempt = attempt.saturating_add(1);
    }
}

/// 必要时拉起 agent，并把结果转成事件；`Err(())` 表示事件接收端已关闭（桌面退出中）。
async fn spawn_agent_if_needed(
    bootstrap: &ServiceBootstrap,
    config: &AgentClientConfig,
    rpc_url: &str,
    probe_listener: bool,
    failure_reported: &mut bool,
    events: &mpsc::Sender<AgentClientEvent>,
) -> Result<(), ()> {
    let event = match bootstrap.ensure_running(rpc_url, probe_listener).await {
        Ok(EnsureOutcome::Spawned) => AgentClientEvent::ServiceStarting,
        Ok(EnsureOutcome::NotNeeded) => return Ok(()),
        Ok(EnsureOutcome::Blocked(blocked)) => {
            if std::mem::replace(failure_reported, true) {
                return Ok(());
            }
            AgentClientEvent::ServiceFailed(service_failure(blocked, &config.bearer_path).await)
        }
        Err(error) => {
            log::warn!("could not start fluxdown-agent: {error:#}");
            AgentClientEvent::Stale
        }
    };
    events.send(event).await.map_err(|_| ())
}

async fn service_failure(blocked: Blocked, bearer_path: &Path) -> ServiceFailure {
    match blocked {
        Blocked::Launch { program, detail } => {
            log::error!("fluxdown-agent could not be launched ({program}): {detail}");
            ServiceFailure::Launch { program, detail }
        }
        Blocked::CrashLoop {
            status,
            spawned_at_ms,
        } => {
            let startup =
                crate::service_failure::read_startup_failure(bearer_path, spawned_at_ms).await;
            log::error!(
                "fluxdown-agent keeps exiting right after launch (last: {status}); startup record: {startup:?}"
            );
            ServiceFailure::Exited { status, startup }
        }
    }
}

/// 连接诊断：只记状态迁移（失败原因变化、恢复连接）与按 2 的幂递增的持续失败提醒，
/// 不逐次记录 100ms 一次的快速重试。
#[derive(Default)]
struct ConnectionLog {
    failures: u64,
    since: Option<Instant>,
    last_reason: String,
}

impl ConnectionLog {
    fn failed(&mut self, error: &ConnectError) {
        self.failures = self.failures.saturating_add(1);
        let since = *self.since.get_or_insert_with(Instant::now);
        let reason = error.describe();
        // 冷启动期间「尚无 bearer / 端口未监听」是预期状态，只作 info。
        let expected = matches!(
            error,
            ConnectError::NoBearer | ConnectError::Refused | ConnectError::TimedOut(_)
        );
        if reason != self.last_reason {
            if expected {
                log::info!("agent not reachable yet: {reason}");
            } else {
                log::warn!("agent connection attempt failed: {reason}");
            }
            self.last_reason = reason;
        } else if self.failures >= 16 && self.failures.is_power_of_two() {
            log::warn!(
                "agent still unreachable after {} attempts over {}s: {reason}",
                self.failures,
                since.elapsed().as_secs()
            );
        }
    }

    fn connected(&mut self) {
        match self.since.take() {
            Some(since) => log::info!(
                "connected to agent after {} failed attempts ({}ms)",
                self.failures,
                since.elapsed().as_millis()
            ),
            None => log::info!("connected to agent"),
        }
        self.failures = 0;
        self.last_reason.clear();
    }
}

/// 连续快速重试的次数（100ms 间隔，约 5s）：覆盖回环重连、agent 冷启动与重启，让界面在
/// 连接宽限内恢复而不显示连接态；之后指数退避，避免后台长期不可用时空转。
const FAST_RETRY_ATTEMPTS: usize = 50;
const FAST_RETRY_INTERVAL: Duration = Duration::from_millis(100);
const BACKOFF_SECS: [u64; 5] = [1, 2, 5, 15, 30];

/// 第 `attempt` 次（从 0 起）连接失败后的等待时间。
fn retry_delay(attempt: usize) -> Duration {
    match attempt.checked_sub(FAST_RETRY_ATTEMPTS) {
        None => FAST_RETRY_INTERVAL,
        Some(slow) => Duration::from_secs(BACKOFF_SECS[slow.min(BACKOFF_SECS.len() - 1)]),
    }
}

/// 握手总超时：WS 升级、`system.hello`、`system.snapshot` 整体的上限。agent 已 bind 但尚未开始
/// serve、或已挂死时，没有它桌面会永久停在「正在连接」。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// 已收到普通 HTTP 应答时，限制恢复性拉起的频率，不影响端点重读和握手重试。
const HTTP_UPGRADE_LAUNCH_INTERVAL: Duration = Duration::from_secs(10);
/// 真正建连的超时上限：连续超时时逐轮加倍，封顶于此。
const CONNECT_TIMEOUT_MAX: Duration = Duration::from_secs(5);
/// 无 bearer 但端口有人监听时，不拉起新 agent 的宽限：监听者可能是本用户 agent 的初始化期，
/// 也可能是其他用户的 agent；超过宽限仍无 bearer 就拉起（本用户 agent 已在时新进程会因数据
/// 目录锁立即以成功码退出，无害）。
const NO_BEARER_LISTENER_GRACE: Duration = Duration::from_secs(3);

/// 真正建连的超时：从 [`PROBE_TIMEOUT`] 起，连续超时逐轮加倍并封顶；被拒或连上即复位。
struct ConnectTimeout {
    current: Duration,
}

impl ConnectTimeout {
    fn new() -> Self {
        Self {
            current: PROBE_TIMEOUT,
        }
    }

    fn current(&self) -> Duration {
        self.current
    }

    /// 记录一轮连接的失败（成功为 `None`）。没读到 bearer 的轮次没有触及网络，不改变超时。
    fn observe(&mut self, failure: Option<&ConnectError>) {
        match failure {
            Some(ConnectError::TimedOut(_)) => {
                self.current = self.current.saturating_mul(2).min(CONNECT_TIMEOUT_MAX);
            }
            Some(ConnectError::NoBearer) => {}
            _ => self.current = PROBE_TIMEOUT,
        }
    }
}

/// 连续「无 bearer」的时间：决定是否仍在不拉起的宽限内。
#[derive(Default)]
struct NoBearerGrace {
    since: Option<Instant>,
}

impl NoBearerGrace {
    /// 本轮仍在宽限内（应先探测监听者，有人监听就不拉起）。
    fn within_grace(&mut self, now: Instant) -> bool {
        let since = *self.since.get_or_insert(now);
        now.saturating_duration_since(since) < NO_BEARER_LISTENER_GRACE
    }

    fn reset(&mut self) {
        self.since = None;
    }
}

/// 握手前 `system.shutdown`：只有支持该首帧的 agent（协议 v4 起）会受理。IPC 端点可用时先经
/// 它发送，失败再走回环 TCP。
async fn request_shutdown(config: &AgentClientConfig, rpc_url: &str) -> bool {
    if let Some((request, stream)) = dial_ipc(config).await
        && shutdown_over(request, stream).await
    {
        return true;
    }
    let Ok((request, stream)) = dial(config, rpc_url, CONNECT_TIMEOUT_MAX).await else {
        return false;
    };
    shutdown_over(request, stream).await
}

async fn shutdown_over(request: Request, stream: AgentStream) -> bool {
    let call = async {
        let mut socket = upgrade(request, stream).await?;
        let mut buffered = Vec::new();
        call_on_socket(&mut socket, 1, method::SYSTEM_SHUTDOWN, None, &mut buffered).await
    };
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, call).await {
        Ok(Ok(_)) => true,
        Ok(Err(error)) => {
            log::warn!("shutdown request to the agent failed: {}", error.describe());
            false
        }
        Err(_) => {
            log::warn!("shutdown request to the agent timed out after {HANDSHAKE_TIMEOUT:?}");
            false
        }
    }
}

/// 读 bearer 并生成带鉴权头的升级请求。
async fn authorized_request(
    config: &AgentClientConfig,
    url: &str,
) -> Result<Request, ConnectError> {
    let bearer = tokio::fs::read_to_string(&config.bearer_path)
        .await
        .map_err(|_| ConnectError::NoBearer)?;
    let bearer = bearer.trim();
    if bearer.is_empty() {
        return Err(ConnectError::NoBearer);
    }
    let mut request = url
        .into_client_request()
        .map_err(|_| ConnectError::Fatal(protocol_error()))?;
    let authorization = HeaderValue::from_str(&format!("Bearer {bearer}"))
        .map_err(|_| ConnectError::Fatal(protocol_error()))?;
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, authorization);
    Ok(request)
}

/// 首选通道：bearer 同目录的 agent IPC 端点。显式指定了 RPC 地址、尚无 bearer、端点不存在或
/// 打不开时返回 `None`，调用方照常走回环 TCP 流程。
async fn dial_ipc(config: &AgentClientConfig) -> Option<(Request, AgentStream)> {
    if config.rpc_url.is_some() {
        return None;
    }
    let request = authorized_request(config, IPC_RPC_URL).await.ok()?;
    let stream = crate::agent_ipc::dial(&config.bearer_path, PROBE_TIMEOUT).await?;
    Some((request, stream))
}

/// 读 bearer 并完成 TCP 连接（超时 `connect_timeout`）。先自行建连：回环端口无人监听时按超时
/// 判定，不等 Windows 约 2s 的拒绝。
async fn dial(
    config: &AgentClientConfig,
    rpc_url: &str,
    connect_timeout: Duration,
) -> Result<(Request, AgentStream), ConnectError> {
    let request = authorized_request(config, rpc_url).await?;
    let stream = match connect_listener(rpc_url, connect_timeout).await {
        Ok(ListenerProbe::Listening(stream)) => stream,
        Ok(ListenerProbe::Refused) => return Err(ConnectError::Refused),
        Ok(ListenerProbe::TimedOut) => return Err(ConnectError::TimedOut(connect_timeout)),
        Err(error) => return Err(ConnectError::Transient(format!("connect: {error}"))),
    };
    Ok((request, AgentStream::Tcp(stream)))
}

async fn upgrade(request: Request, stream: AgentStream) -> Result<Socket, ConnectError> {
    // 单帧上限 [`MAX_INBOUND_RPC_MESSAGE_BYTES`](32 MiB)：快照与替换事件只带头，任务表按页
    // （约 1.6 MB）拉取，仍保留余量给大页与插件 / 配置等大字段。
    let limit = Some(fluxdown_protocol::MAX_INBOUND_RPC_MESSAGE_BYTES);
    let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_frame_size(limit)
        .max_message_size(limit);
    let (socket, _) = tokio_tungstenite::client_async_with_config(request, stream, Some(config))
        .await
        .map_err(classify_connect_error)?;
    Ok(socket)
}

async fn connect(
    config: &AgentClientConfig,
    rpc_url: &str,
    connect_timeout: Duration,
    handshake_timeout: Duration,
    reject_outdated: bool,
) -> Result<(Socket, Snapshot, Vec<EventFrame>, Vec<String>), ConnectError> {
    // IPC 端点上的 401 说明对端不是本数据目录的 agent（名字被占或推导不一致）：改走 TCP。
    // 其余结果（含版本不兼容、握手超时）都是本机 agent 的真实应答，原样返回。
    if let Some((request, stream)) = dial_ipc(config).await {
        match tokio::time::timeout(
            handshake_timeout,
            handshake(request, stream, reject_outdated),
        )
        .await
        {
            Ok(Err(ConnectError::Unauthorized)) => {
                log::warn!("agent IPC endpoint rejected the bearer token; using loopback TCP");
            }
            Ok(result) => return result,
            Err(_) => {
                return Err(ConnectError::Transient(format!(
                    "handshake timed out after {handshake_timeout:?} over local IPC"
                )));
            }
        }
    }
    let (request, stream) = dial(config, rpc_url, connect_timeout).await?;
    match tokio::time::timeout(
        handshake_timeout,
        handshake(request, stream, reject_outdated),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(ConnectError::Transient(format!(
            "handshake timed out after {handshake_timeout:?} (agent accepted the connection but did not complete the handshake)"
        ))),
    }
}

/// WS 升级 + `system.hello` + `system.snapshot`；总时长由调用方限制。
async fn handshake(
    request: Request,
    stream: AgentStream,
    reject_outdated: bool,
) -> Result<(Socket, Snapshot, Vec<EventFrame>, Vec<String>), ConnectError> {
    let transport = stream.transport();
    let mut socket = upgrade(request, stream).await?;
    let mut buffered = Vec::new();
    let hello = serde_json::json!({
        "clientName": "fluxdown-desktop",
        "clientVersion": fluxdown_protocol::APP_VERSION,
        "minProtocolVersion": fluxdown_protocol::MIN_PROTOCOL_VERSION,
        "maxProtocolVersion": fluxdown_protocol::PROTOCOL_VERSION,
        "requestedRole": "agent",
        "capabilities": [method::CAPABILITY_CLIENT_SELECTIONS, method::CAPABILITY_CLIENT_UI_READY]
    });
    let hello_value = call_on_socket(
        &mut socket,
        1,
        method::SYSTEM_HELLO,
        Some(hello),
        &mut buffered,
    )
    .await
    .map_err(|error| match error {
        ConnectError::Fatal(data) if data.code == ApplicationErrorCode::ProtocolIncompatible => {
            ConnectError::Incompatible
        }
        other => other,
    })?;
    let service = serde_json::from_value::<ServiceHello>(hello_value)
        .map_err(|_| ConnectError::Fatal(protocol_error()))?;
    if service.role != ServiceRole::Agent {
        return Err(ConnectError::Fatal(protocol_error()));
    }
    if service.protocol_version != fluxdown_protocol::PROTOCOL_VERSION {
        return Err(ConnectError::Incompatible);
    }
    if reject_outdated
        && fluxdown_protocol::is_older_app_version(
            &service.service_version,
            fluxdown_protocol::APP_VERSION,
        )
    {
        return Err(ConnectError::Outdated(service.service_version));
    }
    let snapshot_value =
        call_on_socket(&mut socket, 2, method::SYSTEM_SNAPSHOT, None, &mut buffered).await?;
    let snapshot = serde_json::from_value::<Snapshot>(snapshot_value)
        .map_err(|_| ConnectError::Fatal(protocol_error()))?;
    if !matches!(snapshot.body, SnapshotBody::Agent(_)) {
        return Err(ConnectError::Fatal(protocol_error()));
    }
    log::info!("agent session established over {transport}");
    Ok((socket, snapshot, buffered, service.capabilities))
}

/// 连接正常结束的原因；`Err(())` 表示断线（需重连）。
enum SessionEnd {
    /// 本进程已丢弃客户端（命令通道关闭）。
    ClientDropped,
    /// agent 以 `service-quit` 关闭：完全退出，不再重连。
    ServiceQuit,
}

/// 握手结果：连接循环从这里起步。
struct Bootstrap {
    /// 快照游标 `(epoch, sequence)`。
    cursor: (String, u64),
    /// 握手期缓冲的事件帧。
    buffered: Vec<EventFrame>,
    /// 快照头带待载入标记时的分页载入；`None` = 表已完整。
    tables: Option<TableSync>,
    create_from_torrent: bool,
    acknowledge_ui_ready: bool,
    capture_batch: bool,
}

impl Bootstrap {
    /// 无缓冲帧、表已完整的起步（测试用）。
    #[cfg(test)]
    fn at(epoch: &str, sequence: u64) -> Self {
        Self {
            cursor: (epoch.to_owned(), sequence),
            buffered: Vec::new(),
            tables: None,
            create_from_torrent: false,
            acknowledge_ui_ready: false,
            capture_batch: false,
        }
    }
}

async fn run_connected(
    mut socket: Socket,
    commands: &mut mpsc::Receiver<ClientCommand>,
    events: &mpsc::Sender<AgentClientEvent>,
    bootstrap: Bootstrap,
    mut preference_writes: PreferenceWrites,
    submissions: &mut SubmissionTransport,
) -> Result<SessionEnd, ()> {
    let Bootstrap {
        cursor: snapshot_cursor,
        buffered,
        tables,
        create_from_torrent,
        mut acknowledge_ui_ready,
        capture_batch,
    } = bootstrap;
    let mut next_id = 10_i64;
    let mut pending = HashMap::<i64, PendingCommand>::new();
    let mut cursor = snapshot_cursor;
    // 握手期缓冲帧里换了 epoch 的帧不属于本快照：丢弃（载入期间到达的帧则按 `judge_frame`
    // 严格判定，epoch 变化 = 整体重连）。
    let buffered = buffered
        .into_iter()
        .filter(|frame| frame.epoch == cursor.0)
        .collect::<Vec<_>>();
    let mut load = match tables {
        // 握手拿到的是不含表的头：握手期事件进入缓冲，翻页载入完成后再回放。
        Some(sync) => {
            let mut started = TableLoad::new(sync);
            for frame in buffered {
                started.sync.push_frame(frame).map_err(|error| {
                    log::warn!("table load backlog rejected a handshake frame: {error:?}");
                })?;
            }
            Some(started)
        }
        None => replay(buffered, &mut cursor, events, &mut preference_writes).await?,
    };
    advance_load(
        &mut socket,
        &mut load,
        &mut next_id,
        &mut cursor,
        events,
        &mut preference_writes,
    )
    .await?;
    let mut end = Err(());
    let mut ui_ready_deadline = None;
    let mut owns_capture_launches = !acknowledge_ui_ready;
    let mut refreshing_capabilities = false;
    loop {
        if !refreshing_capabilities && acknowledge_ui_ready && load.is_none() {
            acknowledge_ui_ready = false;
            let request = RpcRequest::new(
                RequestId::Integer(UI_READY_ID),
                method::SYSTEM_PING,
                Some(serde_json::json!({ "uiReady": true })),
            );
            let Ok(text) = serde_json::to_string(&request) else {
                break;
            };
            if socket.send(Message::Text(text.into())).await.is_err() {
                break;
            }
            ui_ready_deadline = Some(tokio::time::Instant::now() + TABLE_PAGE_TIMEOUT);
        }
        tokio::select! {
            admission = submissions.gate.admit(), if !refreshing_capabilities && !submissions.unsent.is_empty() => {
                let Ok(admission) = admission else { break; };
                let Some(command) = submissions.unsent.pop_front() else { continue; };
                if command.ack.is_closed() {
                    continue;
                }
                if command.method == method::DAEMON_TASK_CREATE_FROM_TORRENT && !create_from_torrent {
                    let error = RpcErrorData::new(ApplicationErrorCode::Unsupported, false);
                    if command.ack.send(CaptureReply::Rpc(Err(error))).is_err() {
                        log::trace!("torrent import response receiver already released");
                    }
                    continue;
                }
                let Some(command) = command.for_connection(capture_batch) else { continue; };
                let id = next_id;
                next_id = next_id.saturating_add(1);
                if send_command(&mut socket, &mut pending, &mut preference_writes, id, command, Some(admission), (&submissions.gate, capture_batch)).await.is_err() {
                    break;
                }
            }
            command = commands.recv(), if !refreshing_capabilities => {
                let Some(command) = command else {
                    end = Ok(SessionEnd::ClientDropped);
                    break;
                };
                if command.ack.is_closed() {
                    continue;
                }
                if command.submission != SubmissionKind::Ungated {
                    submissions.unsent.push_back(command);
                    continue;
                }
                let Some(command) = command.for_connection(capture_batch) else { continue; };
                let id = next_id;
                next_id = next_id.saturating_add(1);
                if send_command(&mut socket, &mut pending, &mut preference_writes, id, command, None, (&submissions.gate, capture_batch)).await.is_err() {
                    break;
                }
            }
            () = table_load_timeout(load.as_ref().map(|active| active.deadline)), if !refreshing_capabilities => {
                log::warn!("table page request timed out after {TABLE_PAGE_TIMEOUT:?}; resyncing");
                break;
            }
            () = table_load_timeout(ui_ready_deadline), if !refreshing_capabilities => {
                log::warn!("UI readiness acknowledgement timed out; reconnecting");
                break;
            }
            incoming = socket.next() => {
                let text = match incoming {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Close(Some(frame))))
                        if frame.reason.as_str() == CLOSE_REASON_SERVICE_QUIT =>
                    {
                        end = Ok(SessionEnd::ServiceQuit);
                        break;
                    }
                    Some(Ok(Message::Close(Some(frame))))
                        if frame.reason.as_str() == CLOSE_REASON_CAPABILITIES_CHANGED =>
                    {
                        refreshing_capabilities = true;
                        break;
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                    _ => break,
                };
                if let Ok(notification) = serde_json::from_str::<RpcNotification>(&text)
                    && notification.method == method::SERVICE_EVENT
                {
                    let Some(params) = notification.params else { break; };
                    let Ok(mut frame) = serde_json::from_value::<EventFrame>(params) else { break; };
                    if refreshing_capabilities {
                        // The projection will be replaced after close; do not start another
                        // table load or let its backlog prevent draining admitted RPC replies.
                        if owns_capture_launches {
                            recover_capture_frame(frame, &mut cursor, events).await;
                        }
                        continue;
                    }
                    // 载入期间：只缓冲、不应用（载入完成后按序回放）。
                    if let Some(active) = load.as_mut() {
                        if let Err(error) = active.sync.push_frame(frame) {
                            log::warn!("table load backlog rejected an event frame: {error:?}");
                            break;
                        }
                        continue;
                    }
                    preference_writes.overlay_frame(&mut frame);
                    let reload = frame.event.table_reload_totals();
                    let Ok(accepted) = forward_event(frame, &mut cursor, events).await else { break; };
                    if accepted
                        && let Some((tasks, queue)) = reload
                    {
                        // 以本帧为新基准分页重载：本帧已应用（头里的加载态落地），其后帧缓冲。
                        load = TableSync::new(cursor.0.clone(), cursor.1, tasks, queue)
                            .map(TableLoad::new);
                        if advance_load(&mut socket, &mut load, &mut next_id, &mut cursor, events, &mut preference_writes).await.is_err() {
                            break;
                        }
                    }
                    continue;
                }
                let Ok(response) = serde_json::from_str::<RpcResponse>(&text) else { break; };
                match response {
                    RpcResponse::Success(success) => {
                        if let RequestId::Integer(id) = success.id {
                            if id == UI_READY_ID && ui_ready_deadline.take().is_some() {
                                #[derive(serde::Deserialize)]
                                #[serde(rename_all = "camelCase")]
                                struct UiReadyReply {
                                    task_window_ids: Vec<String>,
                                    task_window_launches: Option<Vec<TaskWindowLaunch>>,
                                    #[serde(default)]
                                    completed_task_window_resumes: Vec<CompletedTaskWindowResume>,
                                }
                                let Ok(reply) = serde_json::from_value::<UiReadyReply>(success.result)
                                else { break; };
                                owns_capture_launches = true;
                                let mut launches = reply.task_window_launches.unwrap_or_else(|| {
                                    reply.task_window_ids.into_iter().map(TaskWindowLaunch::Started).collect()
                                });
                                // A confirmed later run owns the completed row, not an older
                                // start that happened to be queued for the same task ID.
                                for completed in reply.completed_task_window_resumes {
                                    launches.retain(|launch| launch.task_id() != completed.task_id);
                                    launches.push(TaskWindowLaunch::CompletedResume(completed));
                                }
                                if events.send(AgentClientEvent::UiReady(launches)).await.is_err() {
                                    break;
                                }
                                continue;
                            }
                            if let Some(active) = load.as_mut().filter(|active| active.request == Some(id)) {
                                active.request = None;
                                let accepted = serde_json::from_value::<TablePage>(success.result)
                                    .map_err(|error| {
                                        log::warn!("malformed table page: {error}");
                                    })
                                    .and_then(|page| {
                                        if page.section == fluxdown_protocol::TableSection::Tasks {
                                            active.tasks_sampled_through =
                                                active.tasks_sampled_through.max(page.sequence);
                                        }
                                        active.sync.accept(page).map_err(|error| {
                                            log::warn!("table page rejected: {error:?}");
                                        })
                                    });
                                if accepted.is_err()
                                    || advance_load(&mut socket, &mut load, &mut next_id, &mut cursor, events, &mut preference_writes).await.is_err()
                                {
                                    break;
                                }
                                continue;
                            }
                            preference_writes.settle(id, Some(&success.result));
                            if let Some(command) = pending.remove(&id) {
                                command.finish(Ok(success.result));
                            }
                        }
                    }
                    RpcResponse::Failure(failure) => {
                        if failure.id.is_none() {
                            // No request can own this response. Resolve in-flight writes as interrupted.
                            break;
                        }
                        let refresh_rejection = failure.error.data.as_ref().is_some_and(|data| {
                            data.reason == Some(ErrorReason::RpcCapabilitiesRefreshing)
                        });
                        if refresh_rejection && !refreshing_capabilities {
                            refreshing_capabilities = true;
                            if let Some(active) = load.take()
                                && owns_capture_launches
                            {
                                recover_capture_launches(active.sync, &mut cursor, events).await;
                            }
                        }
                        if let Some(RequestId::Integer(id)) = failure.id {
                            if id == UI_READY_ID && ui_ready_deadline.take().is_some() {
                                if refreshing_capabilities { continue; }
                                break;
                            }
                            if load.as_ref().is_some_and(|active| active.request == Some(id)) {
                                log::warn!("table page request failed: {:?}", failure.error.data.as_ref().map(|data| data.code));
                                break;
                            }
                            preference_writes.settle(id, None);
                            if let Some(mut command) = pending.remove(&id) {
                                if refresh_rejection {
                                    submissions
                                        .capture_receipts_to_reconcile
                                        .extend(command.capture_id.take());
                                }
                                let error = if command.dispatch {
                                    dispatch_rpc_error(failure.error)
                                } else if command.record_flv {
                                    recording_rpc_error(failure.error)
                                } else if failure.error.code
                                    == fluxdown_protocol::METHOD_NOT_FOUND_CODE
                                {
                                    RpcErrorData::new(ApplicationErrorCode::Unsupported, false)
                                } else {
                                    failure.error.data.unwrap_or_else(internal_error)
                                };
                                command.finish(Err(error));
                            }
                        }
                    }
                }
            }
        }
    }
    // A ready connection may already be reloading tables when it is asked to
    // reconnect. Its flushed launch events are not part of the next snapshot.
    if refreshing_capabilities
        && owns_capture_launches
        && let Some(active) = load
    {
        recover_capture_launches(active.sync, &mut cursor, events).await;
    }
    for (_, mut command) in pending {
        submissions
            .capture_receipts_to_reconcile
            .extend(command.capture_id.take());
        command.disconnected();
    }
    end
}

async fn recover_capture_launches(
    sync: TableSync,
    cursor: &mut (String, u64),
    events: &mpsc::Sender<AgentClientEvent>,
) {
    for frame in sync.into_parts().backlog {
        if !recover_capture_frame(frame, cursor, events).await {
            break;
        }
    }
}

async fn recover_capture_frame(
    frame: EventFrame,
    cursor: &mut (String, u64),
    events: &mpsc::Sender<AgentClientEvent>,
) -> bool {
    match judge_frame(&cursor.0, cursor.1, &frame) {
        FrameVerdict::Skip => return true,
        FrameVerdict::Resync => return false,
        FrameVerdict::Accept => cursor.1 = frame.sequence,
    }
    let event = match frame.event {
        ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) if ids.len() == 1 => {
            AgentClientEvent::CaptureLaunches(
                ids.into_iter().map(TaskWindowLaunch::Started).collect(),
            )
        }
        ServiceEvent::Agent(AgentEvent::CaptureTasksResumed(ids)) if ids.len() == 1 => {
            AgentClientEvent::CaptureLaunches(
                ids.into_iter().map(TaskWindowLaunch::Resumed).collect(),
            )
        }
        _ => return true,
    };
    events.send(event).await.is_ok()
}

async fn send_command(
    socket: &mut Socket,
    pending: &mut HashMap<i64, PendingCommand>,
    preference_writes: &mut PreferenceWrites,
    id: i64,
    command: ClientCommand,
    admission: Option<tokio::sync::OwnedMutexGuard<()>>,
    submissions: (&Arc<crate::downloads_port::SubmissionGate>, bool),
) -> Result<(), ()> {
    if command.ack.is_closed() {
        // Dropped callers must not send an unsent command, gated or otherwise.
        log::debug!("skipping cancelled unsent command {}", command.method);
        return Ok(());
    }
    let (gate, capture_batch) = submissions;
    let confirmation = command.capture_confirmation();
    let capture_id = confirmation
        .and_then(|params| params.get("transactionId")?.as_str())
        .map(str::to_owned);
    let interrupt = admission.is_some() && command.submission == SubmissionKind::InterruptOnUnknown;
    let source = if !interrupt {
        None
    } else if let Some(params) = confirmation {
        params["request"]["url"].as_str().map(str::to_owned)
    } else if command.method == method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE {
        command
            .params
            .as_ref()
            .and_then(|params| params["path"].as_str())
            .map(str::to_owned)
    } else {
        None
    };
    let silent_link_submit = command.method == method::AGENT_CAPTURE_SUBMIT
        && command
            .params
            .as_ref()
            .and_then(|params| params["silent"].as_bool())
            == Some(true);
    let legacy_capture_receipt = !capture_batch
        && (command.method == method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE || silent_link_submit);
    let unreceipted_wrapper = silent_link_submit
        && interrupt
        && command.params.as_ref().is_some_and(|params| {
            params.get("items").is_none()
                && params["request"]["url"]
                    .as_str()
                    .is_some_and(|url| batch_urls(url).nth(1).is_some())
        });
    let dispatch = method::dispatch_task_id_pointer(&command.method).is_some();
    let torrent_import = command.method == method::DAEMON_TASK_CREATE_FROM_TORRENT;
    let request = RpcRequest::new(RequestId::Integer(id), command.method, command.params);
    let text = match serde_json::to_string(&request) {
        Ok(text) => text,
        Err(error) => {
            log::error!("could not encode agent command: {error}");
            let mut data = internal_error().with_reason(ErrorReason::RpcRequestNotSubmitted);
            if dispatch {
                data = data.confirm_dispatch_rejection();
            }
            if command.ack.send(CaptureReply::Rpc(Err(data))).is_err() {
                log::trace!("agent request response receiver already released");
            }
            return Ok(());
        }
    };
    if let Some(boundary) = command.capture_boundary
        && !boundary.try_claim()
    {
        // Cancellation won before transmission, even if this command had
        // already left the admission queue. No acceptance frame may follow.
        return Ok(());
    }
    preference_writes.stage(id, &request.method, request.params.as_ref());
    let admission = admission.map(|guard| SubmissionAdmission {
        _guard: guard,
        interrupt_on_drop: interrupt.then(|| SubmissionInterruption {
            gate: Arc::clone(gate),
            source,
        }),
    });
    pending.insert(
        id,
        PendingCommand {
            ack: command.ack,
            capture_id,
            dispatch,
            record_flv: request.method == method::DAEMON_TASK_RECORD_FLV,
            torrent_import,
            legacy_capture_receipt,
            unreceipted_wrapper,
            admission,
        },
    );
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|error| {
            log::debug!("agent command send failed: {error}");
        })
}

async fn table_load_timeout(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// 把缓冲帧按序回放给会话（`judge_frame` 以 `cursor` 判定）。回放中遇到要求重载表的帧：应用它，
/// 其后的帧作为新一轮载入的缓冲，返回新一轮载入。
async fn replay(
    frames: Vec<EventFrame>,
    cursor: &mut (String, u64),
    events: &mpsc::Sender<AgentClientEvent>,
    preference_writes: &mut PreferenceWrites,
) -> Result<Option<TableLoad>, ()> {
    let mut frames = frames.into_iter();
    while let Some(mut frame) = frames.next() {
        preference_writes.overlay_frame(&mut frame);
        let reload = frame.event.table_reload_totals();
        let accepted = forward_event(frame, cursor, events).await?;
        let Some((tasks, queue)) = reload.filter(|_| accepted) else {
            continue;
        };
        let Some(mut sync) = TableSync::new(cursor.0.clone(), cursor.1, tasks, queue) else {
            continue;
        };
        for rest in frames {
            sync.push_frame(rest).map_err(|error| {
                log::warn!("table load backlog rejected a replayed frame: {error:?}");
            })?;
        }
        return Ok(Some(TableLoad::new(sync)));
    }
    Ok(None)
}

/// 推进分页载入：有下一页就发请求并返回（页应答由连接循环路由回来）；全部页到齐则通知会话
/// 装入表并回放缓冲帧，回放中遇到新的重载帧则继续新一轮。
async fn advance_load(
    socket: &mut Socket,
    load: &mut Option<TableLoad>,
    next_id: &mut i64,
    cursor: &mut (String, u64),
    events: &mpsc::Sender<AgentClientEvent>,
    preference_writes: &mut PreferenceWrites,
) -> Result<(), ()> {
    while let Some(mut current) = load.take() {
        if let Some(params) = current.sync.next_request() {
            let id = *next_id;
            *next_id = next_id.saturating_add(1);
            let params = serde_json::to_value(&params).map_err(|error| {
                log::error!("could not encode table page params: {error}");
            })?;
            let request = RpcRequest::new(
                RequestId::Integer(id),
                method::SYSTEM_TASK_PAGE,
                Some(params),
            );
            let text = serde_json::to_string(&request).map_err(|error| {
                log::error!("could not encode table page request: {error}");
            })?;
            socket
                .send(Message::Text(text.into()))
                .await
                .map_err(|error| {
                    log::debug!("table page request send failed: {error}");
                })?;
            current.request = Some(id);
            current.deadline = tokio::time::Instant::now() + TABLE_PAGE_TIMEOUT;
            *load = Some(current);
            return Ok(());
        }
        let epoch = current.sync.epoch().to_owned();
        let sequence = current.sync.base_sequence();
        let loaded = current.sync.into_parts();
        events
            .send(AgentClientEvent::TablesLoaded(Box::new(TablesLoaded {
                epoch,
                sequence,
                tasks_sampled_through: current.tasks_sampled_through,
                tasks: loaded.tasks,
                queue: loaded.queue,
            })))
            .await
            .map_err(|_| ())?;
        *load = replay(loaded.backlog, cursor, events, preference_writes).await?;
    }
    Ok(())
}

/// 把一帧交给会话；返回帧是否被接受（旧帧 / 已被快照覆盖的帧返回 `false`）。
async fn forward_event(
    frame: EventFrame,
    cursor: &mut (String, u64),
    events: &mpsc::Sender<AgentClientEvent>,
) -> Result<bool, ()> {
    match judge_frame(&cursor.0, cursor.1, &frame) {
        FrameVerdict::Skip => return Ok(false),
        FrameVerdict::Resync => return Err(()),
        FrameVerdict::Accept => cursor.1 = frame.sequence,
    }
    events
        .send(AgentClientEvent::Event(Box::new(frame)))
        .await
        .map(|()| true)
        .map_err(|_| ())
}

async fn call_on_socket(
    socket: &mut Socket,
    id: i64,
    method_name: &str,
    params: Option<Value>,
    buffered: &mut Vec<EventFrame>,
) -> Result<Value, ConnectError> {
    let request = RpcRequest::new(RequestId::Integer(id), method_name, params);
    let text = serde_json::to_string(&request)
        .map_err(|error| ConnectError::Transient(format!("encode {method_name}: {error}")))?;
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|error| ConnectError::Transient(format!("send {method_name}: {error}")))?;
    while let Some(message) = socket.next().await {
        let message = message
            .map_err(|error| ConnectError::Transient(format!("receive {method_name}: {error}")))?;
        let Message::Text(text) = message else {
            continue;
        };
        if let Ok(notification) = serde_json::from_str::<RpcNotification>(&text)
            && notification.method == method::SERVICE_EVENT
        {
            let Some(params) = notification.params else {
                return Err(ConnectError::Fatal(protocol_error()));
            };
            let frame = serde_json::from_value::<EventFrame>(params)
                .map_err(|_| ConnectError::Fatal(protocol_error()))?;
            if buffered.len() >= HANDSHAKE_EVENT_BUFFER_LIMIT {
                return Err(ConnectError::Transient(format!(
                    "event backlog overflow during {method_name}"
                )));
            }
            buffered.push(frame);
            continue;
        }
        let response = serde_json::from_str::<RpcResponse>(&text).map_err(|_| {
            ConnectError::Transient(format!("unexpected frame during {method_name}"))
        })?;
        match response {
            RpcResponse::Success(success) if success.id == RequestId::Integer(id) => {
                return Ok(success.result);
            }
            RpcResponse::Failure(failure) if failure.id == Some(RequestId::Integer(id)) => {
                return Err(ConnectError::Fatal(
                    failure.error.data.unwrap_or_else(internal_error),
                ));
            }
            _ => {}
        }
    }
    Err(ConnectError::Transient(format!(
        "connection closed during {method_name}"
    )))
}

/// 401 不致命：每次连接都重读 bearer，读完仍被拒说明监听者不是本用户的 agent，交给重连循环
/// 拉起本用户的 agent（它会回退到系统分配端口并重新发布端点）。
fn classify_connect_error(error: tokio_tungstenite::tungstenite::Error) -> ConnectError {
    use tokio_tungstenite::tungstenite::Error;
    use tokio_tungstenite::tungstenite::error::ProtocolError;
    use tokio_tungstenite::tungstenite::http::StatusCode;

    match &error {
        Error::Http(response) if response.status() == StatusCode::UNAUTHORIZED => {
            ConnectError::Unauthorized
        }
        Error::Http(response)
            if response.status().is_success() || response.status() == StatusCode::NOT_FOUND =>
        {
            ConnectError::NotWebSocket(format!("handshake: {error}"))
        }
        Error::Protocol(ProtocolError::WrongHttpVersion) => {
            ConnectError::NotWebSocket(format!("handshake: {error}"))
        }
        _ => ConnectError::Transient(format!("handshake: {error}")),
    }
}

enum ConnectError {
    /// 本机还没有可用 bearer：agent 未启动，或已监听但仍在初始化。
    NoBearer,
    /// 连接 agent 端口被拒：此刻确定无人监听。
    Refused,
    /// TCP 建连在给定时长内未完成：无法确定是否有人监听（杀软 WFP 过滤、高负载、Windows 对
    /// 未监听回环端口约 2s 才返回拒绝）。
    TimedOut(Duration),
    /// 握手被 401 拒绝：监听者不是本用户 / 本数据目录的 agent，或端点文件已陈旧。
    Unauthorized,
    /// 监听者返回普通 HTTP 应答，未提供本机 WebSocket 服务。
    NotWebSocket(String),
    /// 握手 / 传输失败，携带诊断原因。
    Transient(String),
    /// 对端协议版本不兼容：可尝试让旧 agent 退出后由 bootstrap 拉起同级新版本。
    Incompatible,
    /// 对端协议兼容但应用版本旧于本桌面：让它退出，由 bootstrap 拉起同级（同版本）agent。
    Outdated(String),
    Fatal(RpcErrorData),
}

impl ConnectError {
    /// 连接诊断日志用的原因描述。
    fn describe(&self) -> String {
        match self {
            Self::NoBearer => {
                "no bearer token yet (agent not started or still initializing)".to_owned()
            }
            Self::Refused => "connection refused (agent not listening)".to_owned(),
            Self::TimedOut(timeout) => format!(
                "connection attempt timed out after {timeout:?} (agent not accepting loopback connections yet)"
            ),
            Self::Unauthorized => {
                "agent rejected the bearer token (listener is not this user's agent, or the endpoint is stale)"
                    .to_owned()
            }
            Self::NotWebSocket(reason) | Self::Transient(reason) => reason.clone(),
            Self::Incompatible => "incompatible protocol version".to_owned(),
            Self::Outdated(version) => format!("agent v{version} is older than this desktop"),
            Self::Fatal(error) => format!("fatal: {:?}", error.code),
        }
    }
}

fn validate_url(url: &str) -> Result<(), AgentClientError> {
    crate::agent_endpoint::socket_target(url)
        .map(|_| ())
        .map_err(|error| AgentClientError::Configuration(error.to_string()))
}

fn unavailable_error() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
}

fn reply_lost_error() -> RpcErrorData {
    unavailable_error().with_reason(ErrorReason::RpcReplyLost)
}

fn internal_error() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::Internal, false)
}

/// Older agents can reject the method themselves, or relay an older daemon's
/// application-level refusal. Keep the two cases distinct for diagnostics.
fn recording_rpc_error(error: fluxdown_protocol::RpcErrorObject) -> RpcErrorData {
    let mut data = if error.code == fluxdown_protocol::METHOD_NOT_FOUND_CODE {
        RpcErrorData::new(ApplicationErrorCode::NotFound, false)
    } else {
        let data = error.data.unwrap_or_else(internal_error);
        if data.code != ApplicationErrorCode::Unsupported {
            return data;
        }
        data
    };
    data.field = Some(method::DAEMON_TASK_RECORD_FLV.to_owned());
    data
}

fn dispatch_rpc_error(error: fluxdown_protocol::RpcErrorObject) -> RpcErrorData {
    if error.is_dispatch_delivery_uncertain() {
        RpcErrorData::dispatch_delivery_uncertain()
    } else {
        error.data.unwrap_or_else(|| {
            RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
                .confirm_dispatch_rejection()
        })
    }
}

fn protocol_error() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::ProtocolIncompatible, false)
}

#[derive(Debug, thiserror::Error)]
pub enum AgentClientError {
    #[error("agent client configuration is invalid: {0}")]
    Configuration(String),
    #[error("could not create agent client runtime: {0}")]
    Runtime(std::io::Error),
}

#[cfg(test)]
mod delivery_tests {
    use serde_json::{Value, json};

    use super::{CaptureReply, decode_reply, method, reply_lost_error};

    #[test]
    fn dispatch_requires_a_usable_task_receipt() {
        let receipt = method::dispatch_task_id_pointer(method::AGENT_REMOTE_DISPATCH);
        for value in [json!({"task": {}}), json!({"task": {"id": " "}})] {
            let error = decode_reply::<Value>(CaptureReply::Rpc(Ok(value)), receipt)
                .expect_err("missing or empty task ID");
            assert!(error.is_dispatch_delivery_uncertain());
        }
        let value = json!({"task": {"id": "r1"}});
        let error = decode_reply::<String>(CaptureReply::Rpc(Ok(value)), receipt)
            .expect_err("invalid reply shape");
        assert!(error.is_dispatch_delivery_uncertain());
        let error = decode_reply::<Value>(CaptureReply::Rpc(Err(reply_lost_error())), receipt)
            .expect_err("lost dispatch reply");
        assert_eq!(
            error.reason,
            Some(fluxdown_protocol::ErrorReason::DispatchDeliveryUncertain)
        );
    }
}

#[cfg(test)]
#[path = "agent_client_submission_tests.rs"]
mod submission_tests;

#[cfg(test)]
pub(crate) fn detached_test_client(runtime: &Arc<tokio::runtime::Runtime>) -> Arc<AgentClient> {
    submission_tests::test_client(runtime).0
}

#[cfg(test)]
#[path = "agent_client_connect_tests.rs"]
mod connect_tests;

#[cfg(test)]
#[path = "agent_client_plugin_image_tests.rs"]
mod plugin_image_tests;
#[cfg(test)]
#[path = "agent_client_table_tests.rs"]
mod table_tests;
