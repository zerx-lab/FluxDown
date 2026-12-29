//! agent 系统外壳：托盘可用性、关闭全部 UI 后的驻留策略、按需拉起桌面程序。
//!
//! 驻留语义（`close_to_tray` 偏好，默认开启）：
//! - 托盘可用且开启：关闭全部 UI 只退出界面，agent + daemon 继续运行，托盘常驻；
//! - 托盘不可用或关闭：后台随界面一起退出（界面显式调用 `system.shutdown`；界面异常退出时
//!   由这里的闲置检测兜底）；
//! - headless 构建（未启用 `desktop` feature）没有托盘，后台恒驻留。
//!
//! 托盘本身跑在宿主线程（[`host`]，`desktop` feature），这里只通过 [`TrayPort`] 推送
//! [`TrayModel`] 并消费 [`TrayAction`]。

#[cfg(feature = "desktop")]
pub mod host;
mod prompt_launch;
pub(crate) mod quiet_batches;
mod show_window;
#[cfg(feature = "desktop")]
mod tray_model;
mod tray_startup;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use fluxdown_protocol::shortcuts::GlobalShortcutsStatusDto;
use fluxdown_protocol::{
    AgentEvent, AgentPreferencesDto, AgentSnapshot, CompletedTaskWindowResume, DaemonEvent,
    ServiceEvent, ShellStatusDto, TaskWindowLaunch, TrayUnavailableReason, method,
};
use serde_json::Value;
use tokio::sync::{Notify, broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::daemon_client::DaemonClient;
use crate::event_hub::AgentEventHub;
use crate::game_mode::GameModeService;
use crate::lifecycle::Lifecycle;
use crate::power::PowerService;
pub(crate) use prompt_launch::QueuedLaunch;
use prompt_launch::UiLaunches;
use show_window::ShowWindowGuard;

/// 非驻留模式下没有 UI、也没有任何待处理工作多久后完全退出。
#[cfg(not(test))]
const IDLE_EXIT_GRACE: Duration = Duration::from_secs(15);
#[cfg(test)]
const IDLE_EXIT_GRACE: Duration = Duration::from_millis(50);
/// 外壳控制循环轮询间隔（Linux 托盘变化和登录期限走异步唤醒）。
#[cfg(not(test))]
const CONTROLLER_TICK: Duration = Duration::from_secs(1);
#[cfg(test)]
const CONTROLLER_TICK: Duration = Duration::from_millis(10);
const CLOSE_TO_TRAY_KEY: &str = "close_to_tray";
/// 官方 UI 的下载提示窗口开关（设备本地偏好，缺省开启）。
const PROGRESS_WINDOW_PREF: &str = "desktop.progress_window";
const COMPLETION_WINDOW_PREF: &str = "desktop.completion_window";

/// 托盘可用性：固定宿主在启动时确定；Linux 桌面宿主随会话总线 watcher 动态变化。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAvailability {
    Available,
    Unavailable(TrayUnavailableReason),
}

/// 托盘 / 系统事件回流到 runtime 的动作。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    ShowSettings,
    /// 全局快捷键「新建下载」：拉起桌面程序并要求打开新建下载窗口。
    NewDownload,
    PauseAll,
    ResumeAll,
    CancelShutdown,
    ToggleGameMode,
    Quit,
    /// 完全退出后重新拉起桌面程序（桌面再拉起 agent 与 daemon）。
    Restart,
    /// 系统把链接 / `.torrent` 交给了 agent（macOS 上仅当 agent 被 Launch Services 视为
    /// 处理程序时出现，如未打包的开发布局；打包后这些事件由外层桌面程序接收）。
    OpenUrls(Vec<String>),
    /// 系统注销 / 关机：执行完全退出。
    SessionEnd,
}

#[cfg(all(feature = "desktop", any(windows, test)))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadDot {
    Downloading,
    Completed,
    Failed,
}

/// 托盘的完整展示状态；宿主按值比较后只应用变化部分。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayModel {
    pub visible: bool,
    pub show_window: String,
    pub downloads_status: String,
    #[cfg(feature = "desktop")]
    transfers: tray_model::Transfers,
    #[cfg(feature = "desktop")]
    receipt: Option<String>,
    #[cfg(feature = "desktop")]
    new_download: String,
    pub settings: String,
    pub pause_all: String,
    pub resume_all: String,
    pub game_mode: String,
    pub game_mode_checked: bool,
    /// `Some` 时显示「取消完成后关机」菜单项。
    pub cancel_shutdown: Option<String>,
    pub restart: String,
    pub quit: String,
    pub tooltip: String,
    /// 托盘图标（跟随应用图标设置；macOS 恒为 [`TrayIconSource::Default`] 单色模板图）。
    pub icon: TrayIconSource,
    #[cfg(all(windows, feature = "desktop"))]
    pub(crate) download_dot: Option<DownloadDot>,
}

/// 托盘图标来源：默认由宿主按平台 / 明暗选内置图；其余是已缩放好的 PNG。
///
/// 相等性只看 `key`（`bolt` / `custom:<revision>`）：同一个 key 对应同一张图，宿主据此判定是否要
/// 重新 `set_icon`，不比较 PNG 字节。
#[derive(Clone, Debug, Default)]
pub enum TrayIconSource {
    #[default]
    Default,
    Image {
        key: String,
        png: Arc<[u8]>,
    },
}

impl PartialEq for TrayIconSource {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Default, Self::Default) => true,
            (Self::Image { key: left, .. }, Self::Image { key: right, .. }) => left == right,
            _ => false,
        }
    }
}

impl Eq for TrayIconSource {}

/// runtime → 托盘宿主线程的推送端口。
pub trait TrayPort: Send + Sync {
    fn apply(&self, model: &TrayModel);
}

/// 宿主交给 runtime 的外壳能力。
pub struct ShellHost {
    pub availability: TrayAvailability,
    pub port: Option<Arc<dyn TrayPort>>,
    pub actions: Option<mpsc::UnboundedReceiver<TrayAction>>,
    /// 由开机自启拉起（`--autostart`）。
    pub autostart: bool,
    /// 宿主主线程上的全局热键后端承载（仅 macOS 事件循环提供；其它平台后端自带线程）。
    #[cfg(feature = "desktop")]
    pub(crate) hotkey_host: Option<Arc<dyn crate::hotkey::MainThreadHost>>,
    /// Linux 会话总线 watcher 的可用性变化；关闭后宿主回落到 `Unavailable(NoHost)`。
    #[cfg(all(feature = "desktop", target_os = "linux"))]
    pub(crate) tray_changes: Option<tokio::sync::watch::Receiver<TrayAvailability>>,
}

impl ShellHost {
    /// 没有托盘宿主线程（headless 构建或无图形会话）。
    #[must_use]
    pub fn without_tray(reason: TrayUnavailableReason, autostart: bool) -> Self {
        Self {
            availability: TrayAvailability::Unavailable(reason),
            port: None,
            actions: None,
            autostart,
            #[cfg(feature = "desktop")]
            hotkey_host: None,
            #[cfg(all(feature = "desktop", target_os = "linux"))]
            tray_changes: None,
        }
    }

    /// 当前最新的托盘可用性：Linux 动态宿主读通道最新值，其余宿主用固定值。
    #[must_use]
    pub(crate) fn current_availability(&self) -> TrayAvailability {
        #[cfg(all(feature = "desktop", target_os = "linux"))]
        if let Some(receiver) = &self.tray_changes {
            return *receiver.borrow();
        }
        self.availability
    }

    /// 是否仍有动态托盘监听接收端（仅 Linux 桌面宿主提供）。
    fn watching_tray_changes(&self) -> bool {
        #[cfg(all(feature = "desktop", target_os = "linux"))]
        {
            self.tray_changes.is_some()
        }
        #[cfg(not(all(feature = "desktop", target_os = "linux")))]
        {
            let _ = self;
            false
        }
    }

    /// 取通道最新值并标记已读；非动态平台只返回固定值。
    fn latest_availability(&mut self) -> TrayAvailability {
        #[cfg(all(feature = "desktop", target_os = "linux"))]
        if let Some(receiver) = self.tray_changes.as_mut() {
            let latest = *receiver.borrow_and_update();
            self.availability = latest;
            return latest;
        }
        self.availability
    }

    /// 控制器进入完全退出时释放观察端，宿主据此禁止再新建托盘。
    fn stop_tray_observation(&mut self) {
        #[cfg(all(feature = "desktop", target_os = "linux"))]
        {
            self.tray_changes = None;
        }
        #[cfg(not(all(feature = "desktop", target_os = "linux")))]
        let _ = &mut *self;
    }

    /// 等待 Linux 托盘可用性变化；通道关闭时停止监听并回落 `Unavailable(NoHost)`。
    /// 其他平台永不就绪。
    async fn wait_tray_change(&mut self) {
        #[cfg(all(feature = "desktop", target_os = "linux"))]
        {
            if let Some(receiver) = self.tray_changes.as_mut() {
                if receiver.changed().await.is_err() {
                    self.tray_changes = None;
                    self.availability =
                        TrayAvailability::Unavailable(TrayUnavailableReason::NoHost);
                }
                return;
            }
        }
        #[cfg(not(all(feature = "desktop", target_os = "linux")))]
        let _ = &mut *self;
        std::future::pending::<()>().await;
    }
}

/// 由托盘可用性与偏好推导外壳状态（快照首帧与后续变化共用）。
#[must_use]
pub fn shell_status(
    availability: TrayAvailability,
    preferences: &AgentPreferencesDto,
) -> ShellStatusDto {
    let close_to_tray = preference_bool(preferences, CLOSE_TO_TRAY_KEY, true);
    match availability {
        TrayAvailability::Available => ShellStatusDto {
            tray_available: true,
            tray_unavailable_reason: None,
            resident: close_to_tray,
            global_shortcuts: GlobalShortcutsStatusDto::default(),
        },
        TrayAvailability::Unavailable(reason) => ShellStatusDto {
            tray_available: false,
            tray_unavailable_reason: Some(reason),
            resident: reason == TrayUnavailableReason::NotBuilt,
            global_shortcuts: GlobalShortcutsStatusDto::default(),
        },
    }
}

fn preference_bool(preferences: &AgentPreferencesDto, key: &str, default: bool) -> bool {
    preferences
        .values
        .get(key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn task_windows_enabled(preferences: &AgentPreferencesDto) -> bool {
    preference_bool(preferences, PROGRESS_WINDOW_PREF, true)
        || preference_bool(preferences, COMPLETION_WINDOW_PREF, true)
}

fn has_desktop_session(availability: TrayAvailability) -> bool {
    !matches!(
        availability,
        TrayAvailability::Unavailable(
            TrayUnavailableReason::NotBuilt | TrayUnavailableReason::NoDisplay
        )
    )
}

/// Desktop launch delivery bounds. Unnegotiated peers begin with an open stream.
pub(crate) struct DesktopLaunchGate {
    first_live: AtomicU64,
    through: AtomicU64,
}

impl Default for DesktopLaunchGate {
    fn default() -> Self {
        Self {
            first_live: AtomicU64::new(0),
            through: AtomicU64::new(u64::MAX),
        }
    }
}

impl DesktopLaunchGate {
    pub(crate) fn begin_bootstrap(&self) {
        self.first_live.store(u64::MAX, Ordering::Release);
    }

    pub(crate) fn negotiated(&self) -> bool {
        self.first_live.load(Ordering::Acquire) != 0
    }

    pub(crate) fn owns_live(&self, sequence: u64) -> bool {
        let first = self.first_live.load(Ordering::Acquire);
        first != u64::MAX && sequence >= first && sequence <= self.through.load(Ordering::Acquire)
    }

    pub(crate) fn retire_through(&self, sequence: u64) {
        self.through.store(sequence, Ordering::Release);
    }
}

/// A desktop may receive live launch events only while this registration is held.
pub(crate) struct TaskWindowOwner {
    launches: Option<Arc<Mutex<UiLaunches>>>,
    since: Option<u64>,
}

impl TaskWindowOwner {
    /// Capture publishes under the same lock. Everything before retirement may
    /// have relied on this desktop; everything after can no longer rely on it.
    pub(crate) fn stop(mut self, gate: Option<&DesktopLaunchGate>) -> Option<u64> {
        self.release(gate)
    }

    fn release(&mut self, gate: Option<&DesktopLaunchGate>) -> Option<u64> {
        let shared = self.launches.take()?;
        let mut launches = lock_launches(&shared);
        launches.ready_clients -= 1;
        if let Some(gate) = gate {
            gate.retire_through(launches.last_live_sequence.unwrap_or_default());
        }
        launches
            .last_live_sequence
            .filter(|sequence| Some(*sequence) != self.since)
    }
}

impl Drop for TaskWindowOwner {
    fn drop(&mut self) {
        let _ = self.release(None);
    }
}

/// The writer can discard a replay only after an unambiguous delivery.
pub(crate) struct LegacyTaskReplay {
    pub(crate) through: u64,
    pending: PendingTaskWindows,
}

/// Launches remain recoverable until the writer can confirm delivery.
pub(crate) struct PendingTaskWindows {
    shell: Arc<ShellState>,
    tasks: VecDeque<QueuedLaunch>,
    task_attempts: u32,
    overflowed: bool,
}

impl PendingTaskWindows {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &QueuedLaunch> {
        self.tasks.iter()
    }

    pub(crate) fn completed_resumes(&self) -> impl Iterator<Item = CompletedTaskWindowResume> {
        self.iter()
            .filter_map(|entry| self.shell.completed_resume(entry))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub(crate) fn remember(&mut self, sequence: u64, task_id: &str, resumed: bool) {
        // A legacy completion may use the start event as a compatibility
        // fallback. Restore its original resume kind and proof if interrupted.
        let resume_after = self
            .shell
            .launches()
            .resume_origins
            .iter()
            .rev()
            .find_map(|(sent, after)| (*sent == sequence).then_some(*after));
        let resumed = resumed || resume_after.is_some();
        if let Some(index) = self.tasks.iter().position(|entry| {
            entry.launch.task_id() == task_id
                && matches!(entry.launch, TaskWindowLaunch::Resumed(_)) == resumed
        }) && let Some(mut entry) = self.tasks.remove(index)
        {
            entry.sequence = sequence;
            entry.resume_after = resume_after.or(entry.resume_after);
            self.tasks.push_back(entry);
            return;
        }
        if self.tasks.len() == prompt_launch::MAX_PENDING_TASKS {
            drop(self.tasks.pop_front());
            if !self.overflowed {
                tracing::warn!(
                    capacity = prompt_launch::MAX_PENDING_TASKS,
                    "legacy task-window replay full; retaining newest task IDs"
                );
                self.overflowed = true;
            }
        }
        self.tasks.push_back(QueuedLaunch {
            sequence,
            resume_after,
            launch: if resumed {
                TaskWindowLaunch::Resumed(task_id.to_owned())
            } else {
                TaskWindowLaunch::Started(task_id.to_owned())
            },
        });
    }

    pub(crate) fn discard(&mut self) {
        self.tasks.clear();
        self.task_attempts = 0;
    }

    pub(crate) fn delivered_before(&mut self, sequence: u64) {
        while self
            .tasks
            .front()
            .is_some_and(|entry| entry.sequence < sequence)
        {
            drop(self.tasks.pop_front());
        }
    }
}

impl LegacyTaskReplay {
    pub(crate) fn written(mut self) {
        self.pending.discard();
    }
}

impl Drop for PendingTaskWindows {
    fn drop(&mut self) {
        if self.is_empty() {
            return;
        }
        let mut launches = self.shell.launches();
        if self
            .shell
            .events
            .inspect(|snapshot| task_windows_enabled(&snapshot.preferences))
        {
            launches.restore_tasks(std::mem::take(&mut self.tasks), self.task_attempts);
        }
        self.shell.changed.notify_one();
    }
}

fn lock_launches(launches: &Mutex<UiLaunches>) -> MutexGuard<'_, UiLaunches> {
    launches.lock().unwrap_or_else(PoisonError::into_inner)
}

/// gateway / capture / 控制器共享的外壳状态。
pub struct ShellState {
    availability: Mutex<TrayAvailability>,
    ui_clients: AtomicUsize,
    resident: AtomicBool,
    tray_visible: AtomicBool,
    /// 本进程内托盘曾可用（Linux 动态宿主恢复语义：缺失后仍驻留等待宿主）。
    tray_seen: AtomicBool,
    /// 登录宽限期间是否已有用户可见界面接管（握手 / 显示窗口 / 设置 / 新建下载 / 确认拉起）。
    login_ui_claimed: AtomicBool,
    /// 为待确认交互 / 下载提示窗口拉起的桌面进程及待交付意图；回收线程在进程退出时更新。
    launches: Arc<Mutex<UiLaunches>>,
    /// 托盘「显示窗口」的单飞拉起；双击 / 成批点击只拉起一个桌面进程。
    show_window: Arc<Mutex<ShowWindowGuard>>,
    /// 本 agent 在当前 daemon 连接上是否已订阅选择请求。
    selection_subscribed: tokio::sync::Mutex<bool>,
    daemon: Arc<DaemonClient>,
    events: AgentEventHub,
    changed: Arc<Notify>,
    quiet_batches: Option<Arc<quiet_batches::QuietBatches>>,
    /// 「最后一个官方 UI 已断开」的代数，每次断开 +1；应用图标服务记录待办时的代数，等更大的代数再重试
    /// （不用 `Notify`：它会在无人等待时存下许可，让之后才出现的待办立刻误重试）。
    ui_left: tokio::sync::watch::Sender<u64>,
}

impl ShellState {
    #[must_use]
    pub fn new(
        availability: TrayAvailability,
        daemon: Arc<DaemonClient>,
        events: AgentEventHub,
    ) -> Arc<Self> {
        let status = events.inspect(|snapshot| snapshot.shell.clone());
        let quiet_batches =
            cfg!(feature = "desktop").then(|| Arc::new(quiet_batches::QuietBatches::default()));
        Arc::new(Self {
            availability: Mutex::new(availability),
            ui_clients: AtomicUsize::new(0),
            resident: AtomicBool::new(status.resident),
            tray_visible: AtomicBool::new(status.tray_available && status.resident),
            tray_seen: AtomicBool::new(availability == TrayAvailability::Available),
            login_ui_claimed: AtomicBool::new(false),
            launches: Arc::new(Mutex::new(UiLaunches::default())),
            show_window: Arc::new(Mutex::new(ShowWindowGuard::default())),
            selection_subscribed: tokio::sync::Mutex::new(false),
            daemon,
            events,
            changed: Arc::new(Notify::new()),
            quiet_batches,
            ui_left: tokio::sync::watch::channel(0).0,
        })
    }

    fn availability(&self) -> TrayAvailability {
        *self
            .availability
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_availability(&self, availability: TrayAvailability) {
        *self
            .availability
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = availability;
    }

    fn claim_login_ui(&self) {
        self.login_ui_claimed.store(true, Ordering::Release);
    }

    fn login_ui_claimed(&self) -> bool {
        self.login_ui_claimed.load(Ordering::Acquire)
    }

    fn close_to_tray(&self) -> bool {
        self.events
            .inspect(|snapshot| preference_bool(&snapshot.preferences, CLOSE_TO_TRAY_KEY, true))
    }

    /// Claim the intake receipt only when we can show it in the tray. System
    /// notifications are optional and never report an isolated intake.
    pub(crate) fn record_quiet_batch(&self, requested: usize, accepted: usize) -> bool {
        let Some(receipts) = &self.quiet_batches else {
            return false;
        };
        if requested == 0
            || self.availability() != TrayAvailability::Available
            || !self
                .events
                .inspect(|snapshot| preference_bool(&snapshot.preferences, CLOSE_TO_TRAY_KEY, true))
        {
            return false;
        }
        receipts.record(requested, accepted);
        true
    }

    pub(crate) fn quiet_batches(&self) -> Option<Arc<quiet_batches::QuietBatches>> {
        self.quiet_batches.clone()
    }

    #[must_use]
    pub fn resident(&self) -> bool {
        self.resident.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn ui_clients(&self) -> usize {
        self.ui_clients.load(Ordering::Acquire)
    }

    /// A system open must leave a way to reach the downloads on a desktop.
    fn needs_window_for_system_open(&self) -> bool {
        let availability = self.availability();
        has_desktop_session(availability)
            && self.ui_clients() == 0
            && !self.events.inspect(|snapshot| {
                self.effective_status(availability, &snapshot.preferences)
                    .resident
            })
    }

    /// 由可用性与偏好推导外壳状态，并在动态宿主场景下保留「曾可用即驻留」：
    /// Linux 托盘宿主消失（`NoHost`）时不再因非驻留而空闲退出并连带关停 daemon，
    /// 继续等待宿主恢复；`close_to_tray` 关闭或从未出现过宿主时仍按原规则不驻留。
    fn effective_status(
        &self,
        availability: TrayAvailability,
        preferences: &AgentPreferencesDto,
    ) -> ShellStatusDto {
        let mut status = shell_status(availability, preferences);
        if !status.resident
            && self.tray_seen.load(Ordering::Acquire)
            && availability == TrayAvailability::Unavailable(TrayUnavailableReason::NoHost)
            && preference_bool(preferences, CLOSE_TO_TRAY_KEY, true)
        {
            status.resident = true;
        }
        status
    }

    /// 当前「最后一个官方 UI 已断开」的代数。
    #[must_use]
    pub fn ui_left_generation(&self) -> u64 {
        *self.ui_left.borrow()
    }

    /// 等待代数严格大于 `seen`，返回新的代数。
    pub async fn wait_ui_left_after(&self, seen: u64) -> u64 {
        let mut receiver = self.ui_left.subscribe();
        let newer = receiver
            .wait_for(|generation| *generation > seen)
            .await
            .map(|generation| *generation);
        match newer {
            Ok(generation) => generation,
            // 发送端属于 `self`，不会先于它关闭；万一如此，等于永远没有新的断开。
            Err(_) => std::future::pending().await,
        }
    }

    /// 官方 UI（声明 `client.selections`）完成握手。
    pub async fn ui_connected(&self) {
        self.ui_clients.fetch_add(1, Ordering::AcqRel);
        self.claim_login_ui();
        self.show_window_guard().settled();
        self.reconcile_selection(false).await;
        self.changed.notify_one();
    }

    pub(crate) fn pending_task_windows(self: &Arc<Self>) -> PendingTaskWindows {
        PendingTaskWindows {
            shell: Arc::clone(self),
            tasks: VecDeque::new(),
            task_attempts: 0,
            overflowed: false,
        }
    }

    /// Legacy desktops consume the same sequenced events as before. Return
    /// ownership of the replay to the WebSocket writer until they are written.
    pub(crate) fn ui_snapshot_ready(
        self: &Arc<Self>,
    ) -> (TaskWindowOwner, Option<LegacyTaskReplay>) {
        let mut launches = self.launches();
        let (owner, pending) = self.claim_task_launches(&mut launches);
        let mut through = None;
        for entry in pending.iter() {
            let ids = vec![entry.launch.task_id().to_owned()];
            let event = match entry.launch {
                TaskWindowLaunch::Resumed(_) if self.completed_resume(entry).is_none() => {
                    AgentEvent::CaptureTasksResumed(ids)
                }
                // Old clients have no resume-proof field. For a newly proven
                // completion, use the existing idempotent cold-launch event.
                _ => AgentEvent::CaptureTasksStarted(ids),
            };
            let sequence = self.events.publish(event).sequence;
            if let Some(after) = entry.resume_after {
                launches.remember_resume_origin(sequence, after);
            }
            through = Some(sequence);
        }
        let replay = through.map(|through| {
            launches.last_live_sequence = Some(through);
            LegacyTaskReplay { through, pending }
        });
        (owner, replay)
    }

    /// Claim pending launches under the same lock used by capture.
    pub(crate) fn ui_bootstrap_ready(
        self: &Arc<Self>,
        gate: Option<&DesktopLaunchGate>,
    ) -> (TaskWindowOwner, PendingTaskWindows) {
        let mut launches = self.launches();
        if let Some(gate) = gate {
            gate.first_live
                .store(self.events.cursor().saturating_add(1), Ordering::Release);
        }
        self.claim_task_launches(&mut launches)
    }

    fn completed_resume(&self, entry: &QueuedLaunch) -> Option<CompletedTaskWindowResume> {
        let TaskWindowLaunch::Resumed(task_id) = &entry.launch else {
            return None;
        };
        let (run_id, sequence) = self
            .events
            .completed_run_after(task_id, entry.resume_after?)?;
        Some(CompletedTaskWindowResume {
            task_id: task_id.clone(),
            run_id,
            sequence: Some(sequence),
        })
    }

    fn claim_task_launches(
        self: &Arc<Self>,
        launches: &mut UiLaunches,
    ) -> (TaskWindowOwner, PendingTaskWindows) {
        let owner = TaskWindowOwner {
            launches: Some(Arc::clone(&self.launches)),
            since: launches.last_live_sequence,
        };
        launches.ready_clients += 1;
        if !self
            .events
            .inspect(|snapshot| task_windows_enabled(&snapshot.preferences))
        {
            launches.clear_tasks();
        }
        let mut pending = self.pending_task_windows();
        (pending.tasks, pending.task_attempts) = launches.take_tasks();
        (owner, pending)
    }

    /// 官方 UI 断开。最后一个 UI 断开后留静默期给重连，之后若仍有待确认交互由控制循环拉起界面。
    pub async fn ui_disconnected(&self) {
        {
            let mut launches = self.launches();
            let previous = self
                .ui_clients
                .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                    Some(count.saturating_sub(1))
                })
                .unwrap_or_else(|_| panic!("UI client decrement always supplies an updated count"));
            if previous <= 1 {
                launches.ui_left(Instant::now());
                self.ui_left.send_modify(|generation| *generation += 1);
            }
        }
        self.reconcile_selection(false).await;
        self.changed.notify_one();
    }

    /// 有 UI，或托盘驻留可以随时拉起 UI 时，才订阅 daemon 选择请求；否则 daemon 走默认值。
    async fn reconcile_selection(&self, force: bool) {
        let want = self.ui_clients() > 0 || self.tray_visible.load(Ordering::Acquire);
        let mut subscribed = self.selection_subscribed.lock().await;
        if want == *subscribed && !(force && want) {
            return;
        }
        // 未连接时不调用：首次连接前调用会等待 daemon 就绪，而这里在 UI 握手路径上，
        // 等待会拖住首个快照。连上后 `DaemonConnectionChanged(true)` 强制补订。
        if !self.daemon.is_connected() {
            *subscribed = false;
            return;
        }
        let method_name = if want {
            method::DAEMON_SELECTION_SUBSCRIBE
        } else {
            method::DAEMON_SELECTION_UNSUBSCRIBE
        };
        match self
            .daemon
            .call::<Value, Value>(method_name, Some(serde_json::json!({})))
            .await
        {
            Ok(_) => *subscribed = want,
            Err(error) => {
                tracing::debug!(code = ?error.code, method_name, "selection subscription deferred");
                // daemon 未连接时订阅随连接一起丢失：记为未订阅，重连后强制补订。
                *subscribed = false;
            }
        }
    }

    fn launches(&self) -> MutexGuard<'_, UiLaunches> {
        lock_launches(&self.launches)
    }

    fn show_window_guard(&self) -> MutexGuard<'_, ShowWindowGuard> {
        self.show_window
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// 待确认交互发生变化：确认拉起重新计数。
    fn prompts_changed(&self) {
        self.launches().prompts_changed();
    }

    /// 电平触发的确认拉起：有待确认交互、没有 UI 连接时，按 [`UiLaunches`] 的约束拉起界面。
    /// 驻留模式只开确认窗口，非驻留模式开主窗口（没有界面就没有人承载接下来的下载）。
    fn reconcile_prompt(&self, now: Instant) {
        if self.ui_clients() > 0 {
            return;
        }
        let tray_visible = self.tray_visible.load(Ordering::Acquire);
        if !self
            .events
            .inspect(|snapshot| needs_prompt_ui(snapshot, tray_visible))
        {
            return;
        }
        {
            let mut launches = self.launches();
            if !launches.prompt_due(now) {
                return;
            }
            launches.begin_prompt(now);
        }
        let args: &[&str] = if self.resident() { &["--capture"] } else { &[] };
        if let Err(error) = self.launch_tracked(args) {
            tracing::warn!(error = %error, "could not launch desktop for pending prompt");
        }
    }

    /// Register the single-task launch and publish its live notification atomically
    /// with respect to desktop bootstrap and retirement.
    pub(crate) fn announce_task_window(&self, task_id: String, resumed: bool) {
        self.announce_task_window_since(task_id, resumed, None);
    }

    pub(crate) fn announce_task_window_since(
        &self,
        task_id: String,
        resumed: bool,
        resume_after: Option<u64>,
    ) {
        let availability = self.availability();
        let mut launches = self.launches();
        let enabled = has_desktop_session(availability)
            && self
                .events
                .inspect(|snapshot| task_windows_enabled(&snapshot.preferences));
        let queue = enabled && launches.ready_clients == 0;
        if !enabled {
            launches.clear_tasks();
        }
        let queued = queue.then(|| {
            if resumed {
                TaskWindowLaunch::Resumed(task_id.clone())
            } else {
                TaskWindowLaunch::Started(task_id.clone())
            }
        });
        let ids = vec![task_id];
        let event = if resumed {
            AgentEvent::CaptureTasksResumed(ids)
        } else {
            AgentEvent::CaptureTasksStarted(ids)
        };
        let frame = self.events.publish(event);
        if let Some(after) = resume_after {
            launches.remember_resume_origin(frame.sequence, after);
        }
        if let Some(launch) = queued {
            launches.queue_task(QueuedLaunch {
                sequence: frame.sequence,
                launch,
                resume_after,
            });
        } else if enabled {
            launches.last_live_sequence = Some(frame.sequence);
        }
        drop(launches);
        if !queue {
            return;
        }
        self.reconcile_task_windows(Instant::now());
        self.changed.notify_one();
    }

    /// 与确认窗口共享单飞进程、退出回调和静默期；剩余重试由已有控制循环节拍触发。
    fn reconcile_task_windows(&self, now: Instant) {
        if self.ui_clients() > 0 || !has_desktop_session(self.availability()) {
            return;
        }
        let task_id = {
            let mut launches = self.launches();
            if !self
                .events
                .inspect(|snapshot| task_windows_enabled(&snapshot.preferences))
            {
                launches.clear_tasks();
                return;
            }
            let Some(task_id) = launches.begin_task(now) else {
                return;
            };
            task_id
        };
        // Older desktops need the first ID as a fallback; current desktops claim the queue at readiness.
        let resident_args = ["--capture", "--progress-task", task_id.as_str()];
        let foreground_args = ["--progress-task", task_id.as_str()];
        let args = if self.resident() {
            resident_args.as_slice()
        } else {
            foreground_args.as_slice()
        };
        if let Err(error) = self.launch_tracked(args) {
            tracing::warn!(error = %error, "could not launch desktop for task windows");
        }
    }

    /// 拉起已在 [`UiLaunches`] 登记的桌面进程；进程退出（或没能启动）时释放登记并唤醒控制循环
    /// 重新判定。
    fn launch_tracked(&self, args: &[&str]) -> Result<(), crate::platform::PlatformError> {
        let launches = Arc::clone(&self.launches);
        let changed = Arc::clone(&self.changed);
        let launched = crate::platform::launch_desktop_observed(args, move || {
            launches
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .finished();
            changed.notify_one();
        });
        if launched.is_err() {
            self.launches().finished();
        } else {
            self.claim_login_ui();
        }
        launched
    }

    /// 显示（或新开）主窗口。上一次拉起尚未落定（进程未退出、UI 未连上）或仍在双击间隔内时
    /// 忽略：已运行的界面会被那次拉起唤起。
    pub fn show_window(&self) {
        if !self.show_window_guard().try_begin(Instant::now()) {
            tracing::debug!("desktop launch for show-window already in flight; coalesced");
            return;
        }
        self.claim_login_ui();
        let guard = Arc::clone(&self.show_window);
        let launched = crate::platform::launch_desktop_observed(&[], move || {
            guard
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .settled();
        });
        if let Err(error) = launched {
            self.show_window_guard().settled();
            tracing::warn!(error = %error, "could not launch desktop");
        }
    }

    /// 偏好变化后重算驻留与托盘可见；有变化时发布 `ShellChanged` 并返回 `true`。
    async fn refresh(&self) -> bool {
        if !self
            .events
            .inspect(|snapshot| task_windows_enabled(&snapshot.preferences))
        {
            self.launches().clear_tasks();
        }
        let availability = self.availability();
        if availability == TrayAvailability::Available {
            self.tray_seen.store(true, Ordering::Release);
        }
        let (current, next) = self.events.inspect(|snapshot| {
            let mut next = self.effective_status(availability, &snapshot.preferences);
            // 全局快捷键状态由热键控制器发布，这里只推导托盘 / 驻留，不得覆盖它。
            next.global_shortcuts = snapshot.shell.global_shortcuts.clone();
            (snapshot.shell.clone(), next)
        });
        self.resident.store(next.resident, Ordering::Release);
        self.tray_visible
            .store(next.tray_available && next.resident, Ordering::Release);
        if current == next {
            return false;
        }
        self.events.publish(AgentEvent::ShellChanged(next));
        self.reconcile_selection(false).await;
        true
    }
}

/// 外壳控制器依赖的服务。
pub struct ShellServices {
    pub state: Arc<ShellState>,
    pub lifecycle: Arc<Lifecycle>,
    pub power: Arc<PowerService>,
    pub game_mode: Arc<GameModeService>,
    pub daemon: Arc<DaemonClient>,
    pub events: AgentEventHub,
    pub gateway: Arc<crate::gateway::GatewayService>,
    /// agent 数据目录（`icons/` 下的应用图标文件）。
    pub agent_data_dir: std::path::PathBuf,
}

/// 外壳控制循环：偏好 → 驻留 / 托盘展示；托盘动作；待确认交互拉起界面；非驻留闲置退出。
pub async fn run_controller(
    services: ShellServices,
    mut host: ShellHost,
    cancel: CancellationToken,
) {
    let ShellServices {
        state,
        lifecycle,
        power,
        game_mode,
        daemon,
        events,
        gateway,
        agent_data_dir,
    } = services;
    #[cfg(feature = "desktop")]
    let mut tray = tray_model::TrayPresenter::new(host.port.take(), agent_data_dir);
    #[cfg(not(feature = "desktop"))]
    let _ = (host.port.take(), agent_data_dir);
    let mut actions = host.actions.take();
    let availability = host.latest_availability();
    state.set_availability(availability);
    let mut applied_availability = availability;
    #[cfg(feature = "desktop")]
    let mut hotkeys = crate::hotkey::HotkeyController::start(
        has_desktop_session(availability),
        host.hotkey_host.take(),
    );
    #[cfg(not(feature = "desktop"))]
    let mut hotkeys = NoHotkeys;
    let dynamic_tray = host.watching_tray_changes();
    let mut startup = dynamic_tray.then(|| tray_startup::TrayStartup::new(host.autostart));
    let (mut receiver, _) = events.subscribe_and_snapshot();

    state.refresh().await;
    state.reconcile_selection(true).await;
    let initial_now = Instant::now();
    if !lifecycle.quit_requested() && !cancel.is_cancelled() {
        state.reconcile_prompt(initial_now);
        state.reconcile_task_windows(initial_now);
    }
    if let Some(startup) = startup.as_mut() {
        let quitting = lifecycle.quit_requested() || cancel.is_cancelled();
        let ui_claimed = state.ui_clients() > 0 || state.login_ui_claimed();
        if let Some(action) = startup.advance(
            initial_now,
            host.watching_tray_changes(),
            availability,
            state.close_to_tray(),
            ui_claimed,
            quitting,
        ) {
            apply_login_for_state(action, &state, &lifecycle, &cancel);
        }
    } else if host.autostart {
        let action = if state.tray_visible.load(Ordering::Acquire) {
            tray_startup::LoginAction::StayInTray
        } else {
            tray_startup::LoginAction::LaunchMinimized
        };
        apply_login_action(action);
    }
    #[cfg(feature = "desktop")]
    {
        tray.update(&events, state.quiet_batches.as_deref());
        hotkeys.sync(&events);
    }

    let mut idle_since: Option<Instant> = None;
    let mut tick = tokio::time::interval(CONTROLLER_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let startup_deadline = startup
            .as_ref()
            .and_then(tray_startup::TrayStartup::deadline);
        let mut ticked = false;
        tokio::select! {
            _ = cancel.cancelled() => break,
            () = host.wait_tray_change() => {}
            () = wait_startup_deadline(startup_deadline) => {}
            frame = receiver.recv() => match frame {
                Ok(frame) => handle_frame(&state, &frame.event).await,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // 断档期间可能错过待确认交互的变化：按变化处理，确认拉起重新计数。
                    state.prompts_changed();
                    state.reconcile_selection(true).await;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            action = receive_action(&mut actions), if actions.is_some() => match action {
                Some(action) => {
                    handle_action(action, &state, &lifecycle, &power, &game_mode, &daemon, &gateway).await;
                }
                None => actions = None,
            },
            _ = state.changed.notified() => {}
            action = hotkey_action(&mut hotkeys) => {
                if let Some(action) = action {
                    handle_action(action, &state, &lifecycle, &power, &game_mode, &daemon, &gateway).await;
                }
            }
            _ = tick.tick() => { ticked = true; }
        }
        let availability = host.latest_availability();
        if dynamic_tray && availability != applied_availability {
            state.set_availability(availability);
            applied_availability = availability;
        }
        state.refresh().await;
        let now = Instant::now();
        let quitting = lifecycle.quit_requested() || cancel.is_cancelled();
        // 完全退出流程中不再拉起界面：桌面进程会把刚关停的后台重新拉起来。
        if !quitting {
            state.reconcile_prompt(now);
            state.reconcile_task_windows(now);
        }
        if let Some(startup) = startup.as_mut() {
            let ui_claimed = state.ui_clients() > 0 || state.login_ui_claimed();
            if let Some(action) = startup.advance(
                now,
                host.watching_tray_changes(),
                availability,
                state.close_to_tray(),
                ui_claimed,
                quitting,
            ) {
                apply_login_for_state(action, &state, &lifecycle, &cancel);
            }
        }
        let waiting_tray = startup
            .as_ref()
            .is_some_and(|startup| startup.deadline().is_some());
        if waiting_tray || state.resident() {
            idle_since = None;
        } else if ticked && !quitting && should_idle_exit(&state, &events, &mut idle_since, now) {
            tracing::info!("no UI and no pending work outside tray residency: quitting");
            lifecycle.request_quit();
        }
        #[cfg(feature = "desktop")]
        {
            tray.update(&events, state.quiet_batches.as_deref());
            hotkeys.sync(&events);
        }
    }
    host.stop_tray_observation();
    state.launches().clear_tasks();
}

/// 等待登录 / 恢复宽限到期；没有等待时永不就绪，不阻塞其它分支。
async fn wait_startup_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

/// 登录回退在实际拉起前再核对一次最新状态；退出或已有界面接管时不再补窗。
fn apply_login_for_state(
    action: tray_startup::LoginAction,
    state: &ShellState,
    lifecycle: &Arc<Lifecycle>,
    cancel: &CancellationToken,
) {
    if action == tray_startup::LoginAction::LaunchMinimized
        && (state.ui_clients() > 0
            || state.login_ui_claimed()
            || lifecycle.quit_requested()
            || cancel.is_cancelled())
    {
        return;
    }
    apply_login_action(action);
}

async fn receive_action(
    actions: &mut Option<mpsc::UnboundedReceiver<TrayAction>>,
) -> Option<TrayAction> {
    match actions {
        Some(actions) => actions.recv().await,
        None => std::future::pending().await,
    }
}

/// 下一个全局快捷键触发的外壳动作；后端状态回报返回 `None`（由控制循环尾部发布）。
#[cfg(feature = "desktop")]
async fn hotkey_action(hotkeys: &mut crate::hotkey::HotkeyController) -> Option<TrayAction> {
    match hotkeys.recv().await {
        crate::hotkey::HotkeyEvent::Fire(action) => Some(action),
        crate::hotkey::HotkeyEvent::Reported => None,
    }
}

/// headless 构建没有全局快捷键。
#[cfg(not(feature = "desktop"))]
struct NoHotkeys;

#[cfg(not(feature = "desktop"))]
async fn hotkey_action(_: &mut NoHotkeys) -> Option<TrayAction> {
    std::future::pending().await
}

async fn handle_frame(state: &ShellState, event: &ServiceEvent) {
    let ServiceEvent::Agent(event) = event else {
        return;
    };
    match event {
        AgentEvent::PendingCapturesChanged(_)
        | AgentEvent::Daemon(
            DaemonEvent::SelectionPending(_) | DaemonEvent::SelectionResolved { .. },
        ) => state.prompts_changed(),
        // daemon 重连后选择订阅随旧连接丢失，必须补订；替换的快照可能带来新的选择请求。
        AgentEvent::DaemonSnapshotReplaced(_) => {
            state.prompts_changed();
            state.reconcile_selection(true).await;
        }
        AgentEvent::DaemonConnectionChanged(true) => {
            state.reconcile_selection(true).await;
        }
        _ => {}
    }
}

async fn handle_action(
    action: TrayAction,
    state: &ShellState,
    lifecycle: &Arc<Lifecycle>,
    power: &PowerService,
    game_mode: &GameModeService,
    daemon: &DaemonClient,
    gateway: &crate::gateway::GatewayService,
) {
    match action {
        TrayAction::ShowWindow => state.show_window(),
        TrayAction::ShowSettings => {
            state.claim_login_ui();
            if let Err(error) = crate::platform::launch_desktop(&["--settings"]) {
                tracing::warn!(error = %error, "could not launch desktop settings");
            }
        }
        TrayAction::NewDownload => {
            state.claim_login_ui();
            if let Err(error) = crate::platform::launch_desktop(&["--new-download"]) {
                tracing::warn!(error = %error, "could not launch desktop new-download window");
            }
        }
        TrayAction::PauseAll => call_daemon(daemon, method::DAEMON_TASK_PAUSE_ALL).await,
        TrayAction::ResumeAll => call_daemon(daemon, method::DAEMON_TASK_RESUME_ALL).await,
        TrayAction::CancelShutdown => power.disarm(),
        TrayAction::ToggleGameMode => {
            let _ = game_mode.toggle_manual();
        }
        TrayAction::Quit | TrayAction::SessionEnd => lifecycle.request_quit(),
        TrayAction::Restart => restart_agent(lifecycle),
        TrayAction::OpenUrls(urls) => {
            let (not_added, unknown, delivery_notice) =
                submit_opened_urls(urls, |method, params| {
                    gateway.dispatch_local(method, params)
                })
                .await;
            if has_desktop_session(state.availability()) {
                if let Some(key) = delivery_notice {
                    gateway.notify_system_open_issue(key);
                } else if not_added != 0 || unknown {
                    gateway.notify_system_open_batch_issues(not_added, unknown);
                }
            }
            if state.needs_window_for_system_open() {
                state.show_window();
            }
        }
    }
}

async fn call_daemon(daemon: &DaemonClient, method_name: &str) {
    if let Err(error) = daemon.call::<Value, Value>(method_name, None).await {
        tracing::warn!(code = ?error.code, method_name, "tray daemon action failed");
    }
}

/// 托盘「重启」：登记非更新的重启计划后走完全退出（daemon 优雅关停、下载状态照常持久化），
/// agent 运行期结束后由 `main` 重新拉起桌面程序。已在退出流程中（含更新重启）时忽略，避免
/// 覆盖已登记的计划；拿不到任何可重启的程序时保持当前运行，不退出。
fn restart_agent(lifecycle: &Arc<Lifecycle>) {
    if lifecycle.quit_requested() {
        tracing::debug!("restart ignored: a full quit is already in progress");
        return;
    }
    let Some(plan) = crate::update::restart::desktop_relaunch() else {
        tracing::error!("restart unavailable: cannot locate a program to start; keeping running");
        return;
    };
    crate::update::restart::schedule(plan);
    lifecycle.request_restart();
}

/// 与桌面进程一致，系统打开的 `.torrent` 文件与链接按来源关联提交，由网关拦截已关闭的关联。
/// 批量打开汇总托盘尚未报告的结果；单个打开保留路由投递提示。
async fn submit_opened_urls<F>(
    urls: Vec<String>,
    mut dispatch: impl FnMut(&'static str, Value) -> F,
) -> (u64, bool, Option<&'static str>)
where
    F: Future<Output = Result<Value, fluxdown_protocol::RpcErrorData>>,
{
    use fluxdown_protocol::{
        ErrorReason,
        capture_link::{
            system_open_batch_outcome_unknown, system_open_batch_unreported_not_added,
            system_open_capture_calls, system_open_delivery_notice,
        },
    };

    let (batch, calls) =
        system_open_capture_calls(urls.into_iter().filter_map(opened_capture_item));
    let (mut not_added, mut unknown, mut delivery_notice) = (0, false, None);
    for capture in calls {
        let (method_name, params, count) = match capture {
            Ok(call) => call,
            Err(count) => {
                not_added += count as u64;
                continue;
            }
        };
        match dispatch(method_name, params).await {
            Ok(receipt) if batch => {
                not_added += system_open_batch_unreported_not_added(&receipt);
                unknown |= system_open_batch_outcome_unknown(&receipt);
            }
            Ok(receipt) => delivery_notice = system_open_delivery_notice(&receipt),
            Err(error) => {
                tracing::warn!(code = ?error.code, "could not submit opened links");
                if batch {
                    if matches!(
                        error.reason,
                        Some(ErrorReason::RpcReplyLost | ErrorReason::DispatchDeliveryUncertain)
                    ) {
                        unknown = true;
                    } else {
                        not_added += count as u64;
                    }
                }
            }
        }
    }
    (not_added, unknown, delivery_notice)
}

fn opened_capture_item(url: String) -> Option<fluxdown_protocol::capture_link::SystemOpenTarget> {
    use fluxdown_protocol::capture_link::{SystemOpenTarget, is_capture_url, torrent_file_path};

    if let Some(path) = torrent_file_path(&url) {
        Some(SystemOpenTarget::Torrent(path))
    } else {
        is_capture_url(&url).then_some(SystemOpenTarget::Link(url))
    }
}

/// 执行登录阶段的一次性决策：托盘可见只驻留托盘；不可见时拉起最小化的主窗口。
fn apply_login_action(action: tray_startup::LoginAction) {
    match action {
        tray_startup::LoginAction::StayInTray => {
            tracing::info!("started at login; staying in the tray");
        }
        tray_startup::LoginAction::LaunchMinimized => {
            if let Err(error) = crate::platform::launch_desktop(&["--minimized"]) {
                tracing::warn!(error = %error, "could not launch desktop at login");
            }
        }
    }
}

/// 非驻留（托盘构建但托盘不可用或已关闭 `close_to_tray`）时，没有 UI 且没有待处理工作
/// 持续 [`IDLE_EXIT_GRACE`] 即完全退出；有下载 / 捕获 / 选择 / 关机计划时一直等待。
fn should_idle_exit(
    state: &ShellState,
    events: &AgentEventHub,
    idle_since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    let eligible = state.availability()
        != TrayAvailability::Unavailable(TrayUnavailableReason::NotBuilt)
        && !state.resident()
        && state.ui_clients() == 0
        && events.captures_idle()
        && events.inspect(snapshot_is_idle);
    if !eligible {
        *idle_since = None;
        return false;
    }
    let since = *idle_since.get_or_insert(now);
    now.saturating_duration_since(since) >= IDLE_EXIT_GRACE
}

fn snapshot_is_idle(snapshot: &AgentSnapshot) -> bool {
    let stats = &snapshot.daemon.runtime_stats;
    // 自动重试间隙的任务在任务表里是失败状态，只在 `retry_pending_tasks` 里可见。
    stats.active_tasks == 0
        && stats.pending_tasks == 0
        && stats.retry_pending_tasks == 0
        && snapshot.pending_captures.is_empty()
        && snapshot.daemon.pending_selections.is_empty()
        && snapshot.power.armed_delay_secs.is_none()
}

/// 是否有必须由界面承载的待确认交互：外部捕获恒需要；引擎选择只在托盘驻留、由 agent 代为订阅
/// 时才需要拉起界面（非驻留且无 UI 时 agent 不订阅，daemon 直接走默认值）。
fn needs_prompt_ui(snapshot: &AgentSnapshot, tray_visible: bool) -> bool {
    !snapshot.pending_captures.is_empty()
        || (tray_visible && !snapshot.daemon.pending_selections.is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn preferences(values: &[(&str, Value)]) -> AgentPreferencesDto {
        AgentPreferencesDto {
            revision: 1,
            values: values
                .iter()
                .map(|(key, value)| ((*key).to_owned(), value.clone()))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    #[tokio::test]
    async fn opened_urls_report_only_unclaimed_not_added_urls_and_unknown_outcomes() {
        use serde_json::json;

        for (receipt, expected) in [
            (
                json!({"rejected": 2, "unreportedRejected": 0, "quiet": true}),
                (0, false, None),
            ),
            (
                json!({
                    "rejected": 3, "unreportedRejected": 1, "unknown": 1,
                    "unattempted": 5, "unreportedUnattempted": 2,
                }),
                (3, true, None),
            ),
            (
                json!({"rejected": 0, "unreportedRejected": 0, "unknown": 1}),
                (0, true, None),
            ),
        ] {
            let urls = (0..1_001)
                .map(|id| format!("https://example.test/download/{id}"))
                .collect();
            let mut replies = [
                receipt,
                json!({"unattempted": 1, "unreportedUnattempted": 0}),
            ]
            .into_iter();
            let reported = submit_opened_urls(urls, |_, _| {
                std::future::ready(Ok(replies.next().expect("two capture calls")))
            })
            .await;
            assert_eq!(reported, expected);
            assert!(replies.next().is_none());
        }
    }

    #[tokio::test]
    async fn opened_urls_count_multiline_links_and_torrents_at_the_batch_boundary() {
        use fluxdown_protocol::{
            ApplicationErrorCode, ErrorReason, RpcErrorData,
            capture_link::{SYSTEM_OPEN_BATCH_LIMIT, batch_urls},
        };

        let limit = SYSTEM_OPEN_BATCH_LIMIT;
        let wrapper = (0..limit)
            .map(|id| format!("%20https://example.test/{id}%20%0D%0A%20%0A"))
            .collect::<String>();
        let urls = vec![
            format!("fluxdown://download?url={wrapper}"),
            "/tmp/last.torrent".to_owned(),
        ];
        let mut sizes = Vec::new();
        let mut next_url = 0;
        let reported = submit_opened_urls(urls, |method_name, params| {
            assert_eq!(method_name, method::AGENT_CAPTURE_SUBMIT);
            let items = params["items"].as_array().expect("batch items");
            sizes.push(items.len());
            for item in items {
                if let Some(urls) = item["request"]["url"].as_str() {
                    for url in batch_urls(urls) {
                        assert_eq!(url, format!("https://example.test/{next_url}"));
                        next_url += 1;
                    }
                } else {
                    assert_eq!(next_url, limit);
                    assert_eq!(item["path"], "/tmp/last.torrent");
                    assert_eq!(item["association"], "torrent");
                    next_url += 1;
                }
            }
            let mut error = RpcErrorData::new(ApplicationErrorCode::Unavailable, true);
            if sizes.len() == 2 {
                error = error.with_reason(ErrorReason::RpcReplyLost);
            }
            std::future::ready(Err(error))
        })
        .await;

        assert_eq!(sizes, [1, 1]);
        assert_eq!(next_url, limit + 1);
        assert_eq!(reported, (limit as u64, true, None));
    }

    #[tokio::test]
    async fn single_open_retains_routing_delivery_notice() {
        let reported = submit_opened_urls(vec!["https://example.test/a.zip".to_owned()], |_, _| {
            std::future::ready(Ok(
                serde_json::json!({"failedCount": 1, "uncertainCount": 1}),
            ))
        })
        .await;

        assert_eq!(
            reported,
            (0, false, Some("captureRoutingDeliveryUncertain"))
        );
    }

    #[tokio::test]
    async fn silent_system_open_needs_a_window_only_without_a_tray_or_ui() {
        let availability = TrayAvailability::Available;
        let preferences = preferences(&[(crate::capture::SILENT_DOWNLOAD_PREF, Value::Bool(true))]);
        let events = AgentEventHub::new(AgentSnapshot {
            shell: shell_status(availability, &preferences),
            preferences,
            ..AgentSnapshot::default()
        });
        let state = ShellState::new(
            availability,
            Arc::new(DaemonClient::disconnected()),
            events.clone(),
        );
        assert!(
            !state.needs_window_for_system_open(),
            "resident tray is reachable"
        );

        let mut preferences = events.inspect(|snapshot| snapshot.preferences.clone());
        preferences
            .values
            .insert(CLOSE_TO_TRAY_KEY.to_owned(), Value::Bool(false));
        events.publish(AgentEvent::PreferencesChanged(preferences));
        assert!(
            state.needs_window_for_system_open(),
            "no tray or desktop window"
        );

        state.ui_connected().await;
        assert!(
            !state.needs_window_for_system_open(),
            "desktop is already connected"
        );
        state.ui_disconnected().await;
        assert!(state.needs_window_for_system_open());
    }

    #[test]
    fn either_task_window_preference_allows_launch() {
        assert!(task_windows_enabled(&preferences(&[])));
        assert!(task_windows_enabled(&preferences(&[
            (PROGRESS_WINDOW_PREF, Value::Bool(false)),
            (COMPLETION_WINDOW_PREF, Value::Bool(true)),
        ])));
        assert!(task_windows_enabled(&preferences(&[
            (PROGRESS_WINDOW_PREF, Value::Bool(true)),
            (COMPLETION_WINDOW_PREF, Value::Bool(false)),
        ])));
        assert!(!task_windows_enabled(&preferences(&[
            (PROGRESS_WINDOW_PREF, Value::Bool(false)),
            (COMPLETION_WINDOW_PREF, Value::Bool(false)),
        ])));
    }

    #[test]
    fn task_windows_require_a_desktop_session_not_a_working_tray() {
        assert!(has_desktop_session(TrayAvailability::Available));
        for reason in [
            TrayUnavailableReason::NoHost,
            TrayUnavailableReason::InitFailed,
        ] {
            assert!(has_desktop_session(TrayAvailability::Unavailable(reason)));
        }
        for reason in [
            TrayUnavailableReason::NotBuilt,
            TrayUnavailableReason::NoDisplay,
        ] {
            assert!(!has_desktop_session(TrayAvailability::Unavailable(reason)));
        }
    }

    #[tokio::test]
    async fn task_intents_replay_individually_after_snapshot_and_not_again_on_reconnect() {
        let events = AgentEventHub::new(AgentSnapshot {
            preferences: preferences(&[
                (PROGRESS_WINDOW_PREF, Value::Bool(false)),
                (COMPLETION_WINDOW_PREF, Value::Bool(true)),
            ]),
            ..AgentSnapshot::default()
        });
        let state = ShellState::new(
            TrayAvailability::Available,
            Arc::new(DaemonClient::disconnected()),
            events.clone(),
        );
        // 首项已经在单飞启动队列里；hello 尚不足以消费它。
        state.launches().queue_task(QueuedLaunch {
            sequence: 0,
            launch: TaskWindowLaunch::Started("before-hello".to_owned()),
            resume_after: None,
        });
        state.ui_connected().await;
        state.announce_task_window("during-hello".to_owned(), false);
        // 握手后、快照前断线不能消费队列；下一条连接仍能取得全部意图。
        state.ui_disconnected().await;
        state.ui_connected().await;
        let (mut receiver, baseline) = events.subscribe_and_snapshot();
        let (owner, replay) = state.ui_snapshot_ready();
        for (offset, task_id) in ["before-hello", "during-hello"].into_iter().enumerate() {
            let frame = receiver.try_recv().expect("replayed task intent");
            assert_eq!(frame.sequence, baseline.sequence + offset as u64 + 1);
            assert!(matches!(
                &frame.event,
                ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) if *ids == [task_id]
            ));
        }
        replay.expect("legacy replay").written();
        state.announce_task_window("already-ready".to_owned(), false);
        let live = receiver.try_recv().expect("live launch before drain");
        assert_eq!(owner.stop(None), Some(live.sequence));
        // The transport is still present during drain, but it no longer owns launches.
        state.announce_task_window("during-reconnect".to_owned(), true);
        state.ui_disconnected().await;
        state.ui_connected().await;
        let (mut receiver, _) = events.subscribe_and_snapshot();
        let (owner, replay) = state.ui_snapshot_ready();
        let frame = receiver.try_recv().expect("new reconnect intent");
        assert!(matches!(
            &frame.event,
            ServiceEvent::Agent(AgentEvent::CaptureTasksResumed(ids)) if *ids == ["during-reconnect"]
        ));
        assert!(matches!(
            receiver.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        replay.expect("reconnect replay").written();
        drop(owner);
        state.ui_disconnected().await;
    }

    #[tokio::test]
    async fn queued_resume_proves_a_new_completed_run_and_survives_legacy_requeue() {
        let task = |id, status| -> fluxdown_protocol::TaskDto {
            serde_json::from_value(serde_json::json!({
                "taskId": id, "url": "https://example.test/task",
                "fileName": "task", "saveDir": "/tmp", "status": status,
                "downloadedBytes": 0, "totalBytes": 1, "createdAt": "1",
            }))
            .expect("task fixture")
        };
        let events = AgentEventHub::new(AgentSnapshot {
            daemon: fluxdown_protocol::DaemonSnapshot {
                tasks: vec![task("resumed", 2), task("already-completed", 3)],
                ..Default::default()
            },
            ..Default::default()
        });
        let state = ShellState::new(
            TrayAvailability::Available,
            Arc::new(DaemonClient::disconnected()),
            events.clone(),
        );
        state.ui_connected().await;
        let before = events.cursor();
        events.apply_daemon_event(DaemonEvent::TaskChanged(task("resumed", 1)));
        events.apply_daemon_event(DaemonEvent::TaskChanged(task("resumed", 3)));
        events.apply_daemon_event(DaemonEvent::TaskChanged(task("already-completed", 3)));
        for id in ["resumed", "already-completed"] {
            state.announce_task_window_since(id.to_owned(), true, Some(before));
        }

        let mut receiver = events.subscribe();
        let (owner, replay) = state.ui_snapshot_ready();
        let ready = receiver.try_recv().expect("completed legacy resume");
        assert!(matches!(&ready.event,
            ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) if *ids == ["resumed"]
        ));
        let old = receiver.try_recv().expect("unproven resume");
        assert!(matches!(&old.event,
            ServiceEvent::Agent(AgentEvent::CaptureTasksResumed(ids)) if *ids == ["already-completed"]
        ));

        let mut interrupted = state.pending_task_windows();
        interrupted.remember(ready.sequence, "resumed", false);
        interrupted.remember(old.sequence, "already-completed", true);
        replay.expect("legacy frames written").written();
        drop(owner);
        drop(interrupted);
        let (_owner, replay) = state.ui_bootstrap_ready(None);
        assert!(matches!(
            replay.iter().next().map(|entry| &entry.launch),
            Some(TaskWindowLaunch::Resumed(id)) if id == "resumed"
        ));
        let proof: Vec<_> = replay
            .iter()
            .filter_map(|entry| state.completed_resume(entry))
            .collect();
        assert_eq!(
            proof.len(),
            1,
            "the old completed row is not a completed resume"
        );
        assert_eq!(proof[0].task_id, "resumed");
    }

    #[tokio::test]
    async fn failed_readiness_keeps_the_same_task_relaunch_budget() {
        use axum::extract::ws::Message;
        use prompt_launch::{HOLD, MAX_PROMPT_ATTEMPTS};

        use crate::event_pump::{EventPump, WriterMessage, run_writer};

        let state = ShellState::new(
            TrayAvailability::Available,
            Arc::new(DaemonClient::disconnected()),
            AgentEventHub::new(AgentSnapshot::default()),
        );
        let queue = |id: &str| {
            state.launches().queue_task(QueuedLaunch {
                sequence: 0,
                launch: TaskWindowLaunch::Started(id.to_owned()),
                resume_after: None,
            });
        };
        queue("original");
        let pump = EventPump::new();
        let mut now = Instant::now();
        for _ in 0..MAX_PROMPT_ATTEMPTS {
            assert_eq!(
                state.launches().begin_task(now).as_deref(),
                Some("original")
            );
            let (owner, pending) = state.ui_bootstrap_ready(None);
            let (out, outbox) = mpsc::channel(1);
            assert!(
                out.try_send(WriterMessage::UiReady {
                    id: fluxdown_protocol::RequestId::Integer(1),
                    pending,
                })
                .is_ok()
            );
            drop(out);
            let sink = futures_util::sink::unfold((), |(), _: Message| {
                std::future::ready(Err::<(), ()>(()))
            });
            run_writer(sink, outbox, pump.reader()).await;
            drop(owner);
            state.launches().finished();
            now += HOLD;
        }
        assert!(
            state.launches().begin_task(now).is_none(),
            "repeated failed readiness writes must not relaunch past the budget"
        );
        let (owner, mut reply) = state.ui_bootstrap_ready(None);
        assert_eq!(
            reply.iter().map(|entry| entry.launch.task_id()).next(),
            Some("original"),
            "a manually reopened desktop still receives the exhausted batch"
        );
        reply.discard();
        drop(reply);
        drop(owner);
        queue("next");
        assert_eq!(state.launches().begin_task(now).as_deref(), Some("next"));
    }

    #[tokio::test]
    async fn disabling_both_windows_clears_unshown_task_intents() {
        let events = AgentEventHub::new(AgentSnapshot {
            preferences: preferences(&[
                (PROGRESS_WINDOW_PREF, Value::Bool(false)),
                (COMPLETION_WINDOW_PREF, Value::Bool(false)),
            ]),
            ..AgentSnapshot::default()
        });
        let state = ShellState::new(
            TrayAvailability::Available,
            Arc::new(DaemonClient::disconnected()),
            events.clone(),
        );
        state.launches().queue_task(QueuedLaunch {
            sequence: 0,
            launch: TaskWindowLaunch::Started("before-disabled".to_owned()),
            resume_after: None,
        });
        state.refresh().await;
        assert!(state.launches().take_tasks().0.is_empty());
        state.announce_task_window("while-disabled".to_owned(), false);
        assert!(state.launches().take_tasks().0.is_empty());
        let (mut receiver, _) = events.subscribe_and_snapshot();
        state.ui_connected().await;
        let (owner, replay) = state.ui_snapshot_ready();
        assert!(replay.is_none());
        assert!(matches!(
            receiver.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        drop(owner);
        state.ui_disconnected().await;
    }

    #[test]
    fn available_tray_follows_close_to_tray_defaulting_to_resident() {
        let status = shell_status(TrayAvailability::Available, &preferences(&[]));
        assert!(status.tray_available && status.resident);
        let status = shell_status(
            TrayAvailability::Available,
            &preferences(&[(CLOSE_TO_TRAY_KEY, Value::Bool(false))]),
        );
        assert!(status.tray_available && !status.resident);
    }

    #[test]
    fn unavailable_tray_quits_with_ui_except_headless_builds() {
        let on = preferences(&[(CLOSE_TO_TRAY_KEY, Value::Bool(true))]);
        let no_host = shell_status(
            TrayAvailability::Unavailable(TrayUnavailableReason::NoHost),
            &on,
        );
        assert!(!no_host.resident);
        assert_eq!(
            no_host.tray_unavailable_reason,
            Some(TrayUnavailableReason::NoHost)
        );
        let headless = shell_status(
            TrayAvailability::Unavailable(TrayUnavailableReason::NotBuilt),
            &preferences(&[(CLOSE_TO_TRAY_KEY, Value::Bool(false))]),
        );
        assert!(
            headless.resident,
            "headless agents stay resident regardless of prefs"
        );
    }

    #[test]
    fn idle_requires_no_tasks_captures_selections_or_shutdown_plan() {
        let mut snapshot = AgentSnapshot::default();
        assert!(snapshot_is_idle(&snapshot));
        snapshot.daemon.runtime_stats.pending_tasks = 1;
        assert!(!snapshot_is_idle(&snapshot));
        snapshot.daemon.runtime_stats.pending_tasks = 0;
        snapshot.daemon.runtime_stats.retry_pending_tasks = 1;
        assert!(!snapshot_is_idle(&snapshot));
        snapshot.daemon.runtime_stats.retry_pending_tasks = 0;
        snapshot.power.armed_delay_secs = Some(0);
        assert!(!snapshot_is_idle(&snapshot));
    }

    #[test]
    fn captures_always_need_ui_but_selections_only_with_visible_tray() {
        let mut snapshot = AgentSnapshot::default();
        assert!(!needs_prompt_ui(&snapshot, true));
        snapshot.daemon.pending_selections.push(
            serde_json::from_value(serde_json::json!({
                "requestId": "selection-1",
                "taskId": "task-1",
                "kind": { "type": "hls", "options": [] },
                "defaultChoice": { "kind": "hls", "index": 0 },
                "deadlineUnixMs": 0,
            }))
            .expect("selection request"),
        );
        assert!(needs_prompt_ui(&snapshot, true));
        assert!(!needs_prompt_ui(&snapshot, false));
        snapshot.daemon.pending_selections.clear();
        snapshot.pending_captures.push(
            serde_json::from_value(serde_json::json!({
                "transactionId": "capture-1",
                "url": "https://example.com/a.zip",
                "createdAtUnixMs": 0,
            }))
            .expect("pending capture"),
        );
        assert!(needs_prompt_ui(&snapshot, false));
    }

    #[tokio::test]
    async fn idle_exit_waits_for_grace_and_resets_on_ui() {
        let events = AgentEventHub::new(AgentSnapshot {
            shell: shell_status(
                TrayAvailability::Unavailable(TrayUnavailableReason::NoHost),
                &AgentPreferencesDto::default(),
            ),
            ..AgentSnapshot::default()
        });
        let state = ShellState::new(
            TrayAvailability::Unavailable(TrayUnavailableReason::NoHost),
            Arc::new(DaemonClient::disconnected()),
            events.clone(),
        );
        let start = Instant::now();
        let mut idle_since = None;
        assert!(!should_idle_exit(&state, &events, &mut idle_since, start));
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            start + IDLE_EXIT_GRACE / 2
        ));
        state.ui_connected().await;
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            start + IDLE_EXIT_GRACE
        ));
        state.ui_disconnected().await;
        let reconnect = start + IDLE_EXIT_GRACE;
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            reconnect
        ));
        let work = events.begin_capture().expect("silent capture admitted");
        let after_capture = reconnect + IDLE_EXIT_GRACE;
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            after_capture
        ));
        drop(work);
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            after_capture
        ));
        assert!(should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            after_capture + IDLE_EXIT_GRACE
        ));
    }

    #[cfg(all(feature = "desktop", target_os = "linux"))]
    #[tokio::test]
    async fn tray_changes_wake_controller_once_and_closed_channel_does_not_spin() {
        let no_host = TrayAvailability::Unavailable(TrayUnavailableReason::NoHost);
        let (tx, rx) = tokio::sync::watch::channel(no_host);
        let mut host = ShellHost {
            availability: no_host,
            port: None,
            actions: None,
            autostart: false,
            hotkey_host: None,
            tray_changes: Some(rx),
        };
        assert!(host.watching_tray_changes());
        tx.send(TrayAvailability::Available)
            .expect("watch receiver alive");
        assert_eq!(host.current_availability(), TrayAvailability::Available);
        assert_eq!(host.latest_availability(), TrayAvailability::Available);
        tx.send(no_host).expect("watch receiver alive");
        assert_eq!(host.current_availability(), no_host);
        assert_eq!(host.latest_availability(), no_host);
        assert_eq!(host.latest_availability(), no_host);
        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), host.wait_tray_change())
            .await
            .expect("closed sender wakes wait");
        assert!(!host.watching_tray_changes());
        assert_eq!(host.availability, no_host);
        // 已无接收端：后续等待不再就绪，避免控制器空转。
        assert!(
            tokio::time::timeout(Duration::from_millis(20), host.wait_tray_change())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn availability_transitions_publish_once_and_gate_receipts_and_window_fallback() {
        use fluxdown_protocol::shortcuts::{GlobalShortcutBackend, GlobalShortcutsStatusDto};

        let preferences = preferences(&[
            (crate::capture::SILENT_DOWNLOAD_PREF, Value::Bool(true)),
            (CLOSE_TO_TRAY_KEY, Value::Bool(true)),
        ]);
        let no_host = TrayAvailability::Unavailable(TrayUnavailableReason::NoHost);
        let available = TrayAvailability::Available;
        let mut initial_shell = shell_status(no_host, &preferences);
        initial_shell.global_shortcuts = GlobalShortcutsStatusDto {
            backend: GlobalShortcutBackend::X11,
            entries: Vec::new(),
        };
        let events = AgentEventHub::new(AgentSnapshot {
            shell: initial_shell,
            preferences,
            ..AgentSnapshot::default()
        });
        let state = ShellState::new(
            no_host,
            Arc::new(DaemonClient::disconnected()),
            events.clone(),
        );
        assert!(!state.refresh().await, "initial shell already matches");
        let mut frames = events.subscribe();
        assert!(!state.record_quiet_batch(1, 0));
        assert!(state.needs_window_for_system_open());

        state.set_availability(available);
        assert!(state.refresh().await);
        let frame = frames.try_recv().expect("available shell change");
        let ServiceEvent::Agent(AgentEvent::ShellChanged(status)) = &frame.event else {
            panic!("expected shell change");
        };
        assert!(status.tray_available && status.resident);
        assert_eq!(status.global_shortcuts.backend, GlobalShortcutBackend::X11);
        assert!(!state.needs_window_for_system_open());
        assert_eq!(state.record_quiet_batch(1, 0), cfg!(feature = "desktop"));
        assert!(
            !state.refresh().await,
            "same availability must not republish"
        );
        assert!(matches!(
            frames.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));

        state.set_availability(no_host);
        assert!(state.refresh().await);
        let frame = frames.try_recv().expect("unavailable shell change");
        let ServiceEvent::Agent(AgentEvent::ShellChanged(status)) = &frame.event else {
            panic!("expected shell change");
        };
        // 本进程托盘曾可用：宿主消失后仍驻留等待恢复，只是托盘不可用。
        assert!(!status.tray_available && status.resident);
        assert_eq!(
            status.tray_unavailable_reason,
            Some(TrayUnavailableReason::NoHost)
        );
        assert_eq!(status.global_shortcuts.backend, GlobalShortcutBackend::X11);
        assert!(!state.record_quiet_batch(1, 0));
        assert!(!state.needs_window_for_system_open());
        assert!(!state.refresh().await);
        assert!(matches!(
            frames.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));

        state.set_availability(available);
        assert!(state.refresh().await);
        let frame = frames.try_recv().expect("second availability change");
        let ServiceEvent::Agent(AgentEvent::ShellChanged(status)) = &frame.event else {
            panic!("expected shell change");
        };
        assert!(status.tray_available && status.resident);
        assert_eq!(status.global_shortcuts.backend, GlobalShortcutBackend::X11);
        assert_eq!(state.record_quiet_batch(1, 0), cfg!(feature = "desktop"));
        assert!(!state.needs_window_for_system_open());
    }

    #[tokio::test]
    async fn tray_loss_before_any_host_keeps_non_resident_exit() {
        let no_host = TrayAvailability::Unavailable(TrayUnavailableReason::NoHost);
        let events = AgentEventHub::new(AgentSnapshot {
            shell: shell_status(no_host, &AgentPreferencesDto::default()),
            ..AgentSnapshot::default()
        });
        let state = ShellState::new(
            no_host,
            Arc::new(DaemonClient::disconnected()),
            events.clone(),
        );
        state.refresh().await;
        assert!(!state.resident());
        let mut idle_since = None;
        let start = Instant::now();
        assert!(!should_idle_exit(&state, &events, &mut idle_since, start));
        assert!(should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            start + IDLE_EXIT_GRACE
        ));
    }

    #[tokio::test]
    async fn tray_grace_pauses_idle_until_deadline_then_requires_full_idle_window() {
        let no_host = TrayAvailability::Unavailable(TrayUnavailableReason::NoHost);
        let events = AgentEventHub::new(AgentSnapshot {
            shell: shell_status(no_host, &AgentPreferencesDto::default()),
            ..AgentSnapshot::default()
        });
        let state = ShellState::new(
            no_host,
            Arc::new(DaemonClient::disconnected()),
            events.clone(),
        );
        let mut startup = tray_startup::TrayStartup::new(true);
        let start = Instant::now();
        assert_eq!(
            startup.advance(start, true, no_host, true, false, false),
            None
        );
        let deadline = startup.deadline().expect("login wait has a deadline");
        assert_eq!(deadline, start + tray_startup::TRAY_GRACE);

        let mut idle_since = None;
        // 宽限期间即使跨过空闲窗口也不退出。
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            start + IDLE_EXIT_GRACE
        ));
        if startup.deadline().is_some() {
            idle_since = None;
        }
        assert_eq!(
            startup.advance(deadline, true, no_host, true, false, false),
            Some(tray_startup::LoginAction::LaunchMinimized)
        );
        assert!(startup.deadline().is_none());
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            deadline
        ));
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            deadline + IDLE_EXIT_GRACE / 2
        ));
        assert!(should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            deadline + IDLE_EXIT_GRACE
        ));

        // 任务与 UI 仍在时不允许空闲退出。
        let mut idle_since = None;
        let working = events.inspect(|snapshot| {
            let mut next = snapshot.clone();
            next.daemon.runtime_stats.active_tasks = 1;
            next
        });
        assert!(!snapshot_is_idle(&working));
        events.publish(AgentEvent::Daemon(DaemonEvent::RuntimeStatsChanged(
            working.daemon.runtime_stats,
        )));
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            deadline + IDLE_EXIT_GRACE
        ));
        events.publish(AgentEvent::Daemon(DaemonEvent::RuntimeStatsChanged(
            fluxdown_protocol::DaemonRuntimeStatsDto::default(),
        )));
        state.ui_connected().await;
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            deadline + IDLE_EXIT_GRACE
        ));
        state.ui_disconnected().await;
        assert!(!should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            deadline + IDLE_EXIT_GRACE
        ));
        assert!(should_idle_exit(
            &state,
            &events,
            &mut idle_since,
            deadline + IDLE_EXIT_GRACE * 2
        ));
    }

    #[tokio::test]
    async fn resident_and_headless_agents_never_idle_exit() {
        for availability in [
            TrayAvailability::Available,
            TrayAvailability::Unavailable(TrayUnavailableReason::NotBuilt),
        ] {
            let events = AgentEventHub::new(AgentSnapshot {
                shell: shell_status(availability, &AgentPreferencesDto::default()),
                ..AgentSnapshot::default()
            });
            let state = ShellState::new(
                availability,
                Arc::new(DaemonClient::disconnected()),
                events.clone(),
            );
            let mut idle_since = None;
            let start = Instant::now();
            should_idle_exit(&state, &events, &mut idle_since, start);
            assert!(!should_idle_exit(
                &state,
                &events,
                &mut idle_since,
                start + IDLE_EXIT_GRACE * 4
            ));
        }
    }
}
