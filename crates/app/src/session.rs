//! 单一 agent 会话实体：所有快照 / 事件的唯一入口，向任意数量窗口的任意能力视图广播。
//!
//! 视图通过 [attach] 订阅：从持续折叠的同源快照秒开首帧，后续沿单会话
//! 的严格事件游标更新；订阅随视图销毁自动解除。
//!
//! 连接态对视图有宽限：启动时首个快照、断线后的重连快照只要在 [`OFFLINE_NOTICE_GRACE`]
//! 内到达，视图就不会进入「正在连接」只读态（期间发出的命令由客户端排队，重连后送达）。
//! 本进程冷启动了后台服务时，首个快照的宽限放宽到 [`COLD_START_GRACE`]。超过宽限仍未连上才
//! 广播 [`SessionSignal::Stale`]。

use std::sync::Arc;
use std::time::Duration;

use fluxdown_protocol::{
    AgentEvent, AgentSnapshot, CompletedTaskWindowResume, DaemonEvent, EventFrame, FrameVerdict,
    RpcErrorData, ServiceEvent, Snapshot, SnapshotBody, TaskWindowLaunch, WsServerMsg,
    accepted_runtime_status, apply_agent_event, judge_frame,
};
use gpui::{App, Context, Entity, EventEmitter};

use crate::agent_client::{AgentClient, AgentClientEvent, TablesLoaded};
use crate::service_failure::ServiceFailure;

/// 断线（含启动时尚未连上）多久仍未恢复才告知视图。本机回环重连与热启动首个快照都远低于此值。
const OFFLINE_NOTICE_GRACE: Duration = Duration::from_millis(800);
/// 本进程拉起了 agent 时首个快照的宽限：拉起 agent 并完成装配通常在 1s 内，但落在
/// [`OFFLINE_NOTICE_GRACE`] 附近；界面在此期间不开窗 / 不显示连接态，而不是先闪「正在连接」。
/// 到期仍未连上才按离线呈现。
const COLD_START_GRACE: Duration = Duration::from_secs(5);

/// 会话向订阅者广播的信号。
pub enum SessionSignal {
    /// 连接 / 重连后的全量快照。
    Snapshot(Arc<Snapshot>),
    /// 单个事件帧。
    Event(Arc<EventFrame>),
    /// 连接断开超过宽限仍未恢复，视图进入只读的「正在连接」态。
    Stale,
    /// 不可恢复错误（协议不兼容 / 未授权）。
    Fatal(RpcErrorData),
    /// agent 已完全退出（`system.shutdown`）：界面应随之退出。
    ServiceStopped,
    /// agent 无法被拉起或反复启动即退出：界面应展示原因；视图随之进入只读态。
    ServiceFailed(Arc<ServiceFailure>),
}

/// agent 会话状态：最近一次全量快照与连接健康度。
pub struct AgentSession {
    _client: Arc<AgentClient>,
    latest: Option<Arc<Snapshot>>,
    tray_downloads_sequence: u64,
    /// 连接当前不可用（事件帧不再并入快照）。
    stale: bool,
    /// 已向视图广播离线（宽限已过或不可恢复）。
    offline_notified: bool,
    /// 宽限计时器代际：新快照到达即作废在途计时。
    offline_generation: u64,
    /// 冷启动宽限已启用过：agent 反复拉起失败时不无限顺延离线告知。
    cold_start_grace_armed: bool,
    /// 当前连接的 agent 在 `system.hello` 里通告的能力；尚未连上过为空。
    capabilities: Vec<String>,
    completed_resumes: CompletedResumes,
    ui_ready: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskLaunchBootstrap {
    Waiting,
    Legacy,
    Settled,
}

impl TaskLaunchBootstrap {
    fn connected(negotiated: bool, delivered: bool) -> Self {
        match (negotiated, delivered) {
            (false, _) => Self::Legacy,
            (true, false) => Self::Waiting,
            (true, true) => Self::Settled,
        }
    }

    pub(crate) fn legacy_task(self, task_id: String) -> Option<String> {
        (self == Self::Legacy).then_some(task_id)
    }
}

#[derive(Default)]
struct CompletedResumes {
    pending: Vec<CompletedTaskWindowResume>,
    tasks_sampled_through: u64,
}

impl CompletedResumes {
    fn replace_snapshot(&mut self, snapshot: &Snapshot, same_epoch: bool) {
        self.tasks_sampled_through = snapshot.sequence;
        let Some(body) = agent_body(snapshot).filter(|_| same_epoch) else {
            self.pending.clear();
            return;
        };
        // A reconnect skips frames up to the replacement snapshot. Status alone
        // cannot distinguish two completed runs of the same task.
        self.pending.retain(|proof| {
            proof.sequence.is_some()
                && body.task_window_completed_runs.get(&proof.task_id) == Some(&proof.run_id)
        });
    }

    fn enqueue(&mut self, proof: CompletedTaskWindowResume) {
        if !self
            .pending
            .iter()
            .any(|entry| entry.run_id == proof.run_id)
        {
            self.pending.push(proof);
        }
    }

    fn tables_loaded(&mut self, sampled_through: u64) {
        self.tasks_sampled_through = self.tasks_sampled_through.max(sampled_through);
    }

    fn observe(&mut self, frame: &EventFrame) {
        if self.pending.is_empty() {
            return;
        }
        let ServiceEvent::Agent(event) = &frame.event else {
            return;
        };
        if event.replaces_daemon_snapshot() {
            self.pending.retain(|proof| {
                proof
                    .sequence
                    .is_some_and(|sequence| sequence >= frame.sequence)
            });
            return;
        }
        self.pending.retain(|proof| {
            let Some(sequence) = proof.sequence else {
                return true;
            };
            if frame.sequence <= sequence {
                return true;
            }
            let id = &proof.task_id;
            !match event {
                AgentEvent::Daemon(DaemonEvent::TaskChanged(task)) => {
                    &task.task_id == id && task.status != 3
                }
                AgentEvent::Daemon(DaemonEvent::TasksChanged(tasks)) => tasks
                    .iter()
                    .any(|task| &task.task_id == id && task.status != 3),
                AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TaskProgress {
                    task_id,
                    status,
                    ..
                })) => task_id == id && *status != 3,
                AgentEvent::Daemon(DaemonEvent::TaskDeleted { task_id }) => task_id == id,
                AgentEvent::Daemon(DaemonEvent::TasksDeleted { task_ids }) => task_ids.contains(id),
                AgentEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TasksSnapshot { tasks })) => {
                    !tasks
                        .iter()
                        .any(|task| &task.task_id == id && task.status == 3)
                }
                _ => false,
            }
        });
    }

    fn can_resolve(&self, snapshot: &Snapshot) -> bool {
        self.pending.iter().any(|proof| {
            proof
                .sequence
                .is_none_or(|sequence| sequence <= snapshot.sequence)
        }) && snapshot.sequence >= self.tasks_sampled_through
            && agent_body(snapshot).is_some_and(|body| !body.daemon.tables_loading())
    }

    fn resolve(&mut self, snapshot: &Snapshot) -> Vec<CompletedTaskWindowResume> {
        if !self.can_resolve(snapshot) {
            return Vec::new();
        }
        let Some(body) = agent_body(snapshot) else {
            return Vec::new();
        };
        self.pending
            .extract_if(.., |proof| {
                proof
                    .sequence
                    .is_none_or(|sequence| sequence <= snapshot.sequence)
            })
            .filter(|proof| {
                body.daemon
                    .task(&proof.task_id)
                    .is_some_and(|task| task.status == 3)
            })
            .collect()
    }
}

/// Sent before the handshake snapshot signal so interrupted confirmations
/// that are still pending can be offered again.
pub(crate) struct PendingCaptureReoffers(pub Vec<String>);

/// Revoke session-bound permissions immediately, independently of the UI's offline grace period.
pub(crate) struct SessionCapabilitiesRevoked;

impl EventEmitter<SessionSignal> for AgentSession {}
impl EventEmitter<PendingCaptureReoffers> for AgentSession {}
impl EventEmitter<SessionCapabilitiesRevoked> for AgentSession {}

impl AgentSession {
    /// 创建会话并开始启动宽限计时：首个快照在宽限内到达则视图全程不见连接态。
    pub fn new(client: Arc<AgentClient>, cx: &mut Context<Self>) -> Self {
        let mut session = Self {
            _client: client,
            latest: None,
            tray_downloads_sequence: 0,
            stale: true,
            capabilities: Vec::new(),
            offline_notified: false,
            offline_generation: 0,
            cold_start_grace_armed: false,
            completed_resumes: CompletedResumes::default(),
            ui_ready: false,
        };
        session.schedule_offline_notice(OFFLINE_NOTICE_GRACE, cx);
        session
    }

    /// 最近一次同源完整投影（已折叠有序事件）。
    #[must_use]
    pub fn latest(&self) -> Option<&Arc<Snapshot>> {
        self.latest.as_ref()
    }

    /// 最近快照的 agent 主体。
    #[must_use]
    pub fn agent_snapshot(&self) -> Option<&AgentSnapshot> {
        self.latest.as_deref().and_then(agent_body)
    }

    /// Live projection for checks that must not interpret a disconnected host's data as current.
    pub(crate) fn current_agent_snapshot(&self) -> Option<&AgentSnapshot> {
        if self.stale {
            return None;
        }
        self.agent_snapshot()
    }

    /// 任务表 / 队列位置表仍在分页载入：投影里的 `tasks` 只是占位，不是完整列表，调用方
    /// 不得据它推断「任务不存在 / 已删除 / 全部」。
    #[must_use]
    pub fn tables_loading(&self) -> bool {
        self.agent_snapshot()
            .is_some_and(|body| body.daemon.tables_loading())
    }

    pub(crate) fn tray_downloads_ready(&self) -> bool {
        !self.stale
            && self.agent_snapshot().is_some_and(|body| {
                body.daemon_connected
                    && !body.daemon.tables_loading()
                    && body
                        .preferences
                        .values
                        .get("desktop.tray_download_status")
                        .and_then(serde_json::Value::as_bool)
                        != Some(false)
            })
    }

    pub(crate) fn tray_downloads_sequence(&self) -> u64 {
        self.tray_downloads_sequence
    }

    /// 已可呈现界面：拿到快照，或已确认离线（宽限已过 / 不可恢复），不必再等。
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.latest.is_some() || self.offline_notified
    }

    /// 当前已连接会话的代际；重连后即使 agent epoch 相同也会变化。
    pub(crate) fn connected_generation(&self) -> Option<u64> {
        self.current_agent_snapshot()
            .map(|_| self.offline_generation)
    }

    /// 当前连接的 agent 是否通告了某项能力（`system.hello.capabilities`）。
    #[must_use]
    pub fn supports(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|item| item == capability)
    }

    pub(crate) fn task_launch_bootstrap(&self) -> TaskLaunchBootstrap {
        if self.current_agent_snapshot().is_none() {
            return if self.offline_notified {
                TaskLaunchBootstrap::Settled
            } else {
                TaskLaunchBootstrap::Waiting
            };
        }
        TaskLaunchBootstrap::connected(
            self.supports(fluxdown_protocol::method::CAPABILITY_CLIENT_UI_READY),
            self.ui_ready && self.completed_resumes.pending.is_empty(),
        )
    }

    /// 把一批客户端事件逐个转为 [`SessionSignal`] 广播。
    pub fn ingest(&mut self, events: Vec<AgentClientEvent>, cx: &mut Context<Self>) {
        for event in events {
            match event {
                AgentClientEvent::Snapshot {
                    snapshot,
                    pending_capture_reoffers,
                } => {
                    self.ui_ready = false;
                    self._client
                        .submissions
                        .set_ready(agent_body(&snapshot).is_some_and(|body| body.daemon_connected));
                    let same_epoch = self
                        .latest
                        .as_ref()
                        .is_some_and(|old| old.epoch == snapshot.epoch);
                    self.completed_resumes
                        .replace_snapshot(&snapshot, same_epoch);
                    let snapshot = Arc::new(*snapshot);
                    self.tray_downloads_sequence = snapshot.sequence;
                    self.latest = Some(Arc::clone(&snapshot));
                    self.stale = false;
                    self.offline_notified = false;
                    self.offline_generation = self.offline_generation.wrapping_add(1);
                    if !pending_capture_reoffers.is_empty() {
                        cx.emit(PendingCaptureReoffers(pending_capture_reoffers));
                    }
                    cx.emit(SessionSignal::Snapshot(snapshot));
                }
                AgentClientEvent::Event(mut frame) => {
                    let tray_changed = cfg!(windows)
                        && self
                            .agent_snapshot()
                            .is_some_and(|body| affects_tray_downloads(&body.daemon, &frame.event));
                    match self
                        .latest
                        .as_mut()
                        .map(|snapshot| apply_frame(Arc::make_mut(snapshot), &mut frame))
                    {
                        Some(Ok(true)) if !self.stale => {
                            self.completed_resumes.observe(&frame);
                            if tray_changed {
                                self.tray_downloads_sequence = frame.sequence;
                            }
                            match &frame.event {
                                ServiceEvent::Agent(AgentEvent::DaemonConnectionChanged(ready)) => {
                                    self._client.submissions.set_ready(*ready);
                                }
                                ServiceEvent::Agent(AgentEvent::DaemonSnapshotReplaced(_)) => {
                                    self._client.submissions.set_ready(true);
                                }
                                _ => {}
                            }
                            cx.emit(SessionSignal::Event(Arc::new(*frame)));
                        }
                        Some(Ok(_)) => {}
                        _ => self.go_stale(cx),
                    }
                }
                AgentClientEvent::Capabilities(capabilities) => self.capabilities = capabilities,
                AgentClientEvent::UiReady(launches) => {
                    self.ui_ready = true;
                    self.deliver_task_launches(launches, cx);
                }
                AgentClientEvent::CaptureLaunches(launches) => {
                    self.deliver_task_launches(launches, cx);
                }
                AgentClientEvent::Stale => self.go_stale(cx),
                AgentClientEvent::TablesLoaded(loaded) => {
                    let sampled_through = loaded.tasks_sampled_through;
                    let installed = self
                        .latest
                        .as_mut()
                        .is_some_and(|snapshot| install_tables(Arc::make_mut(snapshot), *loaded));
                    match self.latest.as_ref() {
                        Some(snapshot) if installed => {
                            self.completed_resumes.tables_loaded(sampled_through);
                            if !self.stale {
                                cx.emit(SessionSignal::Snapshot(Arc::clone(snapshot)));
                            }
                        }
                        // 载入的表与会话投影对不上（epoch / 游标不符）：投影不可信，等重连。
                        _ => self.go_stale(cx),
                    }
                }
                // 冷启动的首连：尚未拿到过快照、也未宣告离线时放宽一次宽限（重连期间的重新拉起
                // 不放宽；反复拉起也只放宽一次）。
                AgentClientEvent::ServiceStarting => {
                    if self.latest.is_none()
                        && !self.offline_notified
                        && !self.cold_start_grace_armed
                    {
                        self.cold_start_grace_armed = true;
                        self.schedule_offline_notice(COLD_START_GRACE, cx);
                    }
                }
                AgentClientEvent::Fatal(error) => {
                    self.notify_offline_now();
                    cx.emit(SessionSignal::Fatal(error));
                }
                AgentClientEvent::ServiceStopped => {
                    self.notify_offline_now();
                    cx.emit(SessionSignal::ServiceStopped);
                }
                AgentClientEvent::ServiceFailed(failure) => {
                    self.notify_offline_now();
                    cx.emit(SessionSignal::ServiceFailed(Arc::new(failure)));
                }
            }
        }
        if !self.stale
            && self
                .latest
                .as_deref()
                .is_some_and(|snapshot| self.completed_resumes.can_resolve(snapshot))
        {
            // Recheck on the entity when the preceding projection signals have
            // reached the progress-window tracker, not a captured older row.
            let session = cx.entity();
            App::defer(cx, move |cx| {
                let proofs = session.update(cx, |session, cx| {
                    if session.stale {
                        return Vec::new();
                    }
                    let proofs = session.latest.as_deref().map_or_else(Vec::new, |snapshot| {
                        session.completed_resumes.resolve(snapshot)
                    });
                    cx.notify();
                    proofs
                });
                for proof in proofs {
                    crate::progress_windows::completed_external_resume(proof, cx);
                }
            });
        }
        cx.notify();
    }

    fn deliver_task_launches(
        &mut self,
        mut launches: Vec<TaskWindowLaunch>,
        cx: &mut Context<Self>,
    ) {
        for launch in launches.extract_if(.., |launch| {
            matches!(launch, TaskWindowLaunch::CompletedResume(_))
        }) {
            if let TaskWindowLaunch::CompletedResume(proof) = launch {
                self.completed_resumes.enqueue(proof);
            }
        }
        if launches.is_empty() {
            return;
        }
        // Let preceding snapshot and replay signals populate the window tracker first.
        App::defer(cx, move |cx| {
            for launch in launches {
                match launch {
                    TaskWindowLaunch::Started(id) => {
                        crate::progress_windows::user_started_on_launch(id, cx);
                    }
                    TaskWindowLaunch::Resumed(id) => {
                        crate::progress_windows::external_resumed(id, cx);
                    }
                    TaskWindowLaunch::CompletedResume(_) => unreachable!(),
                }
            }
        });
    }

    /// 连接中断：立即停止并帧，但只在宽限内仍未恢复时才告知视图。
    fn go_stale(&mut self, cx: &mut Context<Self>) {
        self._client.submissions.set_ready(false);
        if self.stale {
            return;
        }
        self.stale = true;
        cx.emit(SessionCapabilitiesRevoked);
        self.schedule_offline_notice(OFFLINE_NOTICE_GRACE, cx);
    }

    /// 重新计时离线告知：作废在途计时，`grace` 后仍未恢复才广播 [`SessionSignal::Stale`]。
    fn schedule_offline_notice(&mut self, grace: Duration, cx: &mut Context<Self>) {
        self.offline_generation = self.offline_generation.wrapping_add(1);
        let generation = self.offline_generation;
        cx.spawn(async move |session, cx| {
            cx.background_executor().timer(grace).await;
            if let Err(error) = session.update(cx, |session, cx| {
                if session.stale
                    && !session.offline_notified
                    && session.offline_generation == generation
                {
                    session.notify_offline_now();
                    cx.emit(SessionSignal::Stale);
                    cx.notify();
                }
            }) {
                log::debug!("view or window released before lifecycle update: {error:#}");
            }
        })
        .detach();
    }

    /// 视图即将进入离线态：快照中的运行态作废（晚打开的视图也不显示过期速度）。
    fn notify_offline_now(&mut self) {
        self._client.submissions.set_ready(false);
        self.stale = true;
        self.offline_notified = true;
        // The existing grace timer preserves proofs across a quick reconnect.
        // Once it expires, no undelivered proof may keep a windowless UI alive.
        self.completed_resumes.pending.clear();
        self.offline_generation = self.offline_generation.wrapping_add(1);
        if let Some(snapshot) = self.latest.as_mut()
            && let SnapshotBody::Agent(body) = &mut Arc::make_mut(snapshot).body
        {
            body.daemon_connected = false;
            body.daemon.task_runtime.clear();
        }
    }
}

/// 快照 / 事件消费者：每个能力视图实现一次，由 [`attach`] 驱动。
pub trait SessionConsumer: Sized + 'static {
    fn replace_snapshot(&mut self, snapshot: &AgentSnapshot, cx: &mut Context<Self>);
    fn apply_event(&mut self, event: &ServiceEvent, cx: &mut Context<Self>);
    fn mark_stale(&mut self, cx: &mut Context<Self>);
}

/// 快照主体（agent 角色）。
#[must_use]
pub fn agent_body(snapshot: &Snapshot) -> Option<&AgentSnapshot> {
    match &snapshot.body {
        SnapshotBody::Agent(body) => Some(body),
        SnapshotBody::Daemon(_) => None,
    }
}

/// 仅订阅唯一 AgentSession；同线程同步首帧，没有额外窗口连接或异步快照回放。
pub fn attach<V: SessionConsumer>(session: &Entity<AgentSession>, view: &Entity<V>, cx: &mut App) {
    view.update(cx, |_, cx| {
        cx.subscribe(session, move |view, _, signal, cx| match signal {
            SessionSignal::Event(frame) => view.apply_event(&frame.event, cx),
            SessionSignal::Snapshot(snapshot) => {
                if let Some(body) = agent_body(snapshot) {
                    view.replace_snapshot(body, cx);
                }
            }
            SessionSignal::Stale
            | SessionSignal::Fatal(_)
            | SessionSignal::ServiceStopped
            | SessionSignal::ServiceFailed(_) => {
                view.mark_stale(cx);
            }
        })
        .detach();
    });
    let (latest, offline) = {
        let session = session.read(cx);
        (session.latest.clone(), session.offline_notified)
    };
    if let Some(body) = latest.as_deref().and_then(agent_body) {
        view.update(cx, |view, cx| view.replace_snapshot(body, cx));
    }
    if offline {
        view.update(cx, |view, cx| view.mark_stale(cx));
    }
}

fn affects_tray_downloads(
    daemon: &fluxdown_protocol::DaemonSnapshot,
    event: &ServiceEvent,
) -> bool {
    use fluxdown_protocol::WsServerMsg;

    match event {
        ServiceEvent::Agent(
            AgentEvent::DaemonConnectionChanged(_) | AgentEvent::DaemonSnapshotReplaced(_),
        ) => true,
        ServiceEvent::Agent(AgentEvent::Daemon(event)) => match event {
            DaemonEvent::SnapshotReplaced(_)
            | DaemonEvent::TablesReloading { .. }
            | DaemonEvent::TaskChanged(_)
            | DaemonEvent::TasksChanged(_)
            | DaemonEvent::TaskDeleted { .. }
            | DaemonEvent::TasksDeleted { .. } => true,
            DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id,
                status,
                error_message,
                ..
            }) => daemon
                .task(task_id)
                .is_some_and(|row| row.status != *status || row.error_message != *error_message),
            DaemonEvent::RuntimeStatsChanged(stats) => {
                daemon.runtime_stats.retry_pending_tasks != 0 && stats.retry_pending_tasks == 0
            }
            _ => false,
        },
        _ => false,
    }
}

#[cfg(test)]
#[test]
fn tray_downloads_ignores_progress_without_a_status_change() -> Result<(), serde_json::Error> {
    use fluxdown_protocol::{DaemonSnapshot, WsServerMsg};

    let row = serde_json::from_value(serde_json::json!({
        "taskId": "seen", "url": "https://example.com/file", "fileName": "file",
        "saveDir": "/tmp", "status": 1, "downloadedBytes": 10,
        "totalBytes": 100, "createdAt": "1",
    }))?;
    let mut daemon = DaemonSnapshot::default();
    daemon.install_tasks(vec![row]);
    let progress = |status| {
        let event = DaemonEvent::Engine(WsServerMsg::TaskProgress {
            task_id: "seen".into(),
            status,
            downloaded_bytes: 20,
            total_bytes: 100,
            speed: 10,
            upload_speed: 0,
            file_name: "file".into(),
            save_dir: "/tmp".into(),
            url: "https://example.com/file".into(),
            error_message: String::new(),
            uploaded_bytes: 0,
            seeding_status: 0,
            seeding_message: String::new(),
            seeding_time_secs: 0,
        });
        ServiceEvent::Agent(AgentEvent::Daemon(event))
    };
    assert!(!affects_tray_downloads(&daemon, &progress(1)));
    assert!(affects_tray_downloads(&daemon, &progress(3)));
    Ok(())
}

/// 把帧并入同一 epoch 的快照：旧帧（含快照已覆盖的）不可倒灌，缺口不可静默跳过；合并帧的
/// 覆盖区间可以越过快照游标，按 [`judge_frame`] 判定。
fn apply_frame(snapshot: &mut Snapshot, frame: &mut EventFrame) -> Result<bool, ()> {
    match judge_frame(&snapshot.epoch, snapshot.sequence, frame) {
        FrameVerdict::Skip => return Ok(false),
        FrameVerdict::Resync => return Err(()),
        FrameVerdict::Accept => {}
    }
    let (SnapshotBody::Agent(body), ServiceEvent::Agent(event)) =
        (&mut snapshot.body, &frame.event)
    else {
        return Err(());
    };
    let deliver = match event {
        AgentEvent::Daemon(DaemonEvent::TaskRuntimeChanged(runtime)) => {
            accepted_runtime_status(&body.daemon, runtime).is_some()
        }
        _ => true,
    };
    apply_agent_event(body, event);
    if deliver
        && let ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskRuntimeChanged(runtime))) =
            &mut frame.event
        && let Some(projected) = body.daemon.task_runtime.get(&runtime.task_id)
    {
        runtime.clone_from(projected);
    }
    snapshot.sequence = frame.sequence;
    Ok(deliver)
}

/// 把分页载入完成的表装入会话投影（与 [`AgentClientEvent::TablesLoaded`] 配对）。载入期间不
/// 应用任何帧，所以投影游标必须仍是基准帧；对不上返回 `false`。
fn install_tables(snapshot: &mut Snapshot, loaded: TablesLoaded) -> bool {
    if snapshot.epoch != loaded.epoch || snapshot.sequence != loaded.sequence {
        return false;
    }
    let SnapshotBody::Agent(body) = &mut snapshot.body else {
        return false;
    };
    if let Some(tasks) = loaded.tasks {
        body.daemon.install_tasks(tasks);
    }
    if let Some(queue) = loaded.queue {
        body.daemon.install_queue(queue);
    }
    true
}

macro_rules! forward_consumer {
    ($($view:ty),* $(,)?) => {
        $(
            impl SessionConsumer for $view {
                fn replace_snapshot(&mut self, snapshot: &AgentSnapshot, cx: &mut Context<Self>) {
                    <$view>::replace_snapshot(self, snapshot, cx);
                }
                fn apply_event(&mut self, event: &ServiceEvent, cx: &mut Context<Self>) {
                    <$view>::apply_event(self, event, cx);
                }
                fn mark_stale(&mut self, cx: &mut Context<Self>) {
                    <$view>::mark_stale(self, cx);
                }
            }
        )*
    };
}

forward_consumer!(
    fluxdown_ui_downloads::DownloadView,
    fluxdown_ui_downloads::QueueManagerView,
    fluxdown_ui_downloads::TaskDetailView,
    fluxdown_ui_downloads::GroupDetailView,
    fluxdown_ui_downloads::ProgressWindowView,
    fluxdown_ui_downloads::FileConflictView,
    fluxdown_ui_settings::SettingsStore,
    fluxdown_ui_account::AccountHost,
    fluxdown_ui_rss::RssView,
    fluxdown_ui_assistant::AssistantView,
    fluxdown_ui_offline::OfflineView,
    fluxdown_ui_extensions::ExtensionsView,
);

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{
        AgentEvent, CompletedTaskWindowResume, DaemonEvent, EventFrame, ServiceEvent, Snapshot,
        SnapshotBody, TaskRuntimeDto,
    };

    use super::{
        AgentSession, CompletedResumes, OFFLINE_NOTICE_GRACE, TaskLaunchBootstrap, apply_frame,
        install_tables,
    };
    use crate::agent_client::{AgentClientEvent, TablesLoaded, detached_test_client};

    fn runtime_frame(epoch: &str, sequence: u64, active: u32) -> EventFrame {
        EventFrame {
            epoch: epoch.to_owned(),
            sequence,
            previous: None,
            event: ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskRuntimeChanged(
                TaskRuntimeDto {
                    task_id: "task".into(),
                    sample_sequence: sequence,
                    active_transfers: Some(active),
                    ..Default::default()
                },
            ))),
        }
    }

    fn source_snapshot(epoch: &str, sequence: u64) -> Snapshot {
        let task = serde_json::from_value(serde_json::json!({
            "taskId":"task", "url":"https://example.com/x", "fileName":"x", "saveDir":"/tmp",
            "status":1, "downloadedBytes":0, "totalBytes":100, "errorMessage":"",
            "createdAt":"1", "proxyUrl":"", "queueId":"main", "checksum":""
        }))
        .expect("task fixture");
        let mut agent = fluxdown_protocol::AgentSnapshot::default();
        agent.daemon.tasks.push(task);
        Snapshot {
            epoch: epoch.into(),
            sequence,
            body: SnapshotBody::Agent(Box::new(agent)),
        }
    }

    #[test]
    fn late_view_sees_live_runtime_and_old_or_gapped_frames_never_rewind_it() {
        let mut snapshot = source_snapshot("a", 5);
        assert_eq!(
            apply_frame(&mut snapshot, &mut runtime_frame("a", 6, 3)),
            Ok(true)
        );
        assert_eq!(
            apply_frame(&mut snapshot, &mut runtime_frame("a", 6, 0)),
            Ok(false)
        );
        assert_eq!(
            apply_frame(&mut snapshot, &mut runtime_frame("b", 7, 0)),
            Err(())
        );
        assert_eq!(
            apply_frame(&mut snapshot, &mut runtime_frame("a", 8, 0)),
            Err(())
        );
        let SnapshotBody::Agent(ref body) = snapshot.body else {
            panic!("agent snapshot")
        };
        assert_eq!(body.daemon.task_runtime["task"].active_transfers, Some(3));
        assert_eq!(snapshot.sequence, 6);
        let mut older = runtime_frame("a", 7, 9);
        if let ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskRuntimeChanged(runtime))) =
            &mut older.event
        {
            runtime.sample_sequence = 5;
        }
        assert_eq!(apply_frame(&mut snapshot, &mut older), Ok(false));
        assert_eq!(snapshot.sequence, 7);
        let SnapshotBody::Agent(ref body) = snapshot.body else {
            panic!("agent snapshot")
        };
        assert_eq!(body.daemon.task_runtime["task"].active_transfers, Some(3));
        let mut complete = body.daemon.tasks[0].clone();
        complete.status = 4;
        let mut terminal = EventFrame {
            epoch: "a".into(),
            sequence: 8,
            previous: None,
            event: ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(complete))),
        };
        assert_eq!(apply_frame(&mut snapshot, &mut terminal), Ok(true));
        let mut late = runtime_frame("a", 9, 4);
        assert_eq!(apply_frame(&mut snapshot, &mut late), Ok(true));
        let ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskRuntimeChanged(runtime))) =
            late.event
        else {
            panic!("runtime event")
        };
        assert_eq!(runtime.active_transfers, Some(0));
        // 重连快照作为新 epoch 的唯一权威基线。
        let mut recovered = source_snapshot("b", 20);
        assert_eq!(
            apply_frame(&mut recovered, &mut runtime_frame("b", 21, 4)),
            Ok(true)
        );
        assert_eq!(
            apply_frame(&mut recovered, &mut runtime_frame("a", 7, 0)),
            Err(())
        );
        let SnapshotBody::Agent(body) = recovered.body else {
            panic!("agent snapshot")
        };
        assert_eq!(body.daemon.task_runtime["task"].active_transfers, Some(4));
    }

    #[test]
    fn tasks_changed_batch_applies_like_task_changed_for_later_runtime_samples() {
        let mut snapshot = source_snapshot("a", 5);
        assert_eq!(
            apply_frame(&mut snapshot, &mut runtime_frame("a", 6, 3)),
            Ok(true)
        );
        let SnapshotBody::Agent(body) = &snapshot.body else {
            panic!("agent snapshot")
        };
        let mut complete = body.daemon.tasks[0].clone();
        complete.status = 2;
        let mut added = complete.clone();
        added.task_id = "added".into();
        let mut batch = EventFrame {
            epoch: "a".into(),
            sequence: 7,
            previous: None,
            event: ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TasksChanged(vec![
                complete, added,
            ]))),
        };
        assert_eq!(apply_frame(&mut snapshot, &mut batch), Ok(true));
        let SnapshotBody::Agent(body) = &snapshot.body else {
            panic!("agent snapshot")
        };
        assert_eq!(body.daemon.tasks.len(), 2);
        let mut late = runtime_frame("a", 8, 4);
        assert_eq!(apply_frame(&mut snapshot, &mut late), Ok(true));
        let ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskRuntimeChanged(runtime))) =
            late.event
        else {
            panic!("runtime event")
        };
        assert_eq!(runtime.active_transfers, Some(0));
    }

    #[test]
    fn completed_task_drops_runtime_and_late_frames_are_not_delivered() {
        let mut snapshot = source_snapshot("a", 5);
        assert_eq!(
            apply_frame(&mut snapshot, &mut runtime_frame("a", 6, 3)),
            Ok(true)
        );
        let SnapshotBody::Agent(body) = &snapshot.body else {
            panic!("agent snapshot")
        };
        let mut complete = body.daemon.tasks[0].clone();
        complete.status = 3;
        let mut terminal = EventFrame {
            epoch: "a".into(),
            sequence: 7,
            previous: None,
            event: ServiceEvent::Agent(AgentEvent::Daemon(DaemonEvent::TaskChanged(complete))),
        };
        assert_eq!(apply_frame(&mut snapshot, &mut terminal), Ok(true));
        let SnapshotBody::Agent(body) = &snapshot.body else {
            panic!("agent snapshot")
        };
        assert!(body.daemon.task_runtime.is_empty());
        assert_eq!(
            apply_frame(&mut snapshot, &mut runtime_frame("a", 8, 4)),
            Ok(false)
        );
        let SnapshotBody::Agent(body) = &snapshot.body else {
            panic!("agent snapshot")
        };
        assert!(body.daemon.task_runtime.is_empty());
    }

    #[test]
    fn coalesced_frame_overlapping_the_cursor_applies_but_a_gap_still_resyncs() {
        let mut snapshot = source_snapshot("a", 5);
        // 覆盖 (3, 8]，快照已含 4..=5：区间越过游标仍接受，游标推进到 8。
        let mut merged = runtime_frame("a", 8, 3);
        merged.previous = Some(3);
        assert_eq!(apply_frame(&mut snapshot, &mut merged), Ok(true));
        assert_eq!(snapshot.sequence, 8);
        // 覆盖 (9, 12]：与游标 8 之间缺 9。
        let mut gapped = runtime_frame("a", 12, 1);
        gapped.previous = Some(9);
        assert_eq!(apply_frame(&mut snapshot, &mut gapped), Err(()));
        assert_eq!(snapshot.sequence, 8);
    }

    fn task_fixture(id: &str) -> fluxdown_protocol::TaskDto {
        serde_json::from_value(serde_json::json!({
            "taskId": id, "url": "https://example.com/x", "fileName": "x", "saveDir": "/tmp",
            "status": 1, "downloadedBytes": 0, "totalBytes": 100, "createdAt": "1"
        }))
        .expect("task fixture")
    }

    fn daemon_event_frame(sequence: u64, event: DaemonEvent) -> EventFrame {
        EventFrame {
            epoch: "a".to_owned(),
            sequence,
            previous: None,
            event: ServiceEvent::Agent(AgentEvent::Daemon(event)),
        }
    }

    #[test]
    fn delayed_ready_proof_cannot_repeat_a_dismissed_cold_launch_toast() {
        use fluxdown_ui_downloads::{
            ProgressWindowEffect, ProgressWindowPrefs, ProgressWindowTracker, StartOrigin,
            WindowContext,
        };

        let preferences = ProgressWindowPrefs {
            progress: false,
            completion: true,
        };
        let snapshot = completed_task_snapshot(3, 7);
        let mut tracker = ProgressWindowTracker::default();
        let snapshot_received = TaskLaunchBootstrap::connected(true, false);
        if let Some(id) = snapshot_received.legacy_task("task".to_owned()) {
            tracker.arm_created(&id, StartOrigin::External);
        }
        let early_toast = tracker.observe("task", 3, WindowContext::default(), preferences);
        // If an early toast was shown, it has already been dismissed here.
        // Neither an open window nor its cooldown can mask a second effect.
        let mut proofs = CompletedResumes::default();
        proofs.enqueue(resume_proof());
        let [proof]: [CompletedTaskWindowResume; 1] = proofs
            .resolve(&snapshot)
            .try_into()
            .expect("ready completion proof");
        assert!(tracker.arm_completed_resume(&proof.task_id, proof.run_id));
        let ready_toast = tracker.observe("task", 3, WindowContext::default(), preferences);
        assert_eq!(
            (early_toast, ready_toast),
            (None, Some(ProgressWindowEffect::OpenCompletion))
        );

        let legacy = TaskLaunchBootstrap::connected(false, false);
        let id = legacy
            .legacy_task("legacy".to_owned())
            .expect("old agent uses the CLI ID");
        assert!(tracker.arm_created(&id, StartOrigin::External));
        assert_eq!(
            tracker.observe(&id, 3, WindowContext::default(), preferences),
            Some(ProgressWindowEffect::OpenCompletion)
        );
    }

    #[gpui::test]
    fn disconnect_revokes_authorization_even_when_reconnected_within_ui_grace(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;
        use std::sync::Arc;

        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("detached client runtime"),
        );
        let session = cx.new(|cx| AgentSession::new(detached_test_client(&runtime), cx));
        let notifications = cx.new(|cx| {
            cx.subscribe(
                &session,
                |counts: &mut (usize, usize), _, _: &super::SessionCapabilitiesRevoked, _| {
                    counts.0 += 1;
                },
            )
            .detach();
            cx.subscribe(&session, |counts, _, signal: &super::SessionSignal, _| {
                if matches!(signal, super::SessionSignal::Stale) {
                    counts.1 += 1;
                }
            })
            .detach();
            (0, 0)
        });
        let connected = || AgentClientEvent::Snapshot {
            snapshot: Box::new(source_snapshot("same-epoch", 1)),
            pending_capture_reoffers: Vec::new(),
        };
        session.update(cx, |session, cx| {
            session.ingest(vec![connected()], cx);
        });
        session.update(cx, |session, cx| {
            session.ingest(vec![AgentClientEvent::Stale, AgentClientEvent::Stale], cx);
        });
        cx.run_until_parked();
        notifications.update(cx, |counts, _| assert_eq!(*counts, (1, 0)));
        session.update(cx, |session, cx| {
            session.ingest(vec![connected(), AgentClientEvent::Stale, connected()], cx);
        });
        cx.run_until_parked();
        cx.executor().advance_clock(OFFLINE_NOTICE_GRACE);
        cx.run_until_parked();
        notifications.update(cx, |counts, _| assert_eq!(*counts, (2, 0)));
    }

    #[gpui::test]
    fn cold_launch_proof_survives_quick_reconnect_but_expires_with_offline_grace(
        cx: &mut gpui::TestAppContext,
    ) {
        use fluxdown_protocol::TaskWindowLaunch;
        use gpui::AppContext as _;
        use std::sync::Arc;

        let runtime = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("detached client runtime"),
        );
        let client = detached_test_client(&runtime);
        let session = cx.new(|cx| AgentSession::new(client, cx));
        session.update(cx, |session, cx| {
            session.ingest(
                vec![
                    AgentClientEvent::Capabilities(vec![
                        fluxdown_protocol::method::CAPABILITY_CLIENT_UI_READY.to_owned(),
                    ]),
                    AgentClientEvent::Snapshot {
                        snapshot: Box::new(completed_task_snapshot(2, 5)),
                        pending_capture_reoffers: Vec::new(),
                    },
                    AgentClientEvent::UiReady(vec![TaskWindowLaunch::CompletedResume(
                        resume_proof(),
                    )]),
                    AgentClientEvent::Stale,
                ],
                cx,
            );
            assert_eq!(
                session.task_launch_bootstrap(),
                TaskLaunchBootstrap::Waiting
            );
        });
        cx.run_until_parked();
        cx.executor().advance_clock(OFFLINE_NOTICE_GRACE / 2);
        cx.run_until_parked();

        let mut reconnect = completed_task_snapshot(3, 8);
        let SnapshotBody::Agent(body) = &mut reconnect.body else {
            panic!("agent snapshot");
        };
        body.task_window_completed_runs
            .insert("task".to_owned(), "a:6".to_owned());
        body.daemon = body.daemon.paged_header();
        session.update(cx, |session, cx| {
            session.ingest(
                vec![AgentClientEvent::Snapshot {
                    snapshot: Box::new(reconnect),
                    pending_capture_reoffers: Vec::new(),
                }],
                cx,
            );
        });
        // The first disconnect's timer must not expire a proof still waiting
        // for the replacement connection's task page.
        cx.executor().advance_clock(OFFLINE_NOTICE_GRACE);
        cx.run_until_parked();
        session.update(cx, |session, cx| {
            assert_eq!(session.completed_resumes.pending, [resume_proof()]);
            session.ingest(vec![AgentClientEvent::Stale], cx);
            assert_eq!(
                session.task_launch_bootstrap(),
                TaskLaunchBootstrap::Waiting
            );
        });
        cx.run_until_parked();
        cx.executor().advance_clock(OFFLINE_NOTICE_GRACE);
        cx.run_until_parked();
        session.update(cx, |session, _| {
            assert!(session.completed_resumes.pending.is_empty());
            assert_eq!(
                session.task_launch_bootstrap(),
                TaskLaunchBootstrap::Settled
            );
        });
    }

    fn resume_proof() -> CompletedTaskWindowResume {
        CompletedTaskWindowResume {
            task_id: "task".to_owned(),
            run_id: "a:6".to_owned(),
            sequence: Some(7),
        }
    }

    fn completed_task_snapshot(status: i32, sequence: u64) -> Snapshot {
        let mut snapshot = source_snapshot("a", sequence);
        let SnapshotBody::Agent(body) = &mut snapshot.body else {
            unreachable!();
        };
        body.daemon.tasks[0].status = status;
        snapshot
    }

    fn project_task_status(
        snapshot: &mut Snapshot,
        proofs: &mut CompletedResumes,
        sequence: u64,
        status: i32,
    ) {
        let mut task = task_fixture("task");
        task.status = status;
        let mut frame = daemon_event_frame(sequence, DaemonEvent::TaskChanged(task));
        assert_eq!(apply_frame(snapshot, &mut frame), Ok(true));
        proofs.observe(&frame);
    }

    #[test]
    fn completed_resume_waits_for_the_matching_projected_completion() {
        let mut snapshot = completed_task_snapshot(2, 5);
        let mut proofs = CompletedResumes::default();
        proofs.enqueue(resume_proof());
        assert!(
            proofs.resolve(&snapshot).is_empty(),
            "the paused row is older than the proof"
        );
        project_task_status(&mut snapshot, &mut proofs, 6, 1);
        assert!(proofs.resolve(&snapshot).is_empty());
        project_task_status(&mut snapshot, &mut proofs, 7, 3);
        assert_eq!(proofs.resolve(&snapshot), [resume_proof()]);
        assert!(proofs.resolve(&snapshot).is_empty());
    }

    #[test]
    fn completed_resume_waits_for_replayed_pages_and_rejects_a_different_run() {
        for replacement in [false, true] {
            let mut snapshot = completed_task_snapshot(2, 5);
            let mut proofs = CompletedResumes::default();
            proofs.enqueue(resume_proof());
            let mut reload = daemon_event_frame(
                6,
                DaemonEvent::TablesReloading {
                    tasks: Some(1),
                    queue: None,
                },
            );
            assert_eq!(apply_frame(&mut snapshot, &mut reload), Ok(true));
            proofs.observe(&reload);
            assert!(proofs.resolve(&snapshot).is_empty());

            let mut completed = task_fixture("task");
            completed.status = 3;
            let loaded = TablesLoaded {
                epoch: "a".to_owned(),
                sequence: 6,
                tasks_sampled_through: 9,
                tasks: Some(vec![completed]),
                queue: None,
            };
            proofs.tables_loaded(loaded.tasks_sampled_through);
            assert!(install_tables(&mut snapshot, loaded));
            // The completed page row is sampled ahead of the event replay.
            project_task_status(&mut snapshot, &mut proofs, 7, 3);
            assert!(proofs.resolve(&snapshot).is_empty());
            project_task_status(
                &mut snapshot,
                &mut proofs,
                8,
                if replacement { 1 } else { 3 },
            );
            project_task_status(&mut snapshot, &mut proofs, 9, 3);
            if replacement {
                assert!(
                    proofs.resolve(&snapshot).is_empty(),
                    "a later completed row cannot consume the earlier run's proof"
                );
            } else {
                assert_eq!(proofs.resolve(&snapshot), [resume_proof()]);
            }
        }
    }

    #[test]
    fn completed_resume_survives_same_run_reconnect_but_not_replacement() {
        for run in ["a:6", "a:9"] {
            let mut proofs = CompletedResumes::default();
            proofs.enqueue(resume_proof());
            let mut snapshot = completed_task_snapshot(3, 10);
            let SnapshotBody::Agent(body) = &mut snapshot.body else {
                unreachable!();
            };
            body.task_window_completed_runs
                .insert("task".to_owned(), run.to_owned());
            proofs.replace_snapshot(&snapshot, true);
            assert_eq!(!proofs.resolve(&snapshot).is_empty(), run == "a:6");
        }
    }

    #[test]
    fn completed_resume_does_not_cross_an_unproven_daemon_replacement() {
        for replace_from_agent in [true, false] {
            let mut snapshot = completed_task_snapshot(2, 5);
            let mut proofs = CompletedResumes::default();
            proofs.enqueue(resume_proof());
            project_task_status(&mut snapshot, &mut proofs, 6, 1);
            project_task_status(&mut snapshot, &mut proofs, 7, 3);
            // The socket is replaying a load, so the old proof is still pending
            // when the new daemon projects a different run of the same task.
            proofs.tables_loaded(9);
            assert!(proofs.resolve(&snapshot).is_empty());
            let replacement = fluxdown_protocol::DaemonSnapshot {
                tasks: vec![task_fixture("task")],
                ..Default::default()
            }
            .paged_header();
            let mut frame =
                daemon_event_frame(8, DaemonEvent::SnapshotReplaced(replacement.clone()));
            if replace_from_agent {
                frame.event = ServiceEvent::Agent(AgentEvent::DaemonSnapshotReplaced(replacement));
            }
            assert_eq!(apply_frame(&mut snapshot, &mut frame), Ok(true));
            proofs.observe(&frame);
            let mut completed = task_fixture("task");
            completed.status = 3;
            assert!(install_tables(
                &mut snapshot,
                TablesLoaded {
                    epoch: "a".to_owned(),
                    sequence: 8,
                    tasks_sampled_through: 9,
                    tasks: Some(vec![completed]),
                    queue: None,
                }
            ));
            project_task_status(&mut snapshot, &mut proofs, 9, 3);
            assert!(proofs.resolve(&snapshot).is_empty());
        }
    }

    /// 重载宣告让投影进入加载态（空表不被当成完整表）；表装入前游标对不上的载入被拒绝，
    /// 装入后加载态解除、其后的帧照常折叠。
    #[test]
    fn reload_announcement_keeps_projection_loading_until_matching_tables_install() {
        let mut snapshot = source_snapshot("a", 5);
        let mut reloading = daemon_event_frame(
            6,
            DaemonEvent::TablesReloading {
                tasks: Some(3),
                queue: None,
            },
        );
        assert_eq!(apply_frame(&mut snapshot, &mut reloading), Ok(true));
        let SnapshotBody::Agent(body) = &snapshot.body else {
            panic!("agent snapshot")
        };
        assert!(body.daemon.tables_loading());
        assert!(body.daemon.tasks.is_empty());
        assert_eq!(body.daemon.task_count(), 3);

        let wrong_cursor = TablesLoaded {
            epoch: "a".to_owned(),
            sequence: 5,
            tasks_sampled_through: 5,
            tasks: Some(vec![task_fixture("x")]),
            queue: None,
        };
        assert!(!install_tables(&mut snapshot, wrong_cursor));
        let wrong_epoch = TablesLoaded {
            epoch: "b".to_owned(),
            sequence: 6,
            tasks_sampled_through: 6,
            tasks: Some(vec![task_fixture("x")]),
            queue: None,
        };
        assert!(!install_tables(&mut snapshot, wrong_epoch));
        let SnapshotBody::Agent(body) = &snapshot.body else {
            panic!("agent snapshot")
        };
        assert!(
            body.daemon.tables_loading(),
            "rejected tables must not clear the loading state"
        );

        let loaded = TablesLoaded {
            epoch: "a".to_owned(),
            sequence: 6,
            tasks_sampled_through: 6,
            tasks: Some(vec![
                task_fixture("a"),
                task_fixture("b"),
                task_fixture("c"),
            ]),
            queue: None,
        };
        assert!(install_tables(&mut snapshot, loaded));
        let mut later = daemon_event_frame(
            7,
            DaemonEvent::TaskDeleted {
                task_id: "b".to_owned(),
            },
        );
        assert_eq!(apply_frame(&mut snapshot, &mut later), Ok(true));
        let SnapshotBody::Agent(body) = &snapshot.body else {
            panic!("agent snapshot")
        };
        assert!(!body.daemon.tables_loading());
        let mut ids: Vec<_> = body
            .daemon
            .tasks
            .iter()
            .map(|task| task.task_id.as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["a", "c"]);
    }
}
