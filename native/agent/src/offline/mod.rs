//! FluxCloud 离线下载（`agent.offline.*`）：建任务、看进度、删除，并把完成的文件取回本机。
//!
//! 安全边界：
//! - 只经当前登录会话访问本人的任务；云端按账号隔离，这里不缓存其他账号的数据。取回绑定随账号暂存
//!   （[`crate::state::AgentState::bind_account`]），写入时用请求开始时的会话纪元确认会话没被换。
//! - 签名地址与防盗链密钥头是下载凭据：只交给 daemon 建 / 改本机任务，不回传客户端、不进日志。
//! - 文件路径来自来源元数据，落盘前逐段清洗（[`paths`]），落点永远在保存目录之内。
//! - 云端返回的地址与请求头也做校验：只接受 https（自建 http 端点时允许 http）与 `X-` 自定义头。
//! - http 来源的取源请求上下文（Cookie / 请求头 / HTTP Basic / 请求体，见 [`request`]）只随建任务
//!   发给 FluxCloud（云端加密保存、只交给取源的离线节点、任务结束即删），不回传客户端、不进日志。
//! - 提交前的来源识别（[`resolve`]）：插件解析返回的 Cookie / 请求头同属取源请求上下文，规则同上；
//!   HLS / DASH 分段流与插件无法脱离本机的结果在本机拒绝，不发往云端。

mod cloud;
#[cfg(test)]
mod flow_tests;
mod paths;
mod renew;
mod request;
mod resolve;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine as _;
use fluxdown_protocol::daemon::{
    OfflineDeliveryDomain, OfflineDeliverySource, OfflineRenewalTarget, RenewOfflineTaskParams,
};
use fluxdown_protocol::{
    APPLICATION_ERROR_CODE, AgentEvent, ApplicationErrorCode, ChangeTaskUrlParams,
    CreateGroupResponse, CreateTaskRequest, DaemonCreateTaskParams, DaemonEvent, DownloadRequest,
    ErrorReason, GroupItemRequest, METHOD_NOT_FOUND_CODE, OfflineCreateParams,
    OfflineCreateResultDto, OfflineFetchParams, OfflineFetchResultDto, OfflineHttpRequestDto,
    OfflineListParams, OfflinePhase, OfflineQuotaDto, OfflineSourceKind, OfflineTaskDto,
    OfflineTaskPageDto, ResolvePreviewRequest, ResolveSourceResponse, RpcErrorData, RpcErrorObject,
    ServiceEvent, SiteAuthCredentialDto, TaskDto, TaskEditSnapshot, WsServerMsg, method,
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::capture::CaptureOutcome;
use crate::cloud::{CloudApi, CloudError, RequestEpoch, encode_path_segment};
use crate::daemon_client::DaemonClient;
use crate::event_hub::AgentEventHub;
use crate::state::{AgentState, OfflineBinding, StateStore};

/// 离线服务用到的 daemon 能力（建任务、改地址、继续）；测试以脚本化实现替换真实连接。
#[async_trait::async_trait]
pub(crate) trait OfflineDaemon: Send + Sync {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcErrorData>;

    /// `None` means the peer definitively did not dispatch this method.
    async fn call_optional(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Option<Value>, RpcErrorData>;
}

#[async_trait::async_trait]
impl OfflineDaemon for DaemonClient {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcErrorData> {
        self.call_detailed::<Value, Value>(method, Some(params))
            .await
            .map_err(|error| offline_daemon_error(method, error))
    }

    async fn call_optional(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Option<Value>, RpcErrorData> {
        match self
            .call_detailed::<Value, Value>(method, Some(params))
            .await
        {
            Ok(value) => Ok(Some(value)),
            Err(error) if method_missing(&error) => Ok(None),
            Err(error) => Err(offline_daemon_error(method, error)),
        }
    }
}

fn method_missing(error: &RpcErrorObject) -> bool {
    (error.code == METHOD_NOT_FOUND_CODE && error.data.is_none())
        // Older FluxDown builds rejected unknown methods with a structured application error.
        || (error.code == APPLICATION_ERROR_CODE
            && error.message == "method is not supported by this daemon build"
            && error.data.as_ref()
                == Some(&RpcErrorData::new(ApplicationErrorCode::Unsupported, false)))
}

fn offline_daemon_error(method: &str, error: RpcErrorObject) -> RpcErrorData {
    if method_missing(&error) {
        tracing::debug!(method, "offline daemon method not supported");
        return RpcErrorData::new(ApplicationErrorCode::Unsupported, false);
    }
    let data = error
        .data
        .unwrap_or_else(|| RpcErrorData::new(ApplicationErrorCode::Internal, false));
    // Legacy changeUrl returns these exact errors before touching task state.
    if method == method::DAEMON_TASK_CHANGE_URL
        && data.code == ApplicationErrorCode::Internal
        && matches!(error.message.as_str(), "task-active" | "edit-busy")
    {
        return RpcErrorData::new(ApplicationErrorCode::Conflict, true)
            .with_reason(ErrorReason::OfflineTaskBusy);
    }
    if !renew::precommit_busy(&data) {
        tracing::warn!(method, code = error.code, "offline daemon call failed");
    }
    data
}

const RENEWAL_REQUIRES_UPGRADE: &str = "This download service cannot safely refresh the offline download link. Update FluxDown and restart its download service.";

/// 外部捕获事务的单次消费（`agent.offline.create` 的 `captureId`）；测试以内存实现替换。
#[async_trait::async_trait]
pub(crate) trait OfflineCaptures: Send + Sync {
    /// 取出待确认事务的捕获原请求；之后它不再出现在确认队列。
    async fn take(&self, transaction_id: &str) -> Result<DownloadRequest, RpcErrorData>;
    fn settle(&self, transaction_id: &str, outcome: CaptureOutcome);
}

#[async_trait::async_trait]
impl OfflineCaptures for crate::capture::CaptureService {
    async fn take(&self, transaction_id: &str) -> Result<DownloadRequest, RpcErrorData> {
        use crate::capture::CaptureError;
        self.take_for_offline(transaction_id)
            .await
            .map_err(|error| match error {
                CaptureError::NotFound => {
                    let mut data = RpcErrorData::new(ApplicationErrorCode::NotFound, false);
                    data.field = Some("captureId".to_owned());
                    data
                }
                CaptureError::Busy => RpcErrorData::new(ApplicationErrorCode::Conflict, true),
                other => {
                    tracing::warn!(error = %other, "offline capture take failed");
                    RpcErrorData::new(ApplicationErrorCode::Internal, false)
                }
            })
    }

    fn settle(&self, transaction_id: &str, outcome: CaptureOutcome) {
        self.settle_offline(transaction_id, outcome);
    }
}

/// 离线接管的捕获在离开作用域时记结局（含 future 被取消的情况）。
struct Settle<'a> {
    captures: &'a dyn OfflineCaptures,
    transaction_id: &'a str,
    may_have_sent: bool,
    created: bool,
}

impl Drop for Settle<'_> {
    fn drop(&mut self) {
        let outcome = if self.created {
            CaptureOutcome::Accepted
        } else if self.may_have_sent {
            CaptureOutcome::Uncertain
        } else {
            CaptureOutcome::Failed
        };
        self.captures.settle(self.transaction_id, outcome);
    }
}

const TASKS_PATH: &str = "/api/v1/offline/tasks";
const QUOTA_PATH: &str = "/api/v1/offline/quota";
/// 与云端来源规范化的上限一致：超限的直接本地拒绝，不浪费一次往返。
const MAX_SOURCE_URL_BYTES: usize = 4096;
const MAX_TORRENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 255;
const MAX_CURSOR_BYTES: usize = 128;
const MAX_CAPTURE_ID_BYTES: usize = 128;
const MAX_TASK_ID_BYTES: usize = 64;
const DEFAULT_PAGE: u32 = 20;
const MAX_PAGE: u32 = 100;
/// 上传种子（最多约 5.6 MB 正文）的请求总超时。
const CREATE_TORRENT_TIMEOUT: Duration = Duration::from_secs(60);
/// 取回时并发签发地址 + 建本机任务的路数。
const FETCH_PARALLEL: usize = 4;
/// 云端返回的自定义请求头：数量与长度上限。
const MAX_DELIVERY_HEADERS: usize = 4;
const MAX_HEADER_VALUE_BYTES: usize = 512;
/// 视频 + 音频分轨任务的文件序号：0 号是视频、1 号是音频（云端契约）。
const TRACK_VIDEO_IDX: u32 = 0;
const TRACK_AUDIO_IDX: u32 = 1;

/// 一次签发的结果：主文件（分轨任务为视频）的地址，分轨任务另带音频文件序号与地址。
type IssuedUrls = (cloud::CloudFileUrl, Option<(u32, cloud::CloudFileUrl)>);

pub struct OfflineService {
    cloud: CloudApi,
    daemon: Arc<dyn OfflineDaemon>,
    events: AgentEventHub,
    state: Arc<tokio::sync::Mutex<AgentState>>,
    store: Arc<StateStore>,
    attempts: renew::Attempts,
    renewal_attempt: tokio::sync::Mutex<()>,
}

/// 一次取回共用的上下文。
struct FetchJob<'a> {
    task_id: &'a str,
    layout: &'a paths::Layout,
    base: Option<&'a Path>,
    epoch: RequestEpoch,
}

/// 多文件取回里已签发地址、待建组的一个成员。
struct GroupMember {
    idx: u32,
    domain_id: Option<String>,
    item: GroupItemRequest,
}

enum RenewalCommit {
    Applied,
    Stale,
    RequiresUpgrade,
}

/// 一个待建的本机取回任务：单个文件，或视频 + 音频分轨对（本机引擎的轨对下载器负责合并成一个
/// 文件）。
struct LocalFetch {
    idx: u32,
    video: cloud::CloudFileUrl,
    /// 分轨对的音频文件序号与已签发地址。
    audio: Option<(u32, cloud::CloudFileUrl)>,
    save_dir: Option<String>,
    file_name: String,
    /// 云端文件清单里的字节数（分轨为两轨之和）；0 = 未知，取签发响应里的大小。
    bytes: u64,
}

impl OfflineService {
    #[must_use]
    pub fn new(
        cloud: CloudApi,
        daemon: Arc<dyn OfflineDaemon>,
        events: AgentEventHub,
        state: Arc<tokio::sync::Mutex<AgentState>>,
        store: Arc<StateStore>,
    ) -> Self {
        Self {
            cloud,
            daemon,
            events,
            state,
            store,
            attempts: renew::Attempts::default(),
            renewal_attempt: tokio::sync::Mutex::new(()),
        }
    }

    /// 本账号额度；未登录不发云请求。
    pub async fn quota(&self) -> Result<OfflineQuotaDto, RpcErrorData> {
        if !self.cloud.is_authenticated().await {
            return Ok(OfflineQuotaDto::default());
        }
        let epoch = self.cloud.request_epoch();
        let quota: cloud::CloudQuota = self.request(Method::GET, QUOTA_PATH, epoch).await?;
        Ok(cloud::quota_dto(quota))
    }

    /// 本人的任务，最近创建在前；未登录返回空页。
    pub async fn list(
        &self,
        params: OfflineListParams,
    ) -> Result<OfflineTaskPageDto, RpcErrorData> {
        if !self.cloud.is_authenticated().await {
            return Ok(OfflineTaskPageDto::default());
        }
        let epoch = self.cloud.request_epoch();
        let limit = params.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
        let mut path = format!("{TASKS_PATH}?limit={limit}");
        if let Some(cursor) = params.cursor.as_deref().filter(|cursor| !cursor.is_empty()) {
            if cursor.len() > MAX_CURSOR_BYTES {
                return Err(invalid("cursor"));
            }
            path.push_str("&cursor=");
            path.push_str(&encode_path_segment(cursor));
        }
        let page: cloud::CloudPage = self.request(Method::GET, &path, epoch).await?;
        let local = self.local_files().await;
        Ok(OfflineTaskPageDto {
            signed_in: true,
            items: page
                .items
                .into_iter()
                .map(|task| {
                    let fetched = local.get(&task.id);
                    cloud::task_dto(task, fetched)
                })
                .collect(),
            next_cursor: page.next_cursor,
        })
    }

    /// 新建离线任务；同一来源已有任务时云端直接返回它（`created: false`）。
    ///
    /// http 来源带上取源请求上下文（`request` 模块）：表单字段，或 `captureId` 指向的外部捕获
    /// 原请求合并表单；外部捕获只在已登录时才被取出，取出后无论成败都记下结局。非捕获的 http
    /// 来源先交本机插件无人值守解析（`resolve` 模块）：命中的换成解析后的来源（含分轨音频）与
    /// 取源上下文，HLS / DASH 分段流与插件无法脱离本机的结果直接拒绝。
    pub async fn create(
        &self,
        params: OfflineCreateParams,
        captures: &dyn OfflineCaptures,
    ) -> Result<OfflineCreateResultDto, RpcErrorData> {
        let mut params = validate_create(params)?;
        let epoch = self.signed_in().await?;
        let form = params.request.take();
        let Some(capture_id) = params.capture_id.take() else {
            let request = if params.source.kind == OfflineSourceKind::Http {
                let mut context = request::SourceContext::from_form(form);
                // 调用方显式给出音频地址：已是最终的分轨来源，不再交插件解析。
                if params.source.audio_url.is_none() {
                    self.resolve_with_plugins(&mut params, &mut context).await?;
                }
                match params.source.url.as_deref() {
                    Some(url) => self.source_request(url, context).await?,
                    None => None,
                }
            } else {
                None
            };
            return self.post_create(&params, request, epoch, None).await;
        };
        let captured = captures.take(&capture_id).await?;
        // 取出后必须记下结局，取消也按创建请求是否可能已送达来记。
        let mut settle = Settle {
            captures,
            transaction_id: &capture_id,
            may_have_sent: false,
            created: false,
        };
        self.create_captured(params, captured, form, epoch, &mut settle)
            .await
    }

    /// 以捕获原请求为底建任务：来源地址恒取捕获地址（表单看不到 method / body，不能改它），
    /// 没填任务名时取插件解析出的文件名，再没有取浏览器定下的文件名。捕获带音频轨时作为分轨来源的
    /// 音频地址发给云端，由离线节点分别取回两轨。
    ///
    /// 捕获同样先交插件解析：插件页面脚本经扩展交来的捕获可能只是本机插件才认得的任务地址（如账号直链
    /// 插件的 `https://pan.quark.cn/__accountdl/…`），原样发给云端只会取回站点首页。已带音频轨的捕获
    /// （浏览器给出的最终分轨地址）与 POST 原请求（插件只按链接解析，换地址会丢掉请求体语义）不解析；
    /// 没有插件命中时与原先一样按捕获地址建任务。
    async fn create_captured(
        &self,
        mut params: OfflineCreateParams,
        captured: DownloadRequest,
        form: Option<OfflineHttpRequestDto>,
        epoch: RequestEpoch,
        settle: &mut Settle<'_>,
    ) -> Result<OfflineCreateResultDto, RpcErrorData> {
        let audio_url = captured
            .audio_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(|url| http_source_url(Some(url)))
            .transpose()?;
        let captured_name = task_name(Some(&captured.filename));
        let merged = crate::capture::merge_offline_request(captured, form);
        let url = http_source_url(Some(&merged.url))?;
        let mut context = request::SourceContext::from_task_request(merged);
        params.source.url = Some(url);
        params.source.audio_url = audio_url;
        if params.source.audio_url.is_none() && context.is_plain_get() {
            self.resolve_with_plugins(&mut params, &mut context).await?;
        }
        if params.name.is_none() {
            params.name = captured_name;
        }
        let request = match params.source.url.as_deref() {
            Some(url) => self.source_request(url, context).await?,
            None => None,
        };
        self.post_create(&params, request, epoch, Some(settle))
            .await
    }

    /// 把链接交 daemon 的插件无人值守解析；命中且成功时替换来源地址 / 音频轨、补任务名并把解析
    /// 返回的取源上下文并入 `context`。daemon 不认识该方法或没编插件 = 没有插件处理，按原链接继续。
    async fn resolve_with_plugins(
        &self,
        params: &mut OfflineCreateParams,
        context: &mut request::SourceContext,
    ) -> Result<(), RpcErrorData> {
        let Some(url) = params.source.url.clone() else {
            return Ok(());
        };
        let mut extra_headers = context.headers.clone();
        if !context.http_user.is_empty() {
            // 与新建下载的预解析一致：HTTP Basic 以 Authorization 头交给插件。
            let credentials = base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{}", context.http_user, context.http_password));
            extra_headers.retain(|name, _| !name.trim().eq_ignore_ascii_case("authorization"));
            extra_headers.insert("Authorization".to_owned(), format!("Basic {credentials}"));
        }
        let request = serde_json::to_value(ResolvePreviewRequest {
            url,
            cookies: context.cookies.clone(),
            referrer: context.referrer.clone(),
            user_agent: context.user_agent.clone(),
            extra_headers,
        })
        .map_err(|error| {
            tracing::warn!(error = %error, "encoding offline source resolve request failed");
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
        })?;
        let reply = match self
            .daemon
            .call(method::DAEMON_PLUGIN_RESOLVE_SOURCE, request)
            .await
        {
            Ok(reply) => reply,
            Err(error) if error.code == ApplicationErrorCode::Unsupported => {
                tracing::debug!(
                    "offline: daemon has no plugin source resolver; using the link as is"
                );
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let response: ResolveSourceResponse = serde_json::from_value(reply).map_err(|error| {
            tracing::warn!(error = %error, "decoding offline source resolve reply failed");
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
        })?;
        let Some(resolved) = resolve::apply(response, context)? else {
            return Ok(());
        };
        params.source.url = Some(resolved.url);
        params.source.audio_url = resolved.audio_url;
        if params.name.is_none() {
            params.name = task_name(resolved.file_name.as_deref());
        }
        Ok(())
    }

    /// 规范化取源请求上下文：没有任何 UA 时取全局 UA 设置；没填 HTTP Basic 且没有
    /// Authorization 头时套用已保存的站点凭据（与引擎对本机任务的自动套用同一份）。
    async fn source_request(
        &self,
        url: &str,
        context: request::SourceContext,
    ) -> Result<Option<request::SourceRequest>, RpcErrorData> {
        let global_user_agent = self.events.inspect(|snapshot| {
            snapshot
                .daemon
                .config
                .values
                .get("global_user_agent")
                .cloned()
                .unwrap_or_default()
        });
        let mut prepared = request::prepare(context, &global_user_agent)?;
        if prepared.needs_site_auth
            && let Some(saved) = self.saved_site_auth(url).await
        {
            prepared.apply_basic_auth(&saved.user, &saved.pass);
        }
        prepared.finish()
    }

    /// 按下载地址查已保存的站点凭据。查询失败只记日志不阻断建任务（同引擎
    /// `apply_site_auth`：凭据库读写失败不影响建任务）。
    async fn saved_site_auth(&self, url: &str) -> Option<SiteAuthCredentialDto> {
        let value = match self
            .daemon
            .call(method::DAEMON_SITE_AUTH_MATCH, json!({ "url": url }))
            .await
        {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(code = ?error.code, "offline: saved site auth lookup failed");
                return None;
            }
        };
        match serde_json::from_value::<Option<SiteAuthCredentialDto>>(value) {
            Ok(saved) => saved,
            Err(error) => {
                tracing::warn!(%error, "offline: saved site auth reply malformed");
                None
            }
        }
    }

    async fn post_create(
        &self,
        params: &OfflineCreateParams,
        request: Option<request::SourceRequest>,
        epoch: RequestEpoch,
        mut settle: Option<&mut Settle<'_>>,
    ) -> Result<OfflineCreateResultDto, RpcErrorData> {
        let timeout =
            (params.source.kind == OfflineSourceKind::Torrent).then_some(CREATE_TORRENT_TIMEOUT);
        let body = request::CreateBody {
            source: &params.source,
            name: params.name.as_deref(),
            request,
        };
        let mut direct_send = false;
        let may_have_sent = settle
            .as_mut()
            .map_or(&mut direct_send, |settle| &mut settle.may_have_sent);
        let result = self
            .cloud
            .offline_create(TASKS_PATH, &body, epoch, timeout, may_have_sent)
            .await;
        let created: cloud::CloudCreated = result.map_err(|error| {
            let mut data = cloud_error(error);
            if *may_have_sent {
                data.retryable = false;
            }
            data
        })?;
        if let Some(settle) = settle {
            settle.created = true;
        }
        let local = self.local_files().await;
        let fetched = local.get(&created.task.id);
        Ok(OfflineCreateResultDto {
            task: cloud::task_dto(created.task, fetched),
            created: created.created,
        })
    }

    /// 任务详情（含文件清单与各文件的取回状态）。
    pub async fn get(&self, task_id: &str) -> Result<OfflineTaskDto, RpcErrorData> {
        let task_id = valid_task_id(task_id)?;
        let epoch = self.signed_in().await?;
        let task = self.task(task_id, epoch).await?;
        let local = self.local_files().await;
        Ok(cloud::task_dto(task, local.get(task_id)))
    }

    /// 删除离线任务（进行中的由云端先取消）；已取回到本机的文件不受影响，但它们不再能续签地址。
    /// 云端已经没有该任务时同样视为成功。
    pub async fn delete(&self, task_id: &str) -> Result<(), RpcErrorData> {
        let task_id = valid_task_id(task_id)?;
        let epoch = self.signed_in().await?;
        let deleted: Result<Value, RpcErrorData> = self
            .request(Method::DELETE, &task_path(task_id), epoch)
            .await;
        match deleted {
            Ok(_) => {}
            Err(error) if error.code == ApplicationErrorCode::NotFound => {}
            Err(error) => return Err(error),
        }
        let removed = match self.cloud.lock_epoch(epoch).await {
            Ok(mut state) => {
                let before = state.offline_bindings.len();
                state
                    .offline_bindings
                    .retain(|_, binding| binding.task_id != task_id);
                before != state.offline_bindings.len()
            }
            Err(error) => {
                tracing::debug!(%error, "session changed; keeping offline bindings");
                false
            }
        };
        if removed {
            self.persist().await;
        }
        Ok(())
    }

    /// 把已完成任务的文件取回本机：逐个签发地址、建本机任务（多个文件建成一个任务组）并记住
    /// 对应关系。
    pub async fn fetch(
        &self,
        params: OfflineFetchParams,
    ) -> Result<OfflineFetchResultDto, RpcErrorData> {
        let task_id = valid_task_id(&params.task_id)?;
        let base = save_base(params.save_dir.as_deref())?;
        let epoch = self.signed_in().await?;
        let task = self.task(task_id, epoch).await?;
        if task.phase != OfflinePhase::Done {
            return Err(not_ready());
        }
        let wanted = select_files(&task.files, &params.files)?;
        let layout = paths::Layout::new(
            &task.name,
            &task.id,
            task.files.iter().map(|file| file.path.as_str()),
        );
        let already = self
            .local_files()
            .await
            .remove(&task.id)
            .unwrap_or_default();
        let mut result = OfflineFetchResultDto::default();
        let mut todo = Vec::with_capacity(wanted.len());
        for (idx, file) in wanted {
            if already.contains_key(&idx) {
                result.existing = result.existing.saturating_add(1);
            } else {
                todo.push((idx, file));
            }
        }
        let job = FetchJob {
            task_id: &task.id,
            layout: &layout,
            base: base.as_deref(),
            epoch,
        };
        // 分轨任务的两条轨都要取回：建成一个本机任务（轨对由本机引擎合并）；其余一次取回多个
        // 文件建成本机任务组（组根 = 保存目录 + 任务文件夹），单个文件建普通任务。
        let mut outcomes = Vec::new();
        if let Some((video, audio)) = take_track_pair(&task, &mut todo) {
            outcomes.push(self.fetch_track_pair(&job, &task, video, audio).await);
        }
        outcomes.extend(match todo.as_slice() {
            [] => Vec::new(),
            [(idx, file)] => vec![self.fetch_file(&job, *idx, file).await],
            _ => self.fetch_group(&job, &task, &todo).await,
        });
        let mut first_error = None;
        for outcome in outcomes {
            match outcome {
                Ok(local_id) => result.task_ids.push(local_id),
                Err(error) => {
                    result.failed = result.failed.saturating_add(1);
                    result.failure = result.failure.or(error.reason);
                    first_error.get_or_insert(error);
                }
            }
        }
        if !result.task_ids.is_empty() {
            self.persist().await;
        }
        // 一个也没建成且没有已取回的：整体失败，客户端按原因提示。
        if result.task_ids.is_empty()
            && result.existing == 0
            && let Some(error) = first_error
        {
            return Err(error);
        }
        Ok(result)
    }

    async fn fetch_file(
        &self,
        job: &FetchJob<'_>,
        idx: u32,
        file: &cloud::CloudFile,
    ) -> Result<String, RpcErrorData> {
        let target = job
            .layout
            .target(&file.path, job.base, || self.default_base())
            .ok_or_else(unplaceable)?;
        let save_dir = ensure_save_dir(&target).await?;
        let video = self.issue_url(job.task_id, idx, None, job.epoch).await?;
        self.create_local(
            job,
            LocalFetch {
                idx,
                video,
                audio: None,
                save_dir,
                file_name: target.file_name,
                bytes: file.bytes(),
            },
        )
        .await
    }

    /// 视频 + 音频分轨对：签发两条轨的地址，建**一个**本机任务（`audioUrl` = 音频轨，由本机引擎
    /// 的轨对下载器合并）。文件名取视频的目标文件名；成品是单个文件，落点按单文件处理（不套任务
    /// 文件夹）。
    async fn fetch_track_pair(
        &self,
        job: &FetchJob<'_>,
        task: &cloud::CloudTask,
        video: &cloud::CloudFile,
        audio: &cloud::CloudFile,
    ) -> Result<String, RpcErrorData> {
        let layout = paths::Layout::new(&task.name, &task.id, std::iter::once(video.path.as_str()));
        let target = layout
            .target(&video.path, job.base, || self.default_base())
            .ok_or_else(unplaceable)?;
        let save_dir = ensure_save_dir(&target).await?;
        let (video_url, audio_url) = self
            .issue_urls(
                job.task_id,
                TRACK_VIDEO_IDX,
                Some(TRACK_AUDIO_IDX),
                None,
                job.epoch,
            )
            .await?;
        self.create_local(
            job,
            LocalFetch {
                idx: TRACK_VIDEO_IDX,
                video: video_url,
                audio: audio_url,
                save_dir,
                file_name: target.file_name,
                bytes: video.bytes().saturating_add(audio.bytes()),
            },
        )
        .await
    }

    /// 把已签发的地址交 daemon 建本机任务，并记下与云端文件的对应关系。
    async fn create_local(
        &self,
        job: &FetchJob<'_>,
        fetch: LocalFetch,
    ) -> Result<String, RpcErrorData> {
        let LocalFetch {
            idx,
            video,
            audio,
            save_dir,
            file_name,
            bytes,
        } = fetch;
        let size = if bytes > 0 {
            bytes
        } else {
            let issued_size =
                |issued: &cloud::CloudFileUrl| u64::try_from(issued.size).unwrap_or(0);
            issued_size(&video)
                .saturating_add(audio.as_ref().map_or(0, |(_, audio)| issued_size(audio)))
        };
        // 引擎对分轨的两路取源共用同一组请求头：两次签发的同名头必须一致才能配成一个本机任务。
        let (audio_idx, audio_url, audio_domain, headers) = match audio {
            Some((audio_idx, audio)) => {
                let headers = shared_headers(video.headers, audio.headers).ok_or_else(|| {
                    tracing::warn!("FluxCloud issued conflicting headers for the two tracks");
                    delivery_unavailable()
                })?;
                (Some(audio_idx), Some(audio.url), audio.domain_id, headers)
            }
            None => (None, None, None, video.headers),
        };
        let mut request = json!({ "url": video.url, "fileName": file_name });
        if let Some(dir) = &save_dir {
            request["saveDir"] = json!(dir);
        }
        if let Some(audio_url) = audio_url {
            request["audioUrl"] = json!(audio_url);
        }
        if !headers.is_empty() {
            request["headers"] = json!(headers);
        }
        let request = serde_json::from_value::<CreateTaskRequest>(request).map_err(|error| {
            tracing::warn!(error = %error, "building offline fetch task failed");
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
        })?;
        let category_route = if save_dir.is_none() {
            self.events.inspect(|snapshot| {
                crate::category_dir::category_route(&snapshot.preferences.values)
            })
        } else {
            None
        };
        let params = DaemonCreateTaskParams {
            request,
            torrent_blob_id: None,
            unattended: true,
            hint_file_size: i64::try_from(size).ok().filter(|size| *size > 0),
            name_hint: None,
            category_route,
        };
        let params = serde_json::to_value(params).map_err(|error| {
            tracing::warn!(error = %error, "encoding offline fetch task failed");
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
        })?;
        let created = self.daemon.call(method::DAEMON_TASK_CREATE, params).await?;
        let local_id = created
            .get("taskId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::Internal, false))?;
        let mut state = self
            .cloud
            .lock_epoch(job.epoch)
            .await
            .map_err(cloud_error)?;
        state.offline_bindings.insert(
            local_id.clone(),
            OfflineBinding {
                task_id: job.task_id.to_owned(),
                file_idx: idx,
                audio_file_idx: audio_idx,
                domain_id: video.domain_id,
                audio_domain_id: audio_domain,
            },
        );
        Ok(local_id)
    }

    /// 多文件取回：分批并发签发地址后一次建成本机任务组，成员按原层级落在保存目录下（与逐个
    /// 建任务的落点一致，组根 = 成员公共目录）。结果与 `todo` 同序。
    async fn fetch_group(
        &self,
        job: &FetchJob<'_>,
        task: &cloud::CloudTask,
        todo: &[(u32, &cloud::CloudFile)],
    ) -> Vec<Result<String, RpcErrorData>> {
        let Some(base) = job
            .base
            .map(Path::to_path_buf)
            .or_else(|| self.default_base())
        else {
            return todo.iter().map(|_| Err(unplaceable())).collect();
        };
        let Some(save_dir) = base.to_str() else {
            return todo.iter().map(|_| Err(invalid("saveDir"))).collect();
        };
        // 分批并发：签发地址是往返，逐个串行在大种子上太慢；不用流组合子是为了让引用着本地
        // 布局的 future 保持 `Send`（网关要求）。
        let mut prepared = Vec::with_capacity(todo.len());
        for chunk in todo.chunks(FETCH_PARALLEL) {
            let mut pending = Vec::with_capacity(chunk.len());
            for &(idx, file) in chunk {
                pending.push(self.prepare_member(job, idx, file));
            }
            prepared.extend(futures_util::future::join_all(pending).await);
        }
        let mut items = Vec::with_capacity(prepared.len());
        let members: Vec<Result<(u32, Option<String>), RpcErrorData>> = prepared
            .into_iter()
            .map(|member| {
                member.map(|member| {
                    items.push(member.item);
                    (member.idx, member.domain_id)
                })
            })
            .collect();
        if items.is_empty() {
            return members
                .into_iter()
                .filter_map(Result::err)
                .map(Err)
                .collect();
        }
        let created = self.create_group(task, save_dir, items).await;
        let state = match created {
            Ok(created) => self
                .cloud
                .lock_epoch(job.epoch)
                .await
                .map(|state| (state, member_ids(created)))
                .map_err(cloud_error),
            Err(error) => Err(error),
        };
        let (mut state, ids) = match state {
            Ok(state) => state,
            Err(error) => {
                return members
                    .into_iter()
                    .map(|member| member.and(Err(error.clone())))
                    .collect();
            }
        };
        // 成员任务 ID 与建组条目同序；宿主没建出来的条目（落库失败）为空串：计为失败，下次
        // 取回只补它。
        let mut ids = ids.into_iter();
        members
            .into_iter()
            .map(|member| {
                let (idx, domain_id) = member?;
                let local_id = ids
                    .next()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::Internal, false))?;
                state.offline_bindings.insert(
                    local_id.clone(),
                    OfflineBinding {
                        task_id: job.task_id.to_owned(),
                        file_idx: idx,
                        audio_file_idx: None,
                        domain_id,
                        audio_domain_id: None,
                    },
                );
                Ok(local_id)
            })
            .collect()
    }

    /// 组成员的相对落点与下载地址（目录由宿主建任务时创建）。
    async fn prepare_member(
        &self,
        job: &FetchJob<'_>,
        idx: u32,
        file: &cloud::CloudFile,
    ) -> Result<GroupMember, RpcErrorData> {
        let (dirs, file_name) = job.layout.relative(&file.path).ok_or_else(unplaceable)?;
        let issued = self.issue_url(job.task_id, idx, None, job.epoch).await?;
        let size = if file.bytes() > 0 {
            file.bytes()
        } else {
            u64::try_from(issued.size).unwrap_or(0)
        };
        Ok(GroupMember {
            idx,
            domain_id: issued.domain_id,
            item: GroupItemRequest {
                url: issued.url,
                extra_headers: issued.headers.into_iter().collect(),
                file_name,
                rel_path: dirs.join("/"),
                size: i64::try_from(size).unwrap_or(0),
                ..GroupItemRequest::default()
            },
        })
    }

    /// 交 daemon 建组：保存目录显式给出（不走分类路由）；组名只作显示，宿主改用成员公共目录名。
    async fn create_group(
        &self,
        task: &cloud::CloudTask,
        save_dir: &str,
        items: Vec<GroupItemRequest>,
    ) -> Result<CreateGroupResponse, RpcErrorData> {
        let request = json!({
            "sourceUrl": task.source.url.as_deref().unwrap_or_default(),
            "groupName": task.name,
            "saveDir": save_dir,
            "items": items,
        });
        let created = self
            .daemon
            .call(method::DAEMON_GROUP_CREATE, request)
            .await?;
        serde_json::from_value(created).map_err(|error| {
            tracing::warn!(error = %error, "decoding offline group response failed");
            RpcErrorData::new(ApplicationErrorCode::Internal, false)
        })
    }

    /// 观察 daemon 任务失败 / 删除事件；每个任务独立退避，实际换发仍串行执行。
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let cancel = cancel.child_token();
        let mut frames = self.events.subscribe_offline();
        let mut queue = renew::Queue::default();
        let mut pending = FuturesUnordered::new();
        // Do not park the observer behind a state write while it owns the
        // renewal futures that need to keep making progress.
        let (save, mut dirty) = tokio::sync::watch::channel(());
        let writer = tokio::spawn({
            let service = Arc::clone(&self);
            async move {
                while dirty.changed().await.is_ok() {
                    service.persist().await;
                }
            }
        });
        'observe: loop {
            let first = tokio::select! {
                () = cancel.cancelled() => break,
                frame = frames.recv() => Some(frame.map_err(|error| match error {
                    RecvError::Closed => TryRecvError::Closed,
                    RecvError::Lagged(skipped) => TryRecvError::Lagged(skipped),
                })),
                Some((local_id, changed)) = pending.next() => {
                    queue.completed(local_id);
                    if changed == Some(true) {
                        save.send_replace(());
                    }
                    None
                }
            };
            // 同一次失败常同时带来进度帧与任务事实两条事件，先合并已到达的通知。
            let buffered = frames.len();
            let batch = first
                .into_iter()
                .chain((0..buffered).map(|_| frames.try_recv()));
            for frame in batch {
                match frame {
                    Ok(frame) => {
                        if self.observe(&frame.event, &mut queue).await {
                            save.send_replace(());
                        }
                    }
                    Err(TryRecvError::Lagged(skipped)) => {
                        queue.lagged();
                        tracing::debug!(skipped, "offline renewal observer lagged");
                    }
                    Err(TryRecvError::Closed) => break 'observe,
                    Err(TryRecvError::Empty) => break,
                }
            }
            while let Some((local_id, failure, job)) = queue.next() {
                let (this, cancel) = (&self, &cancel);
                pending.push(async move {
                    let changed = this.renew(&local_id, failure, cancel, &job).await;
                    (local_id, changed)
                });
            }
        }
        cancel.cancel();
        while let Some((_, changed)) = pending.next().await {
            if changed == Some(true) {
                save.send_replace(());
            }
        }
        drop(save);
        if let Err(error) = writer.await {
            tracing::warn!(%error, "offline binding writer stopped");
        }
    }

    async fn observe(&self, event: &ServiceEvent, queue: &mut renew::Queue) -> bool {
        match event {
            ServiceEvent::Agent(
                AgentEvent::DaemonSnapshotReplaced(snapshot)
                | AgentEvent::Daemon(DaemonEvent::SnapshotReplaced(snapshot)),
            ) => {
                // A reconnect can already show a later attempt failed, even
                // an audio-only attempt whose primary URL was never changed.
                for task in &snapshot.tasks {
                    if task.status != 4 {
                        queue.restarted(&task.task_id);
                    } else if queue.tracks(&task.task_id) {
                        self.consider(
                            &task.task_id,
                            task.status,
                            &task.error_message,
                            task.offline_failure_revision,
                            queue,
                        )
                        .await;
                        if renew::classify(&task.error_message).is_some() {
                            queue.reconnected(&task.task_id);
                        }
                    }
                }
            }
            ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::Engine(
                WsServerMsg::TaskProgress {
                    task_id,
                    status,
                    error_message,
                    ..
                },
            ))) => {
                self.consider(task_id, *status, error_message, None, queue)
                    .await
            }
            ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(task))) => {
                self.consider(
                    &task.task_id,
                    task.status,
                    &task.error_message,
                    task.offline_failure_revision,
                    queue,
                )
                .await;
            }
            ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TasksChanged(tasks))) => {
                for task in tasks {
                    self.consider(
                        &task.task_id,
                        task.status,
                        &task.error_message,
                        task.offline_failure_revision,
                        queue,
                    )
                    .await;
                }
            }
            ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskDeleted { task_id })) => {
                queue.restarted(task_id);
                return self.unbind(std::slice::from_ref(task_id)).await;
            }
            ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TasksDeleted { task_ids })) => {
                for task_id in task_ids {
                    queue.restarted(task_id);
                }
                return self.unbind(task_ids).await;
            }
            _ => {}
        }
        false
    }

    async fn consider(
        &self,
        local_id: &str,
        status: i32,
        error_message: &str,
        revision: Option<i64>,
        queue: &mut renew::Queue,
    ) {
        if status != 4 {
            // The engine publishes the restart and subsequent failure in FIFO
            // order, independently of the renewal RPC response.
            queue.restarted(local_id);
            return;
        }
        // 删除哨兵（状态 4 + "deleted"）不是失败。
        if error_message == "deleted" {
            return;
        }
        let Some(failure) = renew::classify(error_message) else {
            return;
        };
        if !self
            .state
            .lock()
            .await
            .offline_bindings
            .contains_key(local_id)
        {
            return;
        }
        queue.failed(Arc::from(local_id), failure, revision);
    }

    fn renewable_task(&self, local_id: &str, must_exist: bool) -> Option<bool> {
        self.events
            .task_failure_matches(local_id, must_exist, |message| {
                renew::classify(message).is_some()
            })
    }

    /// 换发地址 → 改任务地址 → 从新地址继续下载。
    /// `Some(true)` means the binding changed and needs persisting.
    async fn renew(
        &self,
        local_id: &str,
        failure: renew::Failure,
        cancel: &CancellationToken,
        job: &renew::Job,
    ) -> Option<bool> {
        let failure_ended = &job.ended;
        // 排队期间任务可能已被用户处理（删除 / 重新开始）：只在仍是可续签的失败时动手。
        let current = self.renewable_task(local_id, false);
        if current == Some(false) {
            return None;
        }
        let epoch = self.cloud.request_epoch();
        if !self.cloud.is_authenticated().await {
            return None;
        }
        let state = self.cloud.lock_epoch(epoch).await.ok()?;
        let binding = state.offline_bindings.get(local_id).cloned()?;
        drop(state);

        let still_current = || async {
            match self.cloud.lock_epoch(epoch).await {
                Ok(state)
                    if !failure_ended.is_cancelled()
                        && state.offline_bindings.get(local_id) == Some(&binding) =>
                {
                    // A progress frame or a table reload can leave the row unavailable.
                    self.renewable_task(local_id, current.is_some()) != Some(false)
                }
                _ => false,
            }
        };
        let renewal_target = || async {
            let target = tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                () = failure_ended.cancelled() => return None,
                result = self.read_renewal_fact(
                    method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET, json!({ "taskId": local_id }), job,
                ) => result.ok()?,
            };
            if let Some(target) = target {
                let Ok(target) = serde_json::from_value::<OfflineRenewalTarget>(target) else {
                    self.renewal_requires_upgrade(local_id, job);
                    return None;
                };
                let failure = renew::classify(&target.error_message)?;
                if !job.match_revision(target.failure_revision) {
                    return None;
                }
                Some(Some((target, failure)))
            } else {
                Some(None)
            }
        };
        let mut delay = renew::FIRST_BUSY_RETRY_DELAY;
        let mut pending = None;
        let delivery = loop {
            // Only active attempts take the slot; a busy task releases it before backoff.
            let slot = tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                () = failure_ended.cancelled() => return None,
                slot = self.renewal_attempt.lock() => slot,
            };
            if !still_current().await || cancel.is_cancelled() {
                return None;
            }
            let (issued, refresh_at) = match pending.take() {
                Some(issuance @ (_, refresh_at)) if Instant::now() < refresh_at => issuance,
                _ => {
                    let target = renewal_target().await?;
                    let (audio_only, failed_audio, revision, failure, domain) = match target {
                        Some((target, failure)) => (
                            target.audio_only,
                            target.failed_audio.unwrap_or(target.audio_only),
                            Some(target.failure_revision),
                            failure,
                            target.domain,
                        ),
                        None if binding.audio_file_idx.is_none() => {
                            (false, false, None, failure, None)
                        }
                        None => {
                            if still_current().await {
                                self.renewal_requires_upgrade(local_id, job);
                            }
                            return None;
                        }
                    };
                    let exclude = if failure == renew::Failure::Delivery {
                        // The daemon may have committed an earlier renewal
                        // whose reply (and binding update) was lost.
                        match &domain {
                            Some(domain) => domain.id.as_deref(),
                            None if failed_audio => binding.audio_domain_id.as_deref(),
                            None => binding.domain_id.as_deref(),
                        }
                    } else {
                        None
                    };
                    let issued = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return None,
                        () = failure_ended.cancelled() => return None,
                        issued = self.issue_renewal(local_id, exclude, &binding, audio_only, revision, epoch) => issued,
                    };
                    let issued = match issued {
                        Ok(issued) => issued,
                        Err(removed) => return removed.then_some(true),
                    };
                    let refresh_at = Instant::now() + renew::MAX_PENDING_ISSUANCE_AGE;
                    (issued, refresh_at)
                }
            };
            if binding.audio_file_idx.is_some() {
                let Some((target, _)) = renewal_target().await? else {
                    if still_current().await {
                        self.renewal_requires_upgrade(local_id, job);
                    }
                    return None;
                };
                if target.audio_only != issued.primary.is_none() {
                    // The retained track changed before submission. Discard these URLs
                    // and spend another issuance only if the failure remains active.
                    continue;
                }
            }
            if !still_current().await || cancel.is_cancelled() {
                return None;
            }
            let params = serde_json::to_value(&issued).ok()?;
            // Cancellation can abandon the reply, but an RPC that reached the daemon may commit.
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                result = async {
                    if issued.expected_failure_revision.is_none() {
                        self.renew_legacy(&issued, still_current(), job).await
                    } else {
                        match self.call_renewal_mutation(method::DAEMON_TASK_RENEW_OFFLINE, params, job).await? {
                            Some(_) => Ok(RenewalCommit::Applied),
                            None => {
                                job.commit_possible.store(false, Ordering::Relaxed);
                                Ok(RenewalCommit::RequiresUpgrade)
                            }
                        }
                    }
                } => result,
            };
            drop(slot);
            match result {
                Ok(RenewalCommit::Applied) => break issued,
                Ok(RenewalCommit::Stale) => return None,
                Ok(RenewalCommit::RequiresUpgrade) => {
                    if still_current().await {
                        self.renewal_requires_upgrade(local_id, job);
                    }
                    return None;
                }
                Err(error)
                    if error.code == ApplicationErrorCode::Conflict
                        && error.retryable
                        && error.reason == Some(ErrorReason::OfflineTargetChanged) =>
                {
                    job.commit_possible.store(false, Ordering::Relaxed);
                    continue;
                }
                Err(error) if renew::precommit_busy(&error) => {
                    job.commit_possible.store(false, Ordering::Relaxed);
                    pending = Some((issued, refresh_at));
                }
                // Only a transport rejection known to precede dispatch
                // (recorded by call_renewal_mutation) can retry on reconnect.
                Err(_) => return None,
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                () = failure_ended.cancelled() => return None,
                () = tokio::time::sleep(delay) => {}
            }
            delay = (delay * 2).min(renew::MAX_BUSY_RETRY_DELAY);
        };
        let changed = match self.cloud.lock_epoch(epoch).await {
            Ok(mut state) => state
                .offline_bindings
                .get_mut(local_id)
                .filter(|current| **current == binding)
                .is_some_and(|binding| {
                    let mut changed = false;
                    if let Some(domain) = delivery.primary.and_then(|source| source.domain) {
                        changed |= binding.domain_id != domain.id;
                        binding.domain_id = domain.id;
                    }
                    if let Some(domain) = delivery.audio.and_then(|source| source.domain) {
                        changed |= binding.audio_domain_id != domain.id;
                        binding.audio_domain_id = domain.id;
                    }
                    changed
                }),
            Err(error) => {
                tracing::debug!(%error, "session changed during offline renewal");
                false
            }
        };
        Some(changed)
    }

    async fn read_renewal_fact(
        &self,
        method: &str,
        params: Value,
        job: &renew::Job,
    ) -> Result<Option<Value>, RpcErrorData> {
        self.daemon
            .call_optional(method, params)
            .await
            .inspect_err(|error| {
                // A disconnect can lose this reply, but a lookup cannot have
                // changed the task. Park until a fresh daemon snapshot arrives.
                if error.code == ApplicationErrorCode::Unavailable && error.retryable {
                    job.retry_on_reconnect.store(true, Ordering::Relaxed);
                }
            })
    }

    async fn call_renewal_mutation(
        &self,
        method: &str,
        params: Value,
        job: &renew::Job,
    ) -> Result<Option<Value>, RpcErrorData> {
        job.commit_possible.store(true, Ordering::Relaxed);
        self.daemon
            .call_optional(method, params)
            .await
            .inspect_err(|error| {
                if error.code == ApplicationErrorCode::Unavailable
                    && error.retryable
                    && error.reason == Some(ErrorReason::RpcNotDispatched)
                {
                    job.commit_possible.store(false, Ordering::Relaxed);
                    job.retry_on_reconnect.store(true, Ordering::Relaxed);
                }
            })
    }

    fn renewal_requires_upgrade(&self, task_id: &str, job: &renew::Job) {
        tracing::warn!(task = task_id, "{RENEWAL_REQUIRES_UPGRADE}");
        self.events.annotate_task_failure(
            task_id,
            job.revision(),
            |message| renew::classify(message).is_some(),
            RENEWAL_REQUIRES_UPGRADE,
        );
    }

    async fn renew_legacy(
        &self,
        params: &RenewOfflineTaskParams,
        still_current: impl Future<Output = bool>,
        job: &renew::Job,
    ) -> Result<RenewalCommit, RpcErrorData> {
        // Legacy changeUrl does not update credentials, cannot atomically change two
        // tracks, and can reuse old bytes without proving they match the new URL.
        let Some(primary) = params.primary.as_ref().filter(|_| params.audio.is_none()) else {
            return Ok(RenewalCommit::RequiresUpgrade);
        };
        let task_id = &params.task_id;
        let id = json!({ "taskId": task_id });
        let Some(task) = self
            .read_renewal_fact(method::DAEMON_TASK_GET, id.clone(), job)
            .await?
        else {
            return Ok(RenewalCommit::RequiresUpgrade);
        };
        let Ok(task) = serde_json::from_value::<TaskDto>(task) else {
            return Ok(RenewalCommit::RequiresUpgrade);
        };
        if task.status != 4 || renew::classify(&task.error_message).is_none() {
            return Ok(RenewalCommit::Stale);
        }
        if task.downloaded_bytes != 0
            || !task.properties.auth_ref.is_empty()
            || !task.request_method.is_empty()
            || !task.referrer.is_empty()
        {
            return Ok(RenewalCommit::RequiresUpgrade);
        }
        let Some(edit) = self
            .read_renewal_fact(method::DAEMON_TASK_EDIT_INFO, id.clone(), job)
            .await?
        else {
            return Ok(RenewalCommit::RequiresUpgrade);
        };
        let Ok(edit) = serde_json::from_value::<TaskEditSnapshot>(edit) else {
            return Ok(RenewalCommit::RequiresUpgrade);
        };
        if edit.cookies_configured
            || !edit.properties.auth_ref.is_empty()
            || edit.headers != primary.headers
            || edit.headers.values().any(|value| value == "********")
        {
            return Ok(RenewalCommit::RequiresUpgrade);
        }
        let edit_url = if task.origin_url.is_empty() {
            &task.url
        } else {
            &task.origin_url
        };
        if &edit.url != edit_url
            || edit.file_name != task.file_name
            || edit.save_dir != task.save_dir
        {
            return Ok(RenewalCommit::Stale);
        }
        if !renew::legacy_source_safe(&task, primary).await {
            return Ok(RenewalCommit::RequiresUpgrade);
        }
        if !still_current.await {
            return Ok(RenewalCommit::Stale);
        }
        let change = json!(ChangeTaskUrlParams {
            task_id: task_id.clone(),
            url: primary.url.clone(),
            audio_url: None,
        });
        if self
            .call_renewal_mutation(method::DAEMON_TASK_CHANGE_URL, change, job)
            .await?
            .is_none()
        {
            job.commit_possible.store(false, Ordering::Relaxed);
            return Ok(RenewalCommit::RequiresUpgrade);
        }
        // URL change has committed. Do not treat a failed resume as permission to replay it.
        if let Err(error) = self.daemon.call(method::DAEMON_TASK_RESUME, id).await {
            tracing::warn!(task = task_id, code = ?error.code, "could not resume offline task after updating its link");
        }
        Ok(RenewalCommit::Applied)
    }

    async fn issue_renewal(
        &self,
        local_id: &str,
        exclude: Option<&str>,
        binding: &OfflineBinding,
        audio_only: bool,
        revision: Option<i64>,
        epoch: RequestEpoch,
    ) -> Result<RenewOfflineTaskParams, bool> {
        if !self.attempts.allow(local_id, Instant::now()) {
            tracing::info!(
                task = local_id,
                "offline download address renewal skipped (limit)"
            );
            return Err(false);
        }
        let issued = if let Some(idx) = binding.audio_file_idx.filter(|_| audio_only) {
            self.issue_url(&binding.task_id, idx, exclude, epoch)
                .await
                .map(|audio| (None, Some(audio)))
        } else {
            self.issue_urls(
                &binding.task_id,
                binding.file_idx,
                binding.audio_file_idx,
                exclude,
                epoch,
            )
            .await
            .map(|(primary, audio)| (Some(primary), audio.map(|(_, audio)| audio)))
        };
        let (primary, audio) = match issued {
            Ok(issued) => issued,
            Err(error) => {
                tracing::info!(
                    task = local_id,
                    code = ?error.code,
                    reason = ?error.reason,
                    "renewing offline download address failed"
                );
                // 云端任务 / 文件已不存在（删除或过期清理）：不再尝试。
                if error.code == ApplicationErrorCode::NotFound {
                    return Err(match self.cloud.lock_epoch(epoch).await {
                        Ok(mut state) if state.offline_bindings.get(local_id) == Some(binding) => {
                            state.offline_bindings.remove(local_id).is_some()
                        }
                        _ => false,
                    });
                }
                return Err(false);
            }
        };
        let source = |issued: cloud::CloudFileUrl| OfflineDeliverySource {
            url: issued.url,
            headers: issued.headers.into_iter().collect(),
            domain: Some(OfflineDeliveryDomain {
                id: issued.domain_id,
            }),
        };
        Ok(RenewOfflineTaskParams {
            task_id: local_id.to_owned(),
            expected_failure_revision: revision,
            primary: primary.map(source),
            audio: audio.map(source),
        })
    }

    /// 本机任务已删除：去掉对应绑定。
    async fn unbind(&self, local_ids: &[String]) -> bool {
        let mut state = self.state.lock().await;
        let mut removed = false;
        for local_id in local_ids {
            removed |= state.offline_bindings.remove(local_id).is_some();
        }
        removed
    }

    async fn persist(&self) {
        if let Err(error) = self.store.persist(&self.state).await {
            tracing::warn!(error = %error, "persisting offline bindings failed");
        }
    }

    /// 本机仍在的取回任务：云端任务 id → (文件序号 → 本机任务 id)。daemon 未连接或任务表尚未
    /// 载入完整时无法判断，按绑定全部仍在处理。
    async fn local_files(&self) -> HashMap<String, BTreeMap<u32, String>> {
        let bindings = self.state.lock().await.offline_bindings.clone();
        if bindings.is_empty() {
            return HashMap::new();
        }
        let live: Option<HashSet<String>> = self.events.inspect(|snapshot| {
            (snapshot.daemon_connected && snapshot.daemon.task_total.is_none()).then(|| {
                snapshot
                    .daemon
                    .tasks
                    .iter()
                    .filter(|task| bindings.contains_key(&task.task_id))
                    .map(|task| task.task_id.clone())
                    .collect()
            })
        });
        let mut out: HashMap<String, BTreeMap<u32, String>> = HashMap::new();
        for (local_id, binding) in bindings {
            if live.as_ref().is_some_and(|live| !live.contains(&local_id)) {
                continue;
            }
            let files = out.entry(binding.task_id).or_default();
            // 分轨任务的两个文件共用同一个本机任务。
            if let Some(audio_idx) = binding.audio_file_idx {
                files.insert(audio_idx, local_id.clone());
            }
            files.insert(binding.file_idx, local_id);
        }
        out
    }

    /// 本机默认下载目录：daemon 配置的默认保存目录，未配置时取系统下载目录。
    fn default_base(&self) -> Option<PathBuf> {
        let configured = self.events.inspect(|snapshot| {
            snapshot
                .daemon
                .config
                .values
                .get("default_save_dir")
                .map(|dir| dir.trim().to_owned())
                .filter(|dir| !dir.is_empty())
        });
        configured
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| {
                directories::UserDirs::new().map(|dirs| {
                    dirs.download_dir()
                        .map_or_else(|| dirs.home_dir().join("Downloads"), Path::to_path_buf)
                })
            })
    }

    async fn task(
        &self,
        task_id: &str,
        epoch: RequestEpoch,
    ) -> Result<cloud::CloudTask, RpcErrorData> {
        self.request(Method::GET, &task_path(task_id), epoch).await
    }

    /// 签发一个文件的下载地址；`exclude` = 上一次故障的交付域名。
    async fn issue_url(
        &self,
        task_id: &str,
        idx: u32,
        exclude: Option<&str>,
        epoch: RequestEpoch,
    ) -> Result<cloud::CloudFileUrl, RpcErrorData> {
        let mut path = format!("{}/url?file={idx}", task_path(task_id));
        if let Some(domain) = exclude.filter(|domain| !domain.is_empty()) {
            path.push_str("&exclude=");
            path.push_str(&encode_path_segment(domain));
        }
        let issued: cloud::CloudFileUrl = self.request(Method::GET, &path, epoch).await?;
        let allow_http = self.cloud.endpoint().base_url.starts_with("http://");
        if !delivery_url_ok(&issued.url, allow_http) || !delivery_headers_ok(&issued.headers) {
            tracing::warn!("FluxCloud returned an unusable offline download address");
            return Err(delivery_unavailable());
        }
        Ok(issued)
    }

    /// 签发一个文件的下载地址；分轨任务同时并发签发音频轨（文件序号 `audio_idx`）的地址。
    async fn issue_urls(
        &self,
        task_id: &str,
        idx: u32,
        audio_idx: Option<u32>,
        exclude: Option<&str>,
        epoch: RequestEpoch,
    ) -> Result<IssuedUrls, RpcErrorData> {
        let Some(audio_idx) = audio_idx else {
            return Ok((self.issue_url(task_id, idx, exclude, epoch).await?, None));
        };
        let (video, audio) = futures_util::future::try_join(
            self.issue_url(task_id, idx, exclude, epoch),
            self.issue_url(task_id, audio_idx, exclude, epoch),
        )
        .await?;
        Ok((video, Some((audio_idx, audio))))
    }

    async fn signed_in(&self) -> Result<RequestEpoch, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        if self.cloud.is_authenticated().await {
            Ok(epoch)
        } else {
            Err(CloudError::unauthorized().to_rpc_error())
        }
    }

    async fn request<R: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        epoch: RequestEpoch,
    ) -> Result<R, RpcErrorData> {
        self.cloud
            .offline_request(method, path, epoch)
            .await
            .map_err(cloud_error)
    }
}

fn cloud_error(error: CloudError) -> RpcErrorData {
    tracing::debug!(
        status = ?error.status,
        code = ?error.code,
        message = %error.message,
        "FluxCloud offline request failed"
    );
    error.to_rpc_error()
}

fn invalid(field: &str) -> RpcErrorData {
    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false);
    data.field = Some(field.to_owned());
    data
}

fn not_ready() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::Conflict, false)
        .with_reason(ErrorReason::OfflineNotReady)
}

/// 云端签发的地址交付不可用（响应被篡改 / 两条轨的请求头对不上），客户端稍后重试。
fn delivery_unavailable() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
        .with_reason(ErrorReason::OfflineDeliveryUnavailable)
}

/// 视频 + 音频分轨任务：把「视频与音频两个文件都在待取回范围内」的这一对从 `todo` 取出（只选了
/// 其中一个文件时按普通单文件取回，不动 `todo`）。
fn take_track_pair<'a>(
    task: &cloud::CloudTask,
    todo: &mut Vec<(u32, &'a cloud::CloudFile)>,
) -> Option<(&'a cloud::CloudFile, &'a cloud::CloudFile)> {
    if !task.track_pair {
        return None;
    }
    let find = |wanted: u32| {
        todo.iter()
            .find(|(idx, _)| *idx == wanted)
            .map(|(_, file)| *file)
    };
    let pair = find(TRACK_VIDEO_IDX).zip(find(TRACK_AUDIO_IDX))?;
    todo.retain(|(idx, _)| *idx != TRACK_VIDEO_IDX && *idx != TRACK_AUDIO_IDX);
    Some(pair)
}

/// 取回目标目录：建好并给出 daemon 要的保存目录字符串；`None` = 交给 daemon 的默认目录。
async fn ensure_save_dir(target: &paths::Target) -> Result<Option<String>, RpcErrorData> {
    let Some(dir) = &target.dir else {
        return Ok(None);
    };
    tokio::fs::create_dir_all(dir).await.map_err(|error| {
        tracing::warn!(error = %error, "creating offline save directory failed");
        RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
    })?;
    Ok(Some(
        dir.to_str().ok_or_else(|| invalid("saveDir"))?.to_owned(),
    ))
}

/// 分轨任务两次签发的请求头合并成本机任务的一份：同名头（名字不分大小写）值必须一致，否则这两个
/// 地址配不成一个本机任务。
fn shared_headers(
    mut video: BTreeMap<String, String>,
    audio: BTreeMap<String, String>,
) -> Option<BTreeMap<String, String>> {
    for (name, value) in audio {
        let same = video
            .iter()
            .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
            .map(|(_, current)| *current == value);
        match same {
            Some(true) => {}
            Some(false) => return None,
            None => {
                video.insert(name, value);
            }
        }
    }
    Some(video)
}

/// 文件路径里没有可用的文件名或层级过深，无法在本机落点。
fn unplaceable() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        .with_reason(ErrorReason::OfflineSourceInvalid)
}

/// 建组结果里的成员任务 ID（与请求条目同序）；只剩一个条目时宿主不建组，直接建普通任务。
fn member_ids(created: CreateGroupResponse) -> Vec<String> {
    if created.task_ids.is_empty() {
        vec![created.task_id]
    } else {
        created.task_ids
    }
}

fn source_invalid() -> RpcErrorData {
    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        .with_reason(ErrorReason::OfflineSourceInvalid);
    data.field = Some("source".to_owned());
    data
}

fn task_path(task_id: &str) -> String {
    format!("{TASKS_PATH}/{}", encode_path_segment(task_id))
}

/// 云端任务 id（UUID）：只放行 ASCII 字母数字与 `-`，拼进路径前就挡住畸形输入。
fn valid_task_id(task_id: &str) -> Result<&str, RpcErrorData> {
    let ok = !task_id.is_empty()
        && task_id.len() <= MAX_TASK_ID_BYTES
        && task_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if ok {
        Ok(task_id)
    } else {
        Err(invalid("taskId"))
    }
}

/// 本地预校验建任务参数（与云端同口径的格式 / 大小上限），并规范化成只带该来源所需的字段。
/// 请求上下文、分轨音频地址与外部捕获只对 http 来源有效：其他来源丢弃请求上下文与音频地址、带
/// 捕获则拒绝（不悄悄吞掉一个待确认的捕获）。http 来源（含音频地址）是 HLS / DASH 清单的拒绝。
fn validate_create(mut params: OfflineCreateParams) -> Result<OfflineCreateParams, RpcErrorData> {
    let source = &mut params.source;
    match source.kind {
        OfflineSourceKind::Http => {
            source.url = Some(http_source_url(source.url.as_deref())?);
            source.audio_url = source
                .audio_url
                .as_deref()
                .map(str::trim)
                .filter(|audio| !audio.is_empty())
                .map(|audio| http_source_url(Some(audio)))
                .transpose()?;
            source.torrent_base64 = None;
        }
        OfflineSourceKind::Magnet => {
            source.url = Some(source_url(source.kind, source.url.as_deref())?);
            source.torrent_base64 = None;
        }
        OfflineSourceKind::Torrent => {
            let encoded = source
                .torrent_base64
                .as_deref()
                .map(str::trim)
                .filter(|encoded| {
                    !encoded.is_empty() && encoded.len() <= MAX_TORRENT_BYTES.div_ceil(3) * 4
                })
                .ok_or_else(source_invalid)?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| source_invalid())?;
            // 种子是 bencode 字典：必须以 `d` 开头。
            if bytes.len() > MAX_TORRENT_BYTES || bytes.first() != Some(&b'd') {
                return Err(source_invalid());
            }
            source.torrent_base64 = Some(encoded.to_owned());
            source.url = None;
        }
        OfflineSourceKind::Unknown => return Err(source_invalid()),
    }
    params.name = task_name(params.name.as_deref());
    params.capture_id = match params.capture_id.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(id)
            if params.source.kind == OfflineSourceKind::Http
                && id.len() <= MAX_CAPTURE_ID_BYTES =>
        {
            Some(id.to_owned())
        }
        Some(_) => return Err(invalid("captureId")),
    };
    if params.source.kind != OfflineSourceKind::Http {
        params.request = None;
        params.source.audio_url = None;
    }
    Ok(params)
}

/// http(s) / magnet 来源地址：去首尾空白、不超长、协议对得上。
fn source_url(kind: OfflineSourceKind, url: Option<&str>) -> Result<String, RpcErrorData> {
    let url = url
        .map(str::trim)
        .filter(|url| !url.is_empty() && url.len() <= MAX_SOURCE_URL_BYTES)
        .ok_or_else(source_invalid)?;
    let lower = url.to_ascii_lowercase();
    let scheme_ok = match kind {
        OfflineSourceKind::Http => lower.starts_with("http://") || lower.starts_with("https://"),
        OfflineSourceKind::Magnet => lower.starts_with("magnet:?"),
        OfflineSourceKind::Torrent | OfflineSourceKind::Unknown => false,
    };
    if scheme_ok {
        Ok(url.to_owned())
    } else {
        Err(source_invalid())
    }
}

/// http(s) 来源地址：同 [`source_url`]，且不是云端无法合并的 HLS / DASH 分段清单（路径后缀
/// `.m3u8` / `.m3u` / `.mpd`）。
fn http_source_url(url: Option<&str>) -> Result<String, RpcErrorData> {
    let url = source_url(OfflineSourceKind::Http, url)?;
    if resolve::is_segmented_manifest(&url) {
        Err(resolve::source_unsupported())
    } else {
        Ok(url)
    }
}

/// 任务名：去首尾空白，空 = 由云端按来源推导，过长按字符截断。
fn task_name(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| name.chars().take(MAX_NAME_CHARS).collect())
}

/// 用户选的保存目录：必须是宿主上的绝对路径；缺省 = 默认下载目录。
fn save_base(save_dir: Option<&str>) -> Result<Option<PathBuf>, RpcErrorData> {
    match save_dir.map(str::trim).filter(|dir| !dir.is_empty()) {
        None => Ok(None),
        Some(dir) => {
            let path = PathBuf::from(dir);
            if dir.len() > MAX_SOURCE_URL_BYTES || !path.is_absolute() {
                return Err(invalid("saveDir"));
            }
            Ok(Some(path))
        }
    }
}

/// 要取回的文件：空 = 全部已归档的文件；指定序号时每个都必须存在且已归档。重复序号去重。
fn select_files<'a>(
    files: &'a [cloud::CloudFile],
    wanted: &[u32],
) -> Result<Vec<(u32, &'a cloud::CloudFile)>, RpcErrorData> {
    let indexed: BTreeMap<u32, &cloud::CloudFile> = files
        .iter()
        .filter_map(|file| Some((file.index()?, file)))
        .collect();
    if wanted.is_empty() {
        let ready: Vec<_> = indexed.into_iter().filter(|(_, file)| file.ready).collect();
        return if ready.is_empty() {
            Err(not_ready())
        } else {
            Ok(ready)
        };
    }
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for idx in wanted {
        if !seen.insert(*idx) {
            continue;
        }
        let file = indexed.get(idx).copied().ok_or_else(|| {
            let mut data = RpcErrorData::new(ApplicationErrorCode::NotFound, false);
            data.field = Some("files".to_owned());
            data
        })?;
        if !file.ready {
            return Err(not_ready());
        }
        selected.push((*idx, file));
    }
    Ok(selected)
}

/// 云端签发的地址：https（端点本身是 http 的自建 / 开发环境才允许 http），有主机名，不带账号密码。
fn delivery_url_ok(url: &str, allow_http: bool) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let scheme_ok = match parsed.scheme() {
        "https" => true,
        "http" => allow_http,
        _ => false,
    };
    scheme_ok
        && parsed.host_str().is_some_and(|host| !host.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
}

/// 云端要求附带的请求头：只接受少量 `X-` 自定义头，值为可见 ASCII；挡住被篡改的响应注入
/// `Cookie` / `Host` / `Authorization` 之类的头。
fn delivery_headers_ok(headers: &BTreeMap<String, String>) -> bool {
    headers.len() <= MAX_DELIVERY_HEADERS
        && headers.iter().all(|(name, value)| {
            name.len() <= 64
                && name
                    .get(..2)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-"))
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && !value.is_empty()
                && value.len() <= MAX_HEADER_VALUE_BYTES
                && value.bytes().all(|byte| byte.is_ascii_graphic())
        })
}
