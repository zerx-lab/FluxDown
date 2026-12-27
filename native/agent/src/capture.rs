//! 浏览器/NMH 捕获确认事务：内存有界、单次消费且不持久化敏感请求上下文。
//!
//! Cookie / 请求头 / 请求体只留在事务里；官方 UI 只拿到 [`PendingCaptureDto`] 摘要，
//! 确认时提交表单产出的 [`CreateTaskRequest`]，由 [`merge_confirmed_request`] 以捕获原请求为底合并。

#[cfg(test)]
pub(crate) mod tests;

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

    /// daemon 对应端点的请求体上限（`fluxdown_daemon::http` 的 `REQUEST_BODY_LIMIT` /
    /// `PLUGIN_BLOB_LIMIT`）。
    pub(crate) const fn max_bytes(self) -> usize {
        match self {
            Self::Torrent => 4 * 1024 * 1024,
            Self::Plugin => 10 * 1024 * 1024,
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
