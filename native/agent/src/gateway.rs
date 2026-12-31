//! agent 官方 UI Gateway：单一 RPC 会话、agent 快照与 daemon 透明转发。

#[cfg(test)]
mod tests;

mod download_diagnostics;
mod ipc;
mod local;
mod restart;
mod session_auth;

pub use ipc::IpcListener;
pub use local::{LocalConnection, LocalEventError};
pub(crate) use session_auth::RpcCredential;
use session_auth::{
    CLOSE_CODE_CREDENTIAL_REVOKED, CLOSE_REASON_CREDENTIAL_REVOKED, SessionContext, wait_changed,
};

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{ConnectInfo, Path as AxumPath, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use fluxdown_protocol::capture_link::{
    SYSTEM_OPEN_BATCH_LIMIT, batch_urls, system_open_link_count,
};
use fluxdown_protocol::error::RSS_IMAGE_PROXY_UNVERIFIABLE_HEADER;
use fluxdown_protocol::method;
use fluxdown_protocol::{
    ApplicationErrorCode, CLOSE_REASON_CAPABILITIES_CHANGED, ClientHello, ErrorReason, EventFrame,
    RpcErrorData, RpcErrorObject, RpcRequest, RpcResponse, ServiceHello, ServiceRole,
    validate_first_request,
};
use futures_util::StreamExt;
use reqwest::Method;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::api_host::AgentApiHost;
use crate::assistant::{AssistantError, AssistantService};
use crate::capture::{
    BlobError, BlobKind, CaptureError, CaptureOrigin, CaptureService, DaemonBlobClient,
    capture_deadline,
};
use crate::cloud::{CloudApi, CloudAuthService, CloudError};
use crate::cloud_notify::CloudNotifyService;
use crate::daemon_client::DaemonClient;
use crate::diagnostics::{DiagnosticsError, DiagnosticsService};
use crate::event_hub::AgentEventHub;
use crate::event_pump::{
    EventPump, MAX_PENDING_FRAMES, OUTBOX_CAPACITY, WriterMessage, finish_writer, run_writer,
};
use crate::game_mode::GameModeService;
use crate::lifecycle::Lifecycle;
use crate::link::LinkService;
use crate::platform::PlatformError;
use crate::power::PowerService;
use crate::private_plugin::PrivatePluginService;
use crate::remote::{RemoteError, RemoteTaskService};
use crate::server_mode::{AuthThrottle, ServerHandle};
use crate::shell::{DesktopLaunchGate, ShellState, TaskWindowOwner};
use crate::sync::SyncService;
use crate::update::{UpdateError, UpdateService};

/// 网关依赖的本机外壳服务：UI 在线计数 / 驻留、完成后关机、进程生命周期、系统通知。
pub struct GatewayShell {
    pub shell: Arc<ShellState>,
    pub power: Arc<PowerService>,
    pub game_mode: Arc<GameModeService>,
    pub lifecycle: Arc<Lifecycle>,
    pub notifier: Arc<crate::notification::Notifier>,
}

pub struct GatewayService {
    daemon: Arc<DaemonClient>,
    events: AgentEventHub,
    auth: Arc<CloudAuthService>,
    cloud: Arc<CloudApi>,
    sync: Arc<SyncService>,
    remote: Arc<RemoteTaskService>,
    notify: Arc<CloudNotifyService>,
    /// AI 助手；嵌入式宿主不装配（`agent.assistant.*` 返回 Unsupported）。
    assistant: Option<Arc<AssistantService>>,
    capture: Arc<CaptureService>,
    blobs: Arc<DaemonBlobClient>,
    private_plugins: PrivatePluginService,
    diagnostics: Arc<DiagnosticsService>,
    update: Arc<UpdateService>,
    state: Arc<tokio::sync::Mutex<crate::state::AgentState>>,
    store: Arc<crate::state::StateStore>,
    api_switches: Arc<fluxdown_api::server::ApiRuntimeSwitches>,
    api_token: fluxdown_api::auth::TokenCell,
    hello: ServiceHello,
    open_associations: crate::open_association::OpenAssociationGuard,
    local: GatewayShell,
    server_mode: bool,
    logging_dir: Option<std::path::PathBuf>,
    /// 嵌入宿主：`exportLogs` 的目标路径由同进程 App 给出（应用沙盒内），server 模式下仍放行。
    local_log_export: bool,
    link: Option<Arc<LinkService>>,
    /// FluxCloud 离线下载（`agent.offline.*`）；未装配的宿主（嵌入式移动端）返回 Unsupported，
    /// 也不宣告 `agent.offline` 能力。
    offline: Option<Arc<crate::offline::OfflineService>>,
    /// 社区加速（`agent.community.*`）；没有数据面的宿主返回 Unsupported，也不宣告能力。
    community: Option<Arc<crate::community::CommunityService>>,
    /// 官方 / 社区嗅探规则缓存（`agent.sniffRules.query`），与 NMH 共用一份。
    sniff_rules: Option<Arc<crate::sniff_rules::SniffRuleStore>>,
    /// 访问密钥被改时递增：以旧密钥认证的 `/rpc` 会话据此重新校验，失效即断开。
    access_key_epoch: tokio::sync::watch::Sender<u64>,
    gateway_patch_lock: tokio::sync::Mutex<()>,
    listener_control: restart::GatewayControl,
}

impl GatewayService {
    #[allow(
        clippy::too_many_arguments,
        reason = "gateway composition requires each state owner explicitly"
    )]
    #[must_use]
    pub fn new(
        daemon: Arc<DaemonClient>,
        events: AgentEventHub,
        auth: Arc<CloudAuthService>,
        cloud: Arc<CloudApi>,
        sync: Arc<SyncService>,
        remote: Arc<RemoteTaskService>,
        notify: Arc<CloudNotifyService>,
        capture: Arc<CaptureService>,
        blobs: Arc<DaemonBlobClient>,
        diagnostics: Arc<DiagnosticsService>,
        update: Arc<UpdateService>,
        state: Arc<tokio::sync::Mutex<crate::state::AgentState>>,
        store: Arc<crate::state::StateStore>,
        api_switches: Arc<fluxdown_api::server::ApiRuntimeSwitches>,
        api_token: fluxdown_api::auth::TokenCell,
        local: GatewayShell,
    ) -> Self {
        let open_associations = crate::open_association::OpenAssociationGuard::new(
            events.clone(),
            Arc::clone(&local.notifier),
        );
        let private_plugins =
            PrivatePluginService::new(Arc::clone(&cloud), Arc::clone(&daemon), Arc::clone(&blobs));
        // 云同步的集合对账用:私有来源插件走与「安装私有插件」同一条路径;自动安装插件后发本机通知。
        sync.attach_private_plugins(PrivatePluginService::new(
            Arc::clone(&cloud),
            Arc::clone(&daemon),
            Arc::clone(&blobs),
        ));
        sync.attach_notifier(Arc::clone(&local.notifier));
        Self {
            daemon,
            events,
            auth,
            cloud,
            sync,
            remote,
            notify,
            assistant: None,
            capture,
            blobs,
            private_plugins,
            diagnostics,
            update,
            state,
            store,
            api_switches,
            api_token,
            hello: crate::service_hello(
                Uuid::new_v4().to_string(),
                vec![
                    method::CAPABILITY_AGENT_GATEWAY.to_owned(),
                    method::CAPABILITY_AGENT_DOWNLOAD_DIAGNOSTICS.to_owned(),
                    method::CAPABILITY_AGENT_AUTH.to_owned(),
                    method::CAPABILITY_AGENT_SYNC.to_owned(),
                    method::CAPABILITY_AGENT_REMOTE_TASKS.to_owned(),
                    method::CAPABILITY_AGENT_REMOTE_BATCH.to_owned(),
                    method::CAPABILITY_AGENT_BILLING.to_owned(),
                    method::CAPABILITY_AGENT_REFERRALS.to_owned(),
                    method::CAPABILITY_AGENT_EXTERNAL_CAPTURE.to_owned(),
                ],
            ),
            open_associations,
            local,
            server_mode: false,
            logging_dir: None,
            local_log_export: false,
            link: None,
            offline: None,
            community: None,
            sniff_rules: None,
            access_key_epoch: tokio::sync::watch::Sender::new(0),
            gateway_patch_lock: tokio::sync::Mutex::new(()),
            listener_control: restart::GatewayControl::new(),
        }
    }

    /// server 模式：桌面平台操作、宿主诊断修复与路径日志导出返回 Unsupported，令牌遵循访问密钥策略。
    #[must_use]
    pub fn with_server_mode(mut self, enabled: bool) -> Self {
        self.server_mode = enabled;
        self
    }

    pub(crate) fn with_logging_dir(mut self, path: std::path::PathBuf) -> Self {
        self.logging_dir = Some(path);
        self
    }

    /// 嵌入宿主（移动端进程内 agent）：只有同进程 App 能调用，放行写入 App 自选路径的日志导出。
    #[must_use]
    pub fn with_local_log_export(mut self) -> Self {
        self.local_log_export = true;
        self
    }

    /// 装配局域网直连服务（`agent.link.*`）。只有直连服务存在时才下发 `agent.deviceLink` 能力，
    /// 客户端据此显示 / 隐藏直连入口（嵌入式移动宿主不带直连服务，不会宣告它）。
    #[must_use]
    pub fn with_link(mut self, link: Arc<LinkService>) -> Self {
        self.link = Some(link);
        let capability = method::CAPABILITY_AGENT_DEVICE_LINK.to_owned();
        if !self.hello.capabilities.contains(&capability) {
            self.hello.capabilities.push(capability);
        }
        self
    }

    /// 装配离线下载服务（`agent.offline.*`），并宣告 `agent.offline` 能力。
    #[must_use]
    pub(crate) fn with_offline(mut self, offline: Arc<crate::offline::OfflineService>) -> Self {
        self.offline = Some(offline);
        let capability = method::CAPABILITY_AGENT_OFFLINE.to_owned();
        if !self.hello.capabilities.contains(&capability) {
            self.hello.capabilities.push(capability);
        }
        self
    }

    /// 装配社区加速（`agent.community.*`），并宣告 `agent.community` 能力。
    #[must_use]
    pub(crate) fn with_community(
        mut self,
        community: Arc<crate::community::CommunityService>,
    ) -> Self {
        self.community = Some(community);
        let capability = method::CAPABILITY_AGENT_COMMUNITY.to_owned();
        if !self.hello.capabilities.contains(&capability) {
            self.hello.capabilities.push(capability);
        }
        self
    }

    /// 装配嗅探规则缓存（`agent.sniffRules.query`）。
    #[must_use]
    pub(crate) fn with_sniff_rules(
        mut self,
        store: Arc<crate::sniff_rules::SniffRuleStore>,
    ) -> Self {
        self.sniff_rules = Some(store);
        self
    }

    fn community(&self) -> Result<&Arc<crate::community::CommunityService>, RpcErrorData> {
        self.community
            .as_ref()
            .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::Unsupported, false))
    }

    fn offline(&self) -> Result<&Arc<crate::offline::OfflineService>, RpcErrorData> {
        self.offline
            .as_ref()
            .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::Unsupported, false))
    }

    /// 装配 AI 助手（`agent.assistant.*`）。
    #[must_use]
    pub(crate) fn with_assistant(mut self, assistant: Arc<AssistantService>) -> Self {
        self.assistant = Some(assistant);
        self
    }

    fn assistant(&self) -> Result<&Arc<AssistantService>, RpcErrorData> {
        self.assistant
            .as_ref()
            .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::Unsupported, false))
    }

    /// 构造 RPC 响应，并把连接级上下文（「本机来源」判定、会话凭据）透传给 [`Self::dispatch_with`]。
    async fn call_with(&self, session: &SessionContext, request: RpcRequest) -> RpcResponse {
        let id = request.id.clone();
        match self.dispatch_with(request, session).await {
            Ok(value) => RpcResponse::success(id, value),
            Err(data) => {
                RpcResponse::failure(id, RpcErrorObject::application("agent RPC failed", data))
            }
        }
    }

    pub(crate) fn notify_system_open_issue(&self, key: &'static str) {
        let locale = self
            .events
            .inspect(crate::background_effects::locale_preference);
        let body = crate::notification::NoticeText.text(key, locale.as_deref());
        let notifier = Arc::clone(&self.local.notifier);
        tokio::task::spawn_blocking(move || notifier.show("FluxDown", &body));
    }

    /// agent 内部组件（托盘、剪贴板监听）复用与 UI 相同的 RPC 分发入口。
    pub async fn dispatch_local(
        &self,
        method_name: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        self.dispatch(RpcRequest::new(
            fluxdown_protocol::RequestId::String("agent-local".to_owned()),
            method_name,
            Some(params),
        ))
        .await
    }

    /// Only the assistant's confirmed measurement tool calls this typed internal
    /// route. All gateway RPC sessions (including dispatch_local) still refuse
    /// direct measurement requests.
    pub(crate) async fn measure_routes_for_assistant(
        &self,
        params: fluxdown_protocol::NetMeasureParams,
    ) -> Result<fluxdown_protocol::NetMeasureResultDto, RpcErrorData> {
        self.daemon
            .call(method::DAEMON_NET_MEASURE_ROUTES, Some(params))
            .await
    }

    pub(crate) fn notify_system_open_batch_issues(&self, not_added: u64, unknown: bool) {
        let locale = self
            .events
            .inspect(crate::background_effects::locale_preference);
        let text = |key| crate::notification::NoticeText.text(key, locale.as_deref());
        let title = text("newDownload");
        let mut body = String::new();
        if not_added != 0 {
            body = text("quietBatchNotAdded").replace("{count}", &not_added.to_string());
        }
        if unknown {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(&text("captureBatchResultUnknown"));
        }
        let notifier = Arc::clone(&self.local.notifier);
        tokio::task::spawn_blocking(move || notifier.show(&title, &body));
    }

    /// agent 内部调用方（托盘、剪贴板监听、NMH）的入口：桌面宿主里它们就是本机，可用桌面集成；
    /// server 模式沿用「默认不放行」。
    async fn dispatch(&self, request: RpcRequest) -> Result<serde_json::Value, RpcErrorData> {
        self.dispatch_with(request, &SessionContext::local(!self.server_mode))
            .await
    }

    /// 与 [`Self::dispatch`] 相同，但带连接级上下文。
    ///
    /// `session.allow_local_platform` 是建连时对整条连接的一次判定：桌面宿主的 `agent.token` 与进程内
    /// 连接为 `true`；server 模式由 `ServerHandle::local_platform_permitted` 决定——TCP 对端、整条转发链与所有
    /// `Host` / `Origin` / `X-Forwarded-Host` / `Forwarded` authority 都是字面本机，或运维显式
    /// 设置 `FLUXDOWN_ALLOW_LOCAL_PLATFORM`。即使为 `true`，server 模式也只放行
    /// [`local_platform_method_allowed`] 中的打开 / 定位任务产物，其余 `agent.platform.*` 仍
    /// 返回 `Unsupported`。设备控制凭据会话（局域网配对的手机）恒为 `false`：桌面模式下同样拒绝
    /// 全部 `agent.platform.*`，远程设备不能触发主机本地的平台能力。
    async fn dispatch_with(
        &self,
        request: RpcRequest,
        session: &SessionContext,
    ) -> Result<serde_json::Value, RpcErrorData> {
        // 桌面专属集成（打开 / 定位文件、开机自启、文件与协议关联）在 headless 宿主不存在；
        // 唯一例外是本机来源连接的「打开 / 定位任务产物」。桌面宿主只拒绝非本机来源的连接
        // （设备控制凭据会话）。
        // `agent.sound.preview` 同属本机平台能力（在本机扬声器发声）：与 `agent.platform.*` 同一套准入。
        if request.method.starts_with("agent.platform.")
            || request.method == method::AGENT_SOUND_PREVIEW
        {
            let permitted = if self.server_mode {
                session.allow_local_platform && local_platform_method_allowed(&request.method)
            } else {
                session.allow_local_platform
            };
            if !permitted {
                return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
            }
        }
        if self.server_mode && server_mode_denies(&request, self.local_log_export) {
            return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
        }
        if internal_daemon_method(&request.method) {
            return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
        }
        match request.method.as_str() {
            method::SYSTEM_PING => Ok(serde_json::json!({ "ok": true })),
            // 线上快照只带头；任务表与队列位置表经 `system.taskPage` 分页（协议 `table_sync`）。
            method::SYSTEM_SNAPSHOT => serde_json::to_value(self.events.wire_snapshot())
                .map_err(|error| internal_error("system snapshot", error)),
            method::SYSTEM_TASK_PAGE => {
                let params = parse_params::<fluxdown_protocol::TablePageParams>(request.params)?;
                let page = self.events.task_page(&params).map_err(|_| {
                    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false);
                    data.field = Some("cursor".to_owned());
                    data
                })?;
                serde_json::to_value(page)
                    .map_err(|error| internal_error("system task page", error))
            }
            method::SYSTEM_SHUTDOWN => {
                self.local.lifecycle.request_quit();
                Ok(serde_json::json!({ "ok": true }))
            }
            method::AGENT_POWER_ARM => {
                let params = parse_params::<fluxdown_protocol::PowerArmParams>(request.params)?;
                let armed = if let Some(condition) = params.low_speed {
                    self.local.power.arm_low_speed(condition, params.action)
                } else {
                    self.local.power.arm(
                        std::time::Duration::from_secs(params.delay_secs),
                        params.action,
                    )
                };
                Ok(serde_json::json!({ "armed": armed }))
            }
            method::AGENT_POWER_DISARM => {
                self.local.power.disarm();
                Ok(serde_json::json!({ "ok": true }))
            }
            method::AGENT_GAME_MODE_SET_MANUAL => {
                let params =
                    parse_params::<fluxdown_protocol::GameModeSetManualParams>(request.params)?;
                let status = self.local.game_mode.set_manual(params.active);
                serde_json::to_value(status)
                    .map_err(|error| internal_error("game mode status", error))
            }
            method::AGENT_SESSION_GET => {
                let session = self.events.inspect(|snapshot| snapshot.session.clone());
                serde_json::to_value(session)
                    .map_err(|error| internal_error("agent session", error))
            }
            method::AGENT_GATEWAY_GET => {
                let gateway = self.events.inspect(|snapshot| snapshot.gateway.clone());
                serde_json::to_value(gateway)
                    .map_err(|error| internal_error("gateway status", error))
            }
            method::AGENT_GATEWAY_PATCH => {
                self.gateway_patch(params_or_empty(request.params), session)
                    .await
            }
            method::AGENT_GATEWAY_REVEAL_TOKEN => {
                let token = self.state.lock().await.gateway_user_token.clone();
                Ok(serde_json::json!({ "userToken": token }))
            }
            method::AGENT_AUTH_LOGIN => {
                cloud_value(self.auth.login(&params_or_empty(request.params)).await)
            }
            method::AGENT_AUTH_LOGIN_VERIFY => cloud_value(
                self.auth
                    .login_verify(&params_or_empty(request.params))
                    .await,
            ),
            method::AGENT_AUTH_REGISTER => {
                cloud_value(self.auth.register(&params_or_empty(request.params)).await)
            }
            method::AGENT_AUTH_REGISTER_VERIFY => cloud_value(
                self.auth
                    .register_verify(&params_or_empty(request.params))
                    .await,
            ),
            method::AGENT_AUTH_SEND_CODE => {
                cloud_value(self.auth.send_code(&params_or_empty(request.params)).await)
            }
            method::AGENT_AUTH_VERIFY_CODE => cloud_value(
                self.auth
                    .verify_code(&params_or_empty(request.params))
                    .await,
            ),
            method::AGENT_AUTH_SEND_PASSWORD_RESET_CODE => cloud_value(
                self.auth
                    .send_password_reset_code(&params_or_empty(request.params))
                    .await,
            ),
            method::AGENT_AUTH_RESET_PASSWORD => cloud_value(
                self.auth
                    .reset_password(&params_or_empty(request.params))
                    .await
                    .map(|()| serde_json::json!({ "ok": true })),
            ),
            method::AGENT_AUTH_LOGOUT => {
                if let Some(community) = &self.community {
                    community.leave().await;
                }
                cloud_value(
                    self.auth
                        .logout()
                        .await
                        .map(|()| serde_json::json!({ "ok": true })),
                )
            }
            method::AGENT_AUTH_REFRESH_PROFILE => {
                self.profile_request(Method::GET, "", None, true).await
            }
            method::AGENT_PROFILE_SEND_EMAIL_CODE => {
                self.profile_request(Method::POST, "/email/code", None, false)
                    .await
            }
            method::AGENT_PROFILE_SEND_NEW_EMAIL_CODE => {
                self.profile_request(
                    Method::POST,
                    "/email/code/new",
                    Some(params_or_empty(request.params)),
                    false,
                )
                .await
            }
            method::AGENT_PROFILE_CHANGE_EMAIL => {
                self.profile_request(
                    Method::POST,
                    "/email",
                    Some(params_or_empty(request.params)),
                    true,
                )
                .await
            }
            method::AGENT_PROFILE_SEND_PASSWORD_CODE => {
                self.profile_request(Method::POST, "/password/code", None, false)
                    .await
            }
            method::AGENT_PROFILE_CHANGE_PASSWORD => {
                self.profile_request(
                    Method::POST,
                    "/password",
                    Some(params_or_empty(request.params)),
                    true,
                )
                .await
            }
            method::AGENT_PROFILE_SEND_DELETE_CODE => {
                self.profile_request(Method::POST, "/delete/code", None, false)
                    .await
            }
            method::AGENT_PROFILE_DELETE_ACCOUNT => {
                self.delete_account(params_or_empty(request.params)).await
            }
            method::AGENT_PROFILE_RANDOM_ORIGIN_ID => {
                self.profile_request(Method::GET, "/origin-id/random", None, false)
                    .await
            }
            method::AGENT_PROFILE_CHECK_ORIGIN_ID => {
                let params = params_or_empty(request.params);
                match required_i64(&params, "value") {
                    Ok(value) => {
                        self.profile_request(
                            Method::GET,
                            &format!("/origin-id/check?value={value}"),
                            None,
                            false,
                        )
                        .await
                    }
                    Err(error) => Err(error),
                }
            }
            method::AGENT_PROFILE_CHANGE_ORIGIN_ID => {
                self.profile_request(
                    Method::PUT,
                    "/origin-id",
                    Some(params_or_empty(request.params)),
                    true,
                )
                .await
            }
            method::AGENT_PROFILE_CHANGE_NICKNAME => {
                self.profile_request(
                    Method::PUT,
                    "/nickname",
                    Some(params_or_empty(request.params)),
                    true,
                )
                .await
            }
            method::AGENT_PROFILE_SET_AVATAR => self.set_avatar(request.params).await,
            method::AGENT_PROFILE_CLEAR_AVATAR => self.clear_avatar().await,
            method::AGENT_DEVICE_LIST => self.device_list().await,
            method::AGENT_REMOTE_RECONNECT => {
                if !self.cloud.is_authenticated().await {
                    return Err(RpcErrorData::new(
                        fluxdown_protocol::ApplicationErrorCode::Unauthorized,
                        false,
                    ));
                }
                self.remote.request_reconnect();
                Ok(serde_json::json!({"accepted": true}))
            }
            method::AGENT_DEVICE_RENAME => {
                self.device_rename(params_or_empty(request.params)).await
            }
            method::AGENT_DEVICE_DELETE => {
                self.device_delete(params_or_empty(request.params)).await
            }
            method::AGENT_DEVICE_DISCONNECT => {
                self.device_disconnect(params_or_empty(request.params))
                    .await
            }
            method::AGENT_PLAN_LIST => cloud_value(self.cloud.plans().await),
            method::AGENT_ORDER_CREATE => cloud_value(
                self.cloud
                    .create_order(&params_or_empty(request.params))
                    .await,
            ),
            method::AGENT_ORDER_GET => self.order_get(params_or_empty(request.params)).await,
            method::AGENT_ORDER_LIST => cloud_value(self.cloud.orders().await),
            method::AGENT_PLUGIN_FAVORITE_LIST => cloud_value(self.cloud.plugin_favorites().await),
            method::AGENT_PLUGIN_FAVORITE_SET => {
                let request =
                    parse_params::<fluxdown_protocol::PluginFavoriteSetRequest>(request.params)?;
                cloud_value(self.cloud.set_plugin_favorite(request).await)
            }
            method::AGENT_PRIVATE_PLUGIN_LIST => {
                self.private_plugins.list().await.and_then(to_value)
            }
            method::AGENT_PRIVATE_PLUGIN_INSTALL => {
                let request =
                    parse_params::<fluxdown_protocol::PrivatePluginInstallRequest>(request.params)?;
                self.private_plugins
                    .install(request)
                    .await
                    .and_then(to_value)
            }
            method::AGENT_SNIFF_RULES_QUERY => {
                let store = self
                    .sniff_rules
                    .as_ref()
                    .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::Unsupported, false))?;
                let params = parse_params::<crate::sniff_rules::QueryParams>(Some(
                    params_or_empty(request.params),
                ))?;
                Ok(store.query(&params.have, false).await)
            }
            method::AGENT_CLOUD_THEME_LIST => cloud_value(self.cloud.cloud_themes().await),
            method::AGENT_CLOUD_THEME_GET => {
                let request =
                    parse_params::<fluxdown_protocol::CloudThemeGetParams>(request.params)?;
                cloud_value(self.cloud.cloud_theme(&request.theme_id).await)
            }
            method::AGENT_CLOUD_THEME_SHARE => {
                let request =
                    parse_params::<fluxdown_protocol::CloudThemeShareParams>(request.params)?;
                cloud_value(self.cloud.share_cloud_theme(&request).await)
            }
            method::AGENT_CLOUD_THEME_MINE => cloud_value(self.cloud.cloud_theme_mine().await),
            method::AGENT_OFFLINE_VISIBILITY => cloud_value(self.cloud.offline_visibility().await),
            method::AGENT_OFFLINE_QUOTA => self.offline()?.quota().await.and_then(to_value),
            method::AGENT_OFFLINE_LIST => {
                let params = parse_params::<fluxdown_protocol::OfflineListParams>(request.params)?;
                self.offline()?.list(params).await.and_then(to_value)
            }
            method::AGENT_OFFLINE_CREATE => {
                let params = parse_params::<fluxdown_protocol::OfflineCreateParams>(request.params)
                    .map_err(RpcErrorData::confirm_dispatch_rejection)?;
                self.offline()?
                    .create(params, self.capture.as_ref())
                    .await
                    .map_err(RpcErrorData::confirm_dispatch_rejection)
                    .and_then(to_value)
            }
            method::AGENT_OFFLINE_GET => {
                let params =
                    parse_params::<fluxdown_protocol::OfflineTaskIdParams>(request.params)?;
                self.offline()?
                    .get(&params.task_id)
                    .await
                    .and_then(to_value)
            }
            method::AGENT_OFFLINE_DELETE => {
                let params =
                    parse_params::<fluxdown_protocol::OfflineTaskIdParams>(request.params)?;
                self.offline()?.delete(&params.task_id).await?;
                Ok(serde_json::json!({ "ok": true }))
            }
            method::AGENT_OFFLINE_FETCH => {
                let params = parse_params::<fluxdown_protocol::OfflineFetchParams>(request.params)?;
                self.offline()?.fetch(params).await.and_then(to_value)
            }
            method::AGENT_COMMUNITY_GET => self.community()?.get().await.and_then(to_value),
            method::AGENT_COMMUNITY_REFRESH => self.community()?.refresh().await.and_then(to_value),
            method::AGENT_COMMUNITY_SET_SHARING => {
                let params =
                    parse_params::<fluxdown_protocol::CommunitySharingParams>(request.params)?;
                self.community()?
                    .set_sharing(params.enabled)
                    .await
                    .and_then(to_value)
            }
            method::AGENT_COMMUNITY_SET_LIMITS => {
                let params =
                    parse_params::<fluxdown_protocol::CommunityLimitsParams>(request.params)?;
                self.community()?
                    .set_limits(params)
                    .await
                    .and_then(to_value)
            }
            method::AGENT_COMMUNITY_FILES => {
                self.community()?;
                let Some(user_id) = self.cloud.current_user_id().await else {
                    return to_value(fluxdown_protocol::CommunityFilesDto::default());
                };
                self.daemon
                    .call(
                        method::DAEMON_COMMUNITY_FILES,
                        Some(fluxdown_protocol::CommunityFilesParams { user_id }),
                    )
                    .await
            }
            method::AGENT_COMMUNITY_REPORT => {
                let params =
                    parse_params::<fluxdown_protocol::CommunityReportParams>(request.params)?;
                self.community()?.report(&params).await?;
                Ok(serde_json::json!({ "ok": true }))
            }
            method::AGENT_REFERRAL_SUMMARY => {
                cloud_value(self.cloud.referral("/summary", Method::GET, None).await)
            }
            method::AGENT_REFERRAL_LIST_CODES => {
                self.referral_list_codes(params_or_empty(request.params))
                    .await
            }
            method::AGENT_REFERRAL_CREATE_CODE => cloud_value(
                self.cloud
                    .referral(
                        "/codes",
                        Method::POST,
                        Some(&params_or_empty(request.params)),
                    )
                    .await,
            ),
            method::AGENT_REFERRAL_DELETE_CODE => {
                self.referral_delete_code(params_or_empty(request.params))
                    .await
            }
            method::AGENT_REFERRAL_LIST_RECORDS => {
                self.referral_list_records(params_or_empty(request.params))
                    .await
            }
            method::AGENT_REFERRAL_VALIDATE => {
                self.referral_validate(params_or_empty(request.params))
                    .await
            }
            method::AGENT_PREFERENCES_PATCH => {
                let params = params_or_empty(request.params);
                // 该偏好是会在本机启动的程序：配对设备 / 访问密钥会话不得改写。server 模式一律拒绝：
                // 那里的 `allow_local_platform` 只放行打开 / 定位任务产物，远端客户端也可能为 `true`。
                let command = crate::platform::file_manager::REVEAL_FILE_CMD_PREF;
                if (self.server_mode || !session.allow_local_platform)
                    && params
                        .get("values")
                        .is_some_and(|values| values.get(command).is_some())
                {
                    return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
                }
                self.preferences_patch(params).await
            }
            method::AGENT_CLOUD_NOTIFY_GET => to_value(self.notify.get().await),
            method::AGENT_CLOUD_NOTIFY_REFRESH => cloud_value(self.notify.refresh().await),
            method::AGENT_CLOUD_NOTIFY_SET_REPORTING => {
                let params =
                    parse_params::<fluxdown_protocol::CloudNotifyReportingParams>(request.params)?;
                cloud_value(self.notify.set_reporting(params.enabled).await)
            }
            method::AGENT_CLOUD_NOTIFY_SET_PRIVACY => {
                let params =
                    parse_params::<fluxdown_protocol::CloudNotifyPrivacyParams>(request.params)?;
                cloud_value(self.notify.set_privacy(params).await)
            }
            method::AGENT_CLOUD_NOTIFY_CREATE_CHANNEL => {
                let params = parse_params::<fluxdown_protocol::CloudNotifyChannelCreateParams>(
                    request.params,
                )?;
                cloud_value(self.notify.create_channel(&params).await)
            }
            method::AGENT_CLOUD_NOTIFY_UPDATE_CHANNEL => {
                let params = parse_params::<fluxdown_protocol::CloudNotifyChannelUpdateParams>(
                    request.params,
                )?;
                cloud_value(self.notify.update_channel(&params).await)
            }
            method::AGENT_CLOUD_NOTIFY_DELETE_CHANNEL => {
                let params =
                    parse_params::<fluxdown_protocol::CloudNotifyChannelIdParams>(request.params)?;
                cloud_value(
                    self.notify
                        .delete_channel(&params.id)
                        .await
                        .map(|()| serde_json::json!({ "ok": true })),
                )
            }
            method::AGENT_CLOUD_NOTIFY_TEST_CHANNEL => {
                let params =
                    parse_params::<fluxdown_protocol::CloudNotifyChannelIdParams>(request.params)?;
                cloud_value(self.notify.test_channel(&params.id).await)
            }
            method::AGENT_CLOUD_NOTIFY_TELEGRAM_BIND_START => {
                cloud_value(self.notify.telegram_bind_start().await)
            }
            method::AGENT_CLOUD_NOTIFY_SEND_EMAIL_CODE => {
                let params =
                    parse_params::<fluxdown_protocol::CloudNotifyEmailCodeParams>(request.params)?;
                cloud_value(self.notify.send_email_code(&params.address).await)
            }
            method::AGENT_CLOUD_NOTIFY_VERIFY_EMAIL => {
                let params = parse_params::<fluxdown_protocol::CloudNotifyEmailVerifyParams>(
                    request.params,
                )?;
                cloud_value(
                    self.notify
                        .verify_email(&params.address, &params.code)
                        .await
                        .map(|()| serde_json::json!({ "ok": true })),
                )
            }
            method::AGENT_CLOUD_NOTIFY_TELEGRAM_BIND_STATUS => {
                let params = parse_params::<fluxdown_protocol::CloudNotifyTelegramBindStatusParams>(
                    request.params,
                )?;
                cloud_value(self.notify.telegram_bind_status(&params.code).await)
            }
            method::AGENT_CLOUD_NOTIFY_DELIVERIES => {
                let params =
                    parse_params::<fluxdown_protocol::CloudNotifyDeliveriesParams>(request.params)?;
                cloud_value(self.notify.deliveries(&params).await)
            }
            method::AGENT_ASSISTANT_GET => to_value(self.assistant()?.get().await),
            method::AGENT_ASSISTANT_REFRESH => assistant_value(self.assistant()?.refresh().await),
            method::AGENT_ASSISTANT_SESSIONS => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantSessionsParams>(request.params)?;
                assistant_value(self.assistant()?.sessions(params).await)
            }
            method::AGENT_ASSISTANT_SESSION => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantSessionIdParams>(request.params)?;
                assistant_value(self.assistant()?.session(params).await)
            }
            method::AGENT_ASSISTANT_DELETE_SESSION => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantSessionIdParams>(request.params)?;
                assistant_ok(self.assistant()?.delete_session(params).await)
            }
            method::AGENT_ASSISTANT_CLEAR_SESSIONS => {
                assistant_value(self.assistant()?.clear_sessions().await)
            }
            method::AGENT_ASSISTANT_ASK => {
                let params = parse_params::<fluxdown_protocol::AssistantAskParams>(request.params)?;
                assistant_value(self.assistant()?.ask(params).await)
            }
            method::AGENT_ASSISTANT_CANCEL => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantSessionIdParams>(request.params)?;
                assistant_ok(self.assistant()?.cancel(params).await)
            }
            method::AGENT_ASSISTANT_CONFIRM => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantConfirmParams>(request.params)?;
                assistant_ok(self.assistant()?.confirm(params).await)
            }
            method::AGENT_ASSISTANT_RATE => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantRateParams>(request.params)?;
                assistant_ok(self.assistant()?.rate(params).await)
            }
            method::AGENT_ASSISTANT_CONFIRM_ISSUE => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantIssueParams>(request.params)?;
                assistant_value(self.assistant()?.confirm_issue(params).await)
            }
            method::AGENT_ASSISTANT_DISCARD_ISSUE => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantIssueParams>(request.params)?;
                assistant_ok(self.assistant()?.discard_issue(params).await)
            }
            method::AGENT_ASSISTANT_RENAME_SESSION => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantRenameParams>(request.params)?;
                assistant_value(self.assistant()?.rename_session(params).await)
            }
            method::AGENT_ASSISTANT_EXPORT_SESSION => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantExportParams>(request.params)?;
                assistant_value(self.assistant()?.export_session(params).await)
            }
            method::AGENT_ASSISTANT_ATTACHMENT => {
                let params =
                    parse_params::<fluxdown_protocol::AssistantAttachmentParams>(request.params)?;
                assistant_value(self.assistant()?.attachment(params).await)
            }
            method::AGENT_SYNC_GET => to_value(self.sync.status().await),
            method::AGENT_SYNC_ENABLE => sync_value(self.sync.set_enabled(true).await),
            method::AGENT_SYNC_DISABLE => sync_value(self.sync.set_enabled(false).await),
            method::AGENT_SYNC_NOW => sync_value(self.sync.sync_now().await),
            method::AGENT_SYNC_SET_LOCAL_ONLY => {
                let params =
                    parse_params::<fluxdown_protocol::SyncLocalOnlyParams>(request.params)?;
                self.sync
                    .set_local_only(&params.keys, params.local_only, params.prefer)
                    .await
                    .map_err(sync_error_data)
                    .and_then(to_value)
            }
            method::AGENT_SYNC_SCOPE => to_value(self.sync.scope().await),
            method::AGENT_SYNC_SET_COLLECTION_POLICY => {
                let params =
                    parse_params::<fluxdown_protocol::SyncCollectionPolicyParams>(request.params)?;
                self.sync
                    .set_collection_policy(&params.collection, params.policy)
                    .await
                    .map_err(sync_error_data)
                    .and_then(to_value)
            }
            method::AGENT_SYNC_PENDING => to_value(self.sync.pending().await),
            method::AGENT_SYNC_ACCEPT_PENDING => {
                let params =
                    parse_params::<fluxdown_protocol::SyncAcceptPendingParams>(request.params)?;
                self.sync
                    .accept_pending(params)
                    .await
                    .map_err(sync_error_data)
                    .and_then(to_value)
            }
            method::AGENT_SYNC_DISMISS_PENDING => {
                let params =
                    parse_params::<fluxdown_protocol::SyncPendingIdParams>(request.params)?;
                self.sync
                    .dismiss_pending(&params.id)
                    .await
                    .map_err(sync_error_data)
                    .and_then(to_value)
            }
            method::AGENT_SYNC_OVERWRITE_CLOUD => {
                let params = parse_params::<fluxdown_protocol::SyncBulkParams>(request.params)?;
                self.sync
                    .overwrite_cloud(params.dry_run)
                    .await
                    .map_err(sync_error_data)
                    .and_then(to_value)
            }
            method::AGENT_SYNC_RESTORE_FROM_CLOUD => {
                let params = parse_params::<fluxdown_protocol::SyncBulkParams>(request.params)?;
                self.sync
                    .restore_from_cloud(params.dry_run)
                    .await
                    .map_err(sync_error_data)
                    .and_then(to_value)
            }
            method::AGENT_SYNC_HISTORY => to_value(self.sync.history().await),
            method::AGENT_SYNC_REVERT => {
                let params =
                    parse_params::<fluxdown_protocol::SyncHistoryRevertParams>(request.params)?;
                self.sync
                    .revert(&params.id)
                    .await
                    .map_err(sync_error_data)
                    .and_then(to_value)
            }
            method::AGENT_CLOUD_ENDPOINT_GET => to_value(self.cloud.endpoint()),
            method::AGENT_CLOUD_ENDPOINT_SET => {
                let params =
                    parse_params::<fluxdown_protocol::CloudEndpointSetParams>(request.params)?;
                cloud_value(self.cloud.set_endpoint(&params.base_url).await)
            }
            method::AGENT_REMOTE_LIST => remote_value(self.remote.refresh_snapshot().await),
            method::AGENT_REMOTE_DISPATCH => {
                let params =
                    parse_params::<fluxdown_protocol::RemoteDispatchParams>(request.params)
                        .map_err(RpcErrorData::confirm_dispatch_rejection)?;
                self.remote
                    .dispatch(params)
                    .await
                    .map_err(RemoteError::into_dispatch_rpc_error)
                    .and_then(to_value)
            }
            method::AGENT_REMOTE_COMMAND => {
                let params =
                    parse_params::<fluxdown_protocol::RemoteCommandParams>(request.params)?;
                remote_value(
                    self.remote
                        .command(params)
                        .await
                        .map(|()| serde_json::json!({ "ok": true })),
                )
            }
            method::AGENT_REMOTE_COMMAND_MANY => {
                let params =
                    parse_params::<fluxdown_protocol::RemoteCommandManyParams>(request.params)?;
                remote_value(self.remote.command_many(params).await)
            }
            method::AGENT_LINK_PAIRING_CODE
            | method::AGENT_LINK_STOP_PAIRING
            | method::AGENT_LINK_INTERFACE_SET
            | method::AGENT_LINK_DISCOVERY_SET
            | method::AGENT_LINK_PROBE
            | method::AGENT_LINK_PAIR_BEGIN
            | method::AGENT_LINK_PAIR_FINISH
            | method::AGENT_LINK_APPROVE
            | method::AGENT_LINK_REMOVE
            | method::AGENT_LINK_RENAME
            | method::AGENT_LINK_REFRESH
            | method::AGENT_LINK_CONTROL_CREDENTIAL
            | method::AGENT_LINK_DISPATCH => match &self.link {
                Some(link) => link.rpc(&request.method, request.params).await,
                // 互联服务未装配（如精简测试网关）：明确报不支持，不做假成功。
                None => Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false)),
            },
            method::AGENT_CAPTURE_SUBMIT => {
                let params = params_or_empty(request.params);
                if params.get("items").is_some() {
                    if !self.permits_system_open_batch(session.allow_local_platform) {
                        return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
                    }
                    self.capture_submit_batch(params).await
                } else {
                    self.capture_submit(params).await
                }
            }
            method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE => {
                self.capture_submit_torrent_file(
                    params_or_empty(request.params),
                    capture_deadline(),
                )
                .await
            }
            method::AGENT_CAPTURE_LIST => serde_json::to_value(self.capture.list().await)
                .map_err(|error| internal_error("capture list", error)),
            method::AGENT_CAPTURE_RESOLVE => {
                self.capture_resolve(params_or_empty(request.params)).await
            }
            method::AGENT_CAPTURE_PREVIEW => {
                self.capture_preview(params_or_empty(request.params)).await
            }
            method::AGENT_CAPTURE_CREATE_GROUP => {
                self.capture_create_group(params_or_empty(request.params))
                    .await
            }
            method::AGENT_PLUGIN_INSTALL_FILE => {
                self.plugin_install_file(params_or_empty(request.params))
                    .await
            }
            method::AGENT_PLATFORM_OPEN_TASK => {
                self.platform_task(params_or_empty(request.params), false)
                    .await
            }
            method::AGENT_PLATFORM_REVEAL_TASK => {
                self.platform_task(params_or_empty(request.params), true)
                    .await
            }
            method::AGENT_PLATFORM_COPY_TASK_FILES => {
                let params =
                    parse_params::<fluxdown_protocol::PlatformCopyTaskFilesParams>(request.params)?;
                self.platform_copy_task_files(params).await
            }
            method::AGENT_PLATFORM_OPEN_PATH => {
                let params =
                    parse_params::<fluxdown_protocol::PlatformOpenPathParams>(request.params)?;
                platform_blocking(move || {
                    crate::platform::open_path(Path::new(&params.path), params.reveal)
                })
                .await
                .map(|()| serde_json::json!({ "ok": true }))
            }
            method::AGENT_PLATFORM_FILE_ICON => {
                use base64::Engine as _;

                let params =
                    parse_params::<fluxdown_protocol::PlatformFileIconParams>(request.params)?;
                let png =
                    platform_blocking(move || crate::platform::file_icon_png(&params)).await?;
                to_value(fluxdown_protocol::PlatformFileIconDto {
                    png: base64::engine::general_purpose::STANDARD.encode(png),
                })
            }
            method::AGENT_PLATFORM_SET_APP_ICON => {
                let params = parse_params::<fluxdown_protocol::app_icon::PlatformSetAppIconParams>(
                    request.params,
                )?;
                self.platform_set_app_icon(params).await
            }
            method::AGENT_PLATFORM_APP_ICON_IMAGE => {
                let params = parse_params::<fluxdown_protocol::app_icon::PlatformAppIconImageParams>(
                    request.params,
                )?;
                self.platform_app_icon_image(params).await
            }
            method::AGENT_PLATFORM_SYNC_WINDOW_ICONS => self.platform_sync_window_icons().await,
            method::AGENT_PLATFORM_ACK_TRAY_DOWNLOADS => {
                #[cfg(all(windows, feature = "desktop"))]
                {
                    #[derive(serde::Deserialize)]
                    #[serde(rename_all = "camelCase")]
                    struct SeenCursor {
                        epoch: String,
                        sequence: u64,
                        #[serde(default)]
                        seen_failures: Vec<String>,
                    }
                    let seen = parse_params::<SeenCursor>(request.params)?;
                    self.events.acknowledge_tray_downloads(
                        &seen.epoch,
                        seen.sequence,
                        &seen.seen_failures,
                    );
                }
                Ok(serde_json::json!({ "ok": true }))
            }
            method::AGENT_PLATFORM_BROWSER_EXTENSION_STATUS => {
                platform_blocking(|| Ok(crate::platform::browser_extension::status()))
                    .await
                    .and_then(to_value)
            }
            method::AGENT_PLATFORM_INSTALL_BROWSER_EXTENSION => {
                let params = parse_params::<
                    fluxdown_protocol::browser_extension::BrowserExtensionInstallParams,
                >(request.params)?;
                platform_blocking(move || {
                    crate::platform::browser_extension::install(params.browser)
                })
                .await
                .and_then(to_value)
            }
            method::AGENT_SOUND_PREVIEW => {
                let params =
                    parse_params::<fluxdown_protocol::sound::SoundPreviewParams>(request.params)?;
                let value = params.value;
                let outcome = tokio::task::spawn_blocking({
                    let value = value.clone();
                    move || crate::sound::preview(&value)
                })
                .await
                .map_err(|error| internal_error("sound preview join", error))?;
                outcome
                    .map_err(|error| {
                        tracing::warn!(value = %value, error = %error, "sound preview failed");
                        sound_preview_error(error)
                    })
                    .map(|()| serde_json::json!({ "ok": true }))
            }
            method::AGENT_PLATFORM_INTEGRATION_GET => {
                platform_blocking(|| Ok(crate::platform::integration_status()))
                    .await
                    .and_then(to_value)
            }
            method::AGENT_PLATFORM_SET_AUTOSTART => {
                let params =
                    parse_params::<fluxdown_protocol::PlatformToggleParams>(request.params)?;
                platform_integration_apply(move || crate::platform::set_autostart(params.enabled))
                    .await
            }
            method::AGENT_PLATFORM_SET_FILE_ASSOCIATION => {
                let params =
                    parse_params::<fluxdown_protocol::PlatformToggleParams>(request.params)?;
                platform_integration_apply(move || {
                    crate::platform::set_file_association(params.enabled)
                })
                .await
            }
            method::AGENT_PLATFORM_SET_URL_PROTOCOL => {
                let params =
                    parse_params::<fluxdown_protocol::PlatformUrlProtocolParams>(request.params)?;
                platform_integration_apply(move || {
                    crate::platform::set_url_protocol(&params.scheme, params.enabled)
                })
                .await
            }
            method::AGENT_DOWNLOAD_DIAGNOSTICS_SNAPSHOT
            | method::AGENT_DOWNLOAD_DIAGNOSTICS_PLAN
            | method::AGENT_DOWNLOAD_DIAGNOSTICS_CANCEL => {
                session.diagnostics.dispatch(self, session, request).await
            }
            method::AGENT_DOWNLOAD_DIAGNOSTICS_RUN => {
                session.diagnostics.run(self, session, request.params).await
            }
            method::AGENT_DIAGNOSTICS_RUN => {
                diagnostics_value(self.diagnostics.run().await).and_then(to_value)
            }
            method::AGENT_DIAGNOSTICS_REPAIR => {
                let params =
                    parse_params::<fluxdown_protocol::DiagnosticRepairParams>(request.params)?;
                diagnostics_value(self.diagnostics.repair(&params).await)
            }
            method::AGENT_DIAGNOSTICS_LOG_PATHS => to_value(self.diagnostics.log_paths().await),
            method::AGENT_DIAGNOSTICS_EXPORT_LOGS => {
                let params = parse_params::<fluxdown_protocol::LogExportParams>(request.params)?;
                diagnostics_value(self.diagnostics.export_logs(&params).await).and_then(to_value)
            }
            method::AGENT_UPDATE_CHECK => self.update_check(params_or_empty(request.params)).await,
            method::AGENT_UPDATE_DOWNLOAD => self
                .update
                .download()
                .await
                .map_err(update_error)
                .and_then(to_value),
            method::AGENT_UPDATE_INSTALL => self
                .update
                .install()
                .await
                .map_err(update_error)
                .and_then(to_value),
            method::AGENT_UPDATE_CANCEL => to_value(self.update.cancel()),
            method::DAEMON_RSS_TRANSFER => {
                let desktop = cfg!(target_os = "macos")
                    && !self.server_mode
                    && session.allow_local_platform
                    && matches!(session.auth.credential(), RpcCredential::Agent);
                let server = cfg!(target_os = "linux")
                    && self.server_mode
                    && !matches!(session.auth.credential(), RpcCredential::Device { .. });
                if !desktop && !server {
                    return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
                }
                self.daemon
                    .call::<serde_json::Value, serde_json::Value>(&request.method, request.params)
                    .await
            }
            method::AGENT_SUBSCRIPTION_AUTHORIZE
            | method::AGENT_SUBSCRIPTION_REVOKE
            | method::AGENT_SUBSCRIPTION_FOLDERS
            | method::AGENT_SUBSCRIPTION_CREDENTIAL
            | method::DAEMON_RSS_VALIDATE
            | method::DAEMON_RSS_CREATE_SOURCE
            | method::DAEMON_RSS_UPDATE_SOURCE => {
                let desktop = cfg!(target_os = "macos")
                    && !self.server_mode
                    && session.allow_local_platform
                    && matches!(session.auth.credential(), RpcCredential::Agent);
                let server = cfg!(target_os = "linux")
                    && self.server_mode
                    && !matches!(session.auth.credential(), RpcCredential::Device { .. });
                let mut params = request.params.unwrap_or_else(|| serde_json::json!({}));
                let obj = subscription_params(&mut params, &request.method, desktop, server)?;
                if request.method == method::AGENT_SUBSCRIPTION_CREDENTIAL {
                    obj.insert(
                        "_remoteSession".into(),
                        serde_json::json!(session.subscription_session),
                    );
                }
                if desktop {
                    obj.insert(
                        "_subscriptionSession".into(),
                        serde_json::json!(session.subscription_session),
                    );
                }
                let mut result = self
                    .daemon
                    .call::<_, serde_json::Value>(&request.method, Some(params))
                    .await?;
                if request.method == method::AGENT_SUBSCRIPTION_FOLDERS
                    && let Some(obj) = result.as_object_mut()
                {
                    obj.insert(
                        "remoteDirectories".into(),
                        serde_json::json!(
                            self.server_mode
                                && cfg!(target_os = "linux")
                                && !matches!(
                                    session.auth.credential(),
                                    RpcCredential::Device { .. }
                                )
                        ),
                    );
                }
                Ok(result)
            }
            name if name.starts_with("daemon.") => {
                self.daemon
                    .call::<serde_json::Value, serde_json::Value>(name, request.params)
                    .await
            }
            _ => Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false)),
        }
    }

    /// 删除云账号：服务端 204 后按用户主动路径清本地会话（不发 `SessionRevoked`）。
    /// 服务端同时广播的 `session.revoked(accountDeleted)` 可能先一步清掉会话，此时视为已完成。
    async fn delete_account(
        &self,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        let cloud = self.cloud.at_epoch(epoch);
        let user_id = cloud.current_user_id().await;
        let session_changed = |error: &CloudError| error.code.as_deref() == Some("session_changed");
        match cloud
            .profile_call(Method::POST, "/delete", Some(&body))
            .await
        {
            Ok(_) => {}
            // 有状态码 = 云端已答成功，只是推送先清掉了会话。
            Err(error) if session_changed(&error) && error.status.is_some() => {}
            Err(error) => return Err(cloud_error_data(error)),
        }
        let cleared = self.cloud.clear_session_epoch(epoch).await;
        // 账号已经不在了：会话没有清干净也要删除它的本机记录。
        if let (Some(community), Some(user_id)) = (&self.community, user_id) {
            community.forget(&user_id).await;
        }
        match cleared {
            Err(error) if !session_changed(&error) => return Err(cloud_error_data(error)),
            _ => {}
        }
        Ok(serde_json::json!({ "ok": true }))
    }

    async fn profile_request(
        &self,
        method: Method,
        suffix: &str,
        body: Option<serde_json::Value>,
        persist: bool,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        let value = self
            .cloud
            .at_epoch(epoch)
            .profile_call(method, suffix, body.as_ref())
            .await
            .map_err(cloud_error_data)?;
        if persist {
            self.cloud
                .persist_profile(epoch, value.clone())
                .await
                .map_err(cloud_error_data)?;
        }
        drop(
            self.cloud
                .lock_epoch(epoch)
                .await
                .map_err(cloud_error_data)?,
        );
        // 原样透传的 `MeResponse` 里头像是云端相对路径：与会话投影一致地解析成绝对地址。
        let mut value = value;
        crate::cloud::resolve_avatar_value(&self.cloud.endpoint().base_url, &mut value);
        Ok(value)
    }

    /// `agent.profile.setAvatar`：解码并规范化用户图片（阻塞线程池），上传后写回会话。
    async fn set_avatar(
        &self,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let params = parse_params::<fluxdown_protocol::ProfileAvatarSetParams>(params)?;
        let avatar = tokio::task::spawn_blocking(move || {
            crate::cloud::decode_avatar_param(&params.data)
                .and_then(|source| crate::cloud::normalize_avatar(&source, params.crop))
        })
        .await
        .map_err(|error| internal_error("avatar normalize join", error))?
        .map_err(|error| {
            tracing::debug!(error = %error, "avatar image rejected");
            match error {
                crate::cloud::AvatarError::Crop => invalid_field("crop"),
                _ => invalid_field("data"),
            }
        })?;
        let epoch = self.cloud.request_epoch();
        let value = self
            .cloud
            .at_epoch(epoch)
            .upload_avatar(avatar)
            .await
            .map_err(cloud_error_data)?;
        let session = self
            .cloud
            .persist_profile(epoch, value)
            .await
            .map_err(cloud_error_data)?;
        to_value(session)
    }

    /// `agent.profile.clearAvatar`：删除云端头像后写回会话。
    async fn clear_avatar(&self) -> Result<serde_json::Value, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        let value = self
            .cloud
            .at_epoch(epoch)
            .profile_call::<serde_json::Value>(Method::DELETE, "/avatar", None)
            .await
            .map_err(cloud_error_data)?;
        let session = self
            .cloud
            .persist_profile(epoch, value)
            .await
            .map_err(cloud_error_data)?;
        to_value(session)
    }

    // Keep prepare, link update, persistence, commit and their rollbacks in one serialized
    // transaction so a partial failure cannot publish a port/token combination that never ran.
    async fn gateway_patch(
        &self,
        params: serde_json::Value,
        session: &SessionContext,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let patch = parse_params::<fluxdown_protocol::GatewayPatchParams>(Some(params))?;
        let _transaction = self.gateway_patch_lock.lock().await;
        // server 模式的密钥同时是首次设置的开关：空值会在下次启动重新要求引导码，
        // 不合规的值会让 Web 登录页拒绝自己。二者都在这里拒绝。
        if self.server_mode
            && patch
                .user_token
                .as_deref()
                .is_some_and(|token| crate::server_mode::validate_access_key(token).is_err())
        {
            return Err(invalid_field("userToken"));
        }
        let port_change = {
            let state = self.state.lock().await;
            // Reject the entire patch before binding or changing token/runtime switches.
            if let Some(port) = patch.port
                && (port < 1024 || self.server_mode || !state.gateway.port_editable)
            {
                return Err(invalid_field("port"));
            }
            patch.port.filter(|port| *port != state.gateway.port)
        };
        // The readiness handshake must not hold state: the same router shares its owner.
        let prepared = match port_change {
            Some(port) => Some(
                self.listener_control
                    .prepare(port)
                    .await
                    .map_err(|error| error.rpc_data())?,
            ),
            None => None,
        };
        if let Some(prepared) = &prepared
            && let Some(link) = &self.link
            && let Err(error) = link.update_bound(prepared.bound).await
        {
            self.rollback_listener(prepared).await?;
            return Err(restart::RestartError::Failed(error.to_string()).rpc_data());
        }
        let mut state = self.state.lock().await;
        let previous_gateway = state.gateway.clone();
        let mut previous_user_token = None;
        let api_was_enabled = state.gateway.api_enabled;
        let mcp_was_enabled = state.gateway.mcp_enabled;
        if let Some(value) = patch.takeover_enabled {
            state.gateway.takeover_enabled = value;
        }
        if let Some(value) = patch.jsonrpc_enabled {
            state.gateway.jsonrpc_enabled = value;
        }
        if let Some(value) = patch.api_enabled {
            state.gateway.api_enabled = value;
        }
        if let Some(value) = patch.mcp_enabled {
            state.gateway.mcp_enabled = value;
        }
        if let Some(value) = patch.cors_enabled {
            state.gateway.cors_enabled = value;
        }
        if let Some(value) = patch.lan_enabled {
            state.gateway.lan_enabled = value;
        }
        if let Some(port) = patch.port {
            state.gateway.port = port;
        }
        let token_set_explicitly = patch.user_token.is_some();
        if patch.regenerate_user_token {
            previous_user_token = Some(std::mem::replace(
                &mut state.gateway_user_token,
                generate_user_token(),
            ));
            state.gateway.user_token_configured = true;
        } else if let Some(token) = patch.user_token {
            previous_user_token = Some(std::mem::replace(&mut state.gateway_user_token, token));
            state.gateway.user_token_configured = !state.gateway_user_token.trim().is_empty();
        }
        // 已配置且本次不改 token 时无需分配回滚副本；空值可能被鉴权规则自动补齐。
        if previous_user_token.is_none() && state.gateway_user_token.trim().is_empty() {
            previous_user_token = Some(state.gateway_user_token.clone());
        }
        ensure_forced_auth_token(&mut state, api_was_enabled, mcp_was_enabled);
        if !self.server_mode {
            ensure_exposed_auth_token(&mut state);
        }
        // 本次显式清空 token 且没有同时开启强制鉴权开关（否则上一步已补 token）：
        // 管理 API / MCP 空 token 会拒绝全部请求，随清空一并关闭，保持「开关开 ⇒ 有 token」。
        if token_set_explicitly && state.gateway_user_token.trim().is_empty() {
            state.gateway.api_enabled = false;
            state.gateway.mcp_enabled = false;
        }
        let gateway = state.gateway.clone();
        let user_token = state.gateway_user_token.clone();
        let persisted = match &prepared {
            Some(prepared) => {
                self.store
                    .save_gateway_change(
                        &state,
                        prepared
                            .endpoint_dir
                            .as_deref()
                            .unwrap_or_else(|| self.store.data_dir()),
                        prepared.bound,
                    )
                    .await
            }
            None => self.store.save(&state).await,
        };
        if let Err(error) = persisted {
            // Failed persistence cannot alter runtime switches, the snapshot or the old service.
            state.gateway = previous_gateway;
            if let Some(token) = previous_user_token {
                state.gateway_user_token = token;
            }
            drop(state);
            if let Some(prepared) = &prepared {
                self.rollback_listener(prepared).await?;
                return Err(restart::RestartError::Failed(error.to_string()).rpc_data());
            }
            if patch.port.is_some() {
                return Err(restart::RestartError::Failed(error.to_string()).rpc_data());
            }
            return Err(internal_error("agent state", error));
        }
        if let Some(prepared) = &prepared
            && let Err(error) = self.listener_control.commit().await
        {
            state.gateway = previous_gateway;
            if let Some(token) = previous_user_token {
                state.gateway_user_token = token;
            }
            let rollback = self
                .store
                .save_gateway_change(
                    &state,
                    prepared
                        .endpoint_dir
                        .as_deref()
                        .unwrap_or_else(|| self.store.data_dir()),
                    prepared.previous,
                )
                .await;
            drop(state);
            if let Err(listener_rollback) = self.rollback_listener(prepared).await {
                if let Err(rollback) = rollback {
                    tracing::error!(error = %rollback, "gateway state rollback also failed");
                }
                return Err(listener_rollback);
            }
            if let Err(rollback) = rollback {
                return Err(restart::RestartError::Failed(format!(
                    "{error}; state rollback failed: {rollback}"
                ))
                .rpc_data());
            }
            return Err(error.rpc_data());
        }
        drop(state);
        self.api_switches.update(
            gateway.takeover_enabled,
            gateway.jsonrpc_enabled,
            gateway.api_enabled,
            gateway.mcp_enabled,
            gateway.cors_enabled,
        );
        let access_key_changed = *self.api_token.get() != *user_token;
        self.api_token.set(user_token.as_str());
        if access_key_changed {
            // 先把发起修改的会话记住的值改成新值，再通知其它会话重新校验：发起者不被自己踢掉，
            // 用旧密钥认证的其它会话随即断开。
            session.auth.rebind_access_key(&user_token);
            self.access_key_epoch.send_modify(|epoch| *epoch += 1);
        }
        self.events
            .publish(fluxdown_protocol::AgentEvent::GatewayChanged(
                gateway.clone(),
            ));
        serde_json::to_value(gateway).map_err(|error| internal_error("gateway status", error))
    }

    async fn rollback_listener(
        &self,
        prepared: &restart::PreparedListener,
    ) -> Result<(), RpcErrorData> {
        let listener = self.listener_control.rollback().await;
        let link = match &self.link {
            Some(link) => link.update_bound(prepared.previous).await,
            None => Ok(()),
        };
        if let Err(error) = link {
            if let Err(listener) = listener {
                tracing::error!(error = %listener, "gateway listener rollback also failed");
            }
            return Err(restart::RestartError::Failed(format!(
                "link endpoint rollback failed: {error}"
            ))
            .rpc_data());
        }
        listener.map_err(|error| error.rpc_data())
    }

    async fn device_list(&self) -> Result<serde_json::Value, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        let device_id = self.state.lock().await.device_id.clone();
        let value = self
            .cloud
            .at_epoch(epoch)
            .devices(&device_id)
            .await
            .map_err(cloud_error_data)?;
        let devices = cloud_devices_from_value(&value)?;
        let _state = self
            .cloud
            .lock_epoch(epoch)
            .await
            .map_err(cloud_error_data)?;
        self.events
            .publish(fluxdown_protocol::AgentEvent::CloudDevicesChanged(devices));
        Ok(value)
    }

    async fn device_rename(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        let id = required_string(&params, "id")?;
        let name = required_string(&params, "name")?;
        if name.chars().count() > 64 {
            return Err(invalid_field("name"));
        }
        let value = self
            .cloud
            .at_epoch(epoch)
            .rename_device(&id, &name)
            .await
            .map_err(cloud_error_data)?;
        let updated = serde_json::from_value::<fluxdown_protocol::CloudDevice>(value.clone())
            .map_err(|error| internal_error("device rename response", error))?;
        let mut state = self
            .cloud
            .lock_epoch(epoch)
            .await
            .map_err(cloud_error_data)?;
        if updated.is_current {
            state.device_name.clone_from(&updated.name);
        }
        let mut devices = agent_snapshot(&self.events)?.cloud_devices;
        if let Some(existing) = devices.iter_mut().find(|device| device.id == updated.id) {
            existing.clone_from(&updated);
        } else {
            devices.push(updated);
        }
        self.events
            .publish(fluxdown_protocol::AgentEvent::CloudDevicesChanged(devices));
        drop(state);
        self.store
            .persist(&self.state)
            .await
            .map_err(|error| internal_error("persist renamed device", error))?;
        Ok(value)
    }

    async fn device_delete(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        let id = required_string(&params, "id")?;
        let devices = agent_snapshot(&self.events)?.cloud_devices;
        let deleting_current = devices
            .iter()
            .find(|device| device.id == id)
            .is_some_and(|device| device.is_current);
        let value = self
            .cloud
            .at_epoch(epoch)
            .delete_device(&id)
            .await
            .map_err(cloud_error_data)?;
        if deleting_current {
            // `clear_session` 自身投影 `SessionChanged(None)`。
            self.cloud
                .clear_session_epoch(epoch)
                .await
                .map_err(cloud_error_data)?;
        } else {
            let _state = self
                .cloud
                .lock_epoch(epoch)
                .await
                .map_err(cloud_error_data)?;
            let mut devices = agent_snapshot(&self.events)?.cloud_devices;
            devices.retain(|device| device.id != id);
            self.events
                .publish(fluxdown_protocol::AgentEvent::CloudDevicesChanged(devices));
        }
        Ok(value)
    }

    /// 让同账号另一台在线设备下线以释放在线名额。成功后本机若正处于在线名额受限的等待中，
    /// 立即重连任务通道与配置同步，不必等下一个 30 秒重试。
    async fn device_disconnect(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        let id = required_string(&params, "id")?;
        self.cloud
            .at_epoch(epoch)
            .disconnect_device(&id)
            .await
            .map_err(cloud_error_data)?;
        let snapshot = agent_snapshot(&self.events)?;
        if snapshot.cloud_connection.state != fluxdown_protocol::CloudConnectionState::Connected {
            self.remote.request_reconnect();
        }
        if !snapshot.sync.connected {
            self.sync.request_reconnect();
        }
        Ok(serde_json::json!({"ok": true}))
    }

    async fn order_get(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let order_no = required_string(&params, "orderNo")?;
        let result = self.cloud.order(&order_no).await;
        cloud_value(result)
    }

    async fn referral_list_codes(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let (page, page_size) = pagination(&params)?;
        cloud_value(self.cloud.referral_codes(page, page_size).await)
    }

    async fn referral_delete_code(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let id = required_string(&params, "id")?;
        cloud_value(self.cloud.delete_referral_code(&id).await)
    }

    async fn referral_list_records(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let (page, page_size) = pagination(&params)?;
        let search = params.get("search").and_then(serde_json::Value::as_str);
        cloud_value(self.cloud.referral_records(page, page_size, search).await)
    }

    async fn referral_validate(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let code = required_string(&params, "code")?;
        let plan_code = required_string(&params, "planCode")?;
        cloud_value(self.cloud.validate_referral(&code, &plan_code).await)
    }

    async fn preferences_patch(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let values = params
            .get("values")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| invalid_field("values"))?;
        let sync = params
            .get("sync")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let mut revision = 0_u64;
        for (key, value) in values {
            if key == crate::logging::LEVEL_PREF {
                let root = self
                    .logging_dir
                    .clone()
                    .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::Unsupported, false))?;
                let configured = value
                    .as_str()
                    .and_then(|value| fluxdown_logfile::startup::parse_setting(value).ok())
                    .ok_or_else(|| invalid_field(crate::logging::LEVEL_PREF))?;
                let _guard = self.gateway_patch_lock.lock().await;
                tokio::task::spawn_blocking(move || {
                    fluxdown_logfile::startup::write_level(&root, configured)
                })
                .await
                .map_err(|error| {
                    tracing::error!(%error, "log level configuration write task failed");
                    RpcErrorData::new(ApplicationErrorCode::Internal, false)
                })?
                .map_err(|error| {
                    tracing::error!(%error, "cannot save log level configuration");
                    RpcErrorData::new(ApplicationErrorCode::Internal, false)
                })?;
                let level = fluxdown_logfile::startup::setting_name(configured);
                let revision_now = self
                    .sync
                    .project_local_preference(key.clone(), level.into())
                    .await;
                revision = revision.max(revision_now);
                continue;
            }
            // JSON null = 恢复默认（墓碑）：本机移除该偏好 / daemon 键回到默认，并把删除同步给云端。
            let deleted = value.is_null();
            let result = if sync {
                self.sync
                    .mark_local(key.clone(), value.clone(), deleted)
                    .await
            } else {
                self.sync
                    .set_local_preference(key.clone(), value.clone(), deleted)
                    .await
            };
            revision = revision.max(result.map_err(sync_error_data)?);
        }
        self.update.preferences_changed();
        to_value(fluxdown_protocol::AgentPreferencesPatchResult { ok: true, revision })
    }

    async fn capture_submit(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        if self.open_associations.intercept(&params)? {
            return Ok(ignored_capture());
        }
        let request = capture_request(&params)?;
        // 本机调用方：`silent=true` 是系统打开的链接（桌面 / 外壳交来），按「免打扰下载」偏好
        // 直接建任务或排入确认队列（`SystemOpen`）；否则（剪贴板监听）恒请用户确认。外部接管走
        // HTTP / NMH，由 `CaptureOrigin::External` 分流。
        let silent = params
            .get("silent")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let origin = if silent {
            if batch_urls(&request.url)
                .nth(SYSTEM_OPEN_BATCH_LIMIT)
                .is_some()
            {
                return Err(invalid_field("request"));
            }
            system_open_origin(&params)
        } else {
            CaptureOrigin::Prompt
        };
        capture_value(self.capture.submit(request, origin).await)
    }

    /// One system-open batch may contain URLs and, on a local desktop, torrent paths.
    async fn capture_submit_batch(
        &self,
        mut params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        use crate::capture::SystemOpenBatchPolicy;
        use serde_json::{Value, json};
        let Value::Array(items) = params["items"].take() else {
            return Err(invalid_field("items"));
        };
        if !(1..=SYSTEM_OPEN_BATCH_LIMIT).contains(&items.len())
            || params.get("silent").and_then(Value::as_bool) != Some(true)
        {
            return Err(invalid_field("items"));
        }
        // A link wrapper can expand into multiple downloads. Check the whole
        // batch before creating tasks, queuing confirmations, or importing files.
        let mut remaining = SYSTEM_OPEN_BATCH_LIMIT;
        for item in &items {
            remaining = remaining
                .checked_sub(system_open_item_count(item))
                .ok_or_else(|| invalid_field("items"))?;
        }
        let deadline = capture_deadline();
        let mut task_ids = Vec::new();
        let mut transaction_ids = Vec::new();
        let (mut dispatched, mut pending) = (0, 0);
        let policy = self.capture.system_open_batch_policy();
        let mut confirmations = Vec::new();
        let (mut rejected, mut unknown, mut unattempted) = (0, 0, 0);
        let (mut quiet_requested, mut quiet_accepted) = (0, 0);
        let mut creation_unknown = 0;
        let (mut quiet_rejected, mut quiet_unattempted) = (0, 0);
        let mut items = items.into_iter();
        for mut item in items.by_ref() {
            if tokio::time::Instant::now() >= deadline {
                unattempted += system_open_item_count(&item);
                break;
            }
            if item.get("path").is_none() {
                let request = match self.open_associations.intercept(&item).and_then(|ignored| {
                    if ignored {
                        Ok(None)
                    } else {
                        capture_request(&item).map(Some)
                    }
                }) {
                    Ok(Some(request)) => request,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::debug!(code = ?error.code, "system-open batch item rejected");
                        rejected += system_open_item_count(&item);
                        continue;
                    }
                };
                let origin = system_open_origin(&item);
                let SystemOpenBatchPolicy::Quiet { skip_selection } = &policy else {
                    confirmations.push((request, origin));
                    continue;
                };
                let receipt = match self
                    .capture
                    .submit_quiet_system_open_batch_link(request, origin, *skip_selection, deadline)
                    .await
                {
                    Ok(receipt) => receipt,
                    Err(error) if error.outcome_unknown(true) => {
                        tracing::warn!(%error, "system-open link outcome unknown");
                        unknown += system_open_item_count(&item);
                        break;
                    }
                    Err(error) => {
                        tracing::debug!(%error, "system-open batch link rejected");
                        rejected += system_open_item_count(&item);
                        continue;
                    }
                };
                quiet_requested += receipt.accepted - receipt.creation_unknown
                    + receipt.rejected
                    + receipt.unattempted;
                quiet_accepted += receipt.created_count;
                creation_unknown += receipt.creation_unknown;
                quiet_rejected += receipt.rejected;
                quiet_unattempted += receipt.unattempted;
                task_ids.extend(receipt.task_ids.into_iter().flatten());
                transaction_ids.extend(receipt.transaction_ids.into_iter().flatten().flatten());
                dispatched += receipt.dispatched_count;
                pending += receipt.pending_count;
                rejected += receipt.rejected;
                unknown += receipt.unknown;
                unattempted += receipt.unattempted;
                if receipt.unknown != 0 {
                    break;
                }
                continue;
            }
            let quiet;
            let result = if self.server_mode {
                quiet = false;
                Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false))
            } else {
                quiet = matches!(&policy, SystemOpenBatchPolicy::Quiet { .. });
                item["silent"] = Value::Bool(true);
                self.capture_submit_torrent_file(item, deadline).await
            };
            match result {
                Ok(mut value)
                    if !value
                        .get("ignored")
                        .and_then(Value::as_bool)
                        .unwrap_or(false) =>
                {
                    let created = value["created"].as_bool();
                    if let Value::String(id) = value["taskId"].take() {
                        task_ids.push(id);
                        if quiet {
                            match created {
                                Some(created) => {
                                    quiet_requested += 1;
                                    quiet_accepted += usize::from(created);
                                }
                                None => creation_unknown += 1,
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(error) if error.reason == Some(ErrorReason::RpcReplyLost) => {
                    tracing::debug!(
                        "system-open batch item outcome unknown after daemon disconnect"
                    );
                    unknown += 1;
                    break;
                }
                Err(error) => {
                    tracing::debug!(code = ?error.code, "system-open batch item rejected");
                    rejected += 1;
                    if quiet {
                        quiet_requested += 1;
                        quiet_rejected += 1;
                    }
                }
            }
        }
        // No later wrapper was submitted. Count its full expansion, without
        // attributing it to the tray's receipt for attempted wrappers.
        unattempted += items
            .map(|item| system_open_item_count(&item))
            .sum::<usize>();
        if let SystemOpenBatchPolicy::Confirm(route) = policy {
            let count = confirmations
                .iter()
                .map(|(request, _)| system_open_link_count(&request.url))
                .sum::<usize>();
            match self
                .capture
                .enqueue_system_open_batch(confirmations, route.as_ref())
                .await
            {
                Ok((ids, queue_rejected)) => {
                    rejected += queue_rejected;
                    pending += ids.len();
                    transaction_ids.extend(ids);
                }
                Err(error) => {
                    tracing::debug!(%error, "system-open confirmation queue unavailable");
                    rejected += count;
                }
            }
        }
        let recorded = self
            .local
            .shell
            .record_quiet_batch(quiet_requested, quiet_accepted);
        Ok(json!({
            "taskIds": task_ids,
            "transactionIds": transaction_ids,
            "dispatchedCount": dispatched,
            "failedCount": rejected,
            "uncertainCount": unknown,
            "pendingCount": pending,
            "rejected": rejected,
            "unknown": unknown,
            "creationUnknown": creation_unknown,
            "unattempted": unattempted,
            "unreportedRejected": if recorded { rejected - quiet_rejected } else { rejected },
            "unreportedUnattempted": if recorded { unattempted - quiet_unattempted } else { unattempted },
            "quiet": recorded && quiet_rejected == rejected && quiet_unattempted == unattempted,
        }))
    }

    async fn capture_resolve(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let params = serde_json::from_value::<fluxdown_protocol::CaptureResolveParams>(params)
            .map_err(|error| {
                tracing::debug!(error = %error, "rejected capture resolve params");
                RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
                    .confirm_dispatch_rejection()
            })?;
        let result = if params.accepted
            && let Some(target) = params.route_target
        {
            self.capture
                .resolve_routed(
                    &params.transaction_id,
                    target,
                    params.request,
                    params.file_name_explicit,
                )
                .await
        } else {
            self.capture
                .resolve(
                    &params.transaction_id,
                    params.accepted,
                    params.failed,
                    params.disable_category_route,
                    params.file_name_explicit,
                    params.request,
                )
                .await
        };
        match result {
            Err(CaptureError::NotDelivered | CaptureError::Stopping) => {
                Err(RpcErrorData::new(ApplicationErrorCode::Conflict, false)
                    .with_reason(ErrorReason::RpcRequestNotSubmitted)
                    .confirm_dispatch_rejection())
            }
            other => capture_value(other),
        }
    }

    async fn capture_preview(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let params = serde_json::from_value::<fluxdown_protocol::CapturePreviewParams>(params)
            .map_err(|error| {
                tracing::debug!(error = %error, "rejected capture preview params");
                RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
            })?;
        capture_value(
            self.capture
                .preview(&params.transaction_id, params.request)
                .await,
        )
    }

    async fn capture_create_group(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let params = serde_json::from_value::<fluxdown_protocol::CaptureCreateGroupParams>(params)
            .map_err(|error| {
                tracing::debug!(error = %error, "rejected capture group params");
                RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
            })?;
        capture_value(
            self.capture
                .create_group(&params.transaction_id, params.request, params.context)
                .await,
        )
    }

    /// 读取本机 `.torrent`，上传 daemon blob 后走捕获路径建任务。`silent=false`（用户主动选择）
    /// 不静默：由 daemon 发 BT 文件选择请求；`saveDir` / `queueId` / `startPaused` 缺省维持旧行为。
    async fn capture_submit_torrent_file(
        &self,
        params: serde_json::Value,
        deadline: tokio::time::Instant,
    ) -> Result<serde_json::Value, RpcErrorData> {
        if self.open_associations.intercept(&params)? {
            return Ok(ignored_capture());
        }
        // 缺失 / 空路径先按字段报错，其余参数再整体解析。
        required_string(&params, "path")?;
        let params =
            parse_params::<fluxdown_protocol::agent::CaptureSubmitTorrentFileParams>(Some(params))?;
        let path = PathBuf::from(&params.path);
        let blob_id = tokio::time::timeout_at(deadline, async {
            let bytes = read_upload_file(&path, BlobKind::Torrent).await?;
            blob_value(self.blobs.upload(BlobKind::Torrent, bytes).await)
        })
        .await
        .map_err(|_| {
            RpcErrorData::new(ApplicationErrorCode::Timeout, true)
                .with_reason(ErrorReason::RpcRequestNotSubmitted)
        })??;
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let filename = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let request = fluxdown_protocol::DownloadRequest {
            url: format!("torrent-file://{file_name}"),
            filename,
            name_hints: None,
            browser_source: None,
            save_dir: params
                .save_dir
                .filter(|dir| !dir.trim().is_empty())
                .unwrap_or_default(),
            referrer: String::new(),
            cookies: String::new(),
            headers: None,
            file_size: None,
            mime_type: None,
            hls_hint: false,
            method: None,
            body: None,
            audio_url: None,
            routing_hints: None,
        };
        let options = crate::capture::TorrentCreateOptions {
            unattended: params.silent,
            queue_id: params.queue_id.filter(|id| !id.trim().is_empty()),
            start_paused: params.start_paused.unwrap_or(false),
        };
        capture_value(
            self.capture
                .create_torrent(request, blob_id, options, deadline)
                .await,
        )
    }

    /// 读取本机插件包，上传 daemon blob 后转 `daemon.plugin.install`。
    async fn plugin_install_file(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let path = PathBuf::from(required_string(&params, "path")?);
        let bytes = read_upload_file(&path, BlobKind::Plugin).await?;
        let blob_id = blob_value(self.blobs.upload(BlobKind::Plugin, bytes).await)?;
        self.daemon
            .call::<serde_json::Value, serde_json::Value>(
                method::DAEMON_PLUGIN_INSTALL,
                Some(serde_json::json!({ "blobId": blob_id })),
            )
            .await
    }

    async fn update_check(
        &self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let params = parse_params::<fluxdown_protocol::UpdateCheckParams>(Some(params))?;
        let channel = match params.channel {
            Some(channel) => channel,
            None => self
                .state
                .lock()
                .await
                .preferences
                .values
                .get("general.update_channel")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("stable")
                .to_owned(),
        };
        self.update
            .check(&channel)
            .await
            .map_err(update_error)
            .and_then(to_value)
    }

    async fn persisted_artifact_task(
        &self,
        task_id: String,
    ) -> Result<fluxdown_protocol::TaskDto, RpcErrorData> {
        self.daemon
            .call(
                fluxdown_protocol::method::DAEMON_TASK_GET,
                Some(serde_json::json!({ "taskId": task_id, "persisted": true })),
            )
            .await
    }

    async fn platform_task(
        &self,
        params: serde_json::Value,
        reveal: bool,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let task_id = required_string(&params, "taskId")?;
        let task = self.persisted_artifact_task(task_id).await?;
        // server 模式的客户端可能在远端：不启动状态文件里留下的自定义命令。
        let custom_manager = !self.server_mode;
        platform_blocking(move || {
            if reveal {
                crate::platform::reveal_task(&task, custom_manager)
            } else {
                crate::platform::open_task(&task)
            }
        })
        .await
        .map(|()| serde_json::json!({ "ok": true }))
    }

    /// `agent.platform.copyTaskFiles`：逐个向 daemon 取任务事实（与打开 / 定位同一来源），再在阻塞
    /// 线程上整体写入系统剪贴板。
    async fn platform_copy_task_files(
        &self,
        params: fluxdown_protocol::PlatformCopyTaskFilesParams,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let mut task_ids = params.task_ids;
        if task_ids.is_empty()
            || task_ids.len() > fluxdown_protocol::PLATFORM_COPY_TASK_FILES_MAX
            || task_ids.iter().any(String::is_empty)
        {
            return Err(invalid_field("taskIds"));
        }
        if !crate::platform::copies_files_to_clipboard() {
            return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
        }
        // 剪贴板里的文件顺序无意义（文件管理器粘贴时自行排序），排序去重即可。
        task_ids.sort_unstable();
        task_ids.dedup();
        let mut tasks = Vec::with_capacity(task_ids.len());
        for task_id in task_ids {
            tasks.push(self.persisted_artifact_task(task_id).await?);
        }
        platform_blocking(move || crate::platform::copy_task_files(&tasks))
            .await
            .map(|()| serde_json::json!({ "ok": true }))
    }

    /// 导入 / 校验应用图标图片，再写设备本地偏好 `desktop.app_icon`（偏好永远指向已落盘的图片）；
    /// 之后由 `app_icon` 服务按偏好变化落实托盘、窗口、快捷方式。偏好已是目标值时不写。
    #[cfg(feature = "desktop")]
    async fn platform_set_app_icon(
        &self,
        params: fluxdown_protocol::app_icon::PlatformSetAppIconParams,
    ) -> Result<serde_json::Value, RpcErrorData> {
        use fluxdown_protocol::app_icon::{APP_ICON_PREF_KEY, AppIconStateDto};

        // 导入与写偏好对 `app_icon` 服务的「回落默认」互斥（见 `app_icon::preference_lock`）。
        let _guard = crate::app_icon::preference_lock().await;
        let store = crate::app_icon::IconStore::new(self.store.data_dir());
        let choice =
            platform_blocking(move || crate::app_icon::resolve_request(&store, &params)).await?;
        let value = choice.to_preference();
        let unchanged = self.events.inspect(|snapshot| {
            snapshot
                .preferences
                .values
                .get(APP_ICON_PREF_KEY)
                .and_then(serde_json::Value::as_str)
                == Some(value.as_str())
        });
        if !unchanged {
            self.sync
                .set_local_preference(
                    APP_ICON_PREF_KEY.to_owned(),
                    serde_json::Value::String(value.clone()),
                    false,
                )
                .await
                .map_err(sync_error_data)?;
        }
        to_value(AppIconStateDto { value })
    }

    #[cfg(not(feature = "desktop"))]
    async fn platform_set_app_icon(
        &self,
        _params: fluxdown_protocol::app_icon::PlatformSetAppIconParams,
    ) -> Result<serde_json::Value, RpcErrorData> {
        Err(platform_error_data(PlatformError::Unsupported(
            "app icons require the desktop build",
        )))
    }

    /// 当前自定义应用图标母版缩放后的 PNG（设置页预览 / GPUI 贴图用）。
    #[cfg(feature = "desktop")]
    async fn platform_app_icon_image(
        &self,
        params: fluxdown_protocol::app_icon::PlatformAppIconImageParams,
    ) -> Result<serde_json::Value, RpcErrorData> {
        let store = crate::app_icon::IconStore::new(self.store.data_dir());
        platform_blocking(move || crate::app_icon::icon_image(&store, params.size))
            .await
            .and_then(to_value)
    }

    #[cfg(not(feature = "desktop"))]
    async fn platform_app_icon_image(
        &self,
        _params: fluxdown_protocol::app_icon::PlatformAppIconImageParams,
    ) -> Result<serde_json::Value, RpcErrorData> {
        Err(platform_error_data(PlatformError::Unsupported(
            "app icons require the desktop build",
        )))
    }

    /// 给桌面进程现有窗口补设当前图标（Windows / X11；其余平台无操作）。只做窗口这一步，
    /// 托盘 / 快捷方式 / 通知由偏好变化触发。
    #[cfg(feature = "desktop")]
    async fn platform_sync_window_icons(&self) -> Result<serde_json::Value, RpcErrorData> {
        use fluxdown_protocol::app_icon::{APP_ICON_PREF_KEY, AppIconChoice};

        let store = crate::app_icon::IconStore::new(self.store.data_dir());
        let stored = self
            .events
            .inspect(|snapshot| snapshot.preferences.values.get(APP_ICON_PREF_KEY).cloned());
        let choice = AppIconChoice::from_preference(stored.as_ref());
        platform_blocking(move || crate::app_icon::sync_window_icons(&store, &choice))
            .await
            .map(|()| serde_json::json!({ "ok": true }))
    }

    /// headless 构建没有桌面进程窗口可补设：与「其余平台无操作」一致，直接成功。
    #[cfg(not(feature = "desktop"))]
    #[allow(clippy::unused_async, reason = "与桌面构建的处理器签名一致")]
    async fn platform_sync_window_icons(&self) -> Result<serde_json::Value, RpcErrorData> {
        Ok(serde_json::json!({ "ok": true }))
    }

    async fn ui_connected(&self) {
        self.local.shell.ui_connected().await;
    }

    async fn ui_disconnected(&self) {
        self.local.shell.ui_disconnected().await;
    }
}

fn capture_request_value(params: &serde_json::Value) -> &serde_json::Value {
    params.get("request").unwrap_or(params)
}

fn system_open_origin(params: &serde_json::Value) -> CaptureOrigin {
    if params
        .get("contextUnknown")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        CaptureOrigin::SystemOpenUnknownContext
    } else {
        CaptureOrigin::SystemOpen
    }
}

fn system_open_item_count(item: &serde_json::Value) -> usize {
    if item.get("path").is_some() {
        1
    } else {
        capture_request_value(item)
            .get("url")
            .and_then(serde_json::Value::as_str)
            .map_or(1, system_open_link_count)
    }
}

fn capture_request(
    params: &serde_json::Value,
) -> Result<fluxdown_protocol::DownloadRequest, RpcErrorData> {
    serde_json::from_value(capture_request_value(params).clone()).map_err(|error| {
        tracing::debug!(error = %error, "rejected capture request");
        RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
    })
}

fn required_string(params: &serde_json::Value, field: &str) -> Result<String, RpcErrorData> {
    params
        .get(field)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid_field(field))
}

fn required_i64(params: &serde_json::Value, field: &str) -> Result<i64, RpcErrorData> {
    params
        .get(field)
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| invalid_field(field))
}

fn pagination(params: &serde_json::Value) -> Result<(u32, u32), RpcErrorData> {
    let page = params
        .get("page")
        .map_or(Some(1), serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| invalid_field("page"))?;
    let page_size = params
        .get("pageSize")
        .map_or(Some(20), serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| (1..=100).contains(value))
        .ok_or_else(|| invalid_field("pageSize"))?;
    Ok((page, page_size))
}

fn update_error(error: UpdateError) -> RpcErrorData {
    match error {
        UpdateError::InvalidChannel(_) => invalid_field("channel"),
        UpdateError::Http(_) | UpdateError::Status(_) => {
            RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
        }
        UpdateError::Client(_) | UpdateError::Decode(_) => {
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
        }
        UpdateError::NoUpdate => RpcErrorData::new(ApplicationErrorCode::Conflict, false),
        UpdateError::Manual(_) => RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
    }
}

/// 提示音试听失败 → RPC 错误：值非法 = `InvalidArgument(value)`；文件缺失 / 类型不支持 / 播放器失败
/// 都带 `soundUnplayable` 原因，供客户端给出可操作文案。
fn sound_preview_error(error: crate::sound::PreviewError) -> RpcErrorData {
    use crate::sound::{PlaybackError, PreviewError};
    match error {
        PreviewError::InvalidValue => invalid_field("value"),
        PreviewError::UnsupportedType(_) => {
            invalid_field("value").with_reason(fluxdown_protocol::ErrorReason::SoundUnplayable)
        }
        PreviewError::Playback(PlaybackError::Missing(_)) => {
            RpcErrorData::new(ApplicationErrorCode::NotFound, false)
                .with_reason(fluxdown_protocol::ErrorReason::SoundUnplayable)
        }
        PreviewError::Playback(PlaybackError::Unsupported) => {
            RpcErrorData::new(ApplicationErrorCode::Unsupported, false)
        }
        PreviewError::Playback(PlaybackError::Failed(_)) => {
            RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
                .with_reason(fluxdown_protocol::ErrorReason::SoundUnplayable)
        }
    }
}

fn subscription_params<'a>(
    params: &'a mut serde_json::Value,
    name: &str,
    desktop: bool,
    server: bool,
) -> Result<&'a mut serde_json::Map<String, serde_json::Value>, RpcErrorData> {
    let obj = params
        .as_object_mut()
        .ok_or_else(|| invalid_field("params"))?;
    obj.remove("_subscriptionSession");
    obj.remove("_remoteSession");
    let local_grant = matches!(
        name,
        method::AGENT_SUBSCRIPTION_AUTHORIZE | method::AGENT_SUBSCRIPTION_REVOKE
    );
    let directory = matches!(
        name,
        method::AGENT_SUBSCRIPTION_CREDENTIAL | method::AGENT_SUBSCRIPTION_FOLDERS
    ) || obj
        .get("providerId")
        .and_then(serde_json::Value::as_str)
        .is_some_and(crate::api_host::directory_provider);
    if (!desktop && local_grant) || (!desktop && !server && directory) {
        return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
    }
    if name == method::DAEMON_RSS_VALIDATE && !desktop && !server {
        if obj.get("discoveryPage").is_some_and(|page| !page.is_null()) {
            return Err(RpcErrorData::new(ApplicationErrorCode::Unsupported, false));
        }
        obj.remove("discover");
    }
    Ok(obj)
}

fn invalid_field(field: &str) -> RpcErrorData {
    RpcErrorData {
        field: Some(field.to_owned()),
        ..RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
    }
}

/// 非任务字段的当前投影（会话、网关、云设备、远程任务……）：取头形态，不克隆任务表。
fn agent_snapshot(
    events: &AgentEventHub,
) -> Result<fluxdown_protocol::AgentSnapshot, RpcErrorData> {
    match events.wire_snapshot().body {
        fluxdown_protocol::SnapshotBody::Agent(snapshot) => Ok(*snapshot),
        fluxdown_protocol::SnapshotBody::Daemon(_) => {
            Err(RpcErrorData::new(ApplicationErrorCode::Internal, false))
        }
    }
}

fn cloud_devices_from_value(
    value: &serde_json::Value,
) -> Result<Vec<fluxdown_protocol::CloudDevice>, RpcErrorData> {
    let devices = value
        .get("devices")
        .or_else(|| value.get("value"))
        .unwrap_or(value)
        .clone();
    serde_json::from_value(devices).map_err(|error| internal_error("cloud device list", error))
}

fn capture_value<T: serde::Serialize>(
    result: Result<T, CaptureError>,
) -> Result<serde_json::Value, RpcErrorData> {
    match result {
        Ok(value) => {
            serde_json::to_value(value).map_err(|error| internal_error("capture result", error))
        }
        Err(CaptureError::Full | CaptureError::Stopping | CaptureError::NotDelivered) => {
            Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                .with_reason(ErrorReason::RpcRequestNotSubmitted))
        }
        Err(CaptureError::NotFound) => {
            Err(RpcErrorData::new(ApplicationErrorCode::NotFound, false))
        }
        Err(CaptureError::Busy) => Err(RpcErrorData::new(ApplicationErrorCode::Conflict, true)),
        Err(
            CaptureError::InvalidGroup
            | CaptureError::InvalidBatchContext
            | CaptureError::LocalContextRequired,
        ) => Err(RpcErrorData::new(
            ApplicationErrorCode::InvalidArgument,
            false,
        )),
        Err(CaptureError::Daemon(error))
            if error.reason == Some(ErrorReason::DispatchDeliveryUncertain) =>
        {
            Err(error.with_reason(ErrorReason::RpcReplyLost))
        }
        Err(CaptureError::Daemon(error)) => Err(error),
        Err(CaptureError::Json(_)) => Err(RpcErrorData::new(
            ApplicationErrorCode::InvalidArgument,
            false,
        )),
        Err(CaptureError::Platform(_)) => {
            Err(RpcErrorData::new(ApplicationErrorCode::Internal, false))
        }
    }
}

fn diagnostics_value<T>(result: Result<T, DiagnosticsError>) -> Result<T, RpcErrorData> {
    use crate::permission::PermissionError;
    use fluxdown_protocol::ErrorReason;

    if let Err(error) = &result {
        tracing::warn!(error = %error, "doctor action failed");
    }
    result.map_err(|error| match error {
        DiagnosticsError::InvalidAction(_) => {
            RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        }
        DiagnosticsError::Platform(error) => platform_error_data(error),
        DiagnosticsError::Daemon(error) => error,
        DiagnosticsError::State(_)
        | DiagnosticsError::Io(_)
        | DiagnosticsError::Export(_)
        | DiagnosticsError::Notification(_)
        | DiagnosticsError::Permission(PermissionError::Failed(_) | PermissionError::TimedOut(_)) => {
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
        }
        DiagnosticsError::Permission(PermissionError::Cancelled) => {
            RpcErrorData::new(ApplicationErrorCode::Cancelled, false)
                .with_reason(ErrorReason::ElevationCancelled)
        }
        DiagnosticsError::Permission(PermissionError::ElevationUnavailable(_)) => {
            RpcErrorData::new(ApplicationErrorCode::Unsupported, false)
                .with_reason(ErrorReason::ElevationUnavailable)
        }
        DiagnosticsError::Permission(PermissionError::RunningElevated) => {
            RpcErrorData::new(ApplicationErrorCode::Unsupported, false)
                .with_reason(ErrorReason::RunningElevated)
        }
        DiagnosticsError::Permission(PermissionError::NotApplicable(_)) => {
            RpcErrorData::new(ApplicationErrorCode::Unsupported, false)
                .with_reason(ErrorReason::RepairNotApplicable)
        }
        DiagnosticsError::RepairIncomplete(_) => {
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
                .with_reason(ErrorReason::RepairIncomplete)
        }
    })
}

fn parse_params<T: serde::de::DeserializeOwned>(
    params: Option<serde_json::Value>,
) -> Result<T, RpcErrorData> {
    serde_json::from_value(params_or_empty(params)).map_err(|error| {
        tracing::debug!(error = %error, "rejected RPC params");
        RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
    })
}

/// 序列化失败 / 云端响应畸形是 agent 自身或云端的问题：记录根因，对外折叠成 `Internal`。
fn internal_error(context: &str, error: impl std::fmt::Display) -> RpcErrorData {
    tracing::error!(context, error = %error, "agent RPC internal error");
    RpcErrorData::new(ApplicationErrorCode::Internal, false)
}

fn to_value<T: serde::Serialize>(value: T) -> Result<serde_json::Value, RpcErrorData> {
    serde_json::to_value(value).map_err(|error| internal_error("serialize RPC result", error))
}

/// 在阻塞线程上执行同步 OS 集成调用。
async fn platform_blocking<T: Send + 'static>(
    action: impl FnOnce() -> Result<T, PlatformError> + Send + 'static,
) -> Result<T, RpcErrorData> {
    tokio::task::spawn_blocking(action)
        .await
        .map_err(|error| internal_error("platform task join", error))?
        .map_err(platform_error_data)
}

/// 系统交来的链接 / 文件因关联已关闭而未建任务。
fn ignored_capture() -> serde_json::Value {
    serde_json::json!({ "ignored": true })
}

/// 应用系统集成变更后返回最新 `PlatformIntegrationDto`。
async fn platform_integration_apply(
    action: impl FnOnce() -> Result<(), PlatformError> + Send + 'static,
) -> Result<serde_json::Value, RpcErrorData> {
    platform_blocking(move || {
        action()?;
        Ok(crate::platform::integration_status())
    })
    .await
    .and_then(to_value)
}

fn platform_error_data(error: PlatformError) -> RpcErrorData {
    match error {
        PlatformError::InvalidScheme(_) => invalid_field("scheme"),
        PlatformError::Unsupported(_) => {
            RpcErrorData::new(ApplicationErrorCode::Unsupported, false)
        }
        PlatformError::NotFound(path) => {
            tracing::debug!(path = %path.display(), "platform target is missing");
            RpcErrorData::new(ApplicationErrorCode::NotFound, false)
        }
        PlatformError::Declined => RpcErrorData::new(ApplicationErrorCode::Cancelled, false),
        error @ (PlatformError::Io(_) | PlatformError::Failed(_)) => {
            internal_error("platform action", error)
        }
    }
}

/// 读取待上传的本机文件；必须是存在的普通文件且不超过 daemon 请求体上限。
async fn read_upload_file(path: &Path, kind: BlobKind) -> Result<Vec<u8>, RpcErrorData> {
    let metadata = tokio::fs::metadata(path).await.map_err(|error| {
        tracing::debug!(path = %path.display(), error = %error, "upload file is not readable");
        invalid_field("path")
    })?;
    if !metadata.is_file()
        || usize::try_from(metadata.len()).map_or(true, |len| len > kind.max_bytes())
    {
        return Err(invalid_field("path"));
    }
    tokio::fs::read(path)
        .await
        .map_err(|error| internal_error("read upload file", error))
}

fn blob_value(result: Result<String, BlobError>) -> Result<String, RpcErrorData> {
    result.map_err(|error| match error {
        BlobError::Status(401 | 403) => {
            RpcErrorData::new(ApplicationErrorCode::Unauthorized, false)
        }
        BlobError::Status(413) => invalid_field("path"),
        BlobError::Http(_) | BlobError::Status(_) => {
            RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
        }
        BlobError::Url(_) | BlobError::Decode => {
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
        }
    })
}

/// 32 字节随机用户 token 的十六进制表示。
fn generate_user_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

/// 管理 API / MCP 端点强制鉴权（空 token → 403）：任一开关由关转开且当前用户 token
/// 为空时生成随机 token，避免开启即全部请求被拒。已有 token 一律保留；
/// 显式清空 token 时的开关联动关闭由 `gateway_patch` 处理。
pub(crate) fn ensure_forced_auth_token(
    state: &mut crate::state::AgentState,
    api_was_enabled: bool,
    mcp_was_enabled: bool,
) {
    let turned_on = (state.gateway.api_enabled && !api_was_enabled)
        || (state.gateway.mcp_enabled && !mcp_was_enabled);
    if turned_on && state.gateway_user_token.trim().is_empty() {
        state.gateway_user_token = generate_user_token();
        state.gateway.user_token_configured = true;
    }
}

/// 局域网暴露面必须有 token：局域网监听且接管 / aria2 兼容端点任一开启时，空 token 等于向
/// 同网段匿名开放（这两个端点空 token 不鉴权）。CORS 放开不在此列：等同 aria2 的
/// `--rpc-allow-origin-all`，用户可显式选择空 token 开启（提交仍弹确认框）。缺 token 时生成
/// 随机 token，返回是否发生了改动；已有 token 一律保留。server 模式的空密钥表示尚未完成
/// 首次设置，由兼容 API 自身拒绝，调用方不得对它调用本函数。
pub(crate) fn ensure_exposed_auth_token(state: &mut crate::state::AgentState) -> bool {
    let exposed = state.gateway.lan_enabled
        && (state.gateway.takeover_enabled || state.gateway.jsonrpc_enabled);
    if exposed && state.gateway_user_token.trim().is_empty() {
        state.gateway_user_token = generate_user_token();
        state.gateway.user_token_configured = true;
        return true;
    }
    false
}

fn remote_value<T: serde::Serialize>(
    result: Result<T, RemoteError>,
) -> Result<serde_json::Value, RpcErrorData> {
    result
        .map_err(RemoteError::into_rpc_error)
        .and_then(to_value)
}

fn params_or_empty(params: Option<serde_json::Value>) -> serde_json::Value {
    params.unwrap_or_else(|| serde_json::json!({}))
}

fn cloud_value<T: serde::Serialize>(
    result: Result<T, CloudError>,
) -> Result<serde_json::Value, RpcErrorData> {
    result.map_err(cloud_error_data).and_then(to_value)
}

/// 云端错误 → RPC 错误（`reason` 承载云端错误码的细分含义，契约 §3）。原始消息只进日志。
fn cloud_error_data(error: CloudError) -> RpcErrorData {
    tracing::debug!(
        status = ?error.status,
        code = ?error.code,
        message = %error.message,
        "FluxCloud request failed"
    );
    error.to_rpc_error()
}

fn assistant_value<T: serde::Serialize>(
    result: Result<T, AssistantError>,
) -> Result<serde_json::Value, RpcErrorData> {
    result.map_err(assistant_error_data).and_then(to_value)
}

fn assistant_ok(result: Result<(), AssistantError>) -> Result<serde_json::Value, RpcErrorData> {
    result
        .map(|()| serde_json::json!({ "ok": true }))
        .map_err(assistant_error_data)
}

/// 助手错误 → RPC 错误。RPC 错误体不带文本：可读原因进日志;提问 / 刷新配置失败另记入
/// `AssistantStateDto.last_error_message`,由 UI 展示。
fn assistant_error_data(error: AssistantError) -> RpcErrorData {
    tracing::debug!(
        code = ?error.data.code,
        message = %error.message,
        "assistant request failed"
    );
    error.data
}

fn sync_value(
    result: Result<(), crate::sync::SyncError>,
) -> Result<serde_json::Value, RpcErrorData> {
    result
        .map(|()| serde_json::json!({ "ok": true }))
        .map_err(sync_error_data)
}

fn sync_error_data(error: crate::sync::SyncError) -> RpcErrorData {
    use crate::sync::SyncError;
    match error {
        SyncError::Cloud(error) => cloud_error_data(error),
        SyncError::Daemon(error) => error,
        SyncError::InvalidValue(message) => {
            tracing::debug!(%message, "rejected synced preference value");
            RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        }
        SyncError::Rejected { reason, field } => RpcErrorData {
            field,
            reason: Some(reason),
            ..RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        },
        SyncError::UnknownKey(key) => {
            tracing::debug!(%key, "rejected a key outside the sync catalog");
            invalid_field("keys")
        }
        SyncError::NotFound(id) => {
            tracing::debug!(%id, "sync item not found");
            RpcErrorData::new(ApplicationErrorCode::NotFound, false)
        }
        SyncError::Disabled => RpcErrorData::new(ApplicationErrorCode::Conflict, false),
        SyncError::AccountChanged => RpcErrorData::new(ApplicationErrorCode::Unavailable, true),
        SyncError::DaemonNotReady => RpcErrorData::new(ApplicationErrorCode::Unavailable, true),
        SyncError::Protocol(message) => internal_error("config sync protocol", message),
        SyncError::State(error) => internal_error("agent state", error),
    }
}

#[derive(Clone)]
struct GatewayState {
    service: Arc<GatewayService>,
    bearer: Arc<str>,
    cancel: CancellationToken,
    /// server 模式：浏览器鉴权与访问密钥；桌面形态为 `None`。
    server: Option<Arc<ServerHandle>>,
    /// 桌面形态 `/rpc` 的按来源失败节流（server 模式用 [`ServerHandle`] 自己的那份）。
    throttle: Arc<AuthThrottle>,
}

/// 在同一 listener 合并兼容 API 与官方 `/rpc`；server 模式再合并初始化 / 文件面 / SPA。
#[allow(
    clippy::too_many_arguments,
    reason = "gateway composition explicitly carries the private endpoint publication directory"
)]
pub async fn serve(
    listener: TcpListener,
    ipc: Option<IpcListener>,
    service: Arc<GatewayService>,
    api_host: Arc<AgentApiHost>,
    api_config: fluxdown_api::server::ApiServerConfig,
    bearer: String,
    cancel: CancellationToken,
    server: Option<Arc<ServerHandle>>,
    endpoint_dir: Option<PathBuf>,
) -> Result<(), std::io::Error> {
    let state = GatewayState {
        service: service.clone(),
        bearer: Arc::from(bearer.as_str()),
        cancel: cancel.clone(),
        server: server.clone(),
        throttle: Arc::new(AuthThrottle::default()),
    };
    let rpc = Router::new()
        .route("/rpc", get(rpc_upgrade))
        .route("/api/web/plugin-images/{session}/{id}", get(plugin_image))
        .route("/api/web/rss-images", get(rss_image))
        .with_state(state);
    let app = fluxdown_api::server::api_router(api_host, api_config).merge(rpc);
    // SPA fallback 只在 server 模式挂载，且 API / `/rpc` 路由优先。
    let app = match server {
        Some(server) => app.merge(crate::server_mode::router(server)),
        None => app,
    };
    service
        .listener_control
        .run(listener, ipc, app, bearer, cancel, endpoint_dir)
        .await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RssImageQuery {
    source_id: String,
    guid: String,
    index: u8,
}

async fn rss_image(
    State(state): State<GatewayState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<RssImageQuery>,
) -> Response {
    use base64::Engine as _;
    if let Err(status) = authorize_image(&state, peer.ip(), &headers).await {
        return status.into_response();
    }
    let payload: serde_json::Value = match state.service.daemon.call(
        method::DAEMON_RSS_GET_IMAGE,
        Some(serde_json::json!({"sourceId": query.source_id, "guid": query.guid, "index": query.index})),
    ).await {
        Ok(payload) => payload,
        Err(error)
            if error.reason == Some(fluxdown_protocol::ErrorReason::RssImageProxyUnverifiable) =>
        {
            return (
                StatusCode::FORBIDDEN,
                [
                    (RSS_IMAGE_PROXY_UNVERIFIABLE_HEADER, "1"),
                    (header::CACHE_CONTROL.as_str(), "no-store"),
                ],
            )
                .into_response();
        }
        Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
    };
    let Some(encoded) = payload.get("pngBase64").and_then(serde_json::Value::as_str) else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let Ok(png) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if png.len() > 512 * 1024 {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        png,
    )
        .into_response()
}

async fn authorize_image(
    state: &GatewayState,
    peer: std::net::IpAddr,
    headers: &HeaderMap,
) -> Result<(), StatusCode> {
    if crate::server_mode::bearer_token(headers).is_none()
        || !crate::server_mode::origin_allowed(headers)
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    match state.server.as_deref() {
        Some(server) => {
            server
                .authorize_rpc_from(peer, headers, &state.bearer)
                .await
        }
        None => {
            authorize_desktop_rpc(
                &state.service,
                &state.throttle,
                &state.bearer,
                peer,
                headers,
            )
            .await
        }
    }
    .map(|_| ())
}

async fn plugin_image(
    State(state): State<GatewayState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    AxumPath((session, id)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(status) = authorize_image(&state, peer.ip(), &headers).await {
        return status.into_response();
    }
    match state.service.blobs.plugin_image(&session, &id).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, "no-store"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        Err(BlobError::Status(status)) => StatusCode::from_u16(status)
            .unwrap_or(StatusCode::BAD_GATEWAY)
            .into_response(),
        Err(error) => {
            tracing::warn!(error = %error, "plugin image proxy failed");
            StatusCode::BAD_GATEWAY.into_response()
        }
    }
}

pub async fn load_or_create_bearer(
    data_dir: &Path,
    override_path: Option<&Path>,
) -> Result<String, std::io::Error> {
    let path = override_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| data_dir.join("agent.token"));
    match tokio::fs::read_to_string(&path).await {
        Ok(value) if !value.trim().is_empty() => return Ok(value.trim().to_owned()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        // 读不了（ACL 只授权给重装前的旧账户 SID、内容不是 UTF-8）：删掉后重建；桌面每次连接前
        // 重读 bearer。删不掉时带上原因失败，不让 rename 报一个看不出缘由的拒绝访问。
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error, "agent token is unreadable; replacing it");
            if let Err(remove) = tokio::fs::remove_file(&path).await
                && remove.kind() != std::io::ErrorKind::NotFound
            {
                return Err(std::io::Error::new(
                    remove.kind(),
                    format!(
                        "agent token {} is unreadable ({error}) and cannot be replaced: {remove}",
                        path.display()
                    ),
                ));
            }
        }
    }
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let parent = path.parent().unwrap_or(data_dir);
    tokio::fs::create_dir_all(parent).await?;
    if override_path.is_none() {
        crate::state::set_private_dir_permissions(parent).await?;
    }
    let temp = temporary_path(&path);
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)
        .await?;
    file.write_all(token.as_bytes()).await?;
    file.write_all(b"\n").await?;
    file.sync_all().await?;
    drop(file);
    crate::state::set_private_file_permissions(&temp).await?;
    crate::state::apply_windows_acl(&temp)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    tokio::fs::rename(temp, path).await?;
    Ok(token)
}

async fn rpc_upgrade(
    State(state): State<GatewayState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    // 凭据种类与「本机来源」都在建连时一次判定，整条连接沿用：桌面宿主的 `agent.token` 本就在
    // 本机；server 模式见 `ServerHandle::local_platform_permitted`（字面本机来源或显式 env 放行）。
    // 设备控制凭据两种模式下都不是本机来源；桌面形态的访问密钥同样不是（远端客户端用它连接）。
    let (upgrade, session) = match state.server.as_deref() {
        Some(server) => {
            let credential = match server
                .authorize_rpc_from(peer.ip(), &headers, &state.bearer)
                .await
            {
                Ok(credential) => credential,
                Err(status) => return status.into_response(),
            };
            let allow_local_platform = !matches!(credential, RpcCredential::Device { .. })
                && server.local_platform_permitted(peer.ip(), &headers);
            // 浏览器经子协议携带密钥：必须回显 `fluxdown.rpc.v1`，否则浏览器会断开握手。
            (
                upgrade.protocols([crate::server_mode::RPC_SUBPROTOCOL]),
                SessionContext::new(allow_local_platform, credential),
            )
        }
        None => {
            let credential = match authorize_desktop_rpc(
                &state.service,
                &state.throttle,
                &state.bearer,
                peer.ip(),
                &headers,
            )
            .await
            {
                Ok(credential) => credential,
                Err(status) => return status.into_response(),
            };
            let allow_local_platform = matches!(credential, RpcCredential::Agent);
            (
                upgrade,
                SessionContext::new(allow_local_platform, credential),
            )
        }
    };
    upgrade
        .on_upgrade(move |socket| run_socket(socket, state.service, state.cancel, session))
        .into_response()
}

/// 桌面形态 `/rpc` 升级鉴权，凭据只认 `Authorization: Bearer`：`agent.token`、访问密钥（开启局域网
/// 访问后远端客户端——如原生移动端「访问密钥」模式——用它连接），以及互联服务校验通过（名册里该
/// 设备被授权控制本机、未被撤销、HMAC 一致）的设备控制凭据。浏览器无法给 WebSocket 设
/// `Authorization`，跨站网页因此出示不了任何凭据。与 server 模式一样按来源节流：同一来源连续失败
/// 过多后锁定（429），回环来源不计。
async fn authorize_desktop_rpc(
    service: &GatewayService,
    throttle: &AuthThrottle,
    agent_bearer: &str,
    peer: std::net::IpAddr,
    headers: &HeaderMap,
) -> Result<RpcCredential, StatusCode> {
    let now = std::time::Instant::now();
    if throttle.is_locked(peer, now) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let Some(presented) = crate::server_mode::bearer_token(headers) else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let credential = if constant_time_eq(presented.as_bytes(), agent_bearer.as_bytes()) {
        Some(RpcCredential::Agent)
    } else if crate::server_mode::key_matches(&service.api_token, presented) {
        Some(RpcCredential::AccessKey(presented.to_owned()))
    } else {
        match &service.link {
            Some(link) => crate::server_mode::device_credential(link, presented).await?,
            None => None,
        }
    };
    match credential {
        Some(credential) => {
            throttle.record_success(peer);
            Ok(credential)
        }
        None => {
            throttle.record_failure(peer, now);
            Err(StatusCode::UNAUTHORIZED)
        }
    }
}

/// 连接循环只读套接字、受理请求，并把应答 / 控制帧放进有序出站通道；套接字写端由
/// [`run_writer`] 独占，事件经 [`EventPump`] 合并后由它写出（见 `event_pump` 模块）。
/// 因此慢客户端（套接字写慢）不会让广播接收停摆，也就不会因落后而 4009 断线重拉快照。
async fn run_socket(
    socket: WebSocket,
    service: Arc<GatewayService>,
    cancel: CancellationToken,
    session: SessionContext,
) {
    let mut ready = false;
    let mut ui_client = false;
    let mut ui_snapshot_sent = false;
    let mut launch_owner = None;
    let mut legacy_desktop = false;
    let mut legacy_snapshot_ready = None;
    let mut legacy_pending_page = None;
    let mut ui_acknowledges_bootstrap = false;
    let mut torrent_import = service.daemon.torrent_import_support();
    let mut advertised_torrent_import = false;
    let (sink, mut incoming_frames) = socket.split();
    let (out, outbox) = tokio::sync::mpsc::channel(OUTBOX_CAPACITY);
    let mut events = EventPump::new();
    let writer = tokio::spawn(run_writer(sink, outbox, events.reader()));
    // 请求按「通道」并发处理：同一通道内严格按到达顺序，慢的云端 RPC 不再阻塞事件转发
    // 与 daemon 命令。
    let mut lanes: Option<RequestLanes> = None;
    let mut responses: Option<tokio::sync::mpsc::Receiver<RpcResponse>> = None;
    let mut pending_responses = 0;
    let mut refreshing_capabilities = false;
    let mut refresh_rejections = Vec::new();
    let lifecycle = &service.local.lifecycle;
    // 撤销订阅：访问密钥被改 / 名册里设备记录变化之后重新校验本会话的凭据。
    let mut key_changes = matches!(session.auth.credential(), RpcCredential::AccessKey(_))
        .then(|| service.access_key_epoch.subscribe());
    let mut roster_changes = match (session.auth.credential(), &service.link) {
        (RpcCredential::Device { .. }, Some(link)) => Some(link.subscribe_roster()),
        _ => None,
    };
    // 订阅之后补一次校验：覆盖「升级时通过校验、订阅前凭据已被撤销」的窗口。
    if !service.session_still_valid(&session.auth).await {
        send_close(
            &out,
            CLOSE_CODE_CREDENTIAL_REVOKED,
            CLOSE_REASON_CREDENTIAL_REVOKED,
        )
        .await;
        finish_writer(out, writer).await;
        return;
    }
    loop {
        // Daemon shutdown also changes the forwarded capabilities. An orderly
        // quit or restart owns the terminal frame and sends it after lease release.
        if refreshing_capabilities && pending_responses == 0 && !lifecycle.quit_requested() {
            // A page failure makes some clients tear down immediately. The writer's
            // FIFO must put admitted replies on the wire before any refresh failure.
            for (response, legacy_page) in refresh_rejections {
                let sent = if legacy_page {
                    send_legacy_page_rejection(&out, &response).await
                } else {
                    send_json(&out, &response).await
                };
                if sent.is_err() {
                    break;
                }
            }
            send_close(&out, 1001, CLOSE_REASON_CAPABILITIES_CHANGED).await;
            break;
        }
        tokio::select! {
            _ = cancel.cancelled() => {
                // 完全退出时客户端必须停止重连 / 重拉；仅 agent 退出（SIGTERM）时允许重拉；
                // headless 服务器为更新重启时浏览器保持重连（见 `Lifecycle::close_reason`）。
                send_close(&out, 1001, lifecycle.close_reason()).await;
                break;
            }
            // 写端已退出（写失败或 4009 已发出）：连接结束。
            () = out.closed() => break,
            // Stop admitting work, but keep reading the remote heartbeat.
            () = wait_torrent_import_change(&mut torrent_import, advertised_torrent_import), if ready && (!ui_client || ui_snapshot_sent) && !refreshing_capabilities && !lifecycle.quit_requested() => {
                // Quit can start while the watch is waiting for the daemon to stop.
                if lifecycle.quit_requested() { continue; }
                refreshing_capabilities = true;
                let gate = (ui_acknowledges_bootstrap || legacy_desktop).then(|| events.desktop_launch_gate());
                if start_capability_drain(&out, &mut launch_owner, gate).await.is_err() { break; }
            }
            written = wait_legacy_snapshot(&mut legacy_snapshot_ready), if !refreshing_capabilities => {
                legacy_snapshot_ready = None;
                if written && finish_legacy_bootstrap(
                    &out, &service.local.shell, &torrent_import, advertised_torrent_import,
                    &mut launch_owner, &mut refreshing_capabilities,
                    events.desktop_launch_gate(),
                ).await.is_err() { break; }
            }
            incoming = incoming_frames.next() => {
                let text = match incoming {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => break,
                };
                let request = serde_json::from_str::<RpcRequest>(&text);
                // The socket and the watch can become ready in the same select turn.
                if refreshing_capabilities
                    || (ready && (!ui_client || ui_snapshot_sent) && !lifecycle.quit_requested()
                        && *torrent_import.borrow() != advertised_torrent_import)
                {
                    if !refreshing_capabilities {
                        refreshing_capabilities = true;
                        let gate = (ui_acknowledges_bootstrap || legacy_desktop).then(|| events.desktop_launch_gate());
                        if start_capability_drain(&out, &mut launch_owner, gate).await.is_err() { break; }
                    }
                    let rejection = match request {
                        Ok(request)
                            if request.method == method::SYSTEM_PING
                                && request.validate().is_ok()
                                && request.params.as_ref().is_none_or(|params| {
                                    params.as_object().is_some_and(serde_json::Map::is_empty)
                                }) =>
                        {
                            // Remote mobile heartbeats must not time out while an
                            // admitted call finishes. This does not admit UI readiness.
                            let response = service.call_with(&session, request).await;
                            if send_json(&out, &response).await.is_err() { break; }
                            continue;
                        }
                        // Excess work was not admitted. The capability close fails it
                        // after admitted replies drain, without blocking heartbeat intake.
                        _ if refresh_rejections.len() >= OUTBOX_CAPACITY => continue,
                        Ok(request) => {
                            let legacy_page = legacy_desktop && request.method == method::SYSTEM_TASK_PAGE;
                            (not_submitted(request, fluxdown_protocol::ErrorReason::RpcCapabilitiesRefreshing), legacy_page)
                        }
                        Err(error) => (RpcResponse::parse_failure(error.to_string()), false),
                    };
                    refresh_rejections.push(rejection);
                    continue;
                }
                let request = match request {
                    Ok(request) => request,
                    Err(error) => {
                        let response = RpcResponse::parse_failure(error.to_string());
                        if send_json(&out, &response).await.is_err() { break; }
                        continue;
                    }
                };
                if !ready && request.method == method::SYSTEM_SHUTDOWN && request.validate().is_ok() {
                    // 握手前也受理：协议版本不兼容的新桌面程序靠它替换旧 agent。
                    let response = RpcResponse::success(request.id, serde_json::json!({ "ok": true }));
                    if send_json(&out, &response).await.is_err() {
                        tracing::debug!("gateway shutdown acknowledgement failed; quit not requested");
                        break;
                    }
                    service.local.lifecycle.request_quit();
                    continue;
                }
                if !ready {
                    let id = request.id.clone();
                    match validate_first_request(&request, ServiceRole::Agent) {
                        Ok(hello) => {
                            ready = true;
                            ui_client = declares_selection_ui(&hello);
                            let batch_notices = hello.capabilities.iter().any(|capability|
                                capability == method::CAPABILITY_CLIENT_CAPTURE_BATCH_NOTICES);
                            ui_acknowledges_bootstrap = session.allow_local_platform && ui_client
                                && hello.capabilities.iter()
                                    .any(|capability| capability == method::CAPABILITY_CLIENT_UI_READY);
                            // Selection-only peers include mobile and web. Only the known
                            // legacy desktop client expects launch replay after its snapshot.
                            legacy_desktop = session.allow_local_platform && ui_client
                                && !ui_acknowledges_bootstrap
                                && hello.client_name == "fluxdown-desktop";
                            if ui_client { service.ui_connected().await; }
                            let (receiver, session_lanes, response_rx) = service.open_session(&session);
                            lanes = Some(session_lanes);
                            responses = Some(response_rx);
                            advertised_torrent_import = *torrent_import.borrow_and_update();
                            let mut hello = service.session_hello(session.allow_local_platform, advertised_torrent_import);
                            if cfg!(target_os = "linux") && service.server_mode
                                && !matches!(session.auth.credential(), RpcCredential::Device { .. })
                            {
                                hello.capabilities.push(method::CAPABILITY_AGENT_SUBSCRIPTION_TOOLS.to_owned());
                            }
                            if ui_acknowledges_bootstrap {
                                events.desktop_launch_gate().begin_bootstrap();
                                hello.capabilities.push(method::CAPABILITY_CLIENT_UI_READY.to_owned());
                            }
                            let result = match serde_json::to_value(hello) {
                                Ok(result) => result,
                                Err(_) => break,
                            };
                            let response = RpcResponse::success(id, result);
                            if legacy_desktop {
                                let Ok(text) = serde_json::to_string(&response) else { break; };
                                if out.send(WriterMessage::LegacyHello {
                                    frame: Message::Text(text.into()),
                                    pending: service.local.shell.pending_task_windows(),
                                }).await.is_err() { break; }
                            } else if send_json(&out, &response).await.is_err() { break; }
                            events.attach(receiver, MAX_PENDING_FRAMES, batch_notices);
                        }
                        Err(data) => {
                            let response = RpcResponse::failure(id, RpcErrorObject::application("hello rejected", data));
                            if send_json(&out, &response).await.is_err() { break; }
                        }
                    }
                    continue;
                }
                // Track selection UI snapshots independently of launch ownership, which
                // paged desktops acquire only after the last required table page.
                if ui_client && (!ui_snapshot_sent || (legacy_desktop && launch_owner.is_none()))
                    && request.method == method::SYSTEM_SNAPSHOT
                {
                    let response = service.call_with(&session, request).await;
                    if legacy_desktop && let RpcResponse::Success(snapshot) = &response {
                        let Ok(text) = serde_json::to_string(&response) else { break; };
                        let (ready, received) = tokio::sync::oneshot::channel();
                        legacy_snapshot_ready = Some(received);
                        let daemon = &snapshot.result["body"]["snapshot"]["daemon"];
                        let msg = WriterMessage::LegacySnapshot {
                            frame: Message::Text(text.into()),
                            sequence: snapshot.result["sequence"].as_u64().unwrap_or_default(),
                            tasks: daemon["taskTotal"].is_u64(),
                            queue: daemon["queueTotal"].is_u64(),
                            ready,
                        };
                        if out.send(msg).await.is_err() { break; }
                    } else if send_json(&out, &response).await.is_err() { break; }
                    ui_snapshot_sent |= matches!(response, RpcResponse::Success(_));
                    continue;
                }
                if ui_acknowledges_bootstrap && request.method == method::SYSTEM_PING
                    && request.params.as_ref().and_then(|params| params.get("uiReady"))
                        .and_then(serde_json::Value::as_bool) == Some(true)
                {
                    let validation = request.validate().and_then(|()| {
                        if ui_snapshot_sent {
                            Ok(())
                        } else {
                            Err(RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false))
                        }
                    });
                    if let Err(data) = validation {
                        let response = RpcResponse::failure(
                            request.id, RpcErrorObject::application("UI readiness rejected", data),
                        );
                        if send_json(&out, &response).await.is_err() { break; }
                        continue;
                    }
                    let Ok(slot) = out.reserve().await else { break; };
                    {
                        let current = torrent_import.borrow();
                        if *current == advertised_torrent_import {
                            if send_ui_ready(
                                slot, &service.local.shell, request.id, &mut launch_owner,
                                events.desktop_launch_gate(),
                            ).is_err() { break; }
                            continue;
                        }
                    }
                    // Readiness may have raced the watch while waiting for outbox
                    // space. Retire ownership and defer the rejection as usual.
                    drop(slot);
                    refreshing_capabilities = true;
                    if start_capability_drain(
                        &out, &mut launch_owner, Some(events.desktop_launch_gate()),
                    ).await.is_err() { break; }
                    refresh_rejections.push((
                        not_submitted(request, fluxdown_protocol::ErrorReason::RpcCapabilitiesRefreshing),
                        false,
                    ));
                    continue;
                }
                if let Some(lanes) = &lanes {
                    let page = if legacy_desktop && legacy_pending_page.is_none()
                        && request.method == method::SYSTEM_TASK_PAGE
                    {
                        legacy_page_request(&request)
                    } else {
                        None
                    };
                    if let Some(rejected) = lanes.submit(request) {
                        if send_json(&out, &rejected).await.is_err() { break; }
                    } else {
                        pending_responses += 1;
                        if page.is_some() {
                            legacy_pending_page = page;
                        }
                    }
                }
            }
            response = receive_response(&mut responses), if responses.is_some() => {
                let Some(response) = response else { break; };
                let page = legacy_pending_page.take_if(|(id, _)| match &response {
                    RpcResponse::Success(success) => success.id == *id,
                    RpcResponse::Failure(failure) => failure.id.as_ref() == Some(&*id),
                });
                if send_legacy_page_or_reply(&out, &response, page.map(|(_, request)| request))
                    .await.is_err()
                {
                    break;
                }
                pending_responses -= 1;
            }
            () = wait_changed(&mut key_changes), if key_changes.is_some() => {
                if !service.session_still_valid(&session.auth).await {
                    send_close(&out, CLOSE_CODE_CREDENTIAL_REVOKED, CLOSE_REASON_CREDENTIAL_REVOKED).await;
                    break;
                }
            }
            () = wait_changed(&mut roster_changes), if roster_changes.is_some() => {
                if !service.session_still_valid(&session.auth).await {
                    send_close(&out, CLOSE_CODE_CREDENTIAL_REVOKED, CLOSE_REASON_CREDENTIAL_REVOKED).await;
                    break;
                }
            }
            completed = receive_lane_exit(&mut lanes), if lanes.is_some() => {
                match completed {
                    Some(Err(error)) => tracing::error!(error = %error, "gateway request lane panicked"),
                    Some(Ok(())) => tracing::warn!("gateway request lane stopped unexpectedly"),
                    None => tracing::warn!("gateway request lanes disappeared"),
                }
                break;
            }
        }
    }
    if let Some(owner) = launch_owner {
        let gate =
            (ui_acknowledges_bootstrap || legacy_desktop).then(|| events.desktop_launch_gate());
        let _ = owner.stop(gate);
    }
    session.diagnostics.close();
    finish_writer(out, writer).await;
    drop(events);
    if ui_client {
        service.ui_disconnected().await;
    }
    drop(responses);
    if let Some(lanes) = lanes {
        lanes.shutdown().await;
    }
}

fn send_ui_ready(
    slot: tokio::sync::mpsc::Permit<'_, WriterMessage>,
    shell: &Arc<ShellState>,
    id: fluxdown_protocol::RequestId,
    launch_owner: &mut Option<TaskWindowOwner>,
    gate: &DesktopLaunchGate,
) -> Result<(), serde_json::Error> {
    if launch_owner.is_some() {
        let response =
            RpcResponse::success(id, serde_json::json!({"ok": true, "taskWindowIds": []}));
        slot.send(WriterMessage::Frame(Message::Text(
            serde_json::to_string(&response)?.into(),
        )));
    } else {
        let (owner, pending) = shell.ui_bootstrap_ready(Some(gate));
        *launch_owner = Some(owner);
        // The claim is recoverable until the writer flushes the reply.
        slot.send(WriterMessage::UiReady { id, pending });
    }
    Ok(())
}

async fn wait_legacy_snapshot(ready: &mut Option<tokio::sync::oneshot::Receiver<()>>) -> bool {
    match ready {
        Some(ready) => ready.await.is_ok(),
        None => std::future::pending().await,
    }
}

fn legacy_page_request(
    request: &RpcRequest,
) -> Option<(
    fluxdown_protocol::RequestId,
    fluxdown_protocol::TablePageParams,
)> {
    let params = serde::Deserialize::deserialize(request.params.as_ref()?).ok()?;
    Some((request.id.clone(), params))
}

async fn send_legacy_page_or_reply(
    out: &tokio::sync::mpsc::Sender<WriterMessage>,
    response: &RpcResponse,
    request: Option<fluxdown_protocol::TablePageParams>,
) -> Result<(), ()> {
    if request.is_some() && matches!(response, RpcResponse::Failure(_)) {
        return send_legacy_page_rejection(out, response).await;
    }
    if let (Some(request), RpcResponse::Success(success)) = (request, response) {
        let section = match request.section {
            fluxdown_protocol::TableSection::Tasks => "tasks",
            fluxdown_protocol::TableSection::Queue => "queue",
        };
        if success.result["section"].as_str() == Some(section)
            && let Some(sequence) = success.result["sequence"].as_u64()
        {
            let text = serde_json::to_string(response).map_err(|_| ())?;
            return out
                .send(WriterMessage::LegacyPage {
                    frame: Message::Text(text.into()),
                    request,
                    sequence,
                    next: success.result["nextCursor"].as_str().map(str::to_owned),
                })
                .await
                .map_err(|_| ());
        }
    }
    send_json(out, response).await
}

async fn send_legacy_page_rejection(
    out: &tokio::sync::mpsc::Sender<WriterMessage>,
    response: &RpcResponse,
) -> Result<(), ()> {
    let text = serde_json::to_string(response).map_err(|_| ())?;
    out.send(WriterMessage::LegacyPageRejected(Message::Text(
        text.into(),
    )))
    .await
    .map_err(|_| ())
}

async fn finish_legacy_bootstrap(
    out: &tokio::sync::mpsc::Sender<WriterMessage>,
    shell: &Arc<ShellState>,
    torrent_import: &tokio::sync::watch::Receiver<bool>,
    advertised_torrent_import: bool,
    launch_owner: &mut Option<TaskWindowOwner>,
    refreshing_capabilities: &mut bool,
    gate: &DesktopLaunchGate,
) -> Result<(), ()> {
    let replay = {
        let current = torrent_import.borrow();
        if *current != advertised_torrent_import {
            *refreshing_capabilities = true;
        }
        if *refreshing_capabilities {
            None
        } else {
            let (owner, replay) = shell.ui_snapshot_ready();
            *launch_owner = Some(owner);
            replay
        }
    };
    if *refreshing_capabilities {
        return start_capability_drain(out, launch_owner, Some(gate)).await;
    }
    out.send(WriterMessage::LegacyReady(replay))
        .await
        .map_err(|_| ())
}

async fn start_capability_drain(
    out: &tokio::sync::mpsc::Sender<WriterMessage>,
    launch_owner: &mut Option<TaskWindowOwner>,
    gate: Option<&DesktopLaunchGate>,
) -> Result<(), ()> {
    // Retire synchronously before waiting for space. Captures that relied on
    // this connection before retirement must precede refresh rejections and close.
    let through = if let Some(owner) = launch_owner.take() {
        owner.stop(gate)
    } else {
        if let Some(gate) = gate {
            gate.retire_through(0);
        }
        None
    };
    out.send(WriterMessage::CapabilityDrain(through))
        .await
        .map_err(|_| ())
}

/// 应答序列化后放进出站通道；写端已退出时返回 `Err`。
async fn send_json<T: serde::Serialize>(
    out: &tokio::sync::mpsc::Sender<WriterMessage>,
    value: &T,
) -> Result<(), ()> {
    let text = serde_json::to_string(value).map_err(|_| ())?;
    out.send(WriterMessage::Frame(Message::Text(text.into())))
        .await
        .map_err(|_| ())
}

async fn send_close(
    out: &tokio::sync::mpsc::Sender<WriterMessage>,
    code: u16,
    reason: &'static str,
) {
    let close = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    if out.send(WriterMessage::Frame(close)).await.is_err() {
        tracing::debug!(close_code = code, "gateway peer closed before close frame");
    }
}

fn not_submitted(request: RpcRequest, reason: fluxdown_protocol::ErrorReason) -> RpcResponse {
    let mut data = RpcErrorData::new(ApplicationErrorCode::Unavailable, true).with_reason(reason);
    if method::dispatch_task_id_pointer(&request.method).is_some()
        || request.method == method::AGENT_CAPTURE_RESOLVE
    {
        data = data.confirm_dispatch_rejection();
    }
    RpcResponse::failure(
        request.id,
        RpcErrorObject::application("agent RPC request not submitted", data),
    )
}

async fn wait_torrent_import_change(
    support: &mut tokio::sync::watch::Receiver<bool>,
    advertised: bool,
) {
    // The owning GatewayService keeps the sender alive for this connection.
    let _changed = support.wait_for(|supported| *supported != advertised).await;
}

async fn receive_response(
    receiver: &mut Option<tokio::sync::mpsc::Receiver<RpcResponse>>,
) -> Option<RpcResponse> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

/// 单个连接上待写回的响应队列容量。
const RESPONSE_QUEUE: usize = 256;
/// 每个通道待处理请求上限；超出立即以可重试的 `Unavailable` 拒绝，而不是阻塞整个连接。
const LANE_QUEUE: usize = 128;

/// 握手声明了 `client.selections` 的是官方 UI：计入 UI 在线数并接收选择请求。
fn declares_selection_ui(hello: &ClientHello) -> bool {
    hello
        .capabilities
        .iter()
        .any(|capability| capability == method::CAPABILITY_CLIENT_SELECTIONS)
}

impl GatewayService {
    /// 握手通过后的连接装配：事件订阅、请求通道与响应队列（WebSocket 与进程内连接共用）。
    fn open_session(
        self: &Arc<Self>,
        session: &SessionContext,
    ) -> (
        tokio::sync::broadcast::Receiver<Arc<EventFrame>>,
        RequestLanes,
        tokio::sync::mpsc::Receiver<RpcResponse>,
    ) {
        let events = self.events.subscribe();
        let (response_tx, response_rx) = tokio::sync::mpsc::channel(RESPONSE_QUEUE);
        let lanes = RequestLanes::spawn(self, response_tx, session);
        (events, lanes, response_rx)
    }

    /// 会话凭据是否仍然有效：`agent.token` / 进程内连接恒有效；访问密钥会话要求所呈密钥仍等于当前
    /// 访问密钥；设备凭据会话要求互联服务按名册重新校验后仍指向同一台设备。
    async fn session_still_valid(&self, auth: &session_auth::SessionAuth) -> bool {
        match auth.credential() {
            RpcCredential::Agent => true,
            RpcCredential::AccessKey(key) => crate::server_mode::key_matches(&self.api_token, &key),
            RpcCredential::Device { token, fingerprint } => match &self.link {
                Some(link) => link
                    .verify_control_credential(&token)
                    .await
                    .is_ok_and(|current| current.as_deref() == Some(fingerprint.as_str())),
                None => false,
            },
        }
    }

    fn permits_system_open_batch(&self, allow_local_platform: bool) -> bool {
        self.server_mode || allow_local_platform
    }

    /// 本连接的 `system.hello` 应答：在服务级能力之外，只有可在主机上打开 / 定位任务产物的
    /// 连接（本机来源且本构建能启动系统打开器）才带 `agent.openTaskFiles`，客户端据此决定
    /// 是否展示「打开文件 / 在文件夹中显示」；同为本机来源且本构建 / 会话有系统剪贴板时才带
    /// `agent.copyTaskFiles`（「复制文件」）。
    fn session_hello(&self, allow_local_platform: bool, torrent_import: bool) -> ServiceHello {
        let mut hello = self.hello.clone();
        if torrent_import {
            hello
                .capabilities
                .push(method::CAPABILITY_DAEMON_CREATE_FROM_TORRENT.to_owned());
        }
        if self.permits_system_open_batch(allow_local_platform) {
            hello
                .capabilities
                .push(method::CAPABILITY_AGENT_SYSTEM_OPEN_BATCH.to_owned());
        }
        if allow_local_platform && crate::platform::LAUNCHES_PATHS {
            hello
                .capabilities
                .push(method::CAPABILITY_AGENT_OPEN_TASK_FILES.to_owned());
        }
        if allow_local_platform && crate::platform::copies_files_to_clipboard() {
            hello
                .capabilities
                .push(method::CAPABILITY_AGENT_COPY_TASK_FILES.to_owned());
        }
        hello
    }
}

/// 只供 agent 自身调用的 `daemon.*` 方法：UI Gateway 与远端 `/rpc` 的 `daemon.*` 透传一律拒绝。
///
/// - `daemon.bt.guard.cloud.apply`：参数是「agent 已验签」的云名单；放开它等于让任意客户端
///   绕过签名替换封禁名单。
/// - `daemon.bt.guard.evidence.drain`：弹出待上报证据；证据只能经 `bt_guard` 模块（遥测红线例外）
///   上报，任意客户端取走会让证据丢失，且泄露对端 IP 与 infohash。
/// - `daemon.plugin.installPrivate`：来源标记 `private` 只能由 agent 在校验过 FluxCloud 票据包的
///   sha256 之后写入；放开它等于让任意客户端把任意包标成「私有商店」来源。
/// - `daemon.plugin.revokePrivate`：撤回清单与授权范围来自 FluxCloud 私有目录；任意客户端可借它把已装
///   私有插件封锁为 `Revoked`（升级前不可再启用），或伪造 `scope` 解除既有封锁。
/// - `daemon.task.browser*`：只由本机扩展经 NMH 调用；`browserComplete` 把参数给出的任意路径移进
///   下载目录，放开它等于让远端会话搬走主机上的任意文件。
/// - `daemon.migration.*`：导出旧版设备身份私钥、配对密钥与网关令牌，或抢先确认让迁移不再进行。
/// - `daemon.cdnReports.*` / `daemon.cdnConfig.apply`：取走待上报数据，或改写 agent 下发的解析配置。
/// - `daemon.community.*`：以当前账号的名义收发社区请求，由 `community` 模块按用户的同意配置；
///   客户端走 `agent.community.*`。
/// - `daemon.diagnostics.{probe,fixComponent}`：`probe` 会在参数给出的任意目录试写；客户端走
///   `agent.diagnostics.*`。
/// - `daemon.throttle.set`：游戏模式的临时限速，由 agent 设置与撤销。
fn internal_daemon_method(method_name: &str) -> bool {
    matches!(
        method_name,
        method::DAEMON_BT_GUARD_CLOUD_APPLY
            | method::DAEMON_RSS_CATEGORY_ROUTE
            | method::DAEMON_NET_MEASURE_ROUTES
            | method::DAEMON_DIAGNOSTICS_DIRECTORY
            | method::DAEMON_BT_GUARD_EVIDENCE_DRAIN
            | method::DAEMON_PLUGIN_INSTALL_PRIVATE
            | method::DAEMON_PLUGIN_REVOKE_PRIVATE
            | method::DAEMON_TASK_RENEW_OFFLINE
            | method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET
            | method::DAEMON_MIGRATION_LINK_EXPORT
            | method::DAEMON_MIGRATION_LINK_ACK
            | method::DAEMON_MIGRATION_GATEWAY_EXPORT
            | method::DAEMON_MIGRATION_GATEWAY_ACK
            | method::DAEMON_CDN_REPORTS_PEEK
            | method::DAEMON_CDN_REPORTS_ACK
            | method::DAEMON_CDN_CONFIG_APPLY
            | method::DAEMON_COMMUNITY_CONFIGURE
            | method::DAEMON_COMMUNITY_CALLS
            | method::DAEMON_COMMUNITY_ANSWER
            | method::DAEMON_COMMUNITY_FILES
            | method::DAEMON_DIAGNOSTICS_PROBE
            | method::DAEMON_DIAGNOSTICS_FIX_COMPONENT
            | method::DAEMON_THROTTLE_SET
            | method::DAEMON_TASK_BROWSER_START
            | method::DAEMON_TASK_BROWSER_PROGRESS
            | method::DAEMON_TASK_BROWSER_COMPLETE
            | method::DAEMON_TASK_BROWSER_FAIL
    )
}

/// 允许「本机来源」在 server 模式下调用的 `agent.platform.*` 子集。
///
/// 只放行「与本机文件系统交互、但无系统级副作用」的打开 / 定位 / 复制任务产物到剪贴板。**不含**
/// 自启 / 文件关联 / 协议注册 / `openPath` 之类可写注册表或任意路径的动作——那些仍
/// 一律拒绝，即使来源是本机。
fn local_platform_method_allowed(method: &str) -> bool {
    matches!(
        method,
        fluxdown_protocol::method::AGENT_PLATFORM_OPEN_TASK
            | fluxdown_protocol::method::AGENT_PLATFORM_REVEAL_TASK
            | fluxdown_protocol::method::AGENT_PLATFORM_COPY_TASK_FILES
    )
}

/// headless 宿主不提供桌面集成：打开路径、写注册表 / 关联、请求管理员授权、打开系统设置与
/// 测试通知的诊断动作，以及可写任意目标路径的日志导出。Web 的 Doctor 仍可用其余动作（刷新
/// tracker / ed2k 服务器、修复托管组件执行权限等），日志导出走 `/api/web/logs/export`。
fn server_mode_denies(request: &RpcRequest, local_log_export: bool) -> bool {
    match request.method.as_str() {
        method::AGENT_DIAGNOSTICS_EXPORT_LOGS => !local_log_export,
        // 提示音只在桌面宿主的本机扬声器播放。
        method::AGENT_SOUND_PREVIEW => true,
        method::AGENT_DIAGNOSTICS_REPAIR => request
            .params
            .as_ref()
            .and_then(|params| params.get("action"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|action| {
                matches!(
                    action,
                    crate::diagnostics::ACTION_OPEN_LOG_DIR
                        | crate::diagnostics::ACTION_REGISTER
                        | crate::diagnostics::ACTION_REREGISTER
                        | crate::diagnostics::ACTION_USE_THIS_INSTALL
                        | crate::diagnostics::ACTION_FIX_DIR_ACCESS
                        | crate::diagnostics::ACTION_ENABLE_AUTOSTART
                        | crate::diagnostics::ACTION_OPEN_SETTINGS
                        | crate::diagnostics::ACTION_TEST_NOTIFICATION
                        | crate::diagnostics::ACTION_FIX_COMSPEC
                )
            }),
        _ => false,
    }
}

/// 请求通道：同一通道内串行（保持命令顺序），不同通道并发。
#[derive(Clone, Copy)]
enum Lane {
    /// FluxCloud / 网络往返（登录、设备、同步、远程任务、账单、更新检查）。
    Cloud,
    /// 透传给 daemon 的下载命令与设置写入，同通道串行以保持命令顺序。
    Daemon,
    /// 并发下发的通道：透传给 daemon 的长耗时方法（组件安装、插件市场、连通性测试等，清单见
    /// `fluxdown_protocol::method::SLOW_DAEMON_METHODS`）与 `agent.assistant.*`（提问期间的取消 /
    /// 确认必须能越过在途请求）。daemon 本就按请求并发处理，这里同样并发下发，不堵住普通
    /// daemon 命令，也不被彼此堵住。
    DaemonSlow,
    /// 其余本机操作。
    Local,
    /// 系统文件图标：列表首屏会一次发出一批，单独成道，不拖慢打开文件等本机操作。
    Icon,
    /// 局域网配对 / 诊断：含最长约 70s 的对端等待或外部探测，单独成道，不堵住心跳与本机设置操作。
    Slow,
    /// 等待用户在系统对话框里操作（Doctor 修复的授权框、macOS 改默认程序的确认框），可能
    /// 持续数分钟：单独成道，不堵住配对、重新诊断与其他本机操作；同道串行，确认框不叠弹。
    Repair,
}

fn lane_for(method_name: &str) -> Lane {
    if method_name == method::AGENT_REMOTE_RECONNECT {
        return Lane::Local;
    }
    if fluxdown_protocol::method::is_slow_daemon_method(method_name) {
        return Lane::DaemonSlow;
    }
    if method_name.starts_with("daemon.") {
        return Lane::Daemon;
    }
    // 助手方法是云端往返(建会话、提问等响应头),且 `cancel` / `confirm` 必须能越过在途的提问:
    // 与慢 daemon 调用同道并发下发,不占用串行的 Local / Cloud 通道。
    if method_name.starts_with("agent.assistant.") {
        return Lane::DaemonSlow;
    }
    // 离线下载 = 云端往返，`fetch` 还要逐个签发地址并建本机任务；前台轮询进度时不能被串行 Cloud
    // 通道上的登录 / 同步堵住，也不能反过来堵住它们：与慢 daemon 调用同道并发下发。
    if method_name.starts_with("agent.offline.") {
        return Lane::DaemonSlow;
    }
    // 私有包安装 = 云端目录 + 下载（分钟级）+ daemon 安装：与慢 daemon 调用同道并发下发，
    // 不占用串行的 Cloud 通道（登录 / 设备 / 同步等不能被它堵住）。目录 `list` 仍走 Cloud。
    if matches!(
        method_name,
        method::AGENT_CAPTURE_PREVIEW | method::AGENT_PRIVATE_PLUGIN_INSTALL
    ) {
        return Lane::DaemonSlow;
    }
    // 取同步闸门的同步方法(立即同步 / 恢复 / 覆盖 / 撤销 / 处理待处理项 / 重新加入同步)会排在后台对账
    // 之后,而对账可能在下载 / 安装插件(分钟级):与慢 daemon 调用同道并发下发,不堵住串行的 Cloud 通道
    // (登录 / 设备 / 私有目录列表等)。
    if matches!(
        method_name,
        method::AGENT_SYNC_NOW
            | method::AGENT_SYNC_SET_LOCAL_ONLY
            | method::AGENT_SYNC_ACCEPT_PENDING
            | method::AGENT_SYNC_DISMISS_PENDING
            | method::AGENT_SYNC_OVERWRITE_CLOUD
            | method::AGENT_SYNC_RESTORE_FROM_CLOUD
            | method::AGENT_SYNC_REVERT
    ) {
        return Lane::DaemonSlow;
    }
    if method_name == method::AGENT_CAPTURE_CREATE_GROUP {
        return Lane::Daemon;
    }
    if matches!(
        method_name,
        fluxdown_protocol::method::AGENT_PLATFORM_FILE_ICON
            | fluxdown_protocol::method::AGENT_PLATFORM_APP_ICON_IMAGE
    ) {
        return Lane::Icon;
    }
    const CLOUD_PREFIXES: [&str; 13] = [
        "agent.auth.",
        "agent.profile.",
        "agent.device.",
        "agent.plan.",
        "agent.order.",
        "agent.referral.",
        "agent.pluginFavorite.",
        "agent.privatePlugin.",
        "agent.cloudTheme.",
        "agent.community.",
        "agent.remote.",
        "agent.sync.",
        "agent.update.",
    ];
    if CLOUD_PREFIXES
        .iter()
        .any(|prefix| method_name.starts_with(prefix))
    {
        Lane::Cloud
    } else if matches!(
        method_name,
        fluxdown_protocol::method::AGENT_DIAGNOSTICS_REPAIR
            | fluxdown_protocol::method::AGENT_PLATFORM_SET_FILE_ASSOCIATION
            | fluxdown_protocol::method::AGENT_PLATFORM_SET_URL_PROTOCOL
    ) {
        Lane::Repair
    } else if method_name.starts_with("agent.link.")
        || method_name == method::AGENT_SOUND_PREVIEW
        || method_name.starts_with("agent.diagnostics.")
        || method_name == method::AGENT_DOWNLOAD_DIAGNOSTICS_PLAN
        || method_name == method::AGENT_DOWNLOAD_DIAGNOSTICS_RUN
    {
        Lane::Slow
    } else {
        Lane::Local
    }
}

struct RequestLanes {
    diagnostics: Arc<download_diagnostics::Session>,
    cloud: tokio::sync::mpsc::Sender<RpcRequest>,
    daemon: tokio::sync::mpsc::Sender<RpcRequest>,
    daemon_slow: tokio::sync::mpsc::Sender<RpcRequest>,
    local: tokio::sync::mpsc::Sender<RpcRequest>,
    icon: tokio::sync::mpsc::Sender<RpcRequest>,
    slow: tokio::sync::mpsc::Sender<RpcRequest>,
    repair: tokio::sync::mpsc::Sender<RpcRequest>,
    tasks: tokio::task::JoinSet<()>,
}

/// 单条连接同时在途的 daemon 慢调用上限（daemon 侧每连接上限为 16，留出余量）。
const DAEMON_SLOW_CONCURRENCY: usize = 8;

impl RequestLanes {
    fn spawn(
        service: &Arc<GatewayService>,
        responses: tokio::sync::mpsc::Sender<RpcResponse>,
        session: &SessionContext,
    ) -> Self {
        let mut tasks = tokio::task::JoinSet::new();
        let mut start = || {
            let (sender, mut receiver) = tokio::sync::mpsc::channel::<RpcRequest>(LANE_QUEUE);
            let service = Arc::clone(service);
            let responses = responses.clone();
            let session = session.clone();
            tasks.spawn(async move {
                while let Some(request) = receiver.recv().await {
                    let response = service.call_with(&session, request).await;
                    if responses.send(response).await.is_err() {
                        break;
                    }
                }
            });
            sender
        };
        let cloud = start();
        let daemon = start();
        let local = start();
        let icon = start();
        let slow = start();
        let repair = start();
        let (daemon_slow, mut receiver) = tokio::sync::mpsc::channel::<RpcRequest>(LANE_QUEUE);
        let service = Arc::clone(service);
        let diagnostics = Arc::clone(&session.diagnostics);
        let session = session.clone();
        tasks.spawn(async move {
            let mut calls = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    completed = calls.join_next(), if !calls.is_empty() => {
                        if let Some(Err(error)) = completed {
                            tracing::error!(error = %error, "concurrent gateway request panicked");
                            break;
                        }
                    }
                    request = receiver.recv(), if calls.len() < DAEMON_SLOW_CONCURRENCY => {
                        let Some(request) = request else { break; };
                        let service = Arc::clone(&service);
                        let responses = responses.clone();
                        let session = session.clone();
                        calls.spawn(async move {
                            let response = service.call_with(&session, request).await;
                            if responses.send(response).await.is_err() {
                                tracing::trace!("gateway connection closed before concurrent response");
                            }
                        });
                    }
                }
            }
            while let Some(completed) = calls.join_next().await {
                if let Err(error) = completed {
                    tracing::error!(error = %error, "concurrent gateway request failed during close");
                }
            }
        });
        Self {
            cloud,
            daemon,
            daemon_slow,
            local,
            icon,
            slow,
            repair,
            tasks,
            diagnostics,
        }
    }

    async fn shutdown(self) {
        let Self {
            cloud,
            daemon,
            daemon_slow,
            local,
            icon,
            slow,
            repair,
            mut tasks,
            diagnostics,
        } = self;
        diagnostics.close();
        drop((cloud, daemon, daemon_slow, local, icon, slow, repair));
        while let Some(completed) = tasks.join_next().await {
            if let Err(error) = completed {
                tracing::error!(error = %error, "gateway request lane failed during close");
            }
        }
    }

    /// 提交请求；队列已满 / 通道已终止时返回应立即发回的失败响应。
    fn submit(&self, request: RpcRequest) -> Option<RpcResponse> {
        let lane = if request.method == method::AGENT_CAPTURE_SUBMIT
            && request
                .params
                .as_ref()
                .is_some_and(|params| params.get("items").is_some())
        {
            Lane::DaemonSlow
        } else {
            lane_for(&request.method)
        };
        let sender = match lane {
            Lane::Cloud => &self.cloud,
            Lane::Daemon => &self.daemon,
            Lane::DaemonSlow => &self.daemon_slow,
            Lane::Local => &self.local,
            Lane::Icon => &self.icon,
            Lane::Slow => &self.slow,
            Lane::Repair => &self.repair,
        };
        match sender.try_send(request) {
            Ok(()) => None,
            Err(error) => {
                tracing::warn!(error = %error, "RPC request lane rejected a request");
                Some(rejected_request(error.into_inner()))
            }
        }
    }
}

fn rejected_request(request: RpcRequest) -> RpcResponse {
    not_submitted(
        request,
        fluxdown_protocol::ErrorReason::RpcRequestNotSubmitted,
    )
}

async fn receive_lane_exit(
    lanes: &mut Option<RequestLanes>,
) -> Option<Result<(), tokio::task::JoinError>> {
    match lanes {
        Some(lanes) => lanes.tasks.join_next().await,
        None => std::future::pending().await,
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

fn temporary_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("agent.token");
    path.with_file_name(format!(".{name}.{}.tmp", Uuid::new_v4()))
}
