//! Session-bound, passive snapshots and individually confirmed host probes.

use std::time::{Duration, Instant};

use fluxdown_protocol::{
    AgentEvent, ApplicationErrorCode, DaemonEvent, TaskDto, WsServerMsg,
    download_diagnostics::{Plan, Report},
    method,
};
use gpui::{Context, EventEmitter};
use serde_json::json;

use super::{DOCTOR_REPAIR_OUTCOME, SettingsStore};

const PAGE_SIZE: usize = 12;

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

#[derive(Default)]
pub(crate) struct Diagnostics {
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
    pub show_ok: bool,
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
    previous_issue: Option<String>,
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
    fn accept(&mut self, generation: u64, mut report: Report) {
        if self.generation != generation || !self.visible {
            return;
        }
        self.busy = false;
        let directory_probe = self.plan.take().filter(|plan| plan.checks == ["directory"]);
        if report.task_id != self.task_id || report.report_id.is_empty() {
            self.notice = Some("downloadDiagUnknown");
            return;
        }
        if report
            .findings
            .iter()
            .any(|item| item.code == "taskMissing")
        {
            self.selected = None;
            self.notice = Some("diagPcMissing");
            self.previous_issue = None;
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
            if report
                .findings
                .iter()
                .any(|f| f.code == issue && matches!(f.level.as_str(), "warning" | "error"))
            {
                "diagPcStill"
            } else if issue == "directoryFailed" {
                if directory_probe.is_some()
                    && report
                        .findings
                        .iter()
                        .any(|f| f.code == "directoryOk" && f.level == "ok")
                {
                    "diagPcResolved"
                } else {
                    self.previous_issue = Some(issue);
                    "diagPcUnverified"
                }
            } else if report
                .findings
                .iter()
                .any(|f| f.code == issue && f.level == "ok")
            {
                "diagPcResolved"
            } else {
                "diagPcUnverified"
            }
        });
        self.captured = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        report.summary = match fluxdown_ui_i18n::I18nCatalog::load_embedded() {
            Ok(catalog) => crate::sections::doctor::summary(&report, &catalog.translator("en")),
            Err(_) => String::new(),
        };
        self.report = Some(report);
        self.preview = false;
        self.checks.clear();
    }

    fn remember_issue(&mut self) {
        if let Some(report) = self.report.take()
            && self.previous_issue.is_none()
        {
            self.previous_issue = report
                .findings
                .into_iter()
                .find(|f| matches!(f.level.as_str(), "warning" | "error"))
                .map(|f| f.code);
        }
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
        if self.previous_issue.as_deref() == Some("directoryFailed") {
            self.previous_issue = None;
        }
        directory.clone_into(&mut self.directory);
    }

    fn changed(&mut self, event: &DaemonEvent) -> bool {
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
            DaemonEvent::Engine(
                WsServerMsg::TaskRouteChanged { task_id, .. }
                | WsServerMsg::TaskQueueChanged { task_id, .. },
            ) => Some(task_id.as_str()) == id,
            DaemonEvent::TaskChanged(task) => id.is_none_or(|id| id == task.task_id),
            DaemonEvent::TasksChanged(tasks) => {
                id.is_none_or(|id| tasks.iter().any(|task| task.task_id == id))
            }
            DaemonEvent::TaskDeleted { task_id } => id.is_none_or(|id| id == task_id),
            DaemonEvent::TasksDeleted { task_ids } => {
                id.is_none_or(|id| task_ids.iter().any(|item| item == id))
            }
            DaemonEvent::SelectionPending(request) => Some(request.task_id.as_str()) == id,
            DaemonEvent::SelectionResolved { .. } => id.is_some(),
            DaemonEvent::ConfigChanged(_)
            | DaemonEvent::QueuesChanged(_)
            | DaemonEvent::TablesReloading { .. }
            | DaemonEvent::SnapshotReplaced(_)
            | DaemonEvent::Engine(
                WsServerMsg::TasksSnapshot { .. }
                | WsServerMsg::QueueOrderChanged { .. }
                | WsServerMsg::QueuePositionsChanged { .. }
                | WsServerMsg::QueuesChanged { .. }
                | WsServerMsg::PriorityTaskChanged { .. },
            ) => true,
            _ => false,
        }
    }
}

impl SettingsStore {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(crate) fn download_diagnostics_current(&self, report_id: &str, summary: &str) -> bool {
        let d = &self.download_diag;
        self.download_diag_supported
            && self.daemon_connected()
            && d.visible
            && d.preview
            && !summary.is_empty()
            && d.report
                .as_ref()
                .is_some_and(|report| report.report_id == report_id && report.summary == summary)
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
            AgentEvent::Daemon(event) if self.download_diag.changed(event) => {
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
            let Ok(accepted) = this.update(cx, |store, cx| {
                let d = &mut store.download_diag;
                if d.generation != generation {
                    return false;
                }
                d.busy = false;
                match result {
                    Ok(value) => match serde_json::from_value::<Report>(value) {
                        Ok(report) => d.accept(generation, report),
                        Err(_) => d.notice = Some("downloadDiagUnknown"),
                    },
                    Err(error) => {
                        d.notice = Some(match error.code {
                            ApplicationErrorCode::NotFound if d.task_id.is_some() => {
                                "diagPcMissing"
                            }
                            ApplicationErrorCode::Unsupported => "diagPcUnsupported",
                            _ => "downloadDiagUnknown",
                        })
                    }
                }
                cx.notify();
                d.report.is_some()
            }) else {
                return;
            };
            if accepted && let Some(metadata) = metadata {
                let task = metadata.await;
                let Ok(()) = this.update(cx, |store, cx| {
                    let d = &mut store.download_diag;
                    if d.generation != generation {
                        return;
                    }
                    match task {
                        Ok(value) => match serde_json::from_value::<TaskDto>(value) {
                            Ok(task) if d.task_id.as_ref() == Some(&task.task_id) => {
                                d.progress = Some((task.status, task.seeding_status));
                                d.change_directory(&task.save_dir);
                                d.selected = Some(task.into());
                            }
                            _ => {
                                d.selected = None;
                                d.notice = Some("downloadDiagUnknown");
                            }
                        },
                        Err(error) if error.code == ApplicationErrorCode::NotFound => {
                            store.cancel_probe(cx);
                            let d = &mut store.download_diag;
                            d.generation = d.generation.wrapping_add(1);
                            d.report = None;
                            d.selected = None;
                            d.busy = false;
                            d.preview = false;
                            d.exporting = false;
                            d.notice = Some("diagPcMissing");
                        }
                        Err(_) => d.notice = Some("downloadDiagUnknown"),
                    }
                    cx.notify();
                }) else {
                    return;
                };
            }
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

    fn cancel_ticket(&self, ticket: String, cx: &mut Context<Self>) {
        let request = self.raw_call(
            method::AGENT_DOWNLOAD_DIAGNOSTICS_CANCEL,
            json!({"ticket":ticket}),
        );
        cx.spawn(async move |_, _| {
            if let Err(error) = request.await {
                eprintln!("diagnostics cancellation: {:?}", error.code);
            }
        })
        .detach();
    }

    pub(crate) fn cancel_probe(&mut self, cx: &mut Context<Self>) {
        if let Some(plan) = self.download_diag.plan.take() {
            self.download_diag.generation = self.download_diag.generation.wrapping_add(1);
            self.download_diag.running = false;
            self.download_diag.busy = false;
            self.download_diag.notice = Some("diagPcCancelled");
            self.cancel_ticket(plan.ticket, cx);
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
                let plan = result
                    .ok()
                    .and_then(|v| serde_json::from_value::<Plan>(v).ok());
                let d = &mut store.download_diag;
                if d.generation == generation {
                    d.busy = false;
                    cx.notify();
                    if plan.as_ref().is_some_and(|p| d.valid_plan(p)) {
                        d.plan = plan;
                        return;
                    }
                    d.notice = Some("diagPcPlanFailed");
                }
                if let Some(plan) = plan {
                    store.cancel_ticket(plan.ticket, cx);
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
                    Some(report) => d.accept(d.generation, report),
                    None => {
                        d.plan = None;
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
    fn failed_write_needs_a_successful_write_not_a_passive_snapshot() {
        let report = |code: &str, level: &str| Report {
            report_id: "report".into(),
            findings: vec![fluxdown_protocol::download_diagnostics::Finding {
                code: code.into(),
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
        assert!(state.changed(&progress(1, "/downloads", 0)));
        assert!(!state.changed(&progress(2, "/downloads", 0)));
        assert!(state.changed(&progress(2, "", 1)));
        assert!(!state.changed(&progress(3, "", 1)));
        assert!(!state.changed(&progress(3, "/downloads", 1)));
        assert!(state.changed(&progress(3, "/changed", 1)));
        let route = |id: &str| {
            DaemonEvent::Engine(WsServerMsg::TaskRouteChanged {
                task_id: id.into(),
                route: "direct".into(),
            })
        };
        assert!(!state.changed(&route("other")));
        assert!(state.changed(&route("chosen")));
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
