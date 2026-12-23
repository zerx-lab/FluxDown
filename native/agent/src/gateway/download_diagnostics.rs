//! Passive reports use only the host projection. Active checks are never inferred from a URL.
mod facts;
mod queues;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use tokio::time::Instant;

use fluxdown_protocol::daemon::WsServerMsg;
use fluxdown_protocol::download_diagnostics::{Finding, Plan, Report};
use fluxdown_protocol::event::{AgentEvent, AgentSnapshot, DaemonEvent};
use fluxdown_protocol::{ApplicationErrorCode, ErrorReason, RpcErrorData, RpcRequest, method};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{GatewayService, SessionContext, invalid_field, parse_params, to_value};

use crate::event_hub::{AgentEventHub, ProjectionObserver};

const TICKET_TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Session {
    state: Mutex<Option<Review>>,
    closed: std::sync::atomic::AtomicBool,
}

struct Dir {
    key: String,
    daemon: std::sync::Weak<crate::daemon_client::DaemonClient>,
}

impl Drop for Dir {
    fn drop(&mut self) {
        if let Some(daemon) = self.daemon.upgrade()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let key = std::mem::take(&mut self.key);
            runtime.spawn(async move {
                if let Err(error) = daemon
                    .call::<_, ()>(
                        method::DAEMON_DIAGNOSTICS_DIRECTORY,
                        Some(serde_json::json!({"action":"discard","key":key})),
                    )
                    .await
                {
                    tracing::debug!(?error, "directory check will expire on daemon");
                }
            });
        }
    }
}

struct Pending {
    id: String,
    deadline: Instant,
    wall_deadline: SystemTime,
    dir: Dir,
    _stop_timer: tokio_util::sync::DropGuard,
}

struct ReviewScope {
    task_id: Option<String>,
    selection_ids: Vec<String>,
    status: Option<i32>,
    game_limit: u64,
    download_policy_epoch: u64,
    queues: queues::Scope,
    directory: String,
    retired: CancellationToken,
    reauthorize: Notify,
}

struct Review {
    report_id: String,
    scope: Arc<ReviewScope>,
    ticket: Option<Pending>,
    running: Option<(String, CancellationToken)>,
}

impl Drop for Review {
    fn drop(&mut self) {
        if let Some((_, token)) = &self.running {
            token.cancel();
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Scope {
    task_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RequestPlan {
    report_id: String,
    checks: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    ticket: String,
}

fn stale() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::Unavailable, false)
}

fn directory_open_error(error: RpcErrorData) -> RpcErrorData {
    // Never forward a daemon field or detail that could reveal a host path.
    let public = RpcErrorData::new(error.code, error.retryable);
    if error.code == ApplicationErrorCode::Unavailable
        && error.reason == Some(ErrorReason::SaveDirUnavailable)
    {
        public.with_reason(ErrorReason::SaveDirUnavailable)
    } else {
        public
    }
}

fn game_limit(mode: &fluxdown_protocol::GameModeStatusDto) -> u64 {
    if mode.active {
        mode.effective_download_limit_bytes
    } else {
        0
    }
}

impl ProjectionObserver for ReviewScope {
    fn observe(&self, snapshot: &AgentSnapshot, event: &AgentEvent) -> bool {
        if self.invalidated(snapshot, event) {
            self.retired.cancel();
            return false;
        }
        if matches!(
            event,
            AgentEvent::GatewayChanged(_)
                | AgentEvent::LinkedDevicesChanged(_)
                | AgentEvent::PreferencesChanged(_)
        ) {
            self.reauthorize.notify_one();
        }
        true
    }
}

impl ReviewScope {
    fn invalidated(&self, snapshot: &AgentSnapshot, event: &AgentEvent) -> bool {
        let id = self.task_id.as_deref();
        let event = match event {
            AgentEvent::DaemonSnapshotReplaced(_)
            | AgentEvent::DaemonConnectionChanged(_)
            | AgentEvent::SessionChanged(_)
            | AgentEvent::SessionRevoked(_) => return true,
            AgentEvent::GameModeChanged(mode) => return game_limit(mode) != self.game_limit,
            AgentEvent::Daemon(event) => event,
            _ => return false,
        };
        match event {
            DaemonEvent::QueuesChanged(queues)
            | DaemonEvent::Engine(WsServerMsg::QueuesChanged { queues }) => {
                self.queues.policy_changed(queues)
            }
            DaemonEvent::Engine(
                message @ (WsServerMsg::QueueOrderChanged { .. }
                | WsServerMsg::QueuePositionsChanged { .. }
                | WsServerMsg::TaskQueueChanged { .. }),
            ) => id.is_some_and(|task| {
                self.queues
                    .position_changed(task, message, &snapshot.daemon.queue_positions)
            }),
            DaemonEvent::TaskRuntimeChanged(runtime) => {
                self.status == Some(1)
                    && Some(runtime.task_id.as_str()) == id
                    && self
                        .queues
                        .binding_changed(&snapshot.daemon, &runtime.task_id)
            }
            DaemonEvent::RuntimeStatsChanged(stats) => {
                stats.download_policy_epoch != self.download_policy_epoch
                    || (id.is_none() && stats.save_dir != self.directory)
            }
            DaemonEvent::ConfigChanged(_)
            | DaemonEvent::SnapshotReplaced(_)
            | DaemonEvent::TablesReloading { .. }
            | DaemonEvent::Engine(WsServerMsg::TasksSnapshot { .. }) => true,
            DaemonEvent::SelectionPending(request) => Some(request.task_id.as_str()) == id,
            DaemonEvent::SelectionResolved { request_id } => {
                self.selection_ids.contains(request_id)
            }
            DaemonEvent::TaskChanged(task) => Some(task.task_id.as_str()) == id,
            DaemonEvent::TasksChanged(tasks) => {
                tasks.iter().any(|t| Some(t.task_id.as_str()) == id)
            }
            DaemonEvent::TaskDeleted { task_id }
            | DaemonEvent::Engine(WsServerMsg::TaskRouteChanged { task_id, .. }) => {
                Some(task_id.as_str()) == id
            }
            DaemonEvent::TasksDeleted { task_ids } => {
                task_ids.iter().any(|t| Some(t.as_str()) == id)
            }
            DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id,
                status,
                save_dir,
                ..
            }) => {
                Some(task_id.as_str()) == id
                    && (self.status != Some(*status)
                        || (!save_dir.is_empty() && save_dir != &self.directory))
            }
            _ => false,
        }
    }
}

impl Review {
    fn validate(&self, host: &GatewayService) -> Result<(), RpcErrorData> {
        // Synchronize with any publication in progress, including A → B → A.
        if self.scope.directory.is_empty()
            || !host.events.inspect(|snapshot| {
                !self.scope.retired.is_cancelled()
                    && target(snapshot, self.scope.task_id.as_deref())
                        == (self.scope.directory.as_str(), self.scope.status)
            })
        {
            return Err(stale());
        }
        Ok(())
    }

    fn start(&mut self, ticket: &str) -> Result<(Dir, CancellationToken), RpcErrorData> {
        let pending = self.ticket.as_ref().ok_or_else(stale)?;
        if pending.id != ticket || self.running.is_some() {
            return Err(stale());
        }
        // A monotonic deadline alone can outlive a Linux suspend. Drop the
        // matching handle immediately on a late confirmation, even before the timer wakes.
        if self.scope.retired.is_cancelled()
            || Instant::now() >= pending.deadline
            || SystemTime::now() >= pending.wall_deadline
        {
            self.ticket = None;
            return Err(stale());
        }
        let dir = self.ticket.take().ok_or_else(stale)?.dir;
        let cancel = self.scope.retired.child_token();
        self.running = Some((ticket.to_owned(), cancel.clone()));
        Ok((dir, cancel))
    }
}

fn target<'a>(snapshot: &'a AgentSnapshot, id: Option<&str>) -> (&'a str, Option<i32>) {
    if !snapshot.daemon_connected {
        return ("", None);
    }
    match id {
        None => (&snapshot.daemon.runtime_stats.save_dir, None),
        Some(id) if snapshot.daemon.task_total.is_none() => {
            snapshot.daemon.task(id).map_or(("", None), |task| {
                (task.save_dir.as_str(), Some(task.status))
            })
        }
        Some(_) => ("", None),
    }
}

fn snapshot(
    events: &AgentEventHub,
    task_id: Option<String>,
    extra: Option<Finding>,
) -> (Review, Report) {
    let (scope, mut findings) = events.inspect_and_observe(|s| {
        let (directory, status) = target(s, task_id.as_deref());
        let findings = facts::findings(s, task_id.as_deref());
        let scope = Arc::new(ReviewScope {
            task_id: task_id.clone(),
            selection_ids: s
                .daemon
                .pending_selections
                .iter()
                .filter(|request| Some(&request.task_id) == task_id.as_ref())
                .map(|request| request.request_id.clone())
                .collect(),
            status,
            game_limit: game_limit(&s.game_mode),
            download_policy_epoch: s.daemon.runtime_stats.download_policy_epoch,
            queues: queues::Scope::capture(&s.daemon, task_id.as_deref(), &findings),
            directory: directory.to_owned(),
            retired: CancellationToken::new(),
            reauthorize: Notify::new(),
        });
        (scope, findings)
    });
    if let Some(extra) = extra {
        if extra.level == "ok" {
            findings.push(extra);
        } else {
            findings.insert(0, extra);
        }
    }
    let summary = findings
        .iter()
        .map(|f| f.code.as_str())
        .take(64)
        .collect::<Vec<_>>()
        .join("\n");
    let report_id = Uuid::new_v4().to_string();
    let checks = if Path::new(&scope.directory).is_absolute()
        && !scope.directory.chars().any(char::is_control)
    {
        vec!["directory".to_owned()]
    } else {
        Vec::new()
    };
    let review = Review {
        report_id: report_id.clone(),
        scope,
        ticket: None,
        running: None,
    };
    (
        review,
        Report {
            report_id,
            task_id,
            checks,
            findings,
            summary,
        },
    )
}

impl Session {
    pub(super) fn close(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }

    fn issue(self: &Arc<Self>, review: &mut Review, dir: Dir) -> String {
        let id = Uuid::new_v4().to_string();
        let deadline = Instant::now() + TICKET_TTL;
        let stop = CancellationToken::new();
        review.ticket = Some(Pending {
            id: id.clone(),
            deadline,
            wall_deadline: SystemTime::now() + TICKET_TTL,
            dir,
            _stop_timer: stop.clone().drop_guard(),
        });
        let weak = Arc::downgrade(self);
        let expected = id.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep_until(deadline) => {}
            }
            let Some(session) = weak.upgrade() else {
                return;
            };
            // A fresh UUID identifies exactly one plan, even across report replacements.
            let expired = {
                let mut state = session.state.lock().unwrap_or_else(PoisonError::into_inner);
                state
                    .as_mut()
                    .and_then(|r| r.ticket.take_if(|p| p.id == expected))
            };
            drop(expired);
        });
        id
    }

    async fn plan(
        self: &Arc<Self>,
        host: &GatewayService,
        session: &SessionContext,
        req: RequestPlan,
    ) -> Result<Value, RpcErrorData> {
        let directory = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let review = state.as_mut().ok_or_else(stale)?;
            if review.report_id != req.report_id || review.running.is_some() {
                return Err(stale());
            }
            review.validate(host)?;
            if req.checks != ["directory"]
                || !Path::new(&review.scope.directory).is_absolute()
                || review.scope.directory.chars().any(char::is_control)
            {
                return Err(invalid_field("checks"));
            }
            review.ticket = None;
            review.scope.directory.clone()
        };
        let opened = tokio::time::timeout(
            Duration::from_secs(5),
            host.daemon.call(
                method::DAEMON_DIAGNOSTICS_DIRECTORY,
                Some(serde_json::json!({"action":"open","path":directory})),
            ),
        )
        .await
        .map_err(|_| RpcErrorData::new(ApplicationErrorCode::Timeout, true))?
        .map(|key| Dir {
            key,
            daemon: Arc::downgrade(&host.daemon),
        });
        if !host.session_still_valid(&session.auth).await {
            return Err(stale());
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let review = state.as_mut().ok_or_else(stale)?;
        if review.report_id != req.report_id || review.running.is_some() || review.ticket.is_some()
        {
            return Err(stale());
        }
        review.validate(host)?;
        let ticket = self.issue(review, opened.map_err(directory_open_error)?);
        to_value(Plan {
            ticket,
            target: review.scope.directory.clone(),
            checks: req.checks,
        })
    }

    pub(super) async fn dispatch(
        self: &Arc<Self>,
        host: &GatewayService,
        session: &SessionContext,
        request: RpcRequest,
    ) -> Result<Value, RpcErrorData> {
        if request.method == method::AGENT_DOWNLOAD_DIAGNOSTICS_RUN {
            return Err(invalid_field("method"));
        }
        if self.closed.load(std::sync::atomic::Ordering::Acquire)
            || !host.session_still_valid(&session.auth).await
        {
            return Err(RpcErrorData::new(ApplicationErrorCode::Unauthorized, false));
        }
        if request.method == method::AGENT_DOWNLOAD_DIAGNOSTICS_PLAN {
            return self
                .plan(host, session, parse_params(request.params)?)
                .await;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(stale());
        }
        match request.method.as_str() {
            method::AGENT_DOWNLOAD_DIAGNOSTICS_SNAPSHOT => {
                let scope: Scope = parse_params(request.params)?;
                if scope.task_id.as_ref().is_some_and(|id| {
                    id.is_empty() || id.len() > 512 || id.chars().any(char::is_control)
                }) {
                    return Err(invalid_field("taskId"));
                }
                let (review, report) = snapshot(&host.events, scope.task_id, None);
                *state = Some(review);
                to_value(report)
            }
            method::AGENT_DOWNLOAD_DIAGNOSTICS_CANCEL => {
                let Ticket { ticket } = parse_params(request.params)?;
                if let Some(review) = state.as_mut() {
                    if review
                        .ticket
                        .as_ref()
                        .is_some_and(|pending| pending.id == ticket)
                    {
                        review.ticket = None;
                    }
                    if let Some((key, cancel)) = &review.running
                        && *key == ticket
                    {
                        cancel.cancel();
                    }
                }
                Ok(Value::Null)
            }
            _ => Err(invalid_field("method")),
        }
    }

    pub(super) async fn run(
        &self,
        host: &GatewayService,
        session: &SessionContext,
        params: Option<Value>,
    ) -> Result<Value, RpcErrorData> {
        let Ticket { ticket } = parse_params(params)?;
        if self.closed.load(std::sync::atomic::Ordering::Acquire)
            || !host.session_still_valid(&session.auth).await
        {
            return Err(stale());
        }
        let (scope, (dir, cancel)) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let review = state.as_mut().ok_or_else(stale)?;
            review.validate(host)?;
            (Arc::clone(&review.scope), review.start(&ticket)?)
        };
        let _cancel_on_drop = cancel.clone().drop_guard();
        let mut probe = std::pin::pin!(host.daemon.call::<_, Finding>(
            method::DAEMON_DIAGNOSTICS_DIRECTORY,
            Some(serde_json::json!({"action":"run","key":dir.key})),
        ));
        let result = await_probe(&cancel, async {
            loop {
                tokio::select! {
                    result = &mut probe => return result,
                    () = scope.reauthorize.notified() => {
                        if !host.session_still_valid(&session.auth).await {
                            cancel.cancel();
                            return Err(stale());
                        }
                    }
                }
            }
        })
        .await;
        let authorized = result.is_err() || host.session_still_valid(&session.auth).await;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let review = state.as_mut().ok_or_else(stale)?;
        if !review
            .running
            .as_ref()
            .is_some_and(|(key, _)| key == &ticket)
        {
            return Err(stale());
        }
        review.running = None;
        if scope.retired.is_cancelled() {
            return Err(stale());
        }
        let result = result?;
        if !authorized {
            return Err(stale());
        }
        if cancel.is_cancelled() {
            return Err(RpcErrorData::new(ApplicationErrorCode::Cancelled, false));
        }
        // Keep the original scope alive through the replacement projection read.
        let (next, report) = snapshot(&host.events, scope.task_id.clone(), Some(result));
        review.validate(host)?;
        if next.scope.directory != scope.directory || next.scope.status != scope.status {
            return Err(stale());
        }
        *state = Some(next);
        to_value(report)
    }
}

// Dropping the join handle releases the RPC lane, not the worker's directory handle.
// A blocked filesystem call can finish later; the worker still owns cleanup.
async fn await_probe(
    cancel: &CancellationToken,
    probe: impl Future<Output = Result<Finding, RpcErrorData>>,
) -> Result<Finding, RpcErrorData> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(RpcErrorData::new(ApplicationErrorCode::Cancelled, false)),
        () = tokio::time::sleep(Duration::from_secs(10)) => {
            cancel.cancel();
            Err(RpcErrorData::new(ApplicationErrorCode::Timeout, true))
        }
        result = probe => result,
    }
}
