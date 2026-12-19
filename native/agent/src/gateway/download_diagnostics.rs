//! Passive reports use only the host projection. Active checks are never inferred from a URL.
mod facts;
mod queues;
#[cfg(test)]
mod tests;

use cap_std::fs::{Dir, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

use fluxdown_protocol::daemon::WsServerMsg;
use fluxdown_protocol::download_diagnostics::{Finding, Plan, Report};
use fluxdown_protocol::event::{AgentEvent, AgentSnapshot, DaemonEvent, ServiceEvent};
use fluxdown_protocol::{ApplicationErrorCode, EventFrame, RpcErrorData, RpcRequest, method};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    GatewayService, SessionContext, internal_error, invalid_field, parse_params, to_value,
};

#[derive(Default)]
pub(super) struct Session {
    state: Mutex<Option<Review>>,
    closed: std::sync::atomic::AtomicBool,
}

struct Pending {
    id: String,
    deadline: Instant,
    dir: Dir,
    _stop_timer: tokio_util::sync::DropGuard,
}

struct Review {
    report_id: String,
    task_id: Option<String>,
    status: Option<i32>,
    game_limit: u64,
    queues: queues::Scope,
    directory: String,
    changes: broadcast::Receiver<Arc<EventFrame>>,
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

fn game_limit(mode: &fluxdown_protocol::GameModeStatusDto) -> u64 {
    if mode.active {
        mode.effective_download_limit_bytes
    } else {
        0
    }
}

impl Review {
    fn invalidated(&mut self, event: &ServiceEvent) -> bool {
        let id = self.task_id.as_deref();
        let event = match event {
            ServiceEvent::Agent(
                AgentEvent::DaemonSnapshotReplaced(_)
                | AgentEvent::DaemonConnectionChanged(_)
                | AgentEvent::SessionChanged(_),
            ) => return true,
            ServiceEvent::Agent(AgentEvent::GameModeChanged(mode)) => {
                return game_limit(mode) != self.game_limit;
            }
            ServiceEvent::Agent(AgentEvent::Daemon(event)) | ServiceEvent::Daemon(event) => event,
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
            ) => id.is_some_and(|task| self.queues.position_changed(task, message)),
            DaemonEvent::ConfigChanged(_)
            | DaemonEvent::SnapshotReplaced(_)
            | DaemonEvent::TablesReloading { .. }
            | DaemonEvent::Engine(WsServerMsg::TasksSnapshot { .. }) => true,
            DaemonEvent::SelectionPending(request) => Some(request.task_id.as_str()) == id,
            DaemonEvent::SelectionResolved { .. } => id.is_some(),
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

    fn validate(&mut self, host: &GatewayService) -> Result<(), RpcErrorData> {
        if self.directory.is_empty()
            || !host
                .events
                .inspect(|s| target(s, self.task_id.as_deref()).0 == self.directory)
        {
            return Err(stale());
        }
        self.drain_changes()
    }

    fn drain_changes(&mut self) -> Result<(), RpcErrorData> {
        loop {
            match self.changes.try_recv() {
                Ok(frame) if !self.invalidated(&frame.event) => continue,
                Err(broadcast::error::TryRecvError::Empty) => return Ok(()),
                _ => {
                    self.directory.clear();
                    return Err(stale());
                }
            }
        }
    }

    fn start(&mut self, ticket: &str) -> Result<(Dir, CancellationToken), RpcErrorData> {
        let pending = self.ticket.as_ref().ok_or_else(stale)?;
        if pending.id != ticket || self.running.is_some() || Instant::now() >= pending.deadline {
            return Err(stale());
        }
        let dir = self.ticket.take().ok_or_else(stale)?.dir;
        let cancel = CancellationToken::new();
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
    host: &GatewayService,
    task_id: Option<String>,
    extra: Option<Finding>,
) -> (Review, Report) {
    let changes = host.events.subscribe();
    let (directory, status, game_limit, queues, mut findings) = host.events.inspect(|s| {
        let (directory, status) = target(s, task_id.as_deref());
        let findings = facts::findings(s, task_id.as_deref());
        (
            directory.to_owned(),
            status,
            game_limit(&s.game_mode),
            queues::Scope::capture(&s.daemon, task_id.as_deref(), &findings),
            findings,
        )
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
    let checks = if Path::new(&directory).is_absolute() && !directory.chars().any(char::is_control)
    {
        vec!["directory".to_owned()]
    } else {
        Vec::new()
    };
    let review = Review {
        report_id: report_id.clone(),
        task_id: task_id.clone(),
        status,
        game_limit,
        queues,
        directory,
        changes,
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
        let deadline = Instant::now() + Duration::from_secs(60);
        let stop = CancellationToken::new();
        review.ticket = Some(Pending {
            id: id.clone(),
            deadline,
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
                || !Path::new(&review.directory).is_absolute()
                || review.directory.chars().any(char::is_control)
            {
                return Err(invalid_field("checks"));
            }
            review.ticket = None;
            review.directory.clone()
        };
        // Resolve once, off the gateway thread. No file is created until confirmation.
        let open = tokio::task::spawn_blocking(move || {
            Dir::open_ambient_dir(directory, cap_std::ambient_authority())
        });
        let dir = tokio::time::timeout(Duration::from_secs(5), open)
            .await
            .map_err(|_| RpcErrorData::new(ApplicationErrorCode::Timeout, true))?
            .map_err(|error| internal_error("open diagnostic directory", error))?
            .map_err(|_| stale())?;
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
        let ticket = self.issue(review, dir);
        to_value(Plan {
            ticket,
            target: review.directory.clone(),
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
                let (review, report) = snapshot(host, scope.task_id, None);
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
        let mut events = host.events.subscribe();
        let (directory, (dir, cancel)) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let review = state.as_mut().ok_or_else(stale)?;
            review.validate(host)?;
            (review.directory.clone(), review.start(&ticket)?)
        };
        let worker = cancel.clone();
        let _cancel_on_drop = cancel.clone().drop_guard();
        let mut probe =
            tokio::task::spawn_blocking(move || write_probe(&dir, Path::new(&directory), &worker));
        let result = await_probe(&cancel, async {
            loop {
                tokio::select! {
                    result = &mut probe => break result.map_err(|error| internal_error("directory probe", error)),
                    frame = events.recv() => {
                        if frame.is_err() || !host.session_still_valid(&session.auth).await
                            // Drain the original subscription exactly once, including rank deltas.
                            || self.state.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
                                .is_none_or(|review| review.drain_changes().is_err())
                        {
                            cancel.cancel();
                            return Err(stale());
                        }
                    }
                }
            }
        }).await;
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
        let result = result?;
        if !authorized {
            return Err(stale());
        }
        if cancel.is_cancelled() {
            return Err(RpcErrorData::new(ApplicationErrorCode::Cancelled, false));
        }
        // Keep the original subscription through the projection read, including A → B → A.
        let (next, report) = snapshot(host, review.task_id.clone(), Some(result));
        review.validate(host)?;
        if next.directory != review.directory || next.status != review.status {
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

#[cfg(unix)]
fn same_directory(dir: &Dir, path: &Path) -> std::io::Result<bool> {
    use cap_std::fs::MetadataExt;
    let original = dir.dir_metadata()?;
    let current = Dir::open_ambient_dir(path, cap_std::ambient_authority())?.dir_metadata()?;
    Ok(original.dev() == current.dev() && original.ino() == current.ino())
}

#[cfg(windows)]
fn same_directory(dir: &Dir, path: &Path) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    fn identity(dir: &Dir) -> std::io::Result<FILE_ID_INFO> {
        // Stable cap-std metadata does not expose Windows volume and 128-bit file IDs.
        let handle = HANDLE(dir.as_raw_handle());
        let mut info = FILE_ID_INFO::default();
        let output = std::ptr::from_mut(&mut info).cast();
        let size = std::mem::size_of::<FILE_ID_INFO>() as u32;
        // SAFETY: dir owns the live handle for this synchronous call. FileIdInfo writes
        // exactly one properly aligned FILE_ID_INFO, which is used only after success.
        unsafe { GetFileInformationByHandleEx(handle, FileIdInfo, output, size) }
            .map_err(std::io::Error::other)?;
        Ok(info)
    }

    let current = Dir::open_ambient_dir(path, cap_std::ambient_authority())?;
    Ok(identity(dir)? == identity(&current)?)
}

fn write_probe(dir: &Dir, directory: &Path, cancel: &CancellationToken) -> Finding {
    let path = format!(".fluxdown-probe-{}", Uuid::new_v4());
    let mut result = Finding {
        code: "directoryFailed".into(),
        layer: "device".into(),
        level: "error".into(),
        ..Finding::default()
    };
    if cancel.is_cancelled()
        || !matches!(same_directory(dir, directory), Ok(true))
        || cancel.is_cancelled()
    {
        return result;
    }
    let mut file = match dir.open_with(&path, OpenOptions::new().create_new(true).write(true)) {
        Ok(file) => file,
        Err(error) => {
            tracing::debug!(kind = ?error.kind(), "directory probe creation failed");
            return result;
        }
    };
    let written = if cancel.is_cancelled() {
        Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "cancelled",
        ))
    } else {
        file.write_all(b"FluxDown").and_then(|()| file.flush())
    };
    drop(file);
    if let Err(error) = dir.remove_file(&path) {
        tracing::warn!(kind = ?error.kind(), "directory probe cleanup failed");
        result.code = "directoryCleanup".into();
    } else if let Err(error) = written {
        tracing::debug!(kind = ?error.kind(), "directory probe write failed");
    } else if !cancel.is_cancelled() && matches!(same_directory(dir, directory), Ok(true)) {
        result.code = "directoryOk".into();
        result.level = "ok".into();
    }
    result
}
