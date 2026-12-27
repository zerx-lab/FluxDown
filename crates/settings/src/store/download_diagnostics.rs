//! Session-bound, passive snapshots and individually confirmed host probes.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime};

use fluxdown_protocol::{
    AgentEvent, ApplicationErrorCode, DaemonEvent, ErrorReason, QueueDto, QueuePositionDto,
    RpcErrorData, TaskDto, WsServerMsg,
    download_diagnostics::{Finding, Plan, Report},
    event::DaemonSnapshot,
    method,
};
use gpui::{Context, EventEmitter};
use serde_json::json;

use super::{DOCTOR_REPAIR_OUTCOME, SettingsStore};

pub(crate) mod guidance;

const PAGE_SIZE: usize = 12;
const SAMPLE_AGE: Duration = Duration::from_secs(30);

/// Bind a rendered shortcut to the task instance and report that offered it.
#[derive(Clone)]
pub(crate) struct NavigationRequest {
    action: &'static str,
    session: u64,
    generation: u64,
    report: String,
    task: String,
    created: String,
}

pub(crate) struct ProxyRequest(NavigationRequest);

impl EventEmitter<ProxyRequest> for SettingsStore {}

#[derive(Clone, Debug)]
pub struct DownloadDiagnosticsAction {
    pub task_id: String,
    pub action: String,
}

impl EventEmitter<DownloadDiagnosticsAction> for SettingsStore {}
impl EventEmitter<crate::SettingsTarget> for SettingsStore {}

pub(super) fn game_limit(mode: &fluxdown_protocol::GameModeStatusDto) -> u64 {
    if mode.active {
        mode.effective_download_limit_bytes
    } else {
        0
    }
}

// A removal delta carries only IDs. Keep the same compact order keys as the
// downloads view, including while closed; only rank-sensitive reports need a scan.
#[derive(Default)]
pub(super) struct QueueOrder {
    download_policy_epoch: u64,
    default_save_dir: String,
    keys: HashMap<String, i64>,
    loading: bool,
    // task.get only returns scheduling metadata. Track active tasks even while
    // closed so a late runtime frame cannot restore a paused or failed binding.
    limiters: HashMap<String, Option<String>>,
    // Resolution events carry only a request ID, even when the panel was closed at creation.
    selections: HashMap<String, String>,
}

impl QueueOrder {
    pub(super) fn replace(&mut self, snapshot: &DaemonSnapshot) {
        self.download_policy_epoch = snapshot.runtime_stats.download_policy_epoch;
        self.default_save_dir
            .clone_from(&snapshot.runtime_stats.save_dir);
        self.load(&snapshot.queue_positions);
        self.loading = snapshot.queue_total.is_some();
        self.selections.clear();
        self.selections.extend(
            snapshot
                .pending_selections
                .iter()
                .map(|request| (request.request_id.clone(), request.task_id.clone())),
        );
        self.limiters.clear();
        for task in &snapshot.tasks {
            if matches!(task.status, 1 | 5) {
                let binding = snapshot
                    .task_runtime
                    .get(&task.task_id)
                    .filter(|runtime| runtime.task_id == task.task_id)
                    .and_then(|runtime| runtime.diagnostic_limiter_queue_id.clone());
                self.limiters.insert(task.task_id.clone(), binding);
            }
        }
    }

    fn settle_limiter(&mut self, id: &str, status: i32) {
        if !matches!(status, 1 | 5) {
            self.limiters.remove(id);
        } else if !self.limiters.contains_key(id) {
            self.limiters.insert(id.to_owned(), None);
        }
    }

    fn load(&mut self, positions: &[QueuePositionDto]) {
        self.loading = false;
        self.keys.clear();
        self.keys.extend(
            positions
                .iter()
                .filter(|entry| entry.position > 0)
                .map(|entry| (entry.task_id.clone(), entry.order)),
        );
    }

    fn rank(&self, task: &str) -> Option<usize> {
        let key = self.keys.get(task)?;
        Some(1 + self.keys.values().filter(|other| *other < key).count())
    }

    fn update(&mut self, event: &DaemonEvent, diagnostics: &Diagnostics) -> bool {
        match event {
            DaemonEvent::RuntimeStatsChanged(stats) => {
                let policy_changed = self.download_policy_epoch != stats.download_policy_epoch;
                self.download_policy_epoch = stats.download_policy_epoch;
                let directory_changed = self.default_save_dir != stats.save_dir;
                if directory_changed {
                    self.default_save_dir.clone_from(&stats.save_dir);
                }
                policy_changed || (directory_changed && diagnostics.task_id.is_none())
            }
            DaemonEvent::SelectionPending(request) => {
                self.selections
                    .insert(request.request_id.clone(), request.task_id.clone());
                diagnostics.task_id.as_ref() == Some(&request.task_id)
            }
            DaemonEvent::SelectionResolved { request_id } => self
                .selections
                .remove(request_id)
                .is_some_and(|owner| diagnostics.task_id.as_ref() == Some(&owner)),
            DaemonEvent::TaskRuntimeChanged(runtime) => {
                let id = &runtime.task_id;
                let Some(previous) = self.limiters.get_mut(id) else {
                    return false;
                };
                let binding = &runtime.diagnostic_limiter_queue_id;
                if previous == binding {
                    return false;
                }
                let owner = diagnostics.queue_id.as_deref();
                let changed = diagnostics.task_id.as_ref() == Some(id)
                    && diagnostics.progress.is_none_or(|(status, _)| status == 1)
                    && previous.as_deref().or(owner) != binding.as_deref().or(owner);
                previous.clone_from(binding);
                changed
            }
            DaemonEvent::TaskDeleted { task_id } => {
                self.limiters.remove(task_id);
                false
            }
            DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id, status, ..
            }) => {
                self.settle_limiter(task_id, *status);
                false
            }
            DaemonEvent::TasksDeleted { task_ids } => {
                for id in task_ids {
                    self.limiters.remove(id);
                }
                false
            }
            DaemonEvent::TaskChanged(task) => {
                self.settle_limiter(&task.task_id, task.status);
                false
            }
            DaemonEvent::TasksChanged(tasks) => {
                for task in tasks {
                    self.settle_limiter(&task.task_id, task.status);
                }
                false
            }
            DaemonEvent::Engine(WsServerMsg::TasksSnapshot { tasks }) => {
                let mut old = std::mem::take(&mut self.limiters);
                for task in tasks.iter().filter(|task| matches!(task.status, 1 | 5)) {
                    let (id, binding) = old
                        .remove_entry(&task.task_id)
                        .unwrap_or_else(|| (task.task_id.clone(), None));
                    self.limiters.insert(id, binding);
                }
                false
            }
            DaemonEvent::TablesReloading { queue: Some(_), .. } => {
                self.loading = true;
                self.keys.clear();
                false
            }
            DaemonEvent::Engine(WsServerMsg::QueuePositionsChanged { positions }) => {
                let task = diagnostics.ranked_task();
                let previous = task.and_then(|id| self.rank(id));
                self.load(positions);
                previous != task.and_then(|id| self.rank(id))
            }
            DaemonEvent::Engine(WsServerMsg::QueueOrderChanged { removed, added })
                if !self.loading =>
            {
                let task = diagnostics.ranked_task();
                let target = task.and_then(|id| self.keys.get(id)).copied();
                // For a stationary target only crossings of its key can change
                // rank. Scan the table only if the target itself is reordered.
                let moved = task.is_some_and(|id| {
                    removed.iter().any(|item| item == id)
                        || added.iter().any(|entry| entry.task_id == id)
                });
                let previous = task.filter(|_| moved).and_then(|id| self.rank(id));
                let before = |key: Option<i64>| {
                    i64::from(matches!((key, target), (Some(k), Some(t)) if k < t))
                };
                let mut delta = 0;
                for id in removed {
                    delta -= before(self.keys.remove(id));
                }
                for entry in added {
                    let old = if let Some(key) = self.keys.get_mut(&entry.task_id) {
                        Some(std::mem::replace(key, entry.order))
                    } else {
                        self.keys.insert(entry.task_id.clone(), entry.order)
                    };
                    delta += before(Some(entry.order)) - before(old);
                }
                if moved {
                    previous != task.and_then(|id| self.rank(id))
                } else {
                    delta != 0
                }
            }
            _ => false,
        }
    }
}

fn queue_counts(queues: &[QueueDto]) -> [usize; 3] {
    let mut counts = [0; 3];
    for q in queues {
        counts[0] += usize::from(!q.is_running);
        counts[1] += usize::from(q.speed_limit_kbps > 0);
        counts[2] += usize::from(q.schedule_enabled);
    }
    counts
}

fn queue_policy(
    queues: &[QueueDto],
    owner: &str,
    bound: &str,
) -> (Option<(bool, bool, i32)>, Option<i64>) {
    let find = |id: &str| {
        if id.is_empty() {
            return None;
        }
        queues.iter().find(|q| q.queue_id == id)
    };
    let schedule = find(owner);
    let limiter = if bound == owner {
        schedule
    } else {
        find(bound)
    };
    (
        schedule.map(|q| (q.is_running, q.schedule_enabled, q.max_concurrent)),
        limiter.map(|q| q.speed_limit_kbps),
    )
}

#[cfg(target_os = "macos")]
pub(crate) struct RssOrigin {
    pub current: gpui::Entity<bool>,
    pub created: String,
    pub _observer: gpui::Subscription,
}

#[derive(Default)]
pub(crate) struct Diagnostics {
    #[cfg(target_os = "macos")]
    pub rss: Option<RssOrigin>,
    pub visible: bool,
    pub session: u64,
    pub generation: u64,
    pub task_id: Option<String>,
    pub selected: Option<TaskLabel>,
    pub report: Option<Report>,
    pub captured: String,
    pub busy: bool,
    pub notice: Option<&'static str>,
    pub plan: Option<Plan>,
    pub running: bool,
    pub checks: Vec<String>,
    received: Option<SystemTime>,
    sample_timer: Option<gpui::Task<()>>,
    expired: bool,
    pub show_details: bool,
    pub preview: bool,
    pub picker: bool,
    pub listing: bool,
    pub choices: Vec<TaskLabel>,
    pub next: Option<String>,
    pub query: String,
    pub exporting: bool,
    started: Option<Instant>,
    progress: Option<(i32, i32)>,
    directory: String,
    queue_id: Option<String>,
    previous_issue: Option<Finding>,
}

pub(crate) struct TaskLabel {
    pub id: String,
    pub name: String,
    pub status: i32,
    pub created: String,
}

impl From<TaskDto> for TaskLabel {
    fn from(task: TaskDto) -> Self {
        Self {
            id: task.task_id,
            name: task.file_name,
            status: task.status,
            created: task.created_at,
        }
    }
}

impl Diagnostics {
    fn sample_remaining(&self, now: SystemTime) -> Duration {
        self.received
            .and_then(|received| now.duration_since(received).ok())
            .map_or(Duration::ZERO, |age| SAMPLE_AGE.saturating_sub(age))
    }

    pub(crate) fn guide<'a>(&self, report: &'a Report) -> guidance::Guide<'a> {
        let expired = self.expired || self.sample_remaining(SystemTime::now()).is_zero();
        guidance::Guide::new(&report.findings, report.task_id.is_some(), expired)
    }

    fn arm_expiry(&mut self, received: SystemTime, cx: &mut Context<SettingsStore>) {
        let Some(report) = &self.report else {
            return;
        };
        self.received = Some(received);
        self.captured = chrono::DateTime::<chrono::Local>::from(received)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        if !self.guide(report).expires {
            return;
        }
        let wait = self.sample_remaining(SystemTime::now());
        let generation = self.generation;
        self.sample_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let Ok(()) = this.update(cx, |store, cx| {
                let d = &mut store.download_diag;
                if d.generation == generation && d.report.is_some() {
                    d.expired = true;
                    cx.notify();
                }
            }) else {
                return;
            };
        }));
    }

    #[cfg(target_os = "macos")]
    fn invalidate_rss(&mut self, cx: &mut Context<SettingsStore>) {
        if let Some(origin) = &self.rss {
            origin.current.update(cx, |valid, cx| {
                *valid = false;
                cx.notify();
            });
            self.generation = self.generation.wrapping_add(1);
            self.selected = None;
            self.revoke();
        }
    }

    fn revoke(&mut self) {
        self.report = None;
        self.previous_issue = None;
        self.sample_timer = None;
        self.received = None;
        self.expired = false;
        self.show_details = false;
        self.preview = false;
        self.exporting = false;
        self.checks.clear();
    }

    fn accept(&mut self, generation: u64, mut report: Report) {
        if self.generation != generation || !self.visible {
            return;
        }
        self.busy = false;
        let directory_probe = self.plan.take().filter(|plan| plan.checks == ["directory"]);
        if report.task_id != self.task_id || report.report_id.is_empty() {
            self.revoke();
            self.notice = Some("downloadDiagUnknown");
            return;
        }
        if let Some(missing) = report
            .findings
            .iter()
            .find(|item| item.code == "taskMissing")
        {
            self.revoke();
            self.selected = None;
            self.notice = Some(if self.task_id.is_some() && guidance::valid(missing) {
                "diagPcMissing"
            } else {
                "downloadDiagUnknown"
            });
            return;
        }
        // A normal passive snapshot cannot prove that a write failure went away.
        // Keep that question open until a separately confirmed write check returns.
        self.remember_issue();
        // Environment snapshots have no task metadata. Only the confirmed plan
        // identifies the directory whose write result we are comparing.
        if let Some(plan) = &directory_probe {
            self.change_directory(&plan.target);
        }
        self.notice = self.previous_issue.take().map(|issue| {
            if report.findings.iter().any(|f| {
                f.code == issue.code
                    && guidance::valid(f)
                    && guidance::valid(&issue)
                    && matches!(f.level.as_str(), "warning" | "error")
                    && (issue.code != "httpStatus"
                        || (matches!(issue.value, Some(400..=599)) && f.value == issue.value))
            }) {
                "diagPcStill"
            } else if issue.code == "httpStatus" {
                "diagPcUnverified"
            } else if issue.code == "directoryFailed" {
                if directory_probe.is_some()
                    && guidance::valid(&issue)
                    && report
                        .findings
                        .iter()
                        .any(|f| f.code == "directoryOk" && guidance::valid(f))
                {
                    "diagPcResolved"
                } else {
                    self.previous_issue = Some(issue);
                    "diagPcUnverified"
                }
            } else {
                "diagPcUnverified"
            }
        });
        report.summary = match fluxdown_ui_i18n::I18nCatalog::load_embedded() {
            Ok(catalog) => crate::sections::doctor::summary(&report, &catalog.translator("en")),
            Err(_) => String::new(),
        };
        self.report = Some(report);
        self.preview = false;
        self.checks.clear();
    }

    fn remember_issue(&mut self) {
        self.received = None;
        self.sample_timer = None;
        self.expired = false;
        self.show_details = false;
        if let Some(report) = self.report.take()
            && self.previous_issue.is_none()
        {
            self.previous_issue = report
                .findings
                .into_iter()
                .find(|f| matches!(f.level.as_str(), "warning" | "error"));
        }
    }

    fn reject_plan(&mut self, error: Option<&RpcErrorData>) {
        let inaccessible = self.checks == ["directory"]
            && error.is_some_and(|error| {
                error.code == ApplicationErrorCode::Unavailable
                    && error.reason == Some(ErrorReason::SaveDirUnavailable)
            });
        self.revoke();
        self.notice = Some(if inaccessible {
            "diagDirectoryUnavailable"
        } else {
            "diagPcPlanFailed"
        });
    }

    fn valid_plan(&self, plan: &Plan) -> bool {
        !plan.target.trim().is_empty()
            && !plan.ticket.is_empty()
            && !self.checks.is_empty()
            && plan.checks == self.checks
            && self.checks.iter().all(|check| {
                matches!(check.as_str(), "directory" | "current" | "direct")
                    && self
                        .report
                        .as_ref()
                        .is_some_and(|r| r.checks.contains(check))
            })
    }

    fn change_directory(&mut self, directory: &str) {
        if directory.is_empty() || self.directory == directory {
            return;
        }
        if self
            .previous_issue
            .as_ref()
            .is_some_and(|f| matches!(f.code.as_str(), "directoryFailed" | "directoryCleanup"))
        {
            self.previous_issue = None;
        }
        directory.clone_into(&mut self.directory);
    }

    fn ranked_task(&self) -> Option<&str> {
        self.task_id.as_deref().filter(|_| {
            self.report.as_ref().is_none_or(|report| {
                report
                    .findings
                    .iter()
                    .any(|f| matches!(f.code.as_str(), "queuePosition" | "queued"))
            })
        })
    }

    fn changed(&mut self, event: &DaemonEvent, queues: &[QueueDto], order: &QueueOrder) -> bool {
        let id = self.task_id.as_deref();
        match event {
            DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id,
                status,
                seeding_status,
                save_dir,
                ..
            }) if Some(task_id.as_str()) == id => {
                let progress = (*status, *seeding_status);
                let changed = self.progress.replace(progress) != Some(progress);
                if !save_dir.is_empty() && self.directory != *save_dir {
                    self.remember_issue();
                    self.change_directory(save_dir);
                    return true;
                }
                changed
            }
            DaemonEvent::Engine(WsServerMsg::FileMissingChanged { updates }) => {
                updates.iter().any(|item| Some(item.task_id.as_str()) == id)
            }
            DaemonEvent::Engine(WsServerMsg::PluginHookActivity { task_id, .. }) => {
                Some(task_id.as_str()) == id
            }
            DaemonEvent::Engine(WsServerMsg::TaskRouteChanged { task_id, .. }) => {
                Some(task_id.as_str()) == id
            }
            DaemonEvent::Engine(WsServerMsg::TaskQueueChanged { task_id, queue_id })
                if Some(task_id.as_str()) == id && self.queue_id.as_ref() != Some(queue_id) =>
            {
                self.queue_id = Some(queue_id.clone());
                true
            }
            DaemonEvent::QueuesChanged(next)
            | DaemonEvent::Engine(WsServerMsg::QueuesChanged { queues: next }) => {
                let Some(id) = id else {
                    return queue_counts(queues) != queue_counts(next);
                };
                // Until task metadata arrives the owner is unknown, not the default queue.
                self.queue_id.as_deref().is_none_or(|owner| {
                    let bound = order
                        .limiters
                        .get(id)
                        .filter(|_| self.progress.is_some_and(|(status, _)| status == 1))
                        .and_then(Option::as_deref)
                        .unwrap_or(owner);
                    queue_policy(queues, owner, bound) != queue_policy(next, owner, bound)
                })
            }
            DaemonEvent::TaskChanged(task) if id == Some(task.task_id.as_str()) => {
                self.observe_task(task);
                true
            }
            DaemonEvent::TasksChanged(tasks)
            | DaemonEvent::Engine(WsServerMsg::TasksSnapshot { tasks }) => {
                if let Some(task) = id.and_then(|id| tasks.iter().rev().find(|t| t.task_id == id)) {
                    self.observe_task(task);
                    true
                } else {
                    matches!(
                        event,
                        DaemonEvent::Engine(WsServerMsg::TasksSnapshot { .. })
                    )
                }
            }
            DaemonEvent::TaskDeleted { task_id } => id == Some(task_id.as_str()),
            DaemonEvent::TasksDeleted { task_ids } => {
                id.is_some_and(|id| task_ids.iter().any(|item| item == id))
            }
            DaemonEvent::ConfigChanged(_)
            | DaemonEvent::TablesReloading { .. }
            | DaemonEvent::SnapshotReplaced(_) => true,
            _ => false,
        }
    }

    fn observe_task(&mut self, task: &TaskDto) {
        self.progress = Some((task.status, task.seeding_status));
        task.queue_id
            .clone_into(self.queue_id.get_or_insert_default());
    }
}

impl SettingsStore {
    pub(crate) fn navigation_request(&self, action: &'static str) -> Option<NavigationRequest> {
        let d = &self.download_diag;
        let task = d.selected.as_ref()?;
        let report = d.report.as_ref()?;
        let request = NavigationRequest {
            action,
            session: d.session,
            generation: d.generation,
            report: report.report_id.clone(),
            task: task.id.clone(),
            created: task.created.clone(),
        };
        self.navigation_current(&request).then_some(request)
    }

    pub(crate) fn navigate_diagnostics(&self, request: &NavigationRequest, cx: &mut Context<Self>) {
        if !self.navigation_current(request) {
            return;
        }
        match request.action {
            "settings" => cx.emit(ProxyRequest(request.clone())),
            "queue" | "selection" => cx.emit(DownloadDiagnosticsAction {
                task_id: request.task.clone(),
                action: request.action.into(),
            }),
            _ => {}
        }
    }

    pub(crate) fn proxy_current(&self, request: &ProxyRequest) -> bool {
        self.navigation_current(&request.0)
    }

    fn navigation_current(&self, request: &NavigationRequest) -> bool {
        let d = &self.download_diag;
        self.download_diag_supported
            && self.daemon_connected()
            && d.visible
            && !d.busy
            && d.plan.is_none()
            && d.session == request.session
            && d.generation == request.generation
            && !request.created.is_empty()
            && !request.task.is_empty()
            && d.task_id.as_ref() == Some(&request.task)
            && d.selected
                .as_ref()
                .is_some_and(|task| task.id == request.task && task.created == request.created)
            && d.report.as_ref().is_some_and(|report| {
                !report.report_id.is_empty()
                    && report.report_id == request.report
                    && report.task_id == d.task_id
                    && d.guide(report).action() == request.action
            })
    }

    pub fn set_download_diagnostics_supported(&mut self, supported: bool, cx: &mut Context<Self>) {
        if self.download_diag_supported != supported {
            self.download_diag_supported = supported;
            self.reset_download_diagnostics(cx);
        }
    }

    pub(crate) fn close_download_diagnostics(&mut self, cx: &mut Context<Self>) {
        if !self.download_diag.visible {
            return;
        }
        self.cancel_probe(cx);
        self.download_diag = Diagnostics {
            session: self.download_diag.session.wrapping_add(1),
            generation: self.download_diag.generation.wrapping_add(1),
            ..Default::default()
        };
        self.diagnostics = None;
        self.transient.remove(DOCTOR_REPAIR_OUTCOME);
        cx.notify();
    }

    pub(super) fn reset_download_diagnostics(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if self.download_diag.rss.is_some() {
            self.cancel_probe(cx);
            self.download_diag.invalidate_rss(cx);
            return;
        }
        if self.download_diag.visible {
            let task = self.download_diag.task_id.take();
            self.open_download_diagnostics(task, cx);
        }
    }

    pub(crate) fn open_download_diagnostics(
        &mut self,
        task_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.close_download_diagnostics(cx);
        self.download_diag.visible = true;
        self.download_diag.task_id = task_id;
        self.refresh_download_diagnostics(cx);
    }

    pub(super) fn download_diagnostics_event(
        &mut self,
        event: &AgentEvent,
        cx: &mut Context<Self>,
    ) {
        if let AgentEvent::GameModeChanged(mode) = event {
            let limit = game_limit(mode);
            if self.diagnostic_game_limit != limit {
                self.diagnostic_game_limit = limit;
                self.refresh_download_diagnostics(cx);
            }
            return;
        }
        if matches!(event, AgentEvent::DaemonConnectionChanged(false)) {
            self.diagnostic_order.limiters.clear();
            self.diagnostic_order.selections.clear();
        }
        let queue_changed = matches!(event, AgentEvent::Daemon(event)
            if self.diagnostic_order.update(event, &self.download_diag));
        if !self.download_diag.visible {
            return;
        }
        if self.download_diag.picker {
            let choices = &mut self.download_diag.choices;
            let count = choices.len();
            match event {
                AgentEvent::Daemon(DaemonEvent::TaskDeleted { task_id }) => {
                    choices.retain(|row| row.id != *task_id)
                }
                AgentEvent::Daemon(DaemonEvent::TasksDeleted { task_ids }) => {
                    choices.retain(|row| !task_ids.contains(&row.id))
                }
                _ => {}
            }
            if choices.len() != count {
                cx.notify();
            }
        }
        match event {
            AgentEvent::SessionChanged(_) => self.reset_download_diagnostics(cx),
            AgentEvent::Daemon(event)
                if queue_changed
                    || self
                        .download_diag
                        .changed(event, &self.queues, &self.diagnostic_order) =>
            {
                self.refresh_download_diagnostics(cx);
            }
            _ => {}
        }
    }

    pub(crate) fn refresh_download_diagnostics(&mut self, cx: &mut Context<Self>) {
        if !self.download_diag.visible {
            return;
        }
        self.cancel_probe(cx);
        let d = &mut self.download_diag;
        d.generation = d.generation.wrapping_add(1);
        let generation = d.generation;
        d.remember_issue();
        d.notice = None;
        d.checks.clear();
        d.preview = false;
        d.exporting = false;
        d.busy = false;
        cx.notify();
        if !self.download_diag_supported || !self.daemon_connected() {
            return;
        }
        self.download_diag.busy = true;
        let task_id = self.download_diag.task_id.as_deref();
        let params = task_id.map_or_else(|| json!({}), |id| json!({"taskId":id}));
        let metadata = task_id.map(|_| self.raw_call(method::DAEMON_TASK_GET, params.clone()));
        let snapshot = self.raw_call(method::AGENT_DOWNLOAD_DIAGNOSTICS_SNAPSHOT, params);
        cx.spawn(async move |this, cx| {
            let result = snapshot.await;
            let received = SystemTime::now();
            let report = match result {
                Ok(value) => {
                    serde_json::from_value::<Report>(value).map_err(|_| "downloadDiagUnknown")
                }
                Err(error) => Err(match error.code {
                    ApplicationErrorCode::NotFound if metadata.is_some() => "diagPcMissing",
                    ApplicationErrorCode::Unsupported => "diagPcUnsupported",
                    _ => "downloadDiagUnknown",
                }),
            };
            // Publish task facts and the identity they belong to together. A delayed metadata
            // response must never make the previous instance's controls operable.
            let task = match (&report, metadata) {
                (Ok(report), Some(metadata))
                    if !report.findings.iter().any(|f| {
                        matches!(
                            f.code.as_str(),
                            "taskMissing" | "tasksLoading" | "hostOffline"
                        )
                    }) =>
                {
                    match metadata.await {
                        Ok(value) => serde_json::from_value::<TaskDto>(value)
                            .map(Some)
                            .map_err(|_| "downloadDiagUnknown"),
                        Err(error) if error.code == ApplicationErrorCode::NotFound => {
                            Err("diagPcMissing")
                        }
                        Err(_) => Err("downloadDiagUnknown"),
                    }
                }
                _ => Ok(None),
            };
            let Ok(()) = this.update(cx, |store, cx| {
                let d = &mut store.download_diag;
                if !d.visible || d.generation != generation {
                    return;
                }
                d.busy = false;
                #[cfg(target_os = "macos")]
                if let Some(origin) = &d.rss
                    && (!*origin.current.read(cx)
                        || matches!(&task, Ok(Some(row)) if row.status != 4
                            || row.created_at != origin.created
                            || d.task_id.as_ref() != Some(&row.task_id))
                        || matches!(&task, Err("diagPcMissing"))
                        || matches!(&report, Err("diagPcMissing"))
                        || matches!(&report, Ok(value) if value.task_id != d.task_id
                            || value.findings.iter().any(|f| f.code == "taskMissing")))
                {
                    d.invalidate_rss(cx);
                    return;
                }
                match (report, task) {
                    (Ok(report), Ok(task)) => {
                        if let Some(mut task) = task {
                            if d.task_id.as_ref() != Some(&task.task_id) {
                                d.revoke();
                                d.selected = None;
                                d.notice = Some("downloadDiagUnknown");
                                cx.notify();
                                return;
                            }
                            if d.selected
                                .as_ref()
                                .is_some_and(|old| old.created != task.created_at)
                            {
                                d.revoke();
                                d.selected = None;
                                d.notice = Some("diagPcMissing");
                                cx.notify();
                                return;
                            }
                            d.queue_id = Some(std::mem::take(&mut task.queue_id));
                            d.progress = Some((task.status, task.seeding_status));
                            d.change_directory(&task.save_dir);
                            d.selected = Some(task.into());
                        } else {
                            d.selected = None;
                        }
                        d.accept(generation, report);
                        d.arm_expiry(received, cx);
                    }
                    (Err(key), _) | (_, Err(key)) => {
                        d.revoke();
                        d.selected = None;
                        d.notice = Some(key);
                    }
                }
                cx.notify();
            }) else {
                return;
            };
        })
        .detach();
    }

    pub(crate) fn list_diagnostic_tasks(&mut self, next: bool, cx: &mut Context<Self>) {
        if !self.daemon_connected() || !self.download_diag_supported {
            return;
        }
        let d = &mut self.download_diag;
        if !d.visible || d.listing || (next && d.next.is_none()) {
            return;
        }
        d.picker = true;
        d.listing = true;
        let session = d.session;
        let cursor = if next { d.next.clone() } else { None };
        cx.notify();
        let future = self.raw_call(
            method::DAEMON_TASK_LIST,
            json!({"limit":PAGE_SIZE + 1, "cursor":cursor}),
        );
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update(cx, |store, cx| {
                let d = &mut store.download_diag;
                if d.session != session {
                    return;
                }
                d.listing = false;
                match result
                    .map_err(|_| ())
                    .and_then(|value| serde_json::from_value::<Vec<TaskDto>>(value).map_err(|_| ()))
                {
                    Ok(mut tasks) => {
                        let more = tasks.len() > PAGE_SIZE;
                        tasks.truncate(PAGE_SIZE);
                        d.next = tasks
                            .last()
                            .filter(|_| more)
                            .map(|task| task.task_id.clone());
                        d.choices = tasks.into_iter().map(TaskLabel::from).collect();
                    }
                    Err(()) => d.notice = Some("localServiceActionFailed"),
                }
                cx.notify();
            }) else {
                return;
            };
        })
        .detach();
    }

    fn cancel_ticket(&self, ticket: String, generation: Option<u64>, cx: &mut Context<Self>) {
        let request = self.raw_call(
            method::AGENT_DOWNLOAD_DIAGNOSTICS_CANCEL,
            json!({"ticket":ticket}),
        );
        cx.spawn(async move |this, cx| {
            let notice = match request.await {
                Ok(_) => "diagPcCancelled",
                Err(error) => {
                    eprintln!("diagnostics cancellation: {:?}", error.code);
                    "diagPcCancelFailed"
                }
            };
            let Some(generation) = generation else {
                return;
            };
            let Ok(()) = this.update(cx, |store, cx| {
                let d = &mut store.download_diag;
                if d.generation == generation && d.notice == Some("diagPcCancelPending") {
                    d.notice = Some(notice);
                    cx.notify();
                }
            }) else {
                return;
            };
        })
        .detach();
    }

    pub(crate) fn cancel_probe(&mut self, cx: &mut Context<Self>) {
        if let Some(plan) = self.download_diag.plan.take() {
            self.download_diag.generation = self.download_diag.generation.wrapping_add(1);
            self.download_diag.running = false;
            self.download_diag.busy = false;
            self.download_diag.revoke();
            self.download_diag.notice = Some("diagPcCancelPending");
            self.cancel_ticket(plan.ticket, Some(self.download_diag.generation), cx);
            cx.notify();
        }
    }

    pub(crate) fn plan_probe(&mut self, cx: &mut Context<Self>) {
        let d = &mut self.download_diag;
        let Some(report) = &d.report else {
            return;
        };
        if d.busy || d.plan.is_some() || d.checks.is_empty() {
            return;
        }
        let generation = d.generation;
        d.busy = true;
        d.notice = None;
        d.started = Some(Instant::now());
        let params = json!({"reportId":report.report_id,"checks":d.checks});
        let future = self.raw_call(method::AGENT_DOWNLOAD_DIAGNOSTICS_PLAN, params);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update(cx, |store, cx| {
                let (plan, error) = match result {
                    Ok(value) => (serde_json::from_value::<Plan>(value).ok(), None),
                    Err(error) => (None, Some(error)),
                };
                let d = &mut store.download_diag;
                if d.generation == generation {
                    d.busy = false;
                    cx.notify();
                    if plan.as_ref().is_some_and(|p| d.valid_plan(p)) {
                        d.plan = plan;
                        return;
                    }
                    d.reject_plan(error.as_ref());
                }
                if let Some(plan) = plan {
                    store.cancel_ticket(plan.ticket, None, cx);
                }
            }) else {
                return;
            };
        })
        .detach();
    }

    pub(crate) fn run_probe(&mut self, generation: u64, cx: &mut Context<Self>) {
        let d = &mut self.download_diag;
        let Some(plan) = &d.plan else {
            return;
        };
        if generation != d.generation || d.busy || !d.valid_plan(plan) {
            return;
        }
        if d.started
            .is_none_or(|start| start.elapsed() >= Duration::from_secs(60))
        {
            self.cancel_probe(cx);
            self.download_diag.notice = Some("diagPcPlanFailed");
            return;
        }
        d.busy = true;
        d.running = true;
        let params = json!({"ticket":plan.ticket});
        let future = self.raw_call(method::AGENT_DOWNLOAD_DIAGNOSTICS_RUN, params);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = future.await;
            let Ok(()) = this.update(cx, |store, cx| {
                let d = &mut store.download_diag;
                if d.generation != generation {
                    return;
                }
                d.running = false;
                d.busy = false;
                d.generation = d.generation.wrapping_add(1);
                d.exporting = false;
                match result
                    .ok()
                    .and_then(|v| serde_json::from_value::<Report>(v).ok())
                {
                    Some(report) => {
                        d.accept(d.generation, report);
                        d.arm_expiry(SystemTime::now(), cx);
                    }
                    None => {
                        d.plan = None;
                        d.revoke();
                        d.notice = Some("diagPcPlanFailed");
                    }
                }
                cx.notify();
            }) else {
                return;
            };
        })
        .detach();
    }

    pub(crate) fn export_diagnostics(
        &mut self,
        generation: u64,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let d = &mut self.download_diag;
        if d.exporting || !d.preview || generation != d.generation || text.is_empty() {
            return;
        }
        d.exporting = true;
        cx.notify();
        let directory = std::env::home_dir().unwrap_or_else(std::env::temp_dir);
        let receiver = cx.prompt_for_new_path(&directory, Some("fluxdown-diagnostics.txt"));
        cx.spawn(async move |this, cx| {
            let path = receiver.await;
            let Ok(true) = this.update(cx, |store, _| store.download_diag.generation == generation)
            else {
                return;
            };
            let notice = match path {
                Ok(Ok(Some(path))) => Some(
                    if cx
                        .background_executor()
                        .spawn(async move { std::fs::write(path, text) })
                        .await
                        .is_ok()
                    {
                        "diagPcSaved"
                    } else {
                        "diagPcExportFailed"
                    },
                ),
                Ok(Ok(None)) => None,
                _ => Some("diagPcExportFailed"),
            };
            let Ok(()) = this.update(cx, |store, cx| {
                if store.download_diag.generation == generation {
                    store.download_diag.exporting = false;
                    store.download_diag.notice = notice;
                    cx.notify();
                }
            }) else {
                return;
            };
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inaccessible_directory_retires_the_plan_without_reporting_expiry() {
        let stale = RpcErrorData::new(ApplicationErrorCode::Unavailable, false);
        let inaccessible = stale.clone().with_reason(ErrorReason::SaveDirUnavailable);
        for (check, error, notice) in [
            ("directory", &inaccessible, "diagDirectoryUnavailable"),
            ("directory", &stale, "diagPcPlanFailed"),
            ("current", &inaccessible, "diagPcPlanFailed"),
        ] {
            let mut state = Diagnostics {
                report: Some(Report::default()),
                checks: vec![check.into()],
                ..Default::default()
            };
            state.reject_plan(Some(error));
            assert_eq!(state.notice, Some(notice));
            assert!(state.report.is_none());
            assert!(state.checks.is_empty());
        }
    }

    #[test]
    fn http_rechecks_need_the_same_valid_status_and_advance_the_baseline() {
        let mut state = Diagnostics {
            visible: true,
            ..Default::default()
        };
        let mut accept = |code: &str, value| {
            state.accept(
                0,
                Report {
                    report_id: "report".into(),
                    findings: vec![Finding {
                        code: code.into(),
                        layer: "task".into(),
                        level: "error".into(),
                        value,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            );
            state.notice
        };
        assert_eq!(accept("httpStatus", Some(503)), None);
        assert_eq!(accept("httpStatus", Some(503)), Some("diagPcStill"));
        assert_eq!(accept("httpStatus", Some(502)), Some("diagPcUnverified"));
        assert_eq!(accept("httpStatus", Some(502)), Some("diagPcStill"));
        for value in [None, None, Some(600), Some(600), Some(399), Some(399)] {
            assert_eq!(accept("httpStatus", value), Some("diagPcUnverified"));
        }
        assert_eq!(accept("diskLow", Some(100)), Some("diagPcUnverified"));
        assert_eq!(accept("diskLow", Some(90)), Some("diagPcUnverified"));
    }

    #[test]
    fn sample_expiry_includes_sleep_and_the_thirty_second_boundary() {
        let received = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        let state = Diagnostics {
            received: Some(received),
            ..Default::default()
        };
        assert_eq!(
            state.sample_remaining(received + Duration::from_millis(29_999)),
            Duration::from_millis(1)
        );
        assert!(state.sample_remaining(received + SAMPLE_AGE).is_zero());
        assert!(
            state
                .sample_remaining(received + Duration::from_secs(300))
                .is_zero()
        );
        assert!(state.sample_remaining(SystemTime::UNIX_EPOCH).is_zero());
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn rss_session_reset_revokes_the_task_without_retargeting(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let store = cx.new(|_| SettingsStore::new(std::sync::Arc::new(crate::store::NullPort)));
        store.update(cx, |store, cx| {
            let current = cx.new(|_| true);
            let observer = cx.observe(&current, |_, _, cx| cx.notify());
            let d = &mut store.download_diag;
            d.visible = true;
            d.task_id = Some("task".into());
            d.rss = Some(RssOrigin {
                current: current.clone(),
                created: "first".into(),
                _observer: observer,
            });
            let generation = d.generation;
            let report = Report {
                task_id: d.task_id.clone(),
                report_id: "old".into(),
                ..Default::default()
            };
            d.accept(generation, report.clone());
            assert!(d.report.is_some());
            store.reset_download_diagnostics(cx);
            assert!(!*current.read(cx));
            let d = &mut store.download_diag;
            d.accept(generation, report);
            assert!(d.report.is_none());
            assert_eq!(d.task_id.as_deref(), Some("task"));
        });
    }

    #[gpui::test]
    fn replacement_gets_its_own_single_sample_timeout(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        let store = cx.new(|_| SettingsStore::new(std::sync::Arc::new(crate::store::NullPort)));
        let replace = |cx: &mut gpui::TestAppContext, id: &str| {
            store.update(cx, |store, cx| {
                let d = &mut store.download_diag;
                d.visible = true;
                d.task_id = Some("t".into());
                d.generation += 1;
                d.accept(
                    d.generation,
                    Report {
                        report_id: id.into(),
                        task_id: d.task_id.clone(),
                        findings: vec![
                            Finding {
                                code: "downloading".into(),
                                layer: "task".into(),
                                level: "info".into(),
                                ..Default::default()
                            },
                            Finding {
                                code: "noProgress".into(),
                                layer: "protocol".into(),
                                level: "info".into(),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    },
                );
                d.arm_expiry(SystemTime::now(), cx);
            });
            cx.run_until_parked();
        };
        replace(cx, "one");
        cx.executor().advance_clock(SAMPLE_AGE / 2);
        replace(cx, "two");
        for expected in ["noProgress", "stale"] {
            cx.executor().advance_clock(SAMPLE_AGE / 2);
            cx.run_until_parked();
            cx.update(|cx| {
                let d = &store.read(cx).download_diag;
                assert_eq!(d.guide(d.report.as_ref().unwrap()).key, expected);
            });
        }
    }

    #[test]
    fn proxy_navigation_requires_the_same_report_session_and_task_instance() {
        let mut store = SettingsStore::new(std::sync::Arc::new(crate::store::NullPort));
        store.stale = false;
        store.daemon_connected = true;
        store.download_diag_supported = true;
        let d = &mut store.download_diag;
        d.visible = true;
        d.task_id = Some("a".into());
        d.selected = Some(TaskLabel {
            id: "a".into(),
            created: "100".into(),
            name: String::new(),
            status: 4,
        });
        d.accept(
            0,
            Report {
                report_id: "first".into(),
                task_id: Some("a".into()),
                findings: vec![Finding {
                    code: "http407".into(),
                    layer: "network".into(),
                    level: "error".into(),
                    value: Some(407),
                    action: Some("settings".into()),
                }],
                ..Default::default()
            },
        );
        let request = store.navigation_request("settings").expect("current 407");
        store.download_diag.selected.as_mut().unwrap().created = "101".into();
        assert!(!store.navigation_current(&request));
        store.download_diag.selected.as_mut().unwrap().created = "100".into();
        store.download_diag.session += 1;
        assert!(!store.navigation_current(&request));
        let request = store
            .navigation_request("settings")
            .expect("current session");
        store.download_diag.report.as_mut().unwrap().report_id = "second".into();
        assert!(!store.navigation_current(&request));
        store.download_diag.report.as_mut().unwrap().findings[0].code = "http403".into();
        assert!(store.navigation_request("settings").is_none());
    }

    #[gpui::test]
    fn cancelling_a_confirmed_probe_revokes_guidance_even_if_a_result_arrives(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        let store = cx.new(|_| SettingsStore::new(std::sync::Arc::new(crate::store::NullPort)));
        store.update(cx, |store, cx| {
            let d = &mut store.download_diag;
            d.visible = true;
            let report = Report {
                report_id: "old".into(),
                findings: vec![Finding {
                    code: "directoryCleanup".into(),
                    layer: "device".into(),
                    level: "error".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            d.accept(0, report.clone());
            d.plan = Some(Plan {
                ticket: "approved".into(),
                checks: vec!["directory".into()],
                target: "/downloads".into(),
            });
            d.preview = true;
            d.show_details = true;
            d.running = true;
            store.cancel_probe(cx);
            let d = &mut store.download_diag;
            d.accept(0, report);
            assert!(d.report.is_none() && d.plan.is_none() && d.previous_issue.is_none());
            assert!(!d.preview && !d.show_details && !d.running);
            assert_eq!(d.notice, Some("diagPcCancelPending"));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(store.read(cx).download_diag.notice, Some("diagPcCancelled"));
        });
    }

    #[gpui::test]
    fn cancellation_failure_only_updates_the_pending_check(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        struct FailingPort;
        impl crate::port::SettingsPort for FailingPort {
            fn call(
                &self,
                method: &'static str,
                _: serde_json::Value,
            ) -> crate::port::PortFuture<serde_json::Value> {
                assert_eq!(method, method::AGENT_DOWNLOAD_DIAGNOSTICS_CANCEL);
                Box::pin(async {
                    Err(fluxdown_protocol::RpcErrorData::new(
                        ApplicationErrorCode::Unavailable,
                        false,
                    ))
                })
            }
        }

        for replace in [false, true] {
            let store = cx.new(|_| SettingsStore::new(std::sync::Arc::new(FailingPort)));
            store.update(cx, |store, cx| {
                let d = &mut store.download_diag;
                d.visible = true;
                d.plan = Some(Plan {
                    ticket: "approved".into(),
                    checks: vec!["directory".into()],
                    target: "/downloads".into(),
                });
                store.cancel_probe(cx);
                assert_eq!(store.download_diag.notice, Some("diagPcCancelPending"));
                if replace {
                    store.refresh_download_diagnostics(cx);
                    let d = &mut store.download_diag;
                    d.accept(
                        d.generation,
                        Report {
                            report_id: "next".into(),
                            ..Default::default()
                        },
                    );
                }
            });
            cx.run_until_parked();
            cx.update(|cx| {
                let d = &store.read(cx).download_diag;
                if replace {
                    assert_eq!(d.report.as_ref().unwrap().report_id, "next");
                    assert_eq!(d.notice, None);
                } else {
                    assert_eq!(d.notice, Some("diagPcCancelFailed"));
                }
            });
        }
    }

    fn queue(id: &str) -> QueueDto {
        serde_json::from_value(json!({
            "queueId": id, "name": id, "speedLimitKbps": 0, "maxConcurrent": 3,
            "defaultSaveDir": "", "position": 0, "defaultSegments": 2,
            "defaultUserAgent": "", "isRunning": true
        }))
        .expect("queue")
    }

    fn moved_task(status: i32) -> TaskDto {
        serde_json::from_value(json!({
            "taskId": "t", "url": "u", "fileName": "", "saveDir": "/tmp", "status": status,
            "downloadedBytes": 0, "totalBytes": 0, "createdAt": "1", "queueId": "b"
        }))
        .expect("task")
    }

    #[test]
    fn inactive_task_discards_old_limiter_before_retry_even_with_late_runtime() {
        let progress = |status| {
            DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id: "t".into(),
                status,
                downloaded_bytes: 0,
                total_bytes: 100,
                speed: 0,
                upload_speed: 0,
                file_name: String::new(),
                save_dir: String::new(),
                url: String::new(),
                error_message: String::new(),
                uploaded_bytes: 0,
                seeding_status: 0,
                seeding_message: String::new(),
                seeding_time_secs: 0,
            })
        };
        let sample = |sample_sequence| fluxdown_protocol::TaskRuntimeDto {
            task_id: "t".into(),
            sample_sequence,
            diagnostic_limiter_queue_id: Some("a".into()),
            ..Default::default()
        };
        let runtime = |sequence| DaemonEvent::TaskRuntimeChanged(sample(sequence));
        let queues = vec![queue("a"), queue("b")];
        let changed = |index: usize| {
            let mut next = queues.clone();
            next[index].speed_limit_kbps = 10;
            DaemonEvent::QueuesChanged(next)
        };
        for inactive in [
            progress(2),
            DaemonEvent::TaskChanged(moved_task(4)),
            DaemonEvent::TasksChanged(vec![moved_task(0)]),
            DaemonEvent::Engine(WsServerMsg::TasksSnapshot {
                tasks: vec![moved_task(4)],
            }),
        ] {
            let mut order = QueueOrder::default();
            let mut d = Diagnostics {
                task_id: Some("t".into()),
                progress: Some((1, 0)),
                queue_id: Some("b".into()),
                ..Default::default()
            };
            order.update(&progress(1), &d);
            assert!(order.update(&runtime(1), &d));
            order.update(&progress(5), &d);
            order.update(&progress(1), &d);
            assert!(d.changed(&changed(0), &queues, &order));
            order.update(&inactive, &d);
            assert!(d.changed(&inactive, &queues, &order));
            assert!(!order.update(&runtime(2), &d));
            order.update(&progress(1), &d);
            assert!(d.changed(&progress(1), &queues, &order));
            assert!(!d.changed(&changed(0), &queues, &order));
            assert!(d.changed(&changed(1), &queues, &order));
        }

        let mut snapshot = DaemonSnapshot::default();
        snapshot.tasks.push(moved_task(4));
        snapshot.task_runtime.insert("t".into(), sample(3));
        let mut order = QueueOrder::default();
        order.replace(&snapshot);
        let mut d = Diagnostics {
            task_id: Some("t".into()),
            queue_id: Some("a".into()),
            progress: Some((4, 0)),
            ..Default::default()
        };
        let moved = DaemonEvent::Engine(WsServerMsg::TaskQueueChanged {
            task_id: "t".into(),
            queue_id: "b".into(),
        });
        assert!(d.changed(&moved, &queues, &order));
        assert!(!order.update(&runtime(4), &d));
        let retry = DaemonEvent::TaskChanged(moved_task(1));
        order.update(&retry, &d);
        assert!(d.changed(&retry, &queues, &order));
        assert!(d.changed(&changed(1), &queues, &order));
        assert!(!d.changed(&changed(0), &queues, &order));
    }

    #[gpui::test]
    fn runtime_changes_revoke_only_affected_confirmations(cx: &mut gpui::TestAppContext) {
        use fluxdown_protocol::{DaemonRuntimeStatsDto, ServiceEvent};
        use gpui::AppContext as _;

        let store = cx.new(|_| SettingsStore::new(std::sync::Arc::new(crate::store::NullPort)));
        store.update(cx, |store, cx| {
            let mut snapshot = DaemonSnapshot::default();
            snapshot.runtime_stats.download_policy_epoch = 7;
            snapshot.runtime_stats.save_dir = "/a".into();
            store.diagnostic_order.replace(&snapshot);
            store.download_diag.visible = true;
            for (task, epoch, directory, revoked) in [
                (None, 7, "/a", false),
                (None, 7, "/b", true),
                (None, 7, "/a", true),
                (Some("task"), 7, "/b", false),
                (None, 7, "/b", false),
                (None, 8, "/b", true),
                (Some("task"), 9, "/b", true),
            ] {
                store.download_diag.task_id = task.map(String::from);
                store.download_diag.report = Some(Report {
                    report_id: "r".into(),
                    ..Default::default()
                });
                store.download_diag.plan = Some(Plan {
                    ticket: "t".into(),
                    ..Default::default()
                });
                let event = DaemonEvent::RuntimeStatsChanged(DaemonRuntimeStatsDto {
                    total_download_bps: 512,
                    download_policy_epoch: epoch,
                    save_dir: directory.into(),
                    ..Default::default()
                });
                store.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(event)), cx);
                assert_eq!(store.download_diag.report.is_none(), revoked);
                assert_eq!(store.download_diag.plan.is_none(), revoked);
            }
        });
    }

    #[gpui::test]
    fn moved_download_revokes_confirmation_for_live_limiter_changes(cx: &mut gpui::TestAppContext) {
        use fluxdown_protocol::ServiceEvent;
        use gpui::AppContext as _;

        let store = cx.new(|_| SettingsStore::new(std::sync::Arc::new(crate::store::NullPort)));
        store.update(cx, |store, cx| {
            let runtime = |binding: Option<&str>| fluxdown_protocol::TaskRuntimeDto {
                task_id: "t".into(),
                diagnostic_limiter_queue_id: binding.map(String::from),
                ..Default::default()
            };
            let mut snapshot = DaemonSnapshot::default();
            snapshot.tasks.push(moved_task(1));
            snapshot.task_runtime.insert("t".into(), runtime(Some("a")));
            store.diagnostic_order.replace(&snapshot);
            store.queues = vec![queue("a"), queue("b")];
            store.queues[0].speed_limit_kbps = 10;
            let d = &mut store.download_diag;
            d.visible = true;
            d.task_id = Some("t".into());
            d.queue_id = Some("b".into());
            d.progress = Some((1, 0));
            let arm = |d: &mut Diagnostics| {
                d.report = Some(Report {
                    task_id: Some("t".into()),
                    report_id: "old".into(),
                    ..Default::default()
                });
                d.plan = Some(Plan {
                    ticket: "approved".into(),
                    checks: vec!["directory".into()],
                    target: "/downloads".into(),
                });
            };
            arm(d);
            let mut send = |store: &mut SettingsStore, event| {
                store.apply_event(&ServiceEvent::Agent(AgentEvent::Daemon(event)), cx);
            };
            let mut next = store.queues.clone();
            next[0].max_concurrent = 1;
            next[1].speed_limit_kbps = 20;
            send(store, DaemonEvent::QueuesChanged(next.clone()));
            send(store, DaemonEvent::TaskRuntimeChanged(runtime(Some("a"))));
            assert!(store.download_diag.report.is_some() && store.download_diag.plan.is_some());

            next[0].speed_limit_kbps = 30;
            send(store, DaemonEvent::QueuesChanged(next));
            assert!(store.download_diag.report.is_none() && store.download_diag.plan.is_none());

            arm(&mut store.download_diag);
            send(store, DaemonEvent::TaskRuntimeChanged(runtime(Some(""))));
            assert!(store.download_diag.report.is_none() && store.download_diag.plan.is_none());

            arm(&mut store.download_diag);
            let mut next = store.queues.clone();
            next[1].speed_limit_kbps = 40;
            send(store, DaemonEvent::QueuesChanged(next.clone()));
            assert!(store.download_diag.plan.is_some());
            next[1].is_running = false;
            send(store, DaemonEvent::QueuesChanged(next));
            assert!(store.download_diag.plan.is_none());

            arm(&mut store.download_diag);
            send(store, DaemonEvent::TaskRuntimeChanged(runtime(None)));
            assert!(store.download_diag.plan.is_none());
            arm(&mut store.download_diag);
            let mut next = store.queues.clone();
            next[1].speed_limit_kbps = 50;
            send(store, DaemonEvent::QueuesChanged(next));
            assert!(store.download_diag.plan.is_none());

            send(store, DaemonEvent::TaskRuntimeChanged(runtime(Some("a"))));
            for speed in [0, -1] {
                arm(&mut store.download_diag);
                let mut next = store.queues.clone();
                next[0].speed_limit_kbps = speed;
                send(store, DaemonEvent::QueuesChanged(next));
                assert!(store.download_diag.plan.is_none());
            }
            arm(&mut store.download_diag);
            let remaining = vec![store.queues[1].clone()];
            send(store, DaemonEvent::QueuesChanged(remaining));
            assert!(store.download_diag.report.is_none() && store.download_diag.plan.is_none());
        });
        cx.run_until_parked();
    }

    #[test]
    fn queue_policy_changes_are_scoped_to_owner_or_environment_counts() {
        let mut task = Diagnostics {
            task_id: Some("t".into()),
            queue_id: Some("a".into()),
            ..Default::default()
        };
        let mut env = Diagnostics::default();
        let order = QueueOrder::default();
        let queues = vec![queue("a"), queue("b")];
        let mut next = queues.clone();
        next[0].name = "renamed".into();
        next[1].max_concurrent = 4;
        let event = DaemonEvent::QueuesChanged(next.clone());
        assert!(!task.changed(&event, &queues, &order));
        assert!(!env.changed(&event, &queues, &order));
        next[1].speed_limit_kbps = 1;
        let event = DaemonEvent::Engine(WsServerMsg::QueuesChanged {
            queues: next.clone(),
        });
        assert!(!task.changed(&event, &queues, &order));
        assert!(env.changed(&event, &queues, &order));
        let mut changed = next.clone();
        changed[1].speed_limit_kbps = 2;
        changed[0].max_concurrent = 4;
        let event = DaemonEvent::QueuesChanged(changed.clone());
        assert!(task.changed(&event, &next, &order));
        assert!(!env.changed(&event, &next, &order));
        assert!(task.changed(&DaemonEvent::QueuesChanged(next), &changed, &order));
        assert!(task.changed(
            &DaemonEvent::QueuesChanged(vec![queue("b")]),
            &queues,
            &order
        ));
        let moved = |id: &str| {
            DaemonEvent::Engine(WsServerMsg::TaskQueueChanged {
                task_id: "t".into(),
                queue_id: id.into(),
            })
        };
        assert!(!task.changed(&moved("a"), &queues, &order));
        assert!(task.changed(&moved("b"), &queues, &order));
        assert!(task.changed(&moved("a"), &queues, &order));
        assert!(!env.changed(&moved("b"), &queues, &order));
    }

    #[test]
    fn only_displayed_ranks_change_when_other_tasks_leave_or_reenter() {
        let mut order = QueueOrder::default();
        let mut state = Diagnostics::default();
        let full = DaemonEvent::Engine(WsServerMsg::QueuePositionsChanged {
            positions: ["first", "t", "last"]
                .into_iter()
                .zip(1..)
                .map(|(id, position)| QueuePositionDto {
                    task_id: id.into(),
                    position,
                    order: i64::from(position),
                })
                .collect(),
        });
        let remove = |id: &str| {
            DaemonEvent::Engine(WsServerMsg::QueueOrderChanged {
                removed: vec![id.into()],
                added: vec![],
            })
        };
        assert!(!order.update(&full, &state));
        assert!(!order.update(&remove("first"), &state));
        state.task_id = Some("t".into());
        let report = |code: &str| Report {
            findings: vec![Finding {
                code: code.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        state.report = Some(report("queueStopped"));
        assert!(!order.update(&full, &state));
        state.report = Some(report("queuePosition"));
        let reorder = |task: &str, key| {
            DaemonEvent::Engine(WsServerMsg::QueueOrderChanged {
                removed: vec![],
                added: vec![fluxdown_protocol::QueueOrderEntryDto {
                    task_id: task.into(),
                    order: key,
                }],
            })
        };
        assert!(order.update(&reorder("last", 0), &state));
        assert!(order.update(&reorder("last", 3), &state));
        assert!(!order.update(&remove("last"), &state));
        assert!(!order.update(&reorder("t", 4), &state));
        assert!(order.update(&remove("first"), &state));
        assert!(order.update(&full, &state));
        assert!(order.update(&remove("t"), &state));
        state.report = Some(report("queued"));
        assert!(order.update(&full, &state));
        state.report = Some(report("downloading"));
        assert!(!order.update(&remove("first"), &state));
    }

    #[test]
    fn failed_write_needs_a_successful_write_not_a_passive_snapshot() {
        let report = |code: &str, level: &str| Report {
            report_id: "report".into(),
            findings: vec![fluxdown_protocol::download_diagnostics::Finding {
                code: code.into(),
                layer: "device".into(),
                level: level.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut state = Diagnostics {
            visible: true,
            ..Default::default()
        };
        let probe = |state: &mut Diagnostics, target: &str, code: &str, level: &str| {
            state.plan = Some(Plan {
                target: target.into(),
                checks: vec!["directory".into()],
                ticket: "ticket".into(),
            });
            state.accept(0, report(code, level));
        };
        probe(&mut state, "/old", "directoryFailed", "error");
        probe(&mut state, "/old", "directoryFailed", "error");
        assert_eq!(state.notice, Some("diagPcStill"));
        state.remember_issue();
        state.accept(0, report("hostConnected", "ok"));
        assert_eq!(state.notice, Some("diagPcUnverified"));
        for (code, level) in [
            ("directoryFailed", "ok"),
            ("directoryCleanup", "error"),
            ("directoryOk", "unknown"),
        ] {
            state.accept(0, report(code, level));
            assert_eq!(state.notice, Some("diagPcUnverified"));
        }
        probe(&mut state, "/old", "directoryOk", "ok");
        assert_eq!(state.notice, Some("diagPcResolved"));
        probe(&mut state, "/old", "directoryFailed", "error");
        state.remember_issue();
        state.accept(0, report("hostConnected", "ok"));
        probe(&mut state, "/new", "directoryOk", "ok");
        assert_eq!(state.notice, None);
        probe(&mut state, "/new", "directoryFailed", "error");
        probe(&mut state, "/new", "directoryOk", "ok");
        assert_eq!(state.notice, Some("diagPcResolved"));
    }

    #[test]
    fn deleted_task_cannot_be_replaced_by_an_environment_report() {
        let mut state = Diagnostics {
            visible: true,
            task_id: Some("deleted".into()),
            ..Default::default()
        };
        let report = Report {
            report_id: "r".into(),
            task_id: state.task_id.clone(),
            findings: vec![fluxdown_protocol::download_diagnostics::Finding {
                code: "taskMissing".into(),
                layer: "task".into(),
                level: "error".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        state.accept(0, report);
        assert_eq!(state.notice, Some("diagPcMissing"));
        assert!(state.report.is_none());
        assert_eq!(state.task_id.as_deref(), Some("deleted"));
    }

    #[test]
    fn interleaved_selections_only_refresh_their_own_task() {
        use fluxdown_protocol::daemon::{SelectionKind, SelectionOutcome, SelectionRequestDto};

        let request = |task: &str, id: &str| SelectionRequestDto {
            task_id: task.into(),
            request_id: id.into(),
            kind: SelectionKind::Hls { options: vec![] },
            default_choice: SelectionOutcome::Cancelled,
            deadline_unix_ms: i64::MAX,
        };
        let resolved = |id: &str| DaemonEvent::SelectionResolved {
            request_id: id.into(),
        };
        let mut order = QueueOrder::default();
        order.replace(&DaemonSnapshot {
            pending_selections: vec![request("a", "a1"), request("b", "b1")],
            ..Default::default()
        });
        let state = Diagnostics {
            task_id: Some("a".into()),
            ..Default::default()
        };
        assert!(!order.update(&resolved("b1"), &state));
        assert!(order.update(&DaemonEvent::SelectionPending(request("a", "a2")), &state));
        assert!(order.update(&resolved("a2"), &state));
        assert!(!order.update(&resolved("a2"), &state));
        assert!(order.update(&resolved("a1"), &state));
    }

    #[test]
    fn route_and_directory_changes_invalidate_but_speed_alone_does_not() {
        let mut state = Diagnostics {
            task_id: Some("chosen".into()),
            ..Default::default()
        };
        let progress = |speed, path: &str, seeding_status| {
            DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id: "chosen".into(),
                status: 1,
                downloaded_bytes: speed,
                total_bytes: 1024,
                speed,
                upload_speed: 0,
                file_name: "a".into(),
                save_dir: path.into(),
                url: String::new(),
                error_message: String::new(),
                uploaded_bytes: 0,
                seeding_status,
                seeding_message: String::new(),
                seeding_time_secs: 0,
            })
        };
        let order = QueueOrder::default();
        assert!(state.changed(&progress(1, "/downloads", 0), &[], &order));
        assert!(!state.changed(&progress(2, "/downloads", 0), &[], &order));
        assert!(state.changed(&progress(2, "", 1), &[], &order));
        assert!(!state.changed(&progress(3, "", 1), &[], &order));
        assert!(!state.changed(&progress(3, "/downloads", 1), &[], &order));
        assert!(state.changed(&progress(3, "/changed", 1), &[], &order));
        let route = |id: &str| {
            DaemonEvent::Engine(WsServerMsg::TaskRouteChanged {
                task_id: id.into(),
                route: "direct".into(),
            })
        };
        assert!(!state.changed(&route("other"), &[], &order));
        assert!(state.changed(&route("chosen"), &[], &order));
    }

    #[test]
    fn rejects_old_or_foreign_report_and_changed_probe() {
        let mut state = Diagnostics {
            visible: true,
            generation: 2,
            task_id: Some("new".into()),
            ..Default::default()
        };
        let mut report = Report {
            report_id: "r".into(),
            task_id: Some("new".into()),
            checks: vec!["current".into()],
            ..Default::default()
        };
        state.accept(1, report.clone());
        assert!(state.report.is_none());
        report.task_id = Some("old".into());
        state.accept(2, report.clone());
        assert!(state.report.is_none());
        report.task_id = state.task_id.clone();
        state.accept(2, report);
        state.checks = vec!["current".into()];
        let mut plan = Plan {
            ticket: "t".into(),
            target: "example.test".into(),
            checks: state.checks.clone(),
        };
        assert!(state.valid_plan(&plan));
        plan.checks.push("direct".into());
        assert!(!state.valid_plan(&plan));
        state.checks.clone_from(&plan.checks);
        assert!(!state.valid_plan(&plan));
    }
}
