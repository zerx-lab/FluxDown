//! 浏览器/NMH 捕获确认事务：内存有界、单次消费且不持久化敏感请求上下文。
//!
//! Cookie / 请求头 / 请求体只留在事务里；官方 UI 只拿到 [`PendingCaptureDto`] 摘要，
//! 确认时提交表单产出的 [`CreateTaskRequest`]，由 [`merge_confirmed_request`] 以捕获原请求为底合并。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use fluxdown_api::service::CaptureReceipt;
use fluxdown_protocol::{
    AgentEvent, AgentSnapshot, ApplicationErrorCode, CategoryRouteDto, CreateGroupRequest,
    CreateGroupResponse, CreateTaskRequest, DaemonCreateTaskParams, DownloadRequest, ErrorReason,
    PendingCaptureDto, ResolvePreviewRequest, ResolvePreviewResponse, RpcErrorData,
    capture_link::batch_urls,
};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;
use uuid::Uuid;

use crate::daemon_client::{CaptureCallError, DaemonClient};
use crate::event_hub::AgentEventHub;
use crate::shell::ShellState;

/// 不小于 NMH 单批上限（1000），否则合法的整批多选会被确认队列整体拒绝。
pub(crate) const CAPTURE_CAPACITY: usize = 1000;
/// 已结束事务结局的保留数量；超出时丢弃最旧记录，仅供扩展轮询 `capture_status`。
const CAPTURE_OUTCOME_CAPACITY: usize = 1024;
// One wall-clock budget for the whole admitted operation, not per item. Keep it
// inside the extension's 35s receipt window even after ~10s of host startup.
const CAPTURE_WORK_BUDGET: Duration = Duration::from_secs(24);

pub(crate) fn capture_deadline() -> Instant {
    Instant::now() + CAPTURE_WORK_BUDGET
}

/// 「免打扰下载」：外部接管请求不弹确认，直接按默认设置建任务（设置页 `download.rs`）。
pub(crate) const SILENT_DOWNLOAD_PREF: &str = "download.silent_download";
/// 免打扰子开关：未显式指定目录的外部捕获按分类路由，缺省开启。设备本地偏好。
pub(crate) const SILENT_AUTO_CATEGORY_PREF: &str = "download.silent_auto_category";
/// 免打扰子开关：静默建的任务跳过 BT 文件 / HLS·DASH 画质 / 插件变体二次选择。设备本地偏好。
pub(crate) const SILENT_SKIP_SELECTION_PREF: &str = "download.silent_skip_selection";
/// 「跟随上次保存位置」与其记录（官方 UI 新建下载写入）。
const REMEMBER_LAST_SAVE_DIR_PREF: &str = "download.remember_last_save_dir";
const LAST_SAVE_DIR_PREF: &str = "download.last_save_dir";

/// 确认事务的结局，供浏览器扩展判断被拒 / 失败后的回退。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureOutcome {
    Accepted,
    Rejected,
    Failed,
    /// The daemon or offline provider may already have created the task.
    Uncertain,
}

impl CaptureOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
        }
    }
}

#[derive(Default)]
struct CaptureOutcomes {
    in_flight: HashSet<String>,
    settled: VecDeque<(String, CaptureOutcome)>,
}

impl CaptureOutcomes {
    fn record(&mut self, id: &str, outcome: Option<CaptureOutcome>) {
        let Some(outcome) = outcome else {
            self.in_flight.insert(id.to_owned());
            return;
        };
        let id = self.in_flight.take(id).unwrap_or_else(|| id.to_owned());
        if self.settled.len() >= CAPTURE_OUTCOME_CAPACITY {
            self.settled.pop_front();
        }
        self.settled.push_back((id, outcome));
    }

    fn status(&self, id: &str) -> &'static str {
        if self.in_flight.contains(id) {
            return "pending";
        }
        self.settled
            .iter()
            .rev()
            .find(|(outcome_id, _)| outcome_id == id)
            .map_or("unknown", |(_, outcome)| outcome.as_str())
    }
}

/// 捕获来源，决定是否需要用户确认。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureOrigin {
    /// 系统默认处理程序交来的链接（`magnet:` / `ed2k://` / 直链）：遵循「免打扰下载」偏好——
    /// 开启时直接建任务，二次选择由对应子开关决定；关闭时排入确认队列，由官方 UI 弹新建下载窗口。
    SystemOpen,
    /// 只交来链接和文件名的系统深链，无法证明原请求可以交给其他设备。
    SystemOpenUnknownContext,
    /// 浏览器扩展 / 用户脚本 / NMH 等外部接管：按「免打扰下载」偏好静默或确认。
    External,
    /// 需要用户过目的探测结果（剪贴板监听）：恒入确认队列。
    Prompt,
}

/// 本机 `.torrent` 建任务的附加选项；默认 = 静默全选、daemon 默认队列、立即开始。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TorrentCreateOptions {
    /// true：全选文件不弹选择框；false：由 daemon 发 BT 文件选择请求。
    pub unattended: bool,
    /// 目标队列（`None` = daemon 默认队列）。
    pub queue_id: Option<String>,
    pub start_paused: bool,
}

/// 外部接管的静默策略；由偏好现算，改动即生效。
#[derive(Clone, Debug, Eq, PartialEq)]
struct ExternalPolicy {
    silent: bool,
    auto_category: bool,
    skip_selection: bool,
    /// 「跟随上次保存位置」开启且有记录时的目录；捕获方未指定目录时使用。
    remembered_save_dir: Option<String>,
}

impl ExternalPolicy {
    fn from_preferences(preferences: &BTreeMap<String, Value>) -> Self {
        let flag = |key: &str| {
            preferences
                .get(key)
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let remembered_save_dir = flag(REMEMBER_LAST_SAVE_DIR_PREF)
            .then(|| preferences.get(LAST_SAVE_DIR_PREF).and_then(Value::as_str))
            .flatten()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(str::to_owned);
        Self {
            silent: flag(SILENT_DOWNLOAD_PREF),
            auto_category: preferences
                .get(SILENT_AUTO_CATEGORY_PREF)
                .and_then(Value::as_bool)
                .unwrap_or(true),
            skip_selection: flag(SILENT_SKIP_SELECTION_PREF),
            remembered_save_dir,
        }
    }
}

struct CaptureTransaction {
    public: PendingCaptureDto,
    request: DownloadRequest,
    /// 捕获方未指定保存目录时的分类路由（入队时按当时的偏好算定）。
    category: Option<CategoryPlan>,
    /// 按需分配；owned guard 跨 daemon 调用存活，避免重入或旧 resolve 重复建任务。
    group_creation: Option<Arc<Mutex<()>>>,
    /// Do not offer confirmation while the silent path owns the row.
    settling_silently: bool,
}

/// 捕获方未指定保存目录时交给 daemon 的分类路由：引擎按初始名定初始目录，下载完成、最终
/// 文件名确定后（插件改名、按响应推断、HLS 转封装）再复核，见引擎 `category_route.rs`。
#[derive(Clone, Debug)]
struct CategoryPlan {
    route: CategoryRouteDto,
    /// 按捕获名命中的分类目录（确认表单据此预填）；未命中为空串。
    prefill: String,
}

impl CategoryPlan {
    fn of(request: &DownloadRequest, route: Option<&CategoryRouteDto>) -> Option<Self> {
        let route = route.filter(|_| request.save_dir.trim().is_empty())?;
        let prefill = crate::category_dir::route_save_dir(route, &request.filename, &request.url)
            .unwrap_or_default()
            .to_owned();
        Some(Self {
            route: route.clone(),
            prefill,
        })
    }

    /// 确认表单提交的目录仍是系统给出的（空 / 表单默认目录 `offered` / 任一分类目录）时
    /// 继续按分类路由；用户改选了别的目录即以用户选择为准。认任一分类目录而不只是本条的
    /// 预填：多条捕获并入同一张表单时，目录框只预填第一条命中的分类目录。
    fn follows(&self, submitted: &str, offered: &str) -> bool {
        self.route.follows(submitted, offered)
    }

    /// 交给 daemon 路由：基准目录（路由未命中时的落点）= 「跟随上次保存位置」记录，否则
    /// daemon 默认。
    fn apply(self, spec: &mut CaptureCreate, base: Option<&str>) {
        spec.request.save_dir = base.unwrap_or_default().to_owned();
        spec.category_route = Some(self.route);
    }
}

/// 官方新建下载表单在捕获方未给目录时显示的默认目录（`crates/downloads`
/// `build_new_download_context` 同序）：跟随上次 → 设置项 `default_save_dir` → daemon 运行时目录。
fn offered_save_dir(snapshot: &AgentSnapshot, policy: &ExternalPolicy) -> String {
    if let Some(dir) = &policy.remembered_save_dir {
        return dir.clone();
    }
    match snapshot
        .daemon
        .config
        .values
        .get("default_save_dir")
        .map(|dir| dir.trim())
    {
        Some(dir) if !dir.is_empty() => dir.to_owned(),
        _ => snapshot.daemon.runtime_stats.save_dir.trim().to_owned(),
    }
}

mod routing;

const CONTEXT_REQUIRED: &str = "captureRoutingContextRequired";

#[derive(Default)]
struct RouteSuggestion {
    target: Option<String>,
    error: Option<&'static str>,
}

pub(crate) enum CaptureSubmission {
    Prompt(Result<Value, CaptureError>),
    Quiet {
        receipt: CaptureReceipt,
        error: Option<CaptureError>,
        quiet: bool,
    },
}

pub(crate) enum SystemOpenBatchPolicy {
    Confirm(Option<CategoryRouteDto>),
    Quiet { skip_selection: bool },
}

impl CaptureOrigin {
    fn is_system_open(self) -> bool {
        matches!(self, Self::SystemOpen | Self::SystemOpenUnknownContext)
    }
}

pub struct CaptureService {
    daemon: Arc<DaemonClient>,
    events: AgentEventHub,
    dispatch: Option<routing::Dispatch>,
    pending: Mutex<VecDeque<CaptureTransaction>>,
    /// 静默建成单个任务且没有就绪 UI 时按需拉起官方 UI 承载进度 / 完成提示（待确认捕获的
    /// 拉起由外壳控制循环按快照电平触发，见 `shell::prompt_launch`）。
    shell: Arc<ShellState>,
    /// 处理中与最近的已结束事务分别保留，避免处理中占用最终结局的容量。
    outcomes: std::sync::Mutex<CaptureOutcomes>,
}

impl CaptureService {
    #[must_use]
    pub fn new(daemon: Arc<DaemonClient>, events: AgentEventHub, shell: Arc<ShellState>) -> Self {
        Self {
            daemon,
            events,
            dispatch: None,
            pending: Mutex::new(VecDeque::new()),
            shell,
            outcomes: std::sync::Mutex::default(),
        }
    }

    pub(crate) fn with_dispatch(
        mut self,
        remote: Arc<crate::remote::RemoteTaskService>,
        link: Option<Arc<crate::link::LinkService>>,
    ) -> Self {
        self.dispatch = Some(routing::Dispatch { remote, link });
        self
    }

    fn suggest_route(
        &self,
        rules: &str,
        request: &DownloadRequest,
        origin: CaptureOrigin,
    ) -> RouteSuggestion {
        let Some(target) = routing::target(rules, request) else {
            return RouteSuggestion::default();
        };
        if origin == CaptureOrigin::SystemOpenUnknownContext || !routing::portable(request) {
            return RouteSuggestion {
                target: None,
                error: Some(CONTEXT_REQUIRED),
            };
        }
        let error = if !self.route_available(target) {
            Some("captureRoutingTargetUnavailable")
        } else {
            None
        };
        RouteSuggestion {
            target: Some(target.to_owned()),
            error,
        }
    }

    fn record_outcome(&self, id: &str, outcome: Option<CaptureOutcome>) {
        self.outcomes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(id, outcome);
    }

    /// 按事务 ID 查询状态：待确认为 `pending`，已结束取最新结局，查不到为 `unknown`。
    pub async fn statuses(&self, ids: &[String]) -> serde_json::Map<String, Value> {
        let pending = self.pending.lock().await;
        let outcomes = self
            .outcomes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ids.iter()
            .map(|id| {
                let status = if pending
                    .iter()
                    .any(|transaction| transaction.public.transaction_id == *id)
                {
                    "pending"
                } else {
                    outcomes.status(id)
                };
                (id.clone(), Value::from(status))
            })
            .collect()
    }

    /// 按来源分流：开启免打扰的 `SystemOpen` / `External` 直接提交 daemon，其余排入确认队列（外壳
    /// 控制循环据快照在没有 UI 时拉起官方 UI）。批量请求（换行连接的多 URL）先拆成逐条请求。
    ///
    /// 保存目录优先级：捕获方指定 > （外部静默且自动分类开启）分类目录 > 跟随上次 > daemon 默认。
    /// 自动分类关闭时不授权分类路由；开启时由 daemon 按初始名与最终文件名确定分类目录，
    /// 上次目录仅用作未命中分类时的基准目录。确认路径仍按捕获名预填分类目录，不受子开关影响。
    pub async fn submit(
        self: &Arc<Self>,
        request: DownloadRequest,
        origin: CaptureOrigin,
    ) -> Result<Value, CaptureError> {
        self.submit_many(vec![request], origin).await
    }

    /// 多个请求作为一个整体按 [`submit`](Self::submit) 的规则分流：确认队列容量按整批检查，
    /// 放不下时整批拒绝且不留下任何半入队的事务，入队后只发布一次队列变更。
    pub async fn submit_many(
        self: &Arc<Self>,
        requests: Vec<DownloadRequest>,
        origin: CaptureOrigin,
    ) -> Result<Value, CaptureError> {
        match self.submit_with_receipt(requests, origin).await {
            CaptureSubmission::Prompt(result) => result,
            CaptureSubmission::Quiet { receipt, error, .. } => match error {
                Some(error) => Err(error),
                None => Ok(json!(receipt)),
            },
        }
    }

    pub(crate) async fn submit_with_receipt(
        self: &Arc<Self>,
        requests: Vec<DownloadRequest>,
        origin: CaptureOrigin,
    ) -> CaptureSubmission {
        let work = if origin.is_system_open() {
            self.events.wait_to_begin_capture().await
        } else {
            self.events.begin_capture()
        };
        let Some(work) = work else {
            return CaptureSubmission::Prompt(Err(CaptureError::Stopping));
        };
        let deadline = capture_deadline();
        let mut split = Vec::with_capacity(requests.len());
        for request in requests {
            if let Err(error) = split_batch(request, &mut split) {
                return CaptureSubmission::Prompt(Err(error));
            }
        }
        if split.is_empty() {
            return CaptureSubmission::Prompt(Ok(json!({ "taskIds": [] })));
        }
        let (policy, route) = self.events.inspect(|snapshot| {
            let preferences = &snapshot.preferences.values;
            (
                ExternalPolicy::from_preferences(preferences),
                crate::category_dir::category_route(preferences),
            )
        });
        let suggestions = self.route_suggestions(&split, origin);
        if origin == CaptureOrigin::Prompt || !policy.silent {
            let result = self
                .enqueue_routed(split, route.as_ref(), suggestions, false)
                .await
                .map(|ids| json!({ "transactionIds": ids }));
            return CaptureSubmission::Prompt(result);
        }

        let service = Arc::clone(self);
        match tokio::spawn(async move {
            // The receipt waiter can disconnect; the admitted work owns its guard.
            let _work = work;
            let batch = SilentCapture {
                origin,
                policy,
                route,
                deadline,
                allow_windows: suggestions.is_none() && split.len() == 1,
            };
            let result = match suggestions {
                Some(suggestions) => service
                    .finish_silent_batch(split, suggestions, &batch)
                    .await
                    .map(|receipt| (receipt, None)),
                None => Ok(service.create_all(split, &batch).await),
            };
            match result {
                Ok((receipt, error)) => {
                    let requested = receipt.accepted - receipt.creation_unknown
                        + receipt.rejected
                        + receipt.unattempted;
                    let quiet = service
                        .shell
                        .record_quiet_batch(requested, receipt.created_count);
                    CaptureSubmission::Quiet {
                        receipt,
                        error,
                        quiet,
                    }
                }
                Err(error) => CaptureSubmission::Prompt(Err(error)),
            }
        })
        .await
        {
            Ok(submission) => submission,
            Err(error) => {
                tracing::error!(%error, "capture intake worker failed");
                CaptureSubmission::Prompt(Err(CaptureError::Daemon(RpcErrorData::new(
                    ApplicationErrorCode::Internal,
                    false,
                ))))
            }
        }
    }

    fn route_suggestions(
        &self,
        requests: &[DownloadRequest],
        origin: CaptureOrigin,
    ) -> Option<Vec<RouteSuggestion>> {
        if origin == CaptureOrigin::Prompt {
            return None;
        }
        let rules = self.events.inspect(|snapshot| {
            snapshot
                .preferences
                .values
                .get(routing::RULES_PREF)
                .and_then(Value::as_str)
                .filter(|rules| !rules.trim().is_empty())
                .map(str::to_owned)
        })?;
        let suggestions = requests
            .iter()
            .map(|request| self.suggest_route(&rules, request, origin))
            .collect::<Vec<_>>();
        suggestions
            .iter()
            .any(|suggestion| suggestion.target.is_some() || suggestion.error.is_some())
            .then_some(suggestions)
    }

    pub(crate) fn system_open_batch_policy(&self) -> SystemOpenBatchPolicy {
        self.events.inspect(|snapshot| {
            let preferences = &snapshot.preferences.values;
            let policy = ExternalPolicy::from_preferences(preferences);
            if policy.silent {
                SystemOpenBatchPolicy::Quiet {
                    skip_selection: policy.skip_selection,
                }
            } else {
                SystemOpenBatchPolicy::Confirm(crate::category_dir::category_route(preferences))
            }
        })
    }

    pub(crate) async fn submit_quiet_system_open_batch_link(
        self: &Arc<Self>,
        request: DownloadRequest,
        origin: CaptureOrigin,
        skip_selection: bool,
        deadline: Instant,
    ) -> Result<CaptureReceipt, CaptureError> {
        let work = self
            .events
            .wait_to_begin_capture()
            .await
            .ok_or(CaptureError::Stopping)?;
        let mut requests = Vec::new();
        split_batch(request, &mut requests)?;
        let suggestions = self.route_suggestions(&requests, origin);
        let route = self
            .events
            .inspect(|snapshot| crate::category_dir::category_route(&snapshot.preferences.values));
        let batch = SilentCapture {
            origin,
            policy: ExternalPolicy {
                silent: true,
                auto_category: false,
                skip_selection,
                remembered_save_dir: None,
            },
            route,
            deadline,
            allow_windows: false,
        };
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let _work = work;
            if let Some(suggestions) = suggestions {
                return service
                    .finish_silent_batch(requests, suggestions, &batch)
                    .await;
            }
            let (receipt, error) = service.create_all(requests, &batch).await;
            if let Some(error) = error {
                tracing::debug!(%error, "system-open batch link stopped early");
            }
            Ok(receipt)
        })
        .await
        .map_err(|error| {
            tracing::error!(%error, "system-open capture worker failed");
            CaptureError::Daemon(RpcErrorData::dispatch_delivery_uncertain())
        })?
    }

    async fn create_all(
        &self,
        requests: Vec<DownloadRequest>,
        batch: &SilentCapture,
    ) -> (CaptureReceipt, Option<CaptureError>) {
        let requested = requests.len();
        let mut receipt = CaptureReceipt {
            task_ids: vec![None; requested],
            transaction_ids: (requested > 1).then(|| vec![None; requested]),
            ..Default::default()
        };
        let mut started = Vec::new();
        let mut failure = None;
        for (index, request) in requests.into_iter().enumerate() {
            match self.create_one(request, batch).await {
                Ok(result) => record_created(&mut receipt, index, result, &mut started),
                Err(error) => {
                    if error.outcome_unknown(true) {
                        receipt.unknown += 1;
                    } else {
                        receipt.rejected += 1;
                    }
                    receipt.unattempted = requested - index - 1;
                    failure = Some(error);
                    break;
                }
            }
        }
        finalize_receipt(&mut receipt);
        self.announce_capture_started(started, batch.allow_windows);
        (receipt, failure)
    }

    async fn finish_silent_batch(
        self: &Arc<Self>,
        requests: Vec<DownloadRequest>,
        suggestions: Vec<RouteSuggestion>,
        batch: &SilentCapture,
    ) -> Result<CaptureReceipt, CaptureError> {
        // An offered row can be resolved before this batch returns. Its ID is
        // still needed so the browser can observe the recorded outcome.
        let mut offered = suggestions
            .iter()
            .map(|suggestion| suggestion.error.is_some())
            .collect::<Vec<_>>();
        let ids = self
            .enqueue_routed(requests, batch.route.as_ref(), Some(suggestions), true)
            .await?;
        let slots: HashMap<_, _> = ids
            .iter()
            .enumerate()
            .map(|(index, id)| (id.as_str(), index))
            .collect();
        let mut receipt = CaptureReceipt {
            task_ids: vec![None; ids.len()],
            ..Default::default()
        };
        let mut started = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            if Instant::now() >= batch.deadline {
                break;
            }
            let item = {
                let pending = self.pending.lock().await;
                pending
                    .iter()
                    .find(|tx| tx.settling_silently && tx.public.transaction_id == *id)
                    .map(|tx| match &tx.public.suggested_target {
                        Some(target) => Err(target.clone()),
                        None => Ok(tx.request.clone()),
                    })
            };
            let request = match item {
                None => continue,
                Some(Ok(request)) => request,
                Some(Err(target)) => {
                    match self
                        .resolve_route(id, target, None, false, Some(batch.deadline))
                        .await
                    {
                        Ok(routing::RouteOutcome::Dispatched) => receipt.dispatched_count += 1,
                        Ok(routing::RouteOutcome::Uncertain) => {
                            receipt.unknown += 1;
                            break;
                        }
                        Ok(routing::RouteOutcome::Offered(error)) => {
                            offered[index] = true;
                            if error.not_submitted() {
                                break;
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "silent capture route did not settle");
                            receipt.unknown += 1;
                            // The route worker may already have sent the request.
                            // Never expose a second confirmation for this row.
                            self.pending
                                .lock()
                                .await
                                .retain(|tx| tx.public.transaction_id != *id);
                            break;
                        }
                    }
                    continue;
                }
            };
            let created = self.create_one(request, batch).await;
            let mut pending = self.pending.lock().await;
            let stop = match created {
                Ok(result) => {
                    record_created(&mut receipt, index, result, &mut started);
                    false
                }
                // Retain unwritten requests after any earlier delivery or routing prompt.
                Err(error) if error.not_submitted() => break,
                Err(error) if !error.outcome_unknown(true) => {
                    receipt.rejected += 1;
                    false
                }
                Err(_) => {
                    receipt.unknown += 1;
                    true
                }
            };
            // No transaction ID was issued for this private row.
            pending.retain(|tx| tx.public.transaction_id != *id);
            if stop {
                break;
            }
        }
        receipt.pending_count = {
            let mut pending = self.pending.lock().await;
            let mut newly_visible = false;
            let mut count = 0;
            for row in pending.iter_mut() {
                if let Some(&index) = slots.get(row.public.transaction_id.as_str()) {
                    newly_visible |= row.settling_silently;
                    row.settling_silently = false;
                    offered[index] = true;
                    count += 1;
                }
            }
            if newly_visible {
                self.publish_pending(&pending);
            }
            count
        };
        receipt.transaction_ids = Some(
            ids.into_iter()
                .zip(offered)
                .map(|(id, offered)| offered.then_some(id))
                .collect(),
        );
        finalize_receipt(&mut receipt);
        self.announce_capture_started(started, batch.allow_windows);
        Ok(receipt)
    }

    fn announce_capture_started(&self, started: Vec<String>, allow_windows: bool) {
        if started.is_empty() {
            return;
        }
        if allow_windows && let [task_id] = started.as_slice() {
            self.shell.announce_task_window(task_id.clone(), false);
            return;
        }
        let event = if started.len() > 1 {
            AgentEvent::CaptureTasksStarted(started)
        } else {
            AgentEvent::CaptureBatchTasksStarted(started)
        };
        self.events.publish(event);
    }

    async fn create_one(
        &self,
        request: DownloadRequest,
        batch: &SilentCapture,
    ) -> Result<Value, CaptureError> {
        let external = batch.origin == CaptureOrigin::External;
        let policy = &batch.policy;
        let fallback = policy.remembered_save_dir.as_deref().filter(|_| external);
        let plan = CategoryPlan::of(
            &request,
            batch
                .route
                .as_ref()
                .filter(|_| external && policy.auto_category),
        );
        let mut create = captured_create_request(request);
        if let Some(plan) = plan {
            plan.apply(&mut create, fallback);
        } else if let Some(dir) = fallback {
            fill_if_blank(&mut create.request.save_dir, dir.to_owned());
        }
        self.create(create, None, policy.skip_selection, batch.deadline)
            .await
    }

    pub(crate) fn task_window_cursor(&self) -> u64 {
        self.events.cursor()
    }

    /// 插件页面脚本调用开始的任务（`daemon.plugin.pageInvoke` 应答）按单任务静默捕获同一规则
    /// 登记：恰好一个任务开始时才拉起 / 通知官方 UI 弹提示窗口；新建发 `CaptureTasksStarted`，
    /// 恢复已有任务发 `CaptureTasksResumed`。一次开始多个与批量捕获一样不弹。
    pub fn announce_page_started(
        &self,
        created: &[String],
        resumed: &[String],
        resume_after: Option<u64>,
    ) {
        match (created, resumed) {
            ([task_id], []) => self.shell.announce_task_window(task_id.clone(), false),
            ([], [task_id]) => {
                self.shell
                    .announce_task_window_since(task_id.clone(), true, resume_after)
            }
            _ => {}
        }
    }

    /// 浏览器代管下载（POST / `blob:` / `data:`）使用的静默默认目录与分类路由，
    /// 与外部静默捕获遵循同一套用户偏好（跟随上次保存位置 + `download.silent_auto_category`）。
    pub(crate) fn silent_save_dir_and_category_route(&self) -> (String, Option<CategoryRouteDto>) {
        self.events.inspect(|snapshot| {
            let preferences = &snapshot.preferences.values;
            let policy = ExternalPolicy::from_preferences(preferences);
            let route =
                crate::category_dir::category_route(preferences).filter(|_| policy.auto_category);
            let save_dir = policy.remembered_save_dir.unwrap_or_default();
            (save_dir, route)
        })
    }

    async fn enqueue_routed(
        &self,
        requests: Vec<DownloadRequest>,
        route: Option<&CategoryRouteDto>,
        suggestions: Option<Vec<RouteSuggestion>>,
        silent: bool,
    ) -> Result<Vec<String>, CaptureError> {
        let mut pending = self.pending.lock().await;
        let mut transaction_ids = Vec::with_capacity(requests.len());
        if Self::enqueue_wrapper(
            &mut pending,
            requests,
            route,
            suggestions,
            silent,
            &mut transaction_ids,
        )? {
            self.publish_pending(&pending);
        }
        Ok(transaction_ids)
    }

    /// Each wrapper fits atomically. Publish the queue once for the whole system-open batch.
    pub(crate) async fn enqueue_system_open_batch(
        &self,
        wrappers: Vec<(DownloadRequest, CaptureOrigin)>,
        route: Option<&CategoryRouteDto>,
    ) -> Result<(Vec<String>, usize), CaptureError> {
        if wrappers.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let _work = self
            .events
            .wait_to_begin_capture()
            .await
            .ok_or(CaptureError::Stopping)?;
        let mut pending = self.pending.lock().await;
        let mut transaction_ids = Vec::new();
        let mut rejected = 0;
        for (wrapper, origin) in wrappers {
            let count = fluxdown_protocol::capture_link::system_open_link_count(&wrapper.url);
            let mut requests = Vec::with_capacity(count);
            if split_batch(wrapper, &mut requests).is_err() {
                rejected += count;
                continue;
            }
            let suggestions = self.route_suggestions(&requests, origin);
            if Self::enqueue_wrapper(
                &mut pending,
                requests,
                route,
                suggestions,
                false,
                &mut transaction_ids,
            )
            .is_err()
            {
                rejected += count;
            }
        }
        if !transaction_ids.is_empty() {
            self.publish_pending(&pending);
        }
        Ok((transaction_ids, rejected))
    }

    fn enqueue_wrapper(
        pending: &mut VecDeque<CaptureTransaction>,
        requests: Vec<DownloadRequest>,
        route: Option<&CategoryRouteDto>,
        suggestions: Option<Vec<RouteSuggestion>>,
        silent: bool,
        transaction_ids: &mut Vec<String>,
    ) -> Result<bool, CaptureError> {
        if pending.len() + requests.len() > CAPTURE_CAPACITY {
            return Err(CaptureError::Full);
        }
        let suggestions = suggestions
            .into_iter()
            .flatten()
            .chain(std::iter::repeat_with(RouteSuggestion::default));
        transaction_ids.reserve(requests.len());
        let mut visible = false;
        for (request, suggestion) in requests.into_iter().zip(suggestions) {
            let category = CategoryPlan::of(&request, route);
            let mut public = pending_capture_dto(&request);
            public.suggested_target = suggestion.target;
            public.routing_error = suggestion.error.map(str::to_owned);
            // The original request still carries these hints for a local confirmation.
            if public.suggested_target.is_some()
                && let Some(hints) = request.routing_hints
            {
                if hints.page_referrer {
                    public.referrer.clear();
                }
                if hints.fallback_user_agent {
                    public
                        .header_names
                        .retain(|name| !routing::is_fallback_ua(name));
                }
            }
            if let Some(plan) = &category {
                public.save_dir.clone_from(&plan.prefill);
            }
            transaction_ids.push(public.transaction_id.clone());
            let settling_silently = silent && public.routing_error.is_none();
            visible |= !settling_silently;
            pending.push_back(CaptureTransaction {
                public,
                request,
                category,
                group_creation: None,
                settling_silently,
            });
        }
        Ok(visible)
    }

    /// 用户选定的本机 `.torrent`（已上传为 daemon blob）直接建任务；`options.unattended`
    /// 与免打扰、跳过二次选择偏好同时开启时不弹选择框，否则由 daemon 请求选择。保存目录取
    /// `request.save_dir`（空 = daemon 默认），队列与暂停取 `options`。
    pub(crate) async fn create_torrent(
        &self,
        request: DownloadRequest,
        torrent_blob_id: String,
        options: TorrentCreateOptions,
        deadline: Instant,
    ) -> Result<Value, CaptureError> {
        let mut spec = captured_create_request(request);
        if let Some(queue_id) = options.queue_id {
            spec.request.queue_id = queue_id;
        }
        spec.request.start_paused = options.start_paused;
        let unattended = options.unattended
            && self.events.inspect(|snapshot| {
                let policy = ExternalPolicy::from_preferences(&snapshot.preferences.values);
                policy.silent && policy.skip_selection
            });
        self.create(spec, Some(torrent_blob_id), unattended, deadline)
            .await
    }

    pub async fn list(&self) -> Vec<PendingCaptureDto> {
        self.pending
            .lock()
            .await
            .iter()
            .filter(|transaction| !transaction.settling_silently)
            .map(|transaction| transaction.public.clone())
            .collect()
    }

    /// 克隆捕获上下文只读预解析；UI 不会拿到 Cookie、请求头值或请求体。
    /// group 协议无法表达非 GET / body / 音频轨，故这些捕获返回空清单走旧确认路径。
    pub async fn preview(
        &self,
        transaction_id: &str,
        confirmed: CreateTaskRequest,
    ) -> Result<ResolvePreviewResponse, CaptureError> {
        let captured = self
            .pending
            .lock()
            .await
            .iter()
            .find(|transaction| {
                !transaction.settling_silently
                    && transaction.public.transaction_id == transaction_id
            })
            .ok_or(CaptureError::NotFound)?
            .request
            .clone();
        let request = merge_confirmed_request(captured, confirmed, false).request;
        if !supports_manifest(&request) {
            return Ok(ResolvePreviewResponse {
                name: String::new(),
                source_url: request.url,
                error: String::new(),
                plugin_id: String::new(),
                items: Vec::new(),
                archive_metadata: None,
            });
        }
        let source_url = request.url.clone();
        let mut preview: ResolvePreviewResponse = self
            .daemon
            .call(
                fluxdown_protocol::method::DAEMON_GROUP_RESOLVE_PREVIEW,
                Some(into_preview_request(request)),
            )
            .await
            .map_err(CaptureError::Daemon)?;
        preview.source_url = source_url;
        Ok(preview)
    }

    /// 最终选择建组：无效条目不占用事务；确定失败可重试，成功或结局不明时消费事务。
    ///
    /// 创建工作独立存活于调用者：UI 取消等待不能解除尚在运行的 single-flight 锁。
    /// 同一事务创建期间，包括旧 `resolve` 在内的再次确认/拒绝都返回 Conflict。
    pub async fn create_group(
        self: &Arc<Self>,
        transaction_id: &str,
        request: CreateGroupRequest,
        context: CreateTaskRequest,
    ) -> Result<CreateGroupResponse, CaptureError> {
        validate_group_items(&request)?;
        let offered = self.events.inspect(|snapshot| {
            offered_save_dir(
                snapshot,
                &ExternalPolicy::from_preferences(&snapshot.preferences.values),
            )
        });
        let (request, claim) = {
            let mut pending = self.pending.lock().await;
            let transaction = pending
                .iter_mut()
                .find(|transaction| {
                    !transaction.settling_silently
                        && transaction.public.transaction_id == transaction_id
                })
                .ok_or(CaptureError::NotFound)?;
            let mut request = merge_group_request(transaction.request.clone(), request, &context)?;
            // 任务组落在默认目录：预填的是按捕获名（多为分享页地址）算出的分类目录，不代表组内
            // 文件；用户未改选目录时换回表单默认目录，组内文件也不再逐个按后缀分类。
            request.category_route = None;
            if let Some(plan) = &transaction.category
                && !offered.is_empty()
                && plan.route.is_category_dir(request.save_dir.trim())
            {
                request.save_dir = offered;
                request.category_route = Some(plan.route.clone());
            }
            let claim = transaction
                .group_creation
                .get_or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
                .try_lock_owned()
                .map_err(|_| CaptureError::Busy)?;
            (request, claim)
        };
        let save_auth = (context.save_site_auth && !context.http_user.is_empty()).then(|| {
            fluxdown_protocol::SiteAuthSaveRequest {
                site: request.source_url.clone(),
                user: context.http_user,
                pass: context.http_password,
            }
        });
        let service = Arc::clone(self);
        let transaction_id = transaction_id.to_owned();
        tokio::spawn(async move {
            let _claim = claim;
            let created: Result<CreateGroupResponse, CaptureError> = service
                .daemon
                .call(fluxdown_protocol::method::DAEMON_GROUP_CREATE, Some(request))
                .await
                .map_err(CaptureError::Daemon);
            let outcome = match &created {
                Ok(_) => CaptureOutcome::Accepted,
                Err(error) if error.outcome_unknown(true) => CaptureOutcome::Uncertain,
                Err(_) => return created,
            };
            {
                let mut pending = service.pending.lock().await;
                let index = pending
                    .iter()
                    .position(|transaction| transaction.public.transaction_id == transaction_id)
                    .ok_or(CaptureError::NotFound)?;
                pending.remove(index).ok_or(CaptureError::NotFound)?;
                service.record_outcome(&transaction_id, Some(outcome));
            }
            service.publish().await;
            let created = created?;
            if let Some(save_auth) = save_auth
                && let Err(error) = service
                    .daemon
                    .call::<_, fluxdown_protocol::SiteAuthEntryDto>(
                        fluxdown_protocol::method::DAEMON_SITE_AUTH_SAVE,
                        Some(save_auth),
                    )
                    .await
            {
                // 与 TaskCreate 一样，凭据保存失败不撤销已创建的下载；不记录凭据或 URL。
                tracing::warn!(code = ?error.code, "could not save site authentication after capture group creation");
            }
            Ok(created)
        })
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "capture group creation worker failed");
            CaptureError::Daemon(RpcErrorData::new(ApplicationErrorCode::Internal, false))
        })?
    }

    /// 确认用表单覆盖捕获原请求；有路由或显式目录的捕获在明确拒绝时保留原上下文，
    /// 可修改表单后重试。丢失回执不重试。拒绝时用 `failed` 区分无法接管与主动取消。
    pub async fn resolve(
        self: &Arc<Self>,
        transaction_id: &str,
        accepted: bool,
        failed: bool,
        disable_category_route: bool,
        file_name_explicit: bool,
        confirmed: Option<CreateTaskRequest>,
    ) -> Result<Value, CaptureError> {
        if !accepted {
            let outcome = if failed {
                CaptureOutcome::Failed
            } else {
                CaptureOutcome::Rejected
            };
            self.take_pending(transaction_id, Some(outcome), PendingUse::Confirmation)
                .await?;
            return Ok(json!({ "accepted": false }));
        }
        let work = self.events.begin_capture().ok_or(CaptureError::Stopping)?;
        let deadline = capture_deadline();
        let (request, category, claim) = {
            let mut pending = self.pending.lock().await;
            let index = pending
                .iter()
                .position(|tx| !tx.settling_silently && tx.public.transaction_id == transaction_id)
                .ok_or(CaptureError::NotFound)?;
            let transaction = &mut pending[index];
            if transaction.public.retains_after_rejection() {
                let claim = transaction
                    .group_creation
                    .get_or_insert_with(Default::default)
                    .clone()
                    .try_lock_owned()
                    .map_err(|_| CaptureError::Busy)?;
                (
                    transaction.request.clone(),
                    transaction.category.clone(),
                    Some(claim),
                )
            } else {
                let transaction = self.consume_locked(&mut pending, index, None)?;
                (transaction.request, transaction.category, None)
            }
        };
        let mut spec = match confirmed {
            Some(confirmed) => merge_confirmed_request(request, confirmed, file_name_explicit),
            None => captured_create_request(request),
        };
        if !disable_category_route && let Some(plan) = category {
            let (offered, remembered) = self.events.inspect(|snapshot| {
                let policy = ExternalPolicy::from_preferences(&snapshot.preferences.values);
                (
                    offered_save_dir(snapshot, &policy),
                    policy.remembered_save_dir,
                )
            });
            if plan.follows(&spec.request.save_dir, &offered) {
                plan.apply(&mut spec, remembered.as_deref());
            }
        }
        let service = Arc::clone(self);
        let id = transaction_id.to_owned();
        tokio::spawn(async move {
            let _work = work;
            let created = service.create(spec, None, false, deadline).await;
            let outcome = match &created {
                Ok(_) => CaptureOutcome::Accepted,
                Err(error) if error.outcome_unknown(true) => CaptureOutcome::Uncertain,
                Err(_) if claim.is_some() => return created,
                Err(_) => CaptureOutcome::Failed,
            };
            if let Some(_claim) = claim {
                let mut pending = service.pending.lock().await;
                pending.retain(|tx| tx.public.transaction_id != id);
                service.record_outcome(&id, Some(outcome));
                service.publish_pending(&pending);
                if outcome == CaptureOutcome::Uncertain {
                    return Ok(json!({"accepted": true, "deliveryStatus": "uncertain"}));
                }
            } else {
                service.record_outcome(&id, Some(outcome));
            }
            created
        })
        .await
        .map_err(|_| {
            CaptureError::Daemon(RpcErrorData::new(ApplicationErrorCode::Internal, false))
        })?
    }

    async fn create(
        &self,
        spec: CaptureCreate,
        torrent_blob_id: Option<String>,
        unattended: bool,
        deadline: Instant,
    ) -> Result<Value, CaptureError> {
        self.daemon
            .capture_call(
                fluxdown_protocol::method::DAEMON_TASK_CREATE,
                DaemonCreateTaskParams {
                    request: spec.request,
                    torrent_blob_id,
                    unattended,
                    fresh_download: false,
                    hint_file_size: spec.hints.file_size,
                    hls_hint: spec.hints.hls,
                    name_hint: spec.name_hint,
                    name_is_hint: spec.name_is_hint,
                    browser_source: spec.browser_source,
                    category_route: spec.category_route,
                },
                deadline,
            )
            .await
            .map_err(|error| match error {
                CaptureCallError::NotSent => CaptureError::NotDelivered,
                CaptureCallError::Daemon(error) => CaptureError::Daemon(error),
            })
    }

    async fn publish(&self) {
        self.publish_pending(&*self.pending.lock().await);
    }

    fn publish_pending(&self, pending: &VecDeque<CaptureTransaction>) {
        self.events.publish(AgentEvent::PendingCapturesChanged(
            pending
                .iter()
                .filter(|tx| !tx.settling_silently)
                .map(|tx| tx.public.clone())
                .collect(),
        ));
    }
}

#[derive(Clone, Copy)]
enum PendingUse {
    Confirmation,
    Offline,
}

impl CaptureService {
    /// 原子地取出确认事务并记录处理中或最终状态；正在建组的事务回 `Busy`。
    async fn take_pending(
        &self,
        transaction_id: &str,
        outcome: Option<CaptureOutcome>,
        purpose: PendingUse,
    ) -> Result<CaptureTransaction, CaptureError> {
        let mut pending = self.pending.lock().await;
        let index = pending
            .iter()
            .position(|transaction| {
                !transaction.settling_silently
                    && transaction.public.transaction_id == transaction_id
            })
            .ok_or(CaptureError::NotFound)?;
        if matches!(purpose, PendingUse::Offline)
            && pending[index].public.routing_error.as_deref() == Some(CONTEXT_REQUIRED)
        {
            return Err(CaptureError::LocalContextRequired);
        }
        self.consume_locked(&mut pending, index, outcome)
    }

    fn consume_locked(
        &self,
        pending: &mut VecDeque<CaptureTransaction>,
        index: usize,
        outcome: Option<CaptureOutcome>,
    ) -> Result<CaptureTransaction, CaptureError> {
        if pending[index]
            .group_creation
            .as_ref()
            .is_some_and(|lock| lock.try_lock().is_err())
        {
            return Err(CaptureError::Busy);
        }
        let transaction = pending.remove(index).ok_or(CaptureError::NotFound)?;
        self.record_outcome(&transaction.public.transaction_id, outcome);
        self.publish_pending(pending);
        Ok(transaction)
    }

    /// 云端离线下载接管事务（`agent.offline.create` 的 `captureId`）：取出捕获原请求，之后由
    /// [`settle_offline`](Self::settle_offline) 记结局；其间状态查询仍报 `pending`。
    pub(crate) async fn take_for_offline(
        &self,
        transaction_id: &str,
    ) -> Result<DownloadRequest, CaptureError> {
        self.take_pending(transaction_id, None, PendingUse::Offline)
            .await
            .map(|transaction| transaction.request)
    }

    /// Only a proven offline failure allows the original capture to fall back.
    pub(crate) fn settle_offline(&self, transaction_id: &str, outcome: CaptureOutcome) {
        self.record_outcome(transaction_id, Some(outcome));
    }
}

/// 离线任务的取源请求：表单（新建下载窗口高级选项）合并进捕获原请求，规则同
/// [`merge_confirmed_request`]（url / method / body 恒取捕获值，表单留空的字段回退捕获值，
/// 请求头以捕获为底、表单同名覆盖）。
pub(crate) fn merge_offline_request(
    captured: DownloadRequest,
    form: Option<fluxdown_protocol::OfflineHttpRequestDto>,
) -> CreateTaskRequest {
    let Some(form) = form else {
        return captured_create_request(captured).request;
    };
    // url / method / body / 音频轨由 merge_confirmed_request 恒取捕获值，这里留空。
    let confirmed = CreateTaskRequest {
        url: String::new(),
        file_name: String::new(),
        save_dir: String::new(),
        segments: 0,
        cookies: form.cookies,
        referrer: form.referrer,
        proxy_url: String::new(),
        user_agent: form.user_agent,
        queue_id: String::new(),
        checksum: String::new(),
        ignore_tls_errors: false,
        headers: (!form.headers.is_empty()).then(|| form.headers.into_iter().collect()),
        torrent_b64: None,
        method: None,
        body: None,
        audio_url: None,
        start_paused: false,
        http_user: form.http_user,
        http_password: form.http_password,
        save_site_auth: false,
    };
    merge_confirmed_request(captured, confirmed, false).request
}

/// Summarize request context for the UI without exposing header values or the body.
fn pending_capture_dto(request: &DownloadRequest) -> PendingCaptureDto {
    let mut header_names = request
        .headers
        .iter()
        .flatten()
        .map(|(name, _)| name.clone())
        .filter(|name| !name.eq_ignore_ascii_case("cookie"))
        .collect::<Vec<_>>();
    header_names.sort_by_key(|name| name.to_ascii_lowercase());
    let cookie_header = request
        .headers
        .iter()
        .flatten()
        .any(|(name, value)| name.eq_ignore_ascii_case("cookie") && !value.trim().is_empty());
    let has_cookies = !request.cookies.trim().is_empty() || cookie_header;
    let plain_get = request
        .method
        .as_deref()
        .is_none_or(|method| method.eq_ignore_ascii_case("GET"))
        && request.body.is_none()
        && request.audio_url.is_none()
        && request.referrer.trim().is_empty()
        && !has_cookies
        && request
            .headers
            .as_ref()
            .is_none_or(|headers| headers.is_empty());
    let name_hints = request.name_hints.as_ref().and_then(|hints| {
        let bounded = |hint: Option<&str>| {
            let hint: String = hint?
                .chars()
                .filter(|character| !character.is_control())
                .take(256)
                .collect();
            let trimmed = hint.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let page_title = bounded(hints.page_title.as_deref());
        let link_text = bounded(hints.link_text.as_deref());
        (page_title.is_some() || link_text.is_some()).then_some(
            fluxdown_protocol::CaptureNameHints {
                page_title,
                link_text,
            },
        )
    });
    PendingCaptureDto {
        transaction_id: Uuid::new_v4().to_string(),
        url: request.url.clone(),
        file_name: request.filename.clone(),
        name_hints,
        created_at_unix_ms: now_unix_ms(),
        file_size: capture_hints(request).file_size.unwrap_or(0),
        referrer: request.referrer.clone(),
        save_dir: request.save_dir.clone(),
        save_dir_explicit: !request.save_dir.trim().is_empty(),
        has_cookies,
        header_names,
        plain_get,
        suggested_target: None,
        routing_error: None,
    }
}

/// `/download/batch` 的旧版 `urls` 格式把多个 URL 以换行连接成单个请求；
/// 建任务与确认事务都必须逐 URL 进行，否则 daemon 收到多行 URL，确认表单也会把它们拆成与事务
/// 对不上的普通链接而丢掉 Cookie / Referer / 请求头。多 URL 共享这些字段和保存目录，
/// 但不能携带非 GET、请求体或音轨：不能把一个原始请求静默拆成可跨设备派发的 GET。
fn split_batch(
    mut request: DownloadRequest,
    out: &mut Vec<DownloadRequest>,
) -> Result<(), CaptureError> {
    let url = request.url.trim();
    if !url.contains('\n') {
        // The confirmation form trims links before matching them to capture transactions.
        if url.len() != request.url.len() {
            request.url = url.to_owned();
        }
        out.push(request);
        return Ok(());
    }
    if !request.allows_url_split() {
        return Err(CaptureError::InvalidBatchContext);
    }
    out.extend(batch_urls(url).map(|url| DownloadRequest {
        url: url.to_owned(),
        filename: String::new(),
        name_hints: None,
        browser_source: None,
        save_dir: request.save_dir.clone(),
        referrer: request.referrer.clone(),
        cookies: request.cookies.clone(),
        headers: request.headers.clone(),
        file_size: None,
        mime_type: None,
        hls_hint: false,
        method: None,
        body: None,
        audio_url: None,
        routing_hints: request.routing_hints,
    }));
    Ok(())
}

struct SilentCapture {
    origin: CaptureOrigin,
    policy: ExternalPolicy,
    route: Option<CategoryRouteDto>,
    deadline: Instant,
    allow_windows: bool,
}

fn record_created(
    receipt: &mut CaptureReceipt,
    index: usize,
    result: Value,
    started: &mut Vec<String>,
) {
    receipt.accepted += 1;
    let task_id = result["taskId"].as_str();
    match result["created"].as_bool() {
        Some(true) => {
            receipt.created_count += 1;
            if let Some(id) = task_id {
                started.push(id.to_owned());
            }
        }
        Some(false) => {}
        None => receipt.creation_unknown += 1,
    }
    receipt.task_ids[index] = task_id.map(str::to_owned);
}

fn finalize_receipt(receipt: &mut CaptureReceipt) {
    receipt.failed_count = receipt.rejected;
    receipt.uncertain_count = receipt.unknown;
    receipt.outcome_unknown = receipt.unknown != 0;
    receipt.unsafe_to_replay = receipt.accepted != 0
        || receipt.dispatched_count != 0
        || receipt.outcome_unknown
        || receipt
            .transaction_ids
            .as_ref()
            .is_some_and(|ids| ids.iter().any(Option::is_some));
}

/// 建任务请求 + 不在 `CreateTaskRequest` 内的捕获附加信息（大小提示、参照文件名、分类路由）。
struct CaptureCreate {
    request: CreateTaskRequest,
    hints: CaptureHints,
    /// 表单改了名时，浏览器定下的原始名：用户名缺扩展名时引擎借它的扩展名补全。
    name_hint: Option<String>,
    name_is_hint: bool,
    browser_source: Option<fluxdown_protocol::daemon::BrowserSource>,
    /// 由 [`CategoryPlan::apply`] 设置；`None` = 保存目录即最终目录。
    category_route: Option<CategoryRouteDto>,
}

struct CaptureHints {
    file_size: Option<i64>,
    hls: bool,
}

fn capture_hints(request: &DownloadRequest) -> CaptureHints {
    // 普通歌单与 HLS 可以有相同的 MIME，只有发起下载的一方知道要保存哪种产物。
    let hls = request.hls_hint
        && request
            .method
            .as_deref()
            .is_none_or(|m| m.eq_ignore_ascii_case("GET"))
        && request.body.is_none()
        && request.audio_url.is_none();
    CaptureHints {
        // 清单的 Content-Length 只描述文本，不能用于确认页或成品大小提示。
        file_size: request.file_size.filter(|size| *size > 0 && !hls),
        hls,
    }
}

/// 按捕获原请求建任务（静默提交 / 未带表单结果的确认）；队列与分段走 daemon 默认。
fn captured_create_request(request: DownloadRequest) -> CaptureCreate {
    let hints = capture_hints(&request);
    CaptureCreate {
        request: CreateTaskRequest {
            url: request.url,
            file_name: request.filename,
            save_dir: request.save_dir,
            segments: 0,
            cookies: request.cookies,
            referrer: request.referrer,
            proxy_url: String::new(),
            user_agent: String::new(),
            queue_id: String::new(),
            checksum: String::new(),
            ignore_tls_errors: false,
            headers: request.headers,
            torrent_b64: None,
            method: request.method,
            body: request.body,
            audio_url: request.audio_url,
            start_paused: false,
            http_user: String::new(),
            http_password: String::new(),
            save_site_auth: false,
        },
        hints,
        name_hint: None,
        name_is_hint: true,
        browser_source: request.browser_source,
        category_route: None,
    }
}

/// 表单来源页非空且与捕获的来源页（去首尾空白）不同 = 用户改过，捕获的 `Referer` 头须让位。
fn referrer_edited(form: &str, captured: &str) -> bool {
    let form = form.trim();
    !form.is_empty() && form != captured.trim()
}

/// 官方 UI 表单结果合并进捕获原请求（规则见 `CaptureResolveParams::request`）。
///
/// 表单看不到的请求上下文（method / body / 音频轨）与事务身份（url）恒取捕获值；
/// 表单留空的字段回退捕获值；请求头以捕获为底、表单同名覆盖，表单填了 UA 时去掉
/// 捕获的 `User-Agent` 头，表单来源页非空且与捕获的不同时去掉捕获的 `Referer` 头
/// （引擎优先取请求头里的 `Referer`，不去掉则用户的修改不生效；留空或未改则保留浏览器
/// 真实发出的 `Referer`，它可能与记录的来源页不同）。表单的 HTTP 认证原样保留：引擎对非空
/// `httpUser` 注入的 `Authorization` 会覆盖捕获头，留空则沿用浏览器头 / 已保存站点凭据。
fn merge_confirmed_request(
    captured: DownloadRequest,
    mut confirmed: CreateTaskRequest,
    file_name_explicit: bool,
) -> CaptureCreate {
    let CaptureCreate {
        request: base,
        hints,
        browser_source,
        ..
    } = captured_create_request(captured);
    confirmed.url = base.url;
    confirmed.method = base.method;
    confirmed.body = base.body;
    confirmed.audio_url = base.audio_url;
    confirmed.torrent_b64 = None;
    let name_is_hint = confirmed.file_name.trim().is_empty()
        || (!file_name_explicit && confirmed.file_name.trim() == base.file_name.trim());
    let name_hint = if confirmed.file_name.trim().is_empty() {
        confirmed.file_name = base.file_name;
        None
    } else {
        Some(base.file_name).filter(|name| !name.trim().is_empty())
    };
    fill_if_blank(&mut confirmed.save_dir, base.save_dir);
    fill_if_blank(&mut confirmed.cookies, base.cookies);
    let referrer_edited = referrer_edited(&confirmed.referrer, &base.referrer);
    fill_if_blank(&mut confirmed.referrer, base.referrer);
    let mut headers = base.headers.unwrap_or_default();
    if !confirmed.user_agent.trim().is_empty() {
        headers.retain(|name, _| !name.eq_ignore_ascii_case("user-agent"));
    }
    if referrer_edited {
        headers.retain(|name, _| !name.eq_ignore_ascii_case("referer"));
    }
    for (name, value) in confirmed.headers.take().unwrap_or_default() {
        headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
        headers.insert(name, value);
    }
    confirmed.headers = (!headers.is_empty()).then_some(headers);
    CaptureCreate {
        request: confirmed,
        hints,
        name_hint,
        name_is_hint,
        browser_source,
        category_route: None,
    }
}

fn supports_manifest(request: &CreateTaskRequest) -> bool {
    request
        .method
        .as_ref()
        .is_none_or(|method| method.eq_ignore_ascii_case("GET"))
        && request.body.is_none()
        && request.audio_url.is_none()
}

fn into_preview_request(mut request: CreateTaskRequest) -> ResolvePreviewRequest {
    let mut extra_headers = request.headers.take().unwrap_or_default();
    inject_http_auth(&mut extra_headers, &request);
    ResolvePreviewRequest {
        url: request.url,
        cookies: request.cookies,
        referrer: request.referrer,
        user_agent: request.user_agent,
        extra_headers,
    }
}

/// 组的最终选项不由旧 context 覆盖；context 仅提供 group wire 缺少的 Basic 凭据。
fn merge_group_request(
    captured: DownloadRequest,
    mut request: CreateGroupRequest,
    context: &CreateTaskRequest,
) -> Result<CreateGroupRequest, CaptureError> {
    let CaptureCreate {
        request: base,
        browser_source,
        ..
    } = captured_create_request(captured);
    if !supports_manifest(&base) {
        return Err(CaptureError::InvalidGroup);
    }
    request.source_url = base.url;
    request.browser_source = browser_source;
    fill_if_blank(&mut request.cookies, base.cookies);
    let referrer_edited = referrer_edited(&request.referrer, &base.referrer);
    fill_if_blank(&mut request.referrer, base.referrer);
    let mut headers = base.headers.unwrap_or_default();
    if !request.user_agent.trim().is_empty() {
        headers.retain(|name, _| !name.eq_ignore_ascii_case("user-agent"));
    }
    if referrer_edited {
        headers.retain(|name, _| !name.eq_ignore_ascii_case("referer"));
    }
    for (name, value) in request.extra_headers {
        headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
        headers.insert(name, value);
    }
    inject_http_auth(&mut headers, context);
    request.extra_headers = headers;
    Ok(request)
}

fn inject_http_auth(headers: &mut HashMap<String, String>, context: &CreateTaskRequest) {
    // 与 TaskCreate 的 HTTP Basic 规则一致：只检查 is_empty，不修剪凭据。
    if !context.http_user.is_empty() {
        headers.retain(|name, _| !name.eq_ignore_ascii_case("authorization"));
        headers.insert(
            "Authorization".to_owned(),
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD
                    .encode(format!("{}:{}", context.http_user, context.http_password))
            ),
        );
    }
}

fn validate_group_items(request: &CreateGroupRequest) -> Result<(), CaptureError> {
    if request.items.is_empty()
        || request.items.iter().any(|item| {
            item.resolver_item.trim().is_empty()
                || item.file_name.trim().is_empty()
                || item.file_name.contains(['/', '\\'])
                || !is_safe_relative_path(&item.file_name)
                || (!item.rel_path.is_empty() && !is_safe_relative_path(&item.rel_path))
        })
    {
        return Err(CaptureError::InvalidGroup);
    }
    Ok(())
}

// 与插件 manifest 的相对路径规则一致；agent 不依赖 engine，不能调用其验证器。
fn is_safe_relative_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let bytes = path.as_bytes();
    let is_windows_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if is_windows_drive || path.chars().any(char::is_control) {
        return false;
    }
    path.split(['/', '\\'])
        .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn fill_if_blank(target: &mut String, fallback: String) {
    if target.trim().is_empty() {
        *target = fallback;
    }
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            duration.as_millis().min(i64::MAX as u128) as i64
        })
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("capture unavailable while the agent is stopping or updating")]
    Stopping,
    #[error("capture could not be sent to the daemon")]
    NotDelivered,
    #[error("capture confirmation queue is full")]
    Full,
    #[error("capture transaction not found")]
    NotFound,
    #[error("capture transaction is already creating a group")]
    Busy,
    #[error("capture cannot create the selected group")]
    InvalidGroup,
    #[error("a multi-URL capture cannot carry a request method, body or audio track")]
    InvalidBatchContext,
    #[error("capture requires local request context")]
    LocalContextRequired,
    #[error("daemon capture create failed: {0:?}")]
    Daemon(fluxdown_protocol::RpcErrorData),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Platform(#[from] crate::platform::PlatformError),
}

impl CaptureError {
    fn not_submitted(&self) -> bool {
        matches!(self, Self::NotDelivered)
            || matches!(self, Self::Daemon(error)
                if error.reason == Some(ErrorReason::RpcRequestNotSubmitted))
    }

    pub(crate) fn outcome_unknown(&self, queued: bool) -> bool {
        !self.not_submitted()
            && matches!(self, Self::Daemon(error)
                if matches!(error.reason, Some(ErrorReason::RpcReplyLost | ErrorReason::DispatchDeliveryUncertain))
                    || (!error.dispatch_not_delivered && queued
                        && matches!(error.code, ApplicationErrorCode::Unavailable
                            | ApplicationErrorCode::Timeout | ApplicationErrorCode::Internal
                            | ApplicationErrorCode::Cancelled)))
    }
}

/// daemon 专用二进制上传端点（`POST /blobs/{torrents|plugins}`）的客户端。
///
/// 鉴权与目标地址都取自已认证 WebSocket 会话（会话级凭据 + 该会话所连 daemon 的 HTTP 基址），
/// 不使用长期 token；daemon 换端口重连后自动跟随。
pub struct DaemonBlobClient {
    session: crate::daemon_client::HttpSession,
    http: reqwest::Client,
}

/// 上传的 blob 类型，对应 daemon 端点路径段。
#[derive(Clone, Copy, Debug)]
pub enum BlobKind {
    Torrent,
    Plugin,
}

impl BlobKind {
    fn path(self) -> &'static str {
        match self {
            Self::Torrent => "/blobs/torrents",
            Self::Plugin => "/blobs/plugins",
        }
    }
}

impl DaemonBlobClient {
    pub fn new(config: &crate::daemon_client::DaemonClientConfig) -> Result<Self, BlobError> {
        // 只连本机回环 daemon：不需要根证书库，跳过系统根证书加载（macOS 钥匙串，每次约 70ms，
        // 位于 Gateway 开始服务前的装配路径上）。
        let http = reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            // 回环 daemon 不能经环境 / 系统代理转发，否则会话凭据与文件字节会离开本机。
            .no_proxy()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(60))
            .build()?;
        Ok(Self {
            session: config.http_session(),
            http,
        })
    }

    /// 上传字节并返回 daemon 分配的 `blobId`。
    pub async fn upload(&self, kind: BlobKind, bytes: Vec<u8>) -> Result<String, BlobError> {
        // 没有已认证的 daemon 会话（未连上 / 已断开）时没有可用凭据：按 daemon 不可用处理，
        // 绝不退回长期 token。
        let Some(access) = self.session.access() else {
            return Err(BlobError::Status(503));
        };
        let url = access
            .base_url
            .join(kind.path())
            .map_err(|error| BlobError::Url(error.to_string()))?;
        let response = self
            .http
            .post(url)
            .bearer_auth(access.credential)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes)
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(BlobError::Status(status.as_u16()));
        }
        let body = response.json::<Value>().await?;
        body.get("blobId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or(BlobError::Decode)
    }

    /// Read a sanitized PNG through the currently authenticated daemon HTTP session.
    pub async fn plugin_image(&self, session: &str, id: &str) -> Result<Vec<u8>, BlobError> {
        let Some(access) = self.session.access() else {
            return Err(BlobError::Status(503));
        };
        let mut url = access.base_url;
        url.path_segments_mut()
            .map_err(|()| BlobError::Url("daemon base URL cannot hold path segments".to_owned()))?
            .clear()
            .extend(["plugin-images", session, id]);
        let mut response = self
            .http
            .get(url)
            .bearer_auth(access.credential)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(BlobError::Status(response.status().as_u16()));
        }
        let limit = 4 * 1024 * 1024;
        if response
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(BlobError::Status(502));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > limit - bytes.len() {
                return Err(BlobError::Status(502));
            }
            bytes.extend_from_slice(&chunk);
        }
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(BlobError::Status(502));
        }
        Ok(bytes)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    #[error("daemon URL is invalid: {0}")]
    Url(String),
    #[error("daemon blob upload transport failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("daemon blob upload rejected with HTTP {0}")]
    Status(u16),
    #[error("daemon blob upload response has no blobId")]
    Decode,
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use fluxdown_protocol::{
        AgentEvent, AgentSnapshot, ApplicationErrorCode, CreateGroupRequest, CreateTaskRequest,
        RequestBody, RpcErrorData, RpcErrorObject, RpcRequest, RpcResponse, ServiceEvent,
    };
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};

    use super::{
        CaptureError, CaptureOrigin, CaptureOutcome, CaptureService, CategoryPlan, DownloadRequest,
        ExternalPolicy, SILENT_DOWNLOAD_PREF, captured_create_request, into_preview_request,
        merge_confirmed_request, merge_group_request, pending_capture_dto, split_batch,
    };

    fn preferences(
        value: serde_json::Value,
    ) -> std::collections::BTreeMap<String, serde_json::Value> {
        serde_json::from_value(value).expect("preference map")
    }

    /// 断开的 daemon：静默路径的建任务调用必然失败，从而可观察「没有入确认队列」。
    fn service(prefs: serde_json::Value) -> Arc<CaptureService> {
        service_with_daemon(prefs, crate::daemon_client::DaemonClient::disconnected())
    }

    fn service_with_daemon(
        prefs: Value,
        daemon: crate::daemon_client::DaemonClient,
    ) -> Arc<CaptureService> {
        let daemon = Arc::new(daemon);
        let mut snapshot = AgentSnapshot::default();
        snapshot.preferences.values = preferences(prefs);
        let events = crate::event_hub::AgentEventHub::new(snapshot);
        let shell = crate::shell::ShellState::new(
            crate::shell::TrayAvailability::Unavailable(
                fluxdown_protocol::TrayUnavailableReason::NotBuilt,
            ),
            daemon.clone(),
            events.clone(),
        );
        Arc::new(CaptureService::new(daemon, events, shell))
    }

    #[tokio::test]
    async fn device_rules_keep_browser_context_in_the_source_confirmation() {
        let capture = service(json!({
            "download.silent_download": true,
            "download.capture_device_rules": "zip=cloud:phone",
        }));
        let mut request: DownloadRequest =
            serde_json::from_value(json!({"url": "https://example.com/app.zip"})).unwrap();
        request.cookies = "sid=secret".to_owned();
        request.headers = Some([("Authorization".to_owned(), "Bearer secret".to_owned())].into());
        let result = capture
            .submit(request.clone(), CaptureOrigin::External)
            .await
            .expect("confirmation");
        let pending = capture.pending.lock().await;
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].public.transaction_id,
            result["transactionIds"][0]
        );
        assert_eq!(
            pending[0].public.routing_error.as_deref(),
            Some("captureRoutingContextRequired")
        );
        assert_eq!(pending[0].public.suggested_target, None);
        assert_eq!(pending[0].request.cookies, request.cookies);
        assert_eq!(pending[0].request.headers, request.headers);
    }

    #[tokio::test]
    async fn padded_single_capture_preserves_device_suggestion_and_original_request() {
        let capture = service(json!({
            "download.capture_device_rules": "zip=cloud:phone",
        }));
        let portable_url = "https://example.com/app%2EZIP?next=app.exe";
        let portable: DownloadRequest =
            serde_json::from_value(json!({"url": format!(" \t{portable_url}  ")}))
                .expect("portable request");

        let mut original = captured();
        original.url = "https://example.com/private.zip".to_owned();
        original.filename.clear();
        original.save_dir.clear();
        let mut padded = original.clone();
        padded.url = format!(" \r\n\t{}  \r\n", original.url);

        let receipt = capture
            .submit_many(vec![portable, padded], CaptureOrigin::External)
            .await
            .expect("confirmation receipt");
        let rows = capture.list().await;
        let [inferred, local] = rows.as_slice() else {
            panic!("each single URL needs one confirmation");
        };
        assert_eq!(
            receipt["transactionIds"],
            json!([inferred.transaction_id, local.transaction_id])
        );
        assert_eq!(inferred.url, portable_url);
        assert_eq!(inferred.suggested_target.as_deref(), Some("cloud:phone"));
        assert_eq!(local.url, original.url);
        assert_eq!(
            local.routing_error.as_deref(),
            Some(super::CONTEXT_REQUIRED)
        );
        assert!(local.suggested_target.is_none());
        let pending = capture.pending.lock().await;
        let stored = pending
            .iter()
            .find(|transaction| transaction.public.transaction_id == local.transaction_id)
            .expect("the trimmed URL still identifies the original transaction");
        assert_eq!(
            serde_json::to_value(&stored.request).expect("stored request"),
            serde_json::to_value(&original).expect("original request")
        );
    }

    #[tokio::test]
    async fn context_blind_system_link_cannot_leave_local_confirmation() {
        let capture = service(json!({
            "download.silent_download": true,
            "download.capture_device_rules": "zip=cloud:phone",
        }));
        let request =
            serde_json::from_value(json!({"url": "https://example.com/app.zip"})).unwrap();
        let result = capture
            .submit(request, CaptureOrigin::SystemOpenUnknownContext)
            .await
            .expect("local confirmation");
        let id = result["transactionIds"][0].as_str().unwrap();
        assert!(matches!(
            capture.take_for_offline(id).await,
            Err(CaptureError::LocalContextRequired)
        ));
        assert!(matches!(
            capture.resolve_routed(id, "cloud:phone".to_owned(), None, false).await,
            Err(CaptureError::Daemon(error))
                if error.code == ApplicationErrorCode::InvalidArgument
        ));
        let row = capture
            .list()
            .await
            .pop()
            .expect("still awaiting confirmation");
        assert_eq!(row.transaction_id, id);
        assert_eq!(row.routing_error.as_deref(), Some(super::CONTEXT_REQUIRED));
        assert!(row.suggested_target.is_none());
    }

    #[tokio::test]
    async fn rejected_local_confirmation_retains_request_context_for_correction() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, _events, stop, server) = daemon_service().await;
            let submitted = capture
                .submit(captured(), CaptureOrigin::External)
                .await
                .unwrap();
            let id = submitted["transactionIds"][0].as_str().unwrap();
            for reject in [true, false] {
                let worker = {
                    let capture = capture.clone();
                    let id = id.to_owned();
                    tokio::spawn(async move {
                        capture.resolve(&id, true, false, false, false, None).await
                    })
                };
                let (call, reply) = calls.recv().await.unwrap();
                let request: fluxdown_protocol::DaemonCreateTaskParams =
                    serde_json::from_value(call.params.unwrap()).unwrap();
                assert_eq!(request.request.cookies, "sid=1");
                assert_eq!(request.request.method.as_deref(), Some("POST"));
                assert_eq!(request.request.save_dir, "/captured");
                if reject {
                    reply
                        .send(Err(RpcErrorData::new(
                            ApplicationErrorCode::InvalidArgument,
                            false,
                        )))
                        .unwrap();
                    assert!(worker.await.unwrap().is_err());
                    assert_eq!(capture.statuses(&[id.to_owned()]).await[id], "pending");
                } else {
                    reply.send(Ok(json!({"taskId":"created"}))).unwrap();
                    assert_eq!(worker.await.unwrap().unwrap()["taskId"], "created");
                    assert_eq!(capture.statuses(&[id.to_owned()]).await[id], "accepted");
                }
            }
            stop.send(()).unwrap();
            drop(capture);
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn mixed_batch_reports_definite_rejection_without_replaying_uncertain_items() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, _events, stop, server) = daemon_service().await;
            capture.events.publish(AgentEvent::PreferencesChanged(
                fluxdown_protocol::AgentPreferencesDto {
                    revision: 1,
                    values: preferences(json!({
                        "download.silent_download": true,
                        "download.capture_device_rules": "zip=link:missing",
                    })),
                },
            ));
            let worker = {
                let capture = capture.clone();
                tokio::spawn(async move {
                    let requests = ["waiting.zip", "rejected.bin", "unknown.bin"].map(|name| {
                        serde_json::from_value(json!({
                            "url": format!("https://example.com/{name}")
                        }))
                        .unwrap()
                    });
                    capture
                        .submit_many(requests.into(), CaptureOrigin::External)
                        .await
                })
            };
            for code in [
                ApplicationErrorCode::InvalidArgument,
                ApplicationErrorCode::Unavailable,
            ] {
                let (_, reply) = calls.recv().await.expect("local create");
                reply
                    .send(Err(RpcErrorData::new(code, false)))
                    .expect("daemon reply");
            }
            let result = worker.await.expect("worker").expect("batch receipt");
            let pending_id = capture.list().await[0].transaction_id.clone();
            assert_eq!(result["transactionIds"], json!([pending_id, null, null]));
            assert_eq!(result["taskIds"], json!([null, null, null]));
            assert_eq!(result["failedCount"], 1);
            assert_eq!(result["uncertainCount"], 1);
            assert_eq!(result["pendingCount"], 1);
            assert_eq!(
                capture.statuses(std::slice::from_ref(&pending_id)).await[&pending_id],
                "pending"
            );
            stop.send(()).expect("stop test daemon");
            drop(capture);
            server.await.expect("daemon server");
        })
        .await
        .expect("mixed batch lifecycle");
    }

    #[tokio::test]
    async fn batch_receipt_keeps_the_id_of_a_prompt_rejected_before_reply() {
        let (daemon, mut calls) = crate::daemon_client::DaemonClient::controlled_capture_calls();
        let capture = service_with_daemon(
            json!({
                "download.silent_download": true,
                "download.capture_device_rules": "zip=link:missing",
            }),
            daemon,
        );
        let worker = {
            let capture = capture.clone();
            tokio::spawn(async move {
                let requests = ["waiting.zip", "later.bin"]
                    .into_iter()
                    .map(|name| {
                        serde_json::from_value(json!({
                            "url": format!("https://example.com/{name}")
                        }))
                        .unwrap()
                    })
                    .collect();
                capture
                    .submit_many(requests, CaptureOrigin::External)
                    .await
                    .unwrap()
            })
        };

        let later = calls.recv().await.expect("later silent item in flight");
        let id = capture.list().await.remove(0).transaction_id;
        capture
            .resolve(&id, false, false, false, false, None)
            .await
            .unwrap();
        later.send(Ok(json!({"taskId": "later"}))).unwrap();

        let receipt = worker.await.unwrap();
        assert_eq!(receipt["transactionIds"], json!([id, null]));
        assert_eq!(receipt["taskIds"], json!([null, "later"]));
        assert_eq!(receipt["pendingCount"], 0);
        assert_eq!(
            capture.statuses(std::slice::from_ref(&id)).await[&id],
            "rejected"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn batch_deadline_marks_attempt_uncertain_and_retains_unattempted_rows_in_order() {
        let (daemon, mut calls) = crate::daemon_client::DaemonClient::controlled_capture_calls();
        let capture = service_with_daemon(
            json!({
                "download.silent_download": true,
                "download.capture_device_rules": "zip=link:missing",
            }),
            daemon,
        );
        let worker = {
            let capture = capture.clone();
            tokio::spawn(async move {
                let requests =
                    ["waiting.zip", "attempted.bin", "next.bin", "last.bin"].map(|name| {
                        serde_json::from_value(
                            json!({"url": format!("https://example.com/{name}")}),
                        )
                        .unwrap()
                    });
                capture
                    .submit_many(requests.into(), CaptureOrigin::External)
                    .await
                    .unwrap()
            })
        };
        let attempted = calls.recv().await.expect("first local attempt");
        let shutdown = capture.events.close_captures();
        tokio::pin!(shutdown);
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        tokio::time::advance(super::CAPTURE_WORK_BUDGET).await;
        let receipt = worker.await.unwrap();
        shutdown.await;
        assert_eq!(receipt["dispatchedCount"], 0);
        assert_eq!(receipt["uncertainCount"], 1);
        assert_eq!(receipt["pendingCount"], 3);
        assert_eq!(receipt["taskIds"], json!([null, null, null, null]));
        let rows = capture.list().await;
        assert_eq!(rows.len(), 3);
        assert_eq!(
            receipt["transactionIds"],
            json!([
                rows[0].transaction_id,
                null,
                rows[1].transaction_id,
                rows[2].transaction_id,
            ])
        );
        assert!(rows[0].url.ends_with("waiting.zip"));
        assert!(rows[1].url.ends_with("next.bin"));
        assert!(rows[2].url.ends_with("last.bin"));
        assert!(
            calls.try_recv().is_err(),
            "unattempted items were never sent"
        );
        assert!(
            attempted.is_closed(),
            "shutdown did not wait for the stalled daemon reply"
        );
    }

    #[tokio::test]
    async fn mixed_batch_keeps_positions_for_all_999_terminal_local_items() {
        let daemon =
            crate::daemon_client::DaemonClient::answering(|_| Ok(json!({"taskId": "accepted"})));
        let capture = service_with_daemon(
            json!({
                "download.silent_download": true,
                "download.capture_device_rules": "zip=link:missing",
            }),
            daemon,
        );
        let requests = std::iter::once("waiting.zip".to_owned())
            .chain((0..999).map(|index| format!("{index}.bin")))
            .map(|name| {
                serde_json::from_value(json!({"url": format!("https://example.com/{name}")}))
                    .unwrap()
            })
            .collect();
        let receipt = capture
            .submit_many(requests, CaptureOrigin::External)
            .await
            .unwrap();
        let rows = capture.list().await;
        assert_eq!(rows.len(), 1);
        let mut expected_transactions = vec![Value::Null; 1000];
        expected_transactions[0] = json!(rows[0].transaction_id);
        let mut expected_tasks = vec![json!("accepted"); 1000];
        expected_tasks[0] = Value::Null;
        assert_eq!(receipt["transactionIds"], json!(expected_transactions));
        assert_eq!(receipt["taskIds"], json!(expected_tasks));
    }

    #[tokio::test]
    async fn system_open_waits_for_install_but_cannot_enter_after_complete_close() {
        let capture = service(json!({}));
        let install = capture.events.pause_captures().await.unwrap();
        let open = capture.submit(get_capture(), CaptureOrigin::SystemOpen);
        tokio::pin!(open);
        assert!(futures_util::poll!(&mut open).is_pending());
        assert!(capture.list().await.is_empty());
        drop(install);
        let receipt = open.await.expect("system open admitted after install");
        assert_eq!(
            Some(capture.list().await[0].transaction_id.as_str()),
            receipt["transactionIds"][0].as_str()
        );

        capture.events.close_captures().await;
        assert!(matches!(
            capture
                .submit(get_capture(), CaptureOrigin::SystemOpenUnknownContext)
                .await,
            Err(CaptureError::Stopping)
        ));
    }

    #[tokio::test]
    async fn manual_route_waits_for_an_explicit_retry_while_install_owns_the_gate() {
        let capture = service(json!({ "download.capture_device_rules": "zip=link:missing" }));
        let request =
            serde_json::from_value(json!({"url":"https://example.com/file.zip"})).unwrap();
        let receipt = capture
            .submit(request, CaptureOrigin::External)
            .await
            .unwrap();
        let id = receipt["transactionIds"][0].as_str().unwrap();

        let install = capture.events.pause_captures().await.unwrap();
        assert!(matches!(
            capture
                .resolve_routed(id, "link:missing".to_owned(), None, false)
                .await,
            Err(CaptureError::Stopping)
        ));
        drop(install);
        assert!(matches!(
            capture.resolve_routed(id, "link:missing".to_owned(), None, false).await,
            Err(CaptureError::Daemon(error)) if error.code == ApplicationErrorCode::Conflict
        ));
        assert_eq!(capture.statuses(&[id.to_owned()]).await[id], "pending");
    }

    #[tokio::test]
    async fn local_confirmation_preserves_the_guard_after_its_waiter_drops() {
        let (daemon, mut calls) = crate::daemon_client::DaemonClient::controlled_capture_calls();
        let capture = service_with_daemon(json!({}), daemon);
        let mut request = get_capture();
        request.save_dir.clear();
        let id = queued_capture(&capture, request).await;
        let waiter = {
            let capture = capture.clone();
            let id = id.clone();
            tokio::spawn(async move { capture.resolve(&id, true, false, false, false, None).await })
        };
        let command = calls.recv().await.unwrap();
        assert!(capture.list().await.is_empty());
        assert_eq!(
            capture.statuses(std::slice::from_ref(&id)).await[&id],
            "pending"
        );
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert!(capture.events.try_pause_captures().is_none());
        let shutdown = capture.events.close_captures();
        tokio::pin!(shutdown);
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        command.send(Ok(json!({"taskId":"created"}))).unwrap();
        shutdown.await;
        assert_eq!(
            capture.statuses(std::slice::from_ref(&id)).await[&id],
            "accepted"
        );
    }

    #[tokio::test]
    async fn routed_batch_drains_after_receipt_waiter_drops_without_showing_hidden_rows() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, _events, stop, server) = daemon_service().await;
            capture.events.publish(AgentEvent::PreferencesChanged(
                fluxdown_protocol::AgentPreferencesDto {
                    revision: 1,
                    values: preferences(json!({
                        "download.silent_download": true,
                        "download.capture_device_rules": "zip=link:missing",
                    })),
                },
            ));
            let waiter = {
                let capture = capture.clone();
                tokio::spawn(async move {
                    let requests = ["waiting.zip", "first.bin", "second.bin"].map(|name| {
                        serde_json::from_value(json!({
                            "url": format!("https://example.com/{name}")
                        }))
                        .unwrap()
                    });
                    capture
                        .submit_many(requests.into(), CaptureOrigin::External)
                        .await
                })
            };
            let (_, first) = calls.recv().await.expect("first item in flight");
            waiter.abort();
            assert!(waiter.await.unwrap_err().is_cancelled());
            let rows = capture.list().await;
            assert_eq!(rows.len(), 1);
            assert!(rows[0].url.ends_with("waiting.zip"));
            capture.events.inspect(|snapshot| {
                assert_eq!(snapshot.pending_captures.len(), 1);
                assert_eq!(
                    snapshot.pending_captures[0].transaction_id,
                    rows[0].transaction_id
                );
            });
            assert!(capture.events.try_pause_captures().is_none());

            {
                let shutdown = capture.events.close_captures();
                tokio::pin!(shutdown);
                assert!(futures_util::poll!(&mut shutdown).is_pending());
                first.send(Ok(json!({"taskId":"first"}))).unwrap();
                let (_, second) = calls
                    .recv()
                    .await
                    .expect("second item still starts after waiter drop");
                assert!(futures_util::poll!(&mut shutdown).is_pending());
                second.send(Ok(json!({"taskId":"second"}))).unwrap();
                shutdown.await;
            }
            assert!(matches!(
                capture.submit(get_capture(), CaptureOrigin::External).await,
                Err(CaptureError::Stopping)
            ));
            stop.send(()).expect("stop test daemon");
            drop(capture);
            server.await.expect("daemon server");
        })
        .await
        .expect("routed capture shutdown lifecycle");
    }

    #[tokio::test]
    async fn unavailable_rule_target_prompts_instead_of_silently_creating_locally() {
        let capture = service(json!({
            "download.silent_download": true,
            "download.capture_device_rules": "zip=link:missing",
        }));
        let request =
            serde_json::from_value(json!({"url": "https://example.com/app.zip"})).unwrap();
        let result = capture
            .submit(request, CaptureOrigin::External)
            .await
            .expect("confirmation");
        assert_eq!(result["transactionIds"].as_array().unwrap().len(), 1);
        let pending = capture.list().await;
        assert_eq!(
            pending[0].routing_error.as_deref(),
            Some("captureRoutingTargetUnavailable")
        );
    }

    #[tokio::test]
    async fn nonmatching_rules_keep_the_existing_silent_local_path() {
        let capture = service(json!({
            "download.silent_download": true,
            "download.capture_device_rules": "apk=link:phone",
        }));
        let request =
            serde_json::from_value(json!({"url": "https://example.com/app.zip"})).unwrap();
        assert!(
            capture
                .submit(request, CaptureOrigin::External)
                .await
                .is_err()
        );
        assert!(capture.list().await.is_empty());
    }

    #[test]
    fn external_policy_follows_silent_preferences_and_remembered_dir() {
        let off = ExternalPolicy::from_preferences(&preferences(json!({})));
        assert!(!off.silent);
        assert!(!off.skip_selection);
        assert_eq!(off.remembered_save_dir, None);

        let on = ExternalPolicy::from_preferences(&preferences(json!({
            "download.silent_download": true,
            "download.silent_skip_selection": true,
            "download.remember_last_save_dir": true,
            "download.last_save_dir": "  /last  ",
        })));
        assert!(on.silent);
        assert!(on.skip_selection);
        assert_eq!(on.remembered_save_dir.as_deref(), Some("/last"));

        // 「跟随上次」关闭时忽略记录；旧的无命名空间子开关键不生效。
        let not_remembered = ExternalPolicy::from_preferences(&preferences(json!({
            "download.silent_download": true,
            "silent_skip_selection": true,
            "download.last_save_dir": "/last",
        })));
        assert!(!not_remembered.skip_selection);
        assert_eq!(not_remembered.remembered_save_dir, None);
    }

    #[tokio::test]
    async fn silent_external_capture_creates_directly_instead_of_prompting() {
        let capture = service(json!({ "download.silent_download": true }));
        let result = capture.submit(captured(), CaptureOrigin::External).await;
        assert!(matches!(result, Err(CaptureError::NotDelivered)));
        assert!(capture.list().await.is_empty());
    }

    #[tokio::test]
    async fn system_open_follows_silent_download_preference() {
        // 免打扰关闭：系统打开的链接入确认队列（弹新建下载窗口），不建任务。
        let capture = service(json!({ "download.silent_download": false }));
        let queued = capture
            .submit(captured(), CaptureOrigin::SystemOpen)
            .await
            .expect("queued for confirmation");
        assert_eq!(queued["transactionIds"].as_array().map(Vec::len), Some(1));
        assert_eq!(capture.list().await.len(), 1);

        // 偏好缺省视同关闭。
        let capture = service(json!({}));
        capture
            .submit(captured(), CaptureOrigin::SystemOpen)
            .await
            .expect("queued for confirmation");
        assert_eq!(capture.list().await.len(), 1);

        // 免打扰开启：直接提交 daemon（断开的 daemon 下失败即证明走了建任务路径），不入队。
        let capture = service(json!({ "download.silent_download": true }));
        let result = capture.submit(captured(), CaptureOrigin::SystemOpen).await;
        assert!(matches!(result, Err(CaptureError::NotDelivered)));
        assert!(capture.list().await.is_empty());
    }

    #[tokio::test]
    async fn confirmed_capture_distinguishes_daemon_failure_before_and_after_queueing() {
        let disconnected = service(json!({}));
        let unavailable = crate::daemon_client::DaemonClient::answering(|_| {
            Err(RpcErrorObject::application(
                "daemon unavailable",
                RpcErrorData::new(ApplicationErrorCode::Unavailable, true),
            ))
        });
        let after_queue = service_with_daemon(json!({}), unavailable);
        let drained = service_with_daemon(
            json!({}),
            crate::daemon_client::DaemonClient::answering(|_| {
                Err(RpcErrorObject::application(
                    "daemon unavailable",
                    RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                        .with_reason(fluxdown_protocol::ErrorReason::RpcRequestNotSubmitted),
                ))
            }),
        );
        for (capture, expected) in [
            (&disconnected, "failed"),
            (&drained, "failed"),
            (&after_queue, "uncertain"),
        ] {
            let mut request = captured();
            request.save_dir.clear();
            let id = queued_capture(capture, request).await;
            let result = capture.resolve(&id, true, false, false, false, None).await;
            assert!(matches!(
                result,
                Err(CaptureError::NotDelivered) | Err(CaptureError::Daemon(_))
            ));
            assert_eq!(
                capture.statuses(std::slice::from_ref(&id)).await[&id],
                expected
            );
        }
    }

    #[tokio::test]
    async fn silent_capture_receipt_distinguishes_drained_command_from_lost_reply() {
        use fluxdown_protocol::ErrorReason;

        for (reason, unknown) in [
            (ErrorReason::RpcRequestNotSubmitted, false),
            (ErrorReason::RpcReplyLost, true),
        ] {
            let daemon = crate::daemon_client::DaemonClient::answering(move |_| {
                Err(RpcErrorObject::application(
                    "daemon unavailable",
                    RpcErrorData::new(ApplicationErrorCode::Unavailable, true).with_reason(reason),
                ))
            });
            let capture = service_with_daemon(json!({ "download.silent_download": true }), daemon);
            let submission = capture
                .submit_with_receipt(vec![captured(), captured()], CaptureOrigin::External)
                .await;
            let super::CaptureSubmission::Quiet {
                receipt,
                error: Some(_),
                ..
            } = submission
            else {
                panic!("expected failed silent capture");
            };
            assert_eq!(receipt.accepted, 0);
            assert_eq!(receipt.rejected, usize::from(!unknown));
            assert_eq!(receipt.unknown, usize::from(unknown));
            assert_eq!(receipt.unattempted, 1);
            assert_eq!(receipt.outcome_unknown, unknown);
            assert_eq!(receipt.unsafe_to_replay, unknown);
        }
    }

    #[tokio::test]
    async fn confirmation_retains_the_latest_terminal_statuses_by_transaction() {
        let daemon = crate::daemon_client::DaemonClient::answering(|_| {
            Ok(json!({ "taskId": "local-task" }))
        });
        let capture = service_with_daemon(json!({}), daemon);
        let mut oldest = Vec::new();
        for index in 0..=super::CAPTURE_OUTCOME_CAPACITY {
            let id = queued_capture(&capture, captured()).await;
            capture
                .resolve(&id, true, false, false, false, None)
                .await
                .expect("daemon received the capture");
            if index < 2 {
                oldest.push(id);
            }
            if index + 1 == super::CAPTURE_OUTCOME_CAPACITY {
                assert_eq!(capture.statuses(&oldest).await[&oldest[0]], "accepted");
            }
        }
        let statuses = capture.statuses(&oldest).await;
        assert_eq!(statuses[&oldest[0]], "unknown");
        assert_eq!(statuses[&oldest[1]], "accepted");
    }

    #[tokio::test]
    async fn oversized_batch_is_rejected_whole_without_partial_enqueue() {
        let capture = service(json!({}));
        let too_many = (0..=super::CAPTURE_CAPACITY).map(|_| captured()).collect();
        let result = capture.submit_many(too_many, CaptureOrigin::External).await;
        assert!(matches!(result, Err(super::CaptureError::Full)));
        assert!(capture.list().await.is_empty());

        let fits = (0..super::CAPTURE_CAPACITY).map(|_| captured()).collect();
        capture
            .submit_many(fits, CaptureOrigin::External)
            .await
            .expect("whole batch fits");
        assert_eq!(capture.list().await.len(), super::CAPTURE_CAPACITY);
    }

    #[tokio::test]
    async fn silent_category_toggle_keeps_last_directory_as_fallback_not_category() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, _events, stop, server) = daemon_service().await;
            // 上次目录恰好是另一分类的目录：新下载仍按自己的规则分类，
            // 关闭自动分类后才直接沿用该目录；显式请求目录始终优先。
            for (enabled, explicit, expected) in [
                (None, "", "/binary"),
                (Some(false), "", "/pictures"),
                (Some(true), "", "/binary"),
                (Some(true), "/chosen", "/chosen"),
                (Some(false), "/chosen", "/chosen"),
            ] {
                let mut prefs = preferences(json!({
                    "download.silent_download": true,
                    "download.remember_last_save_dir": true,
                    "download.last_save_dir": "/pictures",
                    "custom_categories": [
                        { "id": "bin", "name": "Binary", "extensions": ["bin"], "saveDir": "/binary" },
                        { "id": "img", "name": "Pictures", "extensions": ["jpg"], "saveDir": "/pictures" }
                    ]
                }));
                if let Some(enabled) = enabled {
                    prefs.insert(super::SILENT_AUTO_CATEGORY_PREF.to_owned(), json!(enabled));
                }
                capture.events.publish(AgentEvent::PreferencesChanged(
                    fluxdown_protocol::AgentPreferencesDto {
                        revision: 1,
                        values: prefs,
                    },
                ));
                let mut request = captured();
                request.save_dir = explicit.to_owned();
                let submitted = {
                    let capture = Arc::clone(&capture);
                    tokio::spawn(
                        async move { capture.submit(request, CaptureOrigin::External).await },
                    )
                };
                let (request, reply) = calls.recv().await.expect("silent create");
                let params: fluxdown_protocol::DaemonCreateTaskParams =
                    serde_json::from_value(request.params.expect("create params"))
                        .expect("decode create");
                let effective_dir = params
                    .category_route
                    .as_ref()
                    .and_then(|route| {
                        crate::category_dir::route_save_dir(
                            route,
                            &params.request.file_name,
                            &params.request.url,
                        )
                    })
                    .unwrap_or(&params.request.save_dir);
                assert_eq!(
                    effective_dir, expected,
                    "enabled={enabled:?}, explicit={explicit}"
                );
                reply
                    .send(Ok(json!({"taskId": "silent"})))
                    .expect("created");
                submitted
                    .await
                    .expect("submit task")
                    .expect("silent capture");
            }
            stop.send(()).expect("stop daemon");
            server.await.expect("daemon server");
        })
        .await
        .expect("silent category policy");
    }

    #[test]
    fn category_route_applies_only_when_the_dir_was_not_chosen() {
        let prefs = preferences(json!({
            "custom_categories": [
                { "id": "bin", "name": "bin", "extensions": ["bin"], "position": 1,
                  "saveDir": "/category" },
                { "id": "img", "name": "img", "extensions": ["jpg"], "position": 2,
                  "saveDir": "/pictures" },
            ],
        }));
        let route = crate::category_dir::category_route(&prefs);
        // 捕获方给了目录：不路由。
        assert!(CategoryPlan::of(&captured(), route.as_ref()).is_none());
        let mut unspecified = captured();
        unspecified.save_dir = String::new();
        let plan = CategoryPlan::of(&unspecified, route.as_ref()).expect("routable capture");
        assert_eq!(plan.prefill, "/category");
        // 表单保留预填 / 默认目录 / 留空 = 仍跟随分类；改选别的目录 = 用户选择为准。
        assert!(plan.follows("", "/default"));
        assert!(plan.follows(" /category ", "/default"));
        assert!(plan.follows("/default", "/default"));
        assert!(!plan.follows("/elsewhere", "/default"));
        // 多条捕获共用一张表单时目录框是另一条的预填分类目录：仍各自按分类路由。
        assert!(plan.follows("/pictures", "/default"));
        // 交给 daemon 时保存目录是基准目录（跟随上次 / daemon 默认），分类由引擎定。
        let mut spec = captured_create_request(unspecified);
        plan.clone().apply(&mut spec, Some("/last"));
        assert_eq!(spec.request.save_dir, "/last");
        assert_eq!(spec.category_route, route);
        let mut spec = captured_create_request(captured());
        plan.apply(&mut spec, None);
        assert_eq!(spec.request.save_dir, "");
    }

    #[tokio::test]
    async fn manual_category_directory_disables_capture_route() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, _events, stop, server) = daemon_service().await;
            capture.events.publish(AgentEvent::PreferencesChanged(
                fluxdown_protocol::AgentPreferencesDto {
                    revision: 1,
                    values: [(
                        fluxdown_protocol::CUSTOM_CATEGORIES_PREF_KEY.to_owned(),
                        json!([{
                            "id": "bin",
                            "name": "Binary",
                            "extensions": ["bin"],
                            "position": 1,
                            "saveDir": "/category"
                        }]),
                    )]
                    .into(),
                },
            ));
            let mut original = captured();
            original.save_dir.clear();
            let queued = capture
                .submit(original, CaptureOrigin::External)
                .await
                .expect("queue capture");
            let transaction_id = queued["transactionIds"][0]
                .as_str()
                .expect("transaction id")
                .to_owned();
            let confirming = {
                let capture = capture.clone();
                tokio::spawn(async move {
                    capture
                        .resolve(
                            &transaction_id,
                            true,
                            false,
                            true,
                            false,
                            Some(form(json!({
                                "url": "https://example.com/a.bin",
                                "saveDir": "/category"
                            }))),
                        )
                        .await
                })
            };
            let (request, reply) = calls.recv().await.expect("task create RPC");
            assert_eq!(
                request.method,
                fluxdown_protocol::method::DAEMON_TASK_CREATE
            );
            let params: fluxdown_protocol::DaemonCreateTaskParams =
                serde_json::from_value(request.params.expect("task create params"))
                    .expect("decode task create params");
            assert_eq!(params.request.save_dir, "/category");
            assert!(params.category_route.is_none());
            reply
                .send(Ok(json!({"taskId": "manual-category"})))
                .expect("daemon reply");
            confirming
                .await
                .expect("confirmation task")
                .expect("confirm capture");
            stop.send(()).expect("stop test daemon");
            drop(capture);
            server.await.expect("daemon server");
        })
        .await
        .expect("manual capture category lifecycle");
    }

    #[test]
    fn batch_request_splits_per_url_sharing_only_request_context() {
        let mut batch = captured();
        batch.url = "https://example.com/a.bin\n\n  https://example.com/b.bin  \n".to_owned();
        batch.hls_hint = true;
        let mut split = Vec::new();
        assert!(matches!(
            split_batch(batch.clone(), &mut split),
            Err(CaptureError::InvalidBatchContext)
        ));
        assert!(split.is_empty());
        batch.method = None;
        batch.body = None;
        batch.audio_url = None;
        split_batch(batch, &mut split).expect("split GET batch");
        assert_eq!(split.len(), 2);
        assert_eq!(split[0].url, "https://example.com/a.bin");
        assert_eq!(split[1].url, "https://example.com/b.bin");
        for request in &split {
            assert_eq!(request.cookies, "sid=1");
            assert_eq!(request.referrer, "https://example.com/page");
            assert_eq!(request.save_dir, "/captured");
            assert_eq!(request.headers, captured().headers);
            assert!(request.filename.is_empty());
            assert!(request.method.is_none() && request.body.is_none());
            assert!(request.audio_url.is_none() && request.file_size.is_none());
            assert!(!request.hls_hint);
        }

        let mut single = Vec::new();
        split_batch(captured(), &mut single).expect("single POST");
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].url, "https://example.com/a.bin");
        assert_eq!(single[0].filename, "a.bin");
        assert_eq!(single[0].method.as_deref(), Some("POST"));
        assert!(single[0].audio_url.is_some());
    }

    fn captured() -> DownloadRequest {
        DownloadRequest {
            url: "https://example.com/a.bin".to_owned(),
            filename: "a.bin".to_owned(),
            name_hints: None,
            browser_source: None,
            save_dir: "/captured".to_owned(),
            referrer: "https://example.com/page".to_owned(),
            cookies: "sid=1".to_owned(),
            headers: Some(HashMap::from([
                ("User-Agent".to_owned(), "Browser/1".to_owned()),
                ("Authorization".to_owned(), "Basic YTpi".to_owned()),
                ("Accept".to_owned(), "*/*".to_owned()),
            ])),
            file_size: Some(-1),
            mime_type: None,
            hls_hint: false,
            method: Some("POST".to_owned()),
            body: Some(RequestBody::Urlencoded {
                raw: "k=v".to_owned(),
            }),
            audio_url: Some("https://example.com/a.m4a".to_owned()),
            routing_hints: None,
        }
    }

    fn form(value: serde_json::Value) -> CreateTaskRequest {
        serde_json::from_value(value).expect("form request")
    }

    fn get_capture() -> DownloadRequest {
        DownloadRequest {
            method: None,
            body: None,
            audio_url: None,
            ..captured()
        }
    }

    fn group() -> CreateGroupRequest {
        serde_json::from_value(json!({
            "sourceUrl": "https://changed.example/other",
            "groupName": "Selected",
            "saveDir": "/selected",
            "queueId": "selected-queue",
            "segments": 3,
            "startPaused": true,
            "items": [{ "resolverItem": "opaque@chosen", "fileName": "chosen.bin" }],
        }))
        .expect("group request")
    }

    // Seed only the transaction under test: do not launch the desktop confirmation UI.
    async fn queued_capture(capture: &CaptureService, request: DownloadRequest) -> String {
        let public = pending_capture_dto(&request);
        let id = public.transaction_id.clone();
        capture
            .pending
            .lock()
            .await
            .push_back(super::CaptureTransaction {
                public,
                request,
                category: None,
                group_creation: None,
                settling_silently: false,
            });
        capture.publish().await;
        id
    }

    #[test]
    fn capture_preview_and_group_auth_override_browser_headers_without_changing_source() {
        let context = form(json!({
            "url": "https://changed.example/other",
            "saveDir": "/old-base",
            "queueId": "old-queue",
            "segments": 99,
            "startPaused": false,
            "httpUser": "alice",
            "httpPassword": "secret",
            "userAgent": "Form/2",
            "headers": { "authorization": "Bearer form", "accept": "form/type" },
        }));
        let preview = into_preview_request(
            merge_confirmed_request(get_capture(), context.clone(), false).request,
        );
        assert_eq!(preview.url, captured().url);
        assert_eq!(preview.cookies, "sid=1");
        assert_eq!(preview.referrer, captured().referrer);
        assert_eq!(preview.user_agent, "Form/2");
        assert_eq!(
            preview.extra_headers["Authorization"],
            "Basic YWxpY2U6c2VjcmV0"
        );
        assert!(!preview.extra_headers.contains_key("authorization"));
        assert_eq!(preview.extra_headers["accept"], "form/type");
        assert!(!preview.extra_headers.contains_key("User-Agent"));

        let mut selected = group();
        selected
            .extra_headers
            .insert("authorization".to_owned(), "Bearer selected".to_owned());
        selected
            .extra_headers
            .insert("accept".to_owned(), "selected/type".to_owned());
        selected.browser_source = Some(fluxdown_protocol::daemon::BrowserSource {
            page_url: Some("https://form.example/".to_owned()),
            first_url: None,
        });
        let mut captured_request = get_capture();
        captured_request.browser_source = Some(fluxdown_protocol::daemon::BrowserSource {
            page_url: Some("https://original.example/downloads".to_owned()),
            first_url: Some("https://original.example/start".to_owned()),
        });
        let merged =
            merge_group_request(captured_request, selected, &context).expect("merge group");
        let wire = serde_json::to_value(&merged).expect("serialize group request");
        assert_eq!(
            wire["browserSource"],
            json!({
                "pageUrl": "https://original.example/downloads",
                "firstUrl": "https://original.example/start",
            })
        );
        assert_eq!(merged.source_url, captured().url);
        assert_eq!(merged.save_dir, "/selected");
        assert_eq!(merged.queue_id, "selected-queue");
        assert_eq!(merged.segments, 3);
        assert!(merged.start_paused);
        assert_eq!(merged.items[0].resolver_item, "opaque@chosen");
        assert_eq!(merged.cookies, "sid=1");
        assert_eq!(merged.referrer, captured().referrer);
        assert_eq!(merged.extra_headers["User-Agent"], "Browser/1");
        assert_eq!(
            merged.extra_headers["Authorization"],
            "Basic YWxpY2U6c2VjcmV0"
        );
        assert!(!merged.extra_headers.contains_key("authorization"));
        assert_eq!(merged.extra_headers["accept"], "selected/type");
        assert!(!merged.extra_headers.contains_key("Accept"));

        let mut selected = group();
        selected.cookies = "chosen=2".to_owned();
        selected.referrer = "https://chosen.example".to_owned();
        selected.user_agent = "Chosen/3".to_owned();
        let merged = merge_group_request(get_capture(), selected, &form(json!({ "url": "" })))
            .expect("merge without explicit credentials");
        assert_eq!(merged.cookies, "chosen=2");
        assert_eq!(merged.referrer, "https://chosen.example");
        assert_eq!(merged.user_agent, "Chosen/3");
        assert!(!merged.extra_headers.contains_key("User-Agent"));
        assert_eq!(merged.extra_headers["Authorization"], "Basic YTpi");
    }

    #[tokio::test]
    async fn unsupported_capture_preview_keeps_original_request_for_legacy_confirmation() {
        for request in [
            captured(),
            DownloadRequest {
                method: Some("POST".to_owned()),
                ..get_capture()
            },
            DownloadRequest {
                body: captured().body,
                ..get_capture()
            },
            DownloadRequest {
                audio_url: captured().audio_url,
                ..get_capture()
            },
        ] {
            let capture = service(json!({}));
            let id = queued_capture(&capture, request.clone()).await;
            let preview = capture
                .preview(
                    &id,
                    form(json!({ "url": "https://changed.example", "method": "GET" })),
                )
                .await
                .expect("skip inexpressible request without contacting disconnected daemon");
            assert!(preview.items.is_empty());
            assert!(preview.error.is_empty());
            assert_eq!(preview.source_url, request.url);
            let pending = capture.pending.lock().await;
            let original = serde_json::to_value(&request).expect("original request");
            assert_eq!(
                serde_json::to_value(&pending[0].request).expect("pending request"),
                original
            );
            drop(pending);
            assert!(matches!(
                capture
                    .create_group(&id, group(), form(json!({ "url": "" })))
                    .await,
                Err(CaptureError::InvalidGroup)
            ));
            assert_eq!(capture.list().await.len(), 1);
            capture
                .resolve(&id, false, false, false, false, None)
                .await
                .expect("legacy rejection");
            assert!(matches!(
                capture.resolve(&id, false, false, false, false, None).await,
                Err(CaptureError::NotFound)
            ));
        }
    }

    #[tokio::test]
    async fn offline_takeover_reports_pending_until_settled_and_failures_are_not_rejections() {
        let capture = service(json!({}));
        let status = |capture: Arc<CaptureService>, id: String| async move {
            capture.statuses(std::slice::from_ref(&id)).await[&id].clone()
        };

        let id = queued_capture(&capture, get_capture()).await;
        capture.take_for_offline(&id).await.expect("take");
        assert!(capture.list().await.is_empty());
        // 出队后、云端往返结束前：扩展仍看到 pending，不会把它当作结束。
        assert_eq!(status(capture.clone(), id.clone()).await, "pending");
        capture.settle_offline(&id, CaptureOutcome::Failed);
        assert_eq!(status(capture.clone(), id.clone()).await, "failed");

        let id = queued_capture(&capture, get_capture()).await;
        capture.take_for_offline(&id).await.expect("take");
        capture.settle_offline(&id, CaptureOutcome::Uncertain);
        assert_eq!(status(capture.clone(), id).await, "uncertain");

        let id = queued_capture(&capture, get_capture()).await;
        capture
            .resolve(&id, false, true, false, false, None)
            .await
            .expect("release as failed");
        assert_eq!(status(capture.clone(), id.clone()).await, "failed");

        let id = queued_capture(&capture, get_capture()).await;
        capture
            .resolve(&id, false, false, false, false, None)
            .await
            .expect("user rejection");
        assert_eq!(status(capture.clone(), id).await, "rejected");
    }

    #[tokio::test]
    async fn invalid_group_items_and_failed_creation_do_not_consume_capture() {
        let capture = service(json!({}));
        let id = queued_capture(&capture, get_capture()).await;
        for (name, path, token) in [
            ("", "", "opaque"),
            ("safe.bin", "", ""),
            ("../outside.bin", "", "opaque"),
            ("safe.bin", "/outside", "opaque"),
            ("safe.bin", "..\\outside", "opaque"),
            ("safe.bin", "C:\\outside", "opaque"),
            ("safe.bin", "parent/../outside", "opaque"),
            ("safe.bin", "parent\0outside", "opaque"),
        ] {
            let mut request = group();
            request.items[0].file_name = name.to_owned();
            request.items[0].rel_path = path.to_owned();
            request.items[0].resolver_item = token.to_owned();
            assert!(
                matches!(
                    capture
                        .create_group(&id, request, form(json!({ "url": "" })))
                        .await,
                    Err(CaptureError::InvalidGroup)
                ),
                "{name:?} {path:?} {token:?}"
            );
        }
        let mut empty = group();
        empty.items.clear();
        assert!(matches!(
            capture
                .create_group(&id, empty, form(json!({ "url": "" })))
                .await,
            Err(CaptureError::InvalidGroup)
        ));
        for _ in 0..2 {
            assert!(matches!(
                capture
                    .create_group(&id, group(), form(json!({ "url": "" })))
                    .await,
                Err(CaptureError::Daemon(_))
            ));
            assert_eq!(capture.list().await.len(), 1);
        }
        capture
            .resolve(&id, false, false, false, false, None)
            .await
            .expect("transaction remains rejectable");
    }

    type DaemonCall = (
        RpcRequest,
        tokio::sync::oneshot::Sender<Result<Value, RpcErrorData>>,
    );

    pub(crate) type TestSocket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    pub(crate) async fn socket_request(socket: &mut TestSocket) -> RpcRequest {
        loop {
            let frame = socket
                .next()
                .await
                .expect("daemon client frame")
                .expect("valid frame");
            if let tokio_tungstenite::tungstenite::Message::Text(text) = frame {
                return serde_json::from_str(&text).expect("RPC request");
            }
        }
    }

    pub(crate) async fn socket_response(socket: &mut TestSocket, response: RpcResponse) {
        socket
            .send(tokio_tungstenite::tungstenite::Message::Text(
                serde_json::to_string(&response)
                    .expect("encode response")
                    .into(),
            ))
            .await
            .expect("send response");
    }
    pub(crate) async fn prove_test_daemon(socket: &mut TestSocket, token: &str) {
        use fluxdown_protocol::handshake::{
            AuthChallengeParams, AuthProveParams, server_proof, verify_client_proof,
        };

        let challenge = socket_request(socket).await;
        let params: AuthChallengeParams =
            serde_json::from_value(challenge.params.expect("challenge params")).expect("challenge");
        let nonce = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        socket_response(
            socket,
            RpcResponse::success(challenge.id, json!({
                "serverNonce": nonce,
                "serverProof": server_proof(token, &params.client_nonce, &nonce).expect("server proof"),
            })),
        ).await;
        let prove = socket_request(socket).await;
        let proof: AuthProveParams =
            serde_json::from_value(prove.params.expect("prove params")).expect("proof");
        assert!(verify_client_proof(
            token,
            &params.client_nonce,
            &nonce,
            &proof.client_proof
        ));
        socket_response(
            socket,
            RpcResponse::success(prove.id, json!({ "authenticated": true })),
        )
        .await;
    }

    pub(crate) async fn send_test_daemon_hello(
        socket: &mut TestSocket,
        version: &str,
        capabilities: Vec<String>,
    ) {
        use fluxdown_protocol::{ServiceHello, ServiceRole};

        let hello = socket_request(socket).await;
        assert_eq!(hello.method, fluxdown_protocol::method::SYSTEM_HELLO);
        socket_response(
            socket,
            RpcResponse::success(
                hello.id,
                serde_json::to_value(ServiceHello::new(
                    ServiceRole::Daemon,
                    "daemon",
                    version,
                    "capture-test",
                    capabilities,
                ))
                .expect("hello"),
            ),
        )
        .await;
    }

    pub(crate) async fn send_test_daemon_snapshot(socket: &mut TestSocket) {
        use fluxdown_protocol::{Snapshot, SnapshotBody};

        let snapshot = socket_request(socket).await;
        assert_eq!(snapshot.method, fluxdown_protocol::method::SYSTEM_SNAPSHOT);
        socket_response(
            socket,
            RpcResponse::success(
                snapshot.id,
                serde_json::to_value(Snapshot {
                    epoch: "capture-test".to_owned(),
                    sequence: 0,
                    body: SnapshotBody::Daemon(Box::default()),
                })
                .expect("snapshot"),
            ),
        )
        .await;
    }

    pub(crate) async fn authenticate_test_daemon(socket: &mut TestSocket, token: &str) {
        prove_test_daemon(socket, token).await;
        send_test_daemon_hello(socket, "test", Vec::new()).await;
        send_test_daemon_snapshot(socket).await;
    }

    /// 真实 agent RPC 传输，测试控制 daemon 完成时间与失败结果来覆盖事务状态转换。
    async fn daemon_service() -> (
        Arc<CaptureService>,
        tokio::sync::mpsc::Receiver<DaemonCall>,
        tokio::sync::mpsc::Receiver<crate::daemon_client::DaemonClientEvent>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        const TOKEN: &str = "capture-behavior-test-token";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind daemon");
        let address = listener.local_addr().expect("daemon address");
        let (calls, requests) = tokio::sync::mpsc::channel(8);
        let (stop, mut stopping) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept agent");
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .expect("WebSocket");
            authenticate_test_daemon(&mut socket, TOKEN).await;
            loop {
                let frame = tokio::select! {
                    biased;
                    _ = &mut stopping => break,
                    frame = socket.next() => frame,
                };
                let Some(frame) = frame else {
                    break;
                };
                let frame = frame.expect("valid client frame");
                if frame.is_close() {
                    break;
                }
                let tokio_tungstenite::tungstenite::Message::Text(text) = frame else {
                    continue;
                };
                let request: RpcRequest = serde_json::from_str(&text).expect("daemon request");
                let id = request.id.clone();
                let (reply, response) = tokio::sync::oneshot::channel();
                calls
                    .send((request, reply))
                    .await
                    .expect("deliver daemon call");
                let response = match response.await.expect("test daemon outcome") {
                    Ok(value) => RpcResponse::success(id, value),
                    Err(error) => {
                        RpcResponse::failure(id, RpcErrorObject::application("rejected", error))
                    }
                };
                socket_response(&mut socket, response).await;
            }
        });
        let (daemon, events) = crate::daemon_client::DaemonClient::start(
            crate::daemon_client::DaemonClientConfig::new(format!("ws://{address}/rpc"), TOKEN),
            Arc::new(crate::supervisor::DaemonSupervisor::new(Some(address))),
            tokio_util::sync::CancellationToken::new(),
        )
        .expect("start daemon client");
        let daemon = Arc::new(daemon);
        daemon
            .wait_ready(Duration::from_secs(2))
            .await
            .expect("daemon ready");
        let hub = crate::event_hub::AgentEventHub::new(AgentSnapshot::default());
        let shell = crate::shell::ShellState::new(
            crate::shell::TrayAvailability::Unavailable(
                fluxdown_protocol::TrayUnavailableReason::NotBuilt,
            ),
            daemon.clone(),
            hub.clone(),
        );
        (
            Arc::new(CaptureService::new(daemon, hub, shell)),
            requests,
            events,
            stop,
            server,
        )
    }

    #[tokio::test]
    async fn lost_confirmation_reply_finishes_capture_without_allowing_browser_fallback() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, _events, stop, server) = daemon_service().await;
            for (group_create, explicit_dir, expected_method) in [
                (false, false, fluxdown_protocol::method::DAEMON_TASK_CREATE),
                (false, true, fluxdown_protocol::method::DAEMON_TASK_CREATE),
                (true, true, fluxdown_protocol::method::DAEMON_GROUP_CREATE),
            ] {
                let mut request = get_capture();
                if !explicit_dir {
                    request.save_dir.clear();
                }
                let id = queued_capture(&capture, request).await;
                let worker = tokio::spawn({
                    let capture = Arc::clone(&capture);
                    let id = id.clone();
                    async move {
                        if group_create {
                            capture
                                .create_group(&id, group(), form(json!({ "url": "" })))
                                .await
                                .map(|_| Value::Null)
                        } else {
                            capture.resolve(&id, true, false, false, false, None).await
                        }
                    }
                });
                let (request, reply) = calls.recv().await.expect("create call");
                assert_eq!(request.method, expected_method);
                reply
                    .send(Err(RpcErrorData::new(
                        ApplicationErrorCode::Unavailable,
                        true,
                    )
                    .with_reason(fluxdown_protocol::ErrorReason::RpcReplyLost)))
                    .expect("send outcome");
                let result = worker.await.expect("join capture");
                if explicit_dir && !group_create {
                    assert_eq!(
                        result.expect("retained capture settled"),
                        json!({"accepted": true, "deliveryStatus": "uncertain"})
                    );
                } else {
                    assert!(matches!(
                        result,
                        Err(CaptureError::Daemon(error))
                            if error.reason == Some(fluxdown_protocol::ErrorReason::RpcReplyLost)
                    ));
                }
                assert_eq!(
                    capture.statuses(std::slice::from_ref(&id)).await[&id],
                    "uncertain"
                );
                assert!(matches!(
                    capture.resolve(&id, false, false, false, false, None).await,
                    Err(CaptureError::NotFound)
                ));
            }
            stop.send(()).expect("stop daemon");
            server.await.expect("join daemon");
        })
        .await
        .expect("confirmation outcome deadline");
    }

    #[tokio::test]
    async fn capture_notifications_preserve_single_intents_and_batch_boundaries() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, daemon_events, stop, server) = daemon_service().await;
            capture.events.publish(AgentEvent::PreferencesChanged(
                fluxdown_protocol::AgentPreferencesDto {
                    revision: 1,
                    values: [(SILENT_DOWNLOAD_PREF.to_owned(), json!(true))].into(),
                },
            ));
            let (mut events, _) = capture.events.subscribe_and_snapshot();
            for origin in [CaptureOrigin::SystemOpen, CaptureOrigin::External] {
                let single = {
                    let capture = Arc::clone(&capture);
                    tokio::spawn(async move { capture.submit(get_capture(), origin).await })
                };
                let (request, reply) = calls.recv().await.expect("single create");
                assert_eq!(
                    request.method,
                    fluxdown_protocol::method::DAEMON_TASK_CREATE
                );
                reply
                    .send(Ok(json!({ "taskId": "single", "created": true })))
                    .expect("created single");
                single
                    .await
                    .expect("single caller")
                    .expect("single capture");
                assert!(matches!(
                    &events.try_recv().expect("single notification").event,
                    ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) if *ids == ["single"]
                ));
            }

            for (origin, fail_second) in [
                (CaptureOrigin::SystemOpen, false),
                (CaptureOrigin::SystemOpen, true),
                (CaptureOrigin::External, false),
                (CaptureOrigin::External, true),
            ] {
                let batch = {
                    let capture = Arc::clone(&capture);
                    tokio::spawn(async move {
                        capture
                            .submit_with_receipt(vec![get_capture(), get_capture()], origin)
                            .await
                    })
                };
                let (request, reply) = calls.recv().await.expect("batch first create");
                assert_eq!(
                    request.method,
                    fluxdown_protocol::method::DAEMON_TASK_CREATE
                );
                reply
                    .send(Ok(json!({ "taskId": "first", "created": true })))
                    .expect("first created");
                let (request, reply) = calls.recv().await.expect("batch second create");
                assert_eq!(
                    request.method,
                    fluxdown_protocol::method::DAEMON_TASK_CREATE
                );
                if fail_second {
                    reply
                        .send(Err(RpcErrorData::new(
                            ApplicationErrorCode::InvalidArgument,
                            false,
                        )))
                        .expect("second rejected");
                    let super::CaptureSubmission::Quiet {
                        receipt,
                        error: Some(CaptureError::Daemon(_)),
                        ..
                    } = batch.await.expect("batch caller")
                    else {
                        panic!("expected a partial failure receipt");
                    };
                    assert_eq!(receipt.task_ids, [Some("first".to_owned()), None]);
                    assert_eq!(receipt.failed_count, 1);
                    assert!(matches!(
                        &events.try_recv().expect("partial batch notification").event,
                        ServiceEvent::Agent(AgentEvent::CaptureBatchTasksStarted(ids))
                            if *ids == ["first"]
                    ));
                } else {
                    reply
                        .send(Ok(json!({ "taskId": "second", "created": true })))
                        .expect("second created");
                    assert!(matches!(
                        batch.await.expect("batch caller"),
                        super::CaptureSubmission::Quiet { error: None, .. }
                    ));
                    assert!(matches!(
                        &events.try_recv().expect("batch notification").event,
                        ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids))
                            if *ids == ["first", "second"]
                    ));
                }
            }
            stop.send(()).expect("stop test daemon");
            drop(capture);
            drop(daemon_events);
            server.await.expect("daemon server");
        })
        .await
        .expect("capture notification lifecycle");
    }

    #[tokio::test]
    async fn silent_external_singleton_replays_task_window_intent_after_snapshot() {
        use fluxdown_protocol::method::{DAEMON_SELECTION_SUBSCRIBE, DAEMON_TASK_CREATE};

        tokio::time::timeout(Duration::from_secs(5), async {
            let (mut capture, mut calls, _daemon_events, stop, server) = daemon_service().await;
            let shell = crate::shell::ShellState::new(
                crate::shell::TrayAvailability::Unavailable(
                    fluxdown_protocol::TrayUnavailableReason::NoHost,
                ),
                Arc::clone(&capture.daemon),
                capture.events.clone(),
            );
            Arc::get_mut(&mut capture).expect("unshared service").shell = Arc::clone(&shell);
            capture.events.publish(AgentEvent::PreferencesChanged(
                fluxdown_protocol::AgentPreferencesDto {
                    revision: 1,
                    values: preferences(json!({
                        (SILENT_DOWNLOAD_PREF): true,
                        "desktop.progress_window": false,
                        "desktop.completion_window": true,
                    })),
                },
            ));

            // The UI has sent hello but has not subscribed to events or taken its snapshot.
            tokio::join!(shell.ui_connected(), async {
                let (request, reply) = calls.recv().await.expect("selection subscription");
                assert_eq!(request.method, DAEMON_SELECTION_SUBSCRIBE);
                reply.send(Ok(json!({"ok": true}))).expect("reply");
            });
            let (result, ()) = tokio::join!(
                capture.submit(get_capture(), CaptureOrigin::External),
                async {
                    let (request, reply) = calls.recv().await.expect("silent create");
                    assert_eq!(request.method, DAEMON_TASK_CREATE);
                    reply
                        .send(Ok(json!({"taskId": "external", "created": true})))
                        .expect("created task");
                },
            );
            result.expect("external capture");

            let (mut events, _) = capture.events.subscribe_and_snapshot();
            shell.ui_snapshot_ready();
            assert!(matches!(
                &events.try_recv().expect("late UI received the task intent").event,
                ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) if *ids == ["external"]
            ));

            stop.send(()).expect("stop test daemon");
            server.await.expect("daemon server");
        })
        .await
        .expect("external task-window replay deadline");
    }

    /// 系统打开的磁力 / `.torrent` 文件：仅「免打扰下载」与「跳过二次选择」同时开启才 `unattended`。
    #[tokio::test]
    async fn system_open_unattended_follows_skip_selection_preference() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let (capture, mut calls, daemon_events, stop, server) = daemon_service().await;
            for (index, (silent, skip, expected)) in [
                (true, true, true),
                (true, false, false),
                (false, true, false),
                (false, false, false),
            ]
            .into_iter()
            .enumerate()
            {
                let revision = index as u64 + 1;
                capture.events.publish(AgentEvent::PreferencesChanged(
                    fluxdown_protocol::AgentPreferencesDto {
                        revision,
                        values: [
                            (SILENT_DOWNLOAD_PREF.to_owned(), json!(silent)),
                            (super::SILENT_SKIP_SELECTION_PREF.to_owned(), json!(skip)),
                        ]
                        .into(),
                    },
                ));

                // `.torrent` 文件：RPC `silent:true` 也要受偏好门控。
                let torrent = {
                    let capture = Arc::clone(&capture);
                    tokio::spawn(async move {
                        capture
                            .create_torrent(
                                get_capture(),
                                "blob".to_owned(),
                                super::TorrentCreateOptions {
                                    unattended: true,
                                    queue_id: None,
                                    start_paused: false,
                                },
                                super::capture_deadline(),
                            )
                            .await
                    })
                };
                let (request, reply) = calls.recv().await.expect("torrent create");
                assert_eq!(
                    request
                        .params
                        .as_ref()
                        .and_then(|p| p["unattended"].as_bool()),
                    Some(expected),
                    "torrent file silent={silent} skip={skip}"
                );
                reply.send(Ok(json!({ "taskId": "t" }))).expect("reply");
                torrent.await.expect("torrent caller").expect("torrent");

                // 表单入口 `silent:false` 恒不 unattended。
                let form = {
                    let capture = Arc::clone(&capture);
                    tokio::spawn(async move {
                        capture
                            .create_torrent(
                                get_capture(),
                                "blob".to_owned(),
                                super::TorrentCreateOptions {
                                    unattended: false,
                                    queue_id: None,
                                    start_paused: false,
                                },
                                super::capture_deadline(),
                            )
                            .await
                    })
                };
                let (request, reply) = calls.recv().await.expect("form create");
                assert_eq!(
                    request
                        .params
                        .as_ref()
                        .and_then(|p| p["unattended"].as_bool()),
                    Some(false)
                );
                reply.send(Ok(json!({ "taskId": "f" }))).expect("reply");
                form.await.expect("form caller").expect("form");

                // 系统打开的链接：仅免打扰开启时直接建任务，二次选择取子开关。
                if silent {
                    let link = {
                        let capture = Arc::clone(&capture);
                        tokio::spawn(async move {
                            capture
                                .submit(get_capture(), CaptureOrigin::SystemOpen)
                                .await
                        })
                    };
                    let (request, reply) = calls.recv().await.expect("link create");
                    assert_eq!(
                        request
                            .params
                            .as_ref()
                            .and_then(|p| p["unattended"].as_bool()),
                        Some(skip),
                        "system open link skip={skip}"
                    );
                    reply.send(Ok(json!({ "taskId": "l" }))).expect("reply");
                    link.await.expect("link caller").expect("link");
                }
            }
            stop.send(()).expect("stop test daemon");
            drop(capture);
            drop(daemon_events);
            server.await.expect("daemon server");
        })
        .await
        .expect("unattended preference gating");
    }

    /// 页面脚本调用开始的任务：恰好一个才通知，新建与恢复各用各的事件；多个（含一建一恢复）不通知。
    #[tokio::test]
    async fn page_started_tasks_notify_only_a_single_start() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, _calls, daemon_events, stop, server) = daemon_service().await;
            let (mut events, _) = capture.events.subscribe_and_snapshot();
            let ids = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();

            capture.announce_page_started(&ids(&["new"]), &[], None);
            assert!(matches!(
                &events.try_recv().expect("created notification").event,
                ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) if *ids == ["new"]
            ));
            capture.announce_page_started(&[], &ids(&["old"]), None);
            assert!(matches!(
                &events.try_recv().expect("resumed notification").event,
                ServiceEvent::Agent(AgentEvent::CaptureTasksResumed(ids)) if *ids == ["old"]
            ));
            capture.announce_page_started(&ids(&["a"]), &ids(&["b"]), None);
            capture.announce_page_started(&ids(&["a", "b"]), &[], None);
            capture.announce_page_started(&[], &[], None);
            assert!(events.try_recv().is_err(), "multi-start must stay silent");

            stop.send(()).expect("stop test daemon");
            drop(capture);
            drop(daemon_events);
            server.await.expect("daemon server");
        })
        .await
        .expect("page start notification lifecycle");
    }

    #[tokio::test]
    async fn capture_preview_is_read_only_and_returns_metadata_without_request_secrets() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, daemon_events, stop, server) = daemon_service().await;
            let id = queued_capture(&capture, get_capture()).await;
            let previewing = {
                let capture = capture.clone();
                let id = id.clone();
                tokio::spawn(async move {
                    capture.preview(&id, form(json!({
                        "url": "https://changed.example/other",
                        "httpUser": "alice", "httpPassword": "secret",
                        "saveSiteAuth": true,
                    }))).await
                })
            };
            let (request, reply) = calls.recv().await.expect("preview request");
            assert_eq!(request.method, fluxdown_protocol::method::DAEMON_GROUP_RESOLVE_PREVIEW);
            let params: fluxdown_protocol::ResolvePreviewRequest =
                serde_json::from_value(request.params.expect("preview params")).expect("params");
            assert_eq!(params.url, captured().url);
            assert_eq!(params.cookies, "sid=1");
            assert_eq!(params.extra_headers["User-Agent"], "Browser/1");
            assert_eq!(params.extra_headers["Authorization"], "Basic YWxpY2U6c2VjcmV0");
            reply.send(Ok(json!({
                "name": "Manifest", "sourceUrl": "https://changed.example",
                "items": [{ "id": "opaque", "name": "safe.bin", "path": "", "size": 16, "variants": [] }],
                "cookies": "sid=1", "headers": params.extra_headers, "body": "k=v",
            }))).expect("respond preview");
            let preview = previewing.await.expect("preview caller").expect("preview");
            assert_eq!(preview.source_url, captured().url);
            assert_eq!(preview.items[0].id, "opaque");
            let wire = serde_json::to_string(&preview).expect("preview metadata");
            for secret in ["sid=1", "Browser/1", "YWxpY2U6c2VjcmV0", "k=v", "cookies", "headers", "body"] {
                assert!(!wire.contains(secret), "{secret}");
            }
            assert_eq!(capture.list().await[0].transaction_id, id);
            capture.resolve(&id, false, false, false, false, None).await.expect("still rejectable");
            assert!(calls.try_recv().is_err(), "preview did not create any task");
            stop.send(()).expect("stop test daemon");
            drop(capture);
            drop(daemon_events);
            server.await.expect("daemon server");
        }).await.expect("preview lifecycle");
    }

    #[tokio::test]
    async fn capture_group_retry_single_flight_and_ui_cancellation_preserve_single_consumption() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, daemon_events, stop, server) = daemon_service().await;
            let id = queued_capture(&capture, get_capture()).await;
            let create = |capture: Arc<CaptureService>, id: String| tokio::spawn(async move {
                capture.create_group(&id, group(), form(json!({ "url": "" }))).await
            });
            let failing = create(capture.clone(), id.clone());
            let (request, reply) = calls.recv().await.expect("first group request");
            assert_eq!(request.method, fluxdown_protocol::method::DAEMON_GROUP_CREATE);
            reply.send(Err(RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)))
                .expect("reject before creation");
            assert!(matches!(failing.await.expect("first caller"), Err(CaptureError::Daemon(_))));
            assert_eq!(capture.list().await[0].transaction_id, id);

            let creating = create(capture.clone(), id.clone());
            let (request, reply) = calls.recv().await.expect("retry group request");
            assert_eq!(request.method, fluxdown_protocol::method::DAEMON_GROUP_CREATE);
            for accepted in [false, true] {
                assert!(matches!(
                    capture.resolve(&id, accepted, false, false, false, Some(form(json!({ "url": "" })))).await,
                    Err(CaptureError::Busy)
                ));
            }
            assert!(matches!(
                capture.create_group(&id, group(), form(json!({ "url": "" }))).await,
                Err(CaptureError::Busy)
            ));
            creating.abort();
            assert!(creating.await.expect_err("UI caller cancelled").is_cancelled());
            assert!(matches!(
                capture.create_group(&id, group(), form(json!({ "url": "" }))).await,
                Err(CaptureError::Busy)
            ), "dropping the UI future must not release the running creation");
            let (mut events, _) = capture.events.subscribe_and_snapshot();
            reply.send(Ok(json!({ "groupId": "created-group" }))).expect("create group");
            let event = events.recv().await.expect("consumption published");
            assert!(matches!(
                &event.event,
                ServiceEvent::Agent(AgentEvent::PendingCapturesChanged(pending)) if pending.is_empty()
            ));
            assert!(capture.list().await.is_empty());
            assert!(matches!(
                capture.create_group(&id, group(), form(json!({ "url": "" }))).await,
                Err(CaptureError::NotFound)
            ));
            assert!(matches!(
                capture.resolve(&id, true, false, false, false, None).await,
                Err(CaptureError::NotFound)
            ));
            assert!(calls.try_recv().is_err(), "no duplicate group or ordinary task");
            stop.send(()).expect("stop test daemon");
            drop(capture);
            drop(daemon_events);
            server.await.expect("daemon server");
        }).await.expect("group lifecycle");
    }

    #[tokio::test]
    async fn capture_group_saves_credentials_for_original_site_without_revoking_success() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (capture, mut calls, daemon_events, stop, server) = daemon_service().await;
            let id = queued_capture(&capture, get_capture()).await;
            let creating =
                {
                    let capture = capture.clone();
                    tokio::spawn(async move {
                        capture.create_group(&id, group(), form(json!({
                        "url": "https://changed.example/other",
                        "httpUser": "alice", "httpPassword": "secret", "saveSiteAuth": true,
                    }))).await
                    })
                };
            let (request, reply) = calls.recv().await.expect("group create");
            assert_eq!(
                request.method,
                fluxdown_protocol::method::DAEMON_GROUP_CREATE
            );
            reply
                .send(Ok(json!({ "groupId": "saved-group" })))
                .expect("create success");
            let (request, reply) = calls.recv().await.expect("site authentication save");
            assert_eq!(
                request.method,
                fluxdown_protocol::method::DAEMON_SITE_AUTH_SAVE
            );
            let saved: fluxdown_protocol::SiteAuthSaveRequest =
                serde_json::from_value(request.params.expect("save params")).expect("credentials");
            assert_eq!(saved.site, captured().url);
            assert_eq!(saved.user, "alice");
            assert_eq!(saved.pass, "secret");
            assert!(
                capture.list().await.is_empty(),
                "group already consumed the transaction"
            );
            reply
                .send(Err(RpcErrorData::new(
                    ApplicationErrorCode::Unavailable,
                    true,
                )))
                .expect("save failure");
            let created = creating
                .await
                .expect("caller")
                .expect("group remains successful");
            assert_eq!(created.group_id, "saved-group");
            assert!(
                calls.try_recv().is_err(),
                "save failure does not retry group creation"
            );
            stop.send(()).expect("stop test daemon");
            drop(capture);
            drop(daemon_events);
            server.await.expect("daemon server");
        })
        .await
        .expect("credential save lifecycle");
    }

    #[test]
    fn pending_summary_exposes_header_names_but_no_secret_values() {
        let dto = pending_capture_dto(&captured());
        assert_eq!(dto.header_names, ["Accept", "Authorization", "User-Agent"]);
        assert!(dto.has_cookies);
        assert!(dto.has_authorization());
        assert_eq!(dto.file_size, 0);
        let wire = serde_json::to_string(&dto).expect("serialize summary");
        assert!(!wire.contains("sid=1"));
        assert!(!wire.contains("YTpi"));
    }

    #[test]
    fn playlist_mime_alone_preserves_file_download_even_after_rename() {
        for mime in [
            "audio/x-mpegurl",
            "audio/mpegurl",
            "application/x-mpegurl",
            "Application/Vnd.Apple.MpegURL; charset=utf-8",
        ] {
            let request: DownloadRequest = serde_json::from_value(json!({
                "url": "https://radio.example/export?id=123",
                "filename": "stations.m3u",
                "mimeType": mime,
                "fileSize": 20487
            }))
            .unwrap();
            assert_eq!(pending_capture_dto(&request).file_size, 20487);
            for spec in [
                captured_create_request(request.clone()),
                merge_confirmed_request(
                    request,
                    form(json!({"url": "", "fileName": "music.mp4"})),
                    true,
                ),
            ] {
                assert!(!spec.hints.hls);
                assert_eq!(spec.hints.file_size, Some(20487));
            }
        }
    }

    #[test]
    fn captured_hls_preserves_signed_url_and_ignores_playlist_size() {
        let request = DownloadRequest {
            url: "https://cdn.test/encfile?sign=a%2Fb".into(),
            filename: "clip.mp4".into(),
            mime_type: Some("application/octet-stream".into()),
            hls_hint: true,
            file_size: Some(20487),
            method: None,
            body: None,
            audio_url: None,
            ..captured()
        };
        assert_eq!(pending_capture_dto(&request).file_size, 0);
        for spec in [
            captured_create_request(request.clone()),
            merge_confirmed_request(
                request.clone(),
                form(json!({"url": "", "fileName": "movie.mp4"})),
                true,
            ),
        ] {
            assert!(spec.hints.hls);
            assert_eq!(spec.request.url, request.url);
            assert_eq!(spec.hints.file_size, None);
        }
        for other in [
            DownloadRequest {
                hls_hint: false,
                ..request.clone()
            },
            DownloadRequest {
                method: Some("POST".into()),
                ..request.clone()
            },
            DownloadRequest {
                body: captured().body,
                ..request.clone()
            },
            DownloadRequest {
                audio_url: captured().audio_url,
                ..request
            },
        ] {
            let spec = captured_create_request(other);
            assert!(!spec.hints.hls);
            assert_eq!(spec.hints.file_size, Some(20487));
        }
    }

    #[test]
    fn pending_summary_distinguishes_plain_get_from_other_requests() {
        let mut request = DownloadRequest {
            referrer: String::new(),
            cookies: String::new(),
            headers: None,
            ..get_capture()
        };
        assert!(pending_capture_dto(&request).plain_get);
        request.method = Some("POST".into());
        assert!(!pending_capture_dto(&request).plain_get);
        request.method = Some("get".into());
        assert!(pending_capture_dto(&request).plain_get);
        request.body = Some(RequestBody::Urlencoded {
            raw: "secret=hidden".into(),
        });
        let summary = pending_capture_dto(&request);
        assert!(!summary.plain_get);
        assert!(
            !serde_json::to_string(&summary)
                .unwrap()
                .contains("secret=hidden")
        );
        request.body = None;
        request.headers = Some(HashMap::from([("Cookie".into(), String::new())]));
        assert!(!pending_capture_dto(&request).plain_get);
    }

    #[test]
    fn pending_summary_keeps_browser_title_and_link_separate_from_server_name() {
        let request = DownloadRequest {
            name_hints: Some(fluxdown_protocol::CaptureNameHints {
                page_title: Some(format!("  {}  ", "公".repeat(300))),
                link_text: Some("  Notice\u{0000}.pdf  ".into()),
            }),
            ..captured()
        };
        let public = pending_capture_dto(&request);
        assert_eq!(public.file_name, "a.bin");
        let hints = public.name_hints.expect("browser candidates");
        assert_eq!(hints.link_text.as_deref(), Some("Notice.pdf"));
        assert_eq!(
            hints.page_title.as_deref().expect("title").chars().count(),
            254
        );
        assert_eq!(captured_create_request(request).request.file_name, "a.bin");
    }

    #[test]
    fn declared_file_size_becomes_a_create_hint_only_when_positive() {
        let with_size = |size: Option<i64>| DownloadRequest {
            file_size: size,
            ..captured()
        };
        assert_eq!(
            captured_create_request(with_size(Some(4096)))
                .hints
                .file_size,
            Some(4096)
        );
        // 未知（-1 / 0 / 缺省）不提示，daemon 照常探测。
        for size in [Some(-1), Some(0), None] {
            assert_eq!(
                captured_create_request(with_size(size)).hints.file_size,
                None
            );
        }
        // 表单确认沿用捕获方声明的大小。
        let merged =
            merge_confirmed_request(with_size(Some(4096)), form(json!({ "url": "" })), false);
        assert_eq!(merged.hints.file_size, Some(4096));
        let merged = merge_confirmed_request(with_size(None), form(json!({ "url": "" })), false);
        assert_eq!(merged.hints.file_size, None);
    }

    #[test]
    fn renamed_form_carries_captured_name_as_extension_hint() {
        let renamed = merge_confirmed_request(
            captured(),
            form(json!({ "url": "", "fileName": "123" })),
            false,
        );
        assert_eq!(renamed.request.file_name, "123");
        assert_eq!(renamed.name_hint.as_deref(), Some("a.bin"));
        assert!(!renamed.name_is_hint);
        // 表单未改名：沿用捕获名本身，无需参照。
        let kept = merge_confirmed_request(captured(), form(json!({ "url": "" })), false);
        assert_eq!(kept.request.file_name, "a.bin");
        assert_eq!(kept.name_hint, None);
        assert!(kept.name_is_hint);
        let echoed = merge_confirmed_request(
            captured(),
            form(json!({ "url": "", "fileName": "a.bin" })),
            false,
        );
        assert!(
            echoed.name_is_hint,
            "a client echo of the browser name is not a rename"
        );
        let chosen = merge_confirmed_request(
            captured(),
            form(json!({ "url": "", "fileName": "a.bin" })),
            true,
        );
        assert_eq!(chosen.request.file_name, "a.bin");
        assert!(!chosen.name_is_hint);
    }

    #[test]
    fn blank_form_keeps_captured_context_and_form_choices() {
        let merged = merge_confirmed_request(
            captured(),
            form(json!({
                "url": "https://evil.example/other",
                "queueId": "later",
                "segments": 8,
                "startPaused": true,
            })),
            false,
        )
        .request;
        assert_eq!(merged.url, "https://example.com/a.bin");
        assert_eq!(merged.file_name, "a.bin");
        assert_eq!(merged.save_dir, "/captured");
        assert_eq!(merged.cookies, "sid=1");
        assert_eq!(merged.referrer, "https://example.com/page");
        assert_eq!(merged.method.as_deref(), Some("POST"));
        assert!(matches!(merged.body, Some(RequestBody::Urlencoded { .. })));
        assert_eq!(
            merged.audio_url.as_deref(),
            Some("https://example.com/a.m4a")
        );
        assert_eq!(merged.queue_id, "later");
        assert_eq!(merged.segments, 8);
        assert!(merged.start_paused);
        let headers = merged.headers.expect("captured headers kept");
        assert_eq!(
            headers.get("User-Agent").map(String::as_str),
            Some("Browser/1")
        );
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Basic YTpi")
        );
    }

    #[test]
    fn form_values_override_captured_context_case_insensitively() {
        let merged = merge_confirmed_request(
            captured(),
            form(json!({
                "url": "https://example.com/a.bin",
                "fileName": "renamed.bin",
                "saveDir": "/chosen",
                "cookies": "sid=2",
                "userAgent": "Custom/2",
                "headers": { "accept": "application/octet-stream", "X-Extra": "1" },
                "httpUser": "alice",
                "httpPassword": "secret",
                "saveSiteAuth": true,
            })),
            false,
        )
        .request;
        assert_eq!(merged.file_name, "renamed.bin");
        assert_eq!(merged.save_dir, "/chosen");
        assert_eq!(merged.cookies, "sid=2");
        assert_eq!(merged.user_agent, "Custom/2");
        assert_eq!(merged.http_user, "alice");
        assert!(merged.save_site_auth);
        let headers = merged.headers.expect("merged headers");
        assert!(
            !headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("user-agent")),
            "form UA replaces captured User-Agent header"
        );
        assert!(!headers.contains_key("Accept"));
        assert_eq!(
            headers.get("accept").map(String::as_str),
            Some("application/octet-stream")
        );
        assert_eq!(headers.get("X-Extra").map(String::as_str), Some("1"));
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Basic YTpi")
        );
    }

    fn captured_with_referer_header() -> DownloadRequest {
        let mut request = get_capture();
        request
            .headers
            .get_or_insert_default()
            .insert("referer".to_owned(), "https://example.com/root/".to_owned());
        request
    }

    fn referer_header(headers: &Option<HashMap<String, String>>) -> Option<&str> {
        headers
            .as_ref()?
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("referer"))
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn edited_referrer_replaces_captured_referer_header() {
        let merged = merge_confirmed_request(
            captured_with_referer_header(),
            form(json!({ "url": "", "referrer": "https://edited.example/other" })),
            false,
        )
        .request;
        assert_eq!(merged.referrer, "https://edited.example/other");
        assert_eq!(referer_header(&merged.headers), None);
        // 表单自带 Referer 头仍按同名覆盖规则保留。
        let merged = merge_confirmed_request(
            captured_with_referer_header(),
            form(json!({
                "url": "",
                "referrer": "https://edited.example/other",
                "headers": { "Referer": "https://explicit.example/" },
            })),
            false,
        )
        .request;
        assert_eq!(
            referer_header(&merged.headers),
            Some("https://explicit.example/")
        );
    }

    #[test]
    fn unchanged_or_blank_referrer_keeps_captured_referer_header() {
        for referrer in [
            "",
            "  ",
            "https://example.com/page",
            " https://example.com/page ",
        ] {
            let merged = merge_confirmed_request(
                captured_with_referer_header(),
                form(json!({ "url": "", "referrer": referrer })),
                false,
            )
            .request;
            assert_eq!(
                referer_header(&merged.headers),
                Some("https://example.com/root/"),
                "{referrer:?}"
            );
        }
    }

    #[test]
    fn group_edited_referrer_replaces_captured_referer_header() {
        let context = form(json!({ "url": "" }));
        let mut edited = group();
        edited.referrer = "https://edited.example/other".to_owned();
        let merged = merge_group_request(captured_with_referer_header(), edited, &context)
            .expect("merge edited group");
        assert_eq!(merged.referrer, "https://edited.example/other");
        assert!(
            !merged
                .extra_headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("referer"))
        );
        for referrer in ["", "https://example.com/page"] {
            let mut kept = group();
            kept.referrer = referrer.to_owned();
            let merged = merge_group_request(captured_with_referer_header(), kept, &context)
                .expect("merge kept group");
            assert_eq!(
                merged
                    .extra_headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("referer"))
                    .map(|(_, value)| value.as_str()),
                Some("https://example.com/root/"),
                "{referrer:?}"
            );
        }
    }

    /// 读到请求头结束与整个请求体为止，返回头部文本（小写化便于断言）。
    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut received = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let read = stream.read(&mut chunk).await.expect("read request");
            assert!(read > 0, "client closed before finishing the request");
            received.extend_from_slice(&chunk[..read]);
            let Some(head_end) = received.windows(4).position(|window| window == b"\r\n\r\n")
            else {
                continue;
            };
            let head = String::from_utf8_lossy(&received[..head_end]).to_ascii_lowercase();
            let body_len = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if received.len() >= head_end + 4 + body_len {
                return head;
            }
        }
    }

    #[tokio::test]
    async fn blob_upload_needs_a_daemon_session_and_authenticates_with_its_credential() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake daemon");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let head = read_http_request(&mut stream).await;
            let body = br#"{"blobId":"blob-1"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("respond");
            stream.write_all(body).await.expect("respond body");
            head
        });
        let rpc_url = format!("ws://{address}/rpc");
        let config = crate::daemon_client::DaemonClientConfig::new(
            rpc_url.clone(),
            "long-lived-daemon-token",
        );
        let client = super::DaemonBlobClient::new(&config).expect("blob client");

        // 还没有已认证会话：不发任何请求（服务端尚未被连接），更不会退回长期 token。
        let error = client
            .upload(super::BlobKind::Torrent, vec![1, 2, 3])
            .await
            .expect_err("no session yet");
        assert!(matches!(error, super::BlobError::Status(503)), "{error}");
        assert!(!server.is_finished());

        config.http_session().install(
            crate::daemon_client::DaemonHttpAccess::from_rpc_url(
                &rpc_url,
                "session-credential".to_owned(),
            )
            .expect("session access"),
        );
        let blob_id = client
            .upload(super::BlobKind::Torrent, vec![1, 2, 3])
            .await
            .expect("upload with session credential");
        assert_eq!(blob_id, "blob-1");
        let head = server.await.expect("server");
        assert!(
            head.contains("authorization: bearer session-credential"),
            "{head}"
        );
        assert!(!head.contains("long-lived-daemon-token"), "{head}");
    }
}
