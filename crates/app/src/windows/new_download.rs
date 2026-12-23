//! 「新建下载」窗口：菜单 / 快捷键 / 拖放入口，以及外部捕获（浏览器扩展 / NMH）确认。
//!
//! 外部捕获不单独开确认弹窗：待确认队列里新出现的事务追加进同一个新建下载表单（没有就开
//! 一个，无主窗口时也可以）。提交时普通链接经主窗口下载页建任务（无主窗口时直接走 agent
//! 端口），捕获条目经 `agent.capture.resolve` 确认；表单释放时未确认的捕获一并忽略。
//! 成功后关窗并在主窗口 toast。

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};

use fluxdown_protocol::{
    AgentEvent, AgentSnapshot, CaptureResolveParams, CloudDevice, DaemonEvent, LinkDeviceInfo,
    PendingCaptureDto, ServiceEvent, TaskDto,
};
use fluxdown_ui_components::toast;
use fluxdown_ui_downloads::{
    DownloadsCommand, DownloadsPort, NewDownloadContext, NewDownloadSubmission, NewDownloadView,
    OfflineItem, SubmissionHooks, SubmitNotice, new_download_context_from_snapshot,
    new_download_targets, run_submission,
};
use fluxdown_ui_i18n::{Translator, keys};
use fluxdown_ui_offline::OfflineLink;
use fluxdown_ui_shell::{AuxiliaryWindowView, auxiliary_window_options};
use gpui::{App, AppContext as _, Global, WeakEntity, WindowBounds, px, size};
use gpui_component::{Root, WindowExt as _};

use crate::{
    app::{CaptureSubmissionFailure, Desktop},
    downloads_port::AgentDownloadsPort,
    lifecycle,
    session::{PendingCaptureReoffers, SessionSignal, agent_body},
    windows::{WindowKey, WindowRegistry},
};

/// 初始尺寸；打开后高度由表单按内容贴合（`new_download/window_fit.rs`）。
const NEW_DOWNLOAD_WINDOW_SIZE: gpui::Size<gpui::Pixels> = size(px(620.), px(380.));
/// 最小高度只需容纳标题栏 + 链接框 + 保存目录 + 页脚，留给贴合收缩的空间。
const NEW_DOWNLOAD_WINDOW_MIN_SIZE: gpui::Size<gpui::Pixels> = size(px(540.), px(300.));

#[derive(Default)]
struct CaptureGroup {
    target: Option<String>,
    error: Option<String>,
    explicit_save_dir: Option<String>,
}

impl CaptureGroup {
    fn key(capture: &PendingCaptureDto) -> (Option<&str>, Option<&str>, Option<&str>) {
        (
            capture.suggested_target.as_deref(),
            capture.routing_error.as_deref(),
            capture.save_dir_explicit.then(|| capture.save_dir.trim()),
        )
    }

    fn of(capture: &PendingCaptureDto) -> Self {
        let (target, error, explicit_save_dir) = Self::key(capture);
        Self {
            target: target.map(str::to_owned),
            error: error.map(str::to_owned),
            explicit_save_dir: explicit_save_dir.map(str::to_owned),
        }
    }

    fn includes(&self, capture: &PendingCaptureDto) -> bool {
        (
            self.target.as_deref(),
            self.error.as_deref(),
            self.explicit_save_dir.as_deref(),
        ) == Self::key(capture)
    }
}

fn capture_groups_remaining(pending: &[PendingCaptureDto], handed: &HashSet<String>) -> usize {
    let mut groups = HashMap::<_, HashMap<_, usize>>::new();
    for capture in pending
        .iter()
        .filter(|capture| !handed.contains(&capture.transaction_id))
    {
        let urls = groups.entry(CaptureGroup::key(capture)).or_default();
        *urls.entry(capture.url.as_str()).or_default() += 1;
    }
    groups.values().filter_map(|urls| urls.values().max()).sum()
}

/// 外部捕获派发状态：当前表单 + 已交给表单的事务（agent 移除前不重复追加，
/// 关窗忽略后也不会因列表尚未刷新而重开）；另缓存设备名册，随事件推给已打开的表单。
#[derive(Default)]
struct CaptureDispatch {
    form: Option<WeakEntity<NewDownloadView>>,
    /// Drops belong to the regular editor, even if a recording draft is open.
    deferred_urls: Vec<String>,
    /// 当前表单按 daemon 未连上时的空环境打开（冷启动：agent 首个快照先于 daemon 就绪，
    /// 不带配置 / 队列 / 运行时目录），daemon 连上后需补投影一次。
    provisional: bool,
    handed: HashSet<String>,
    retryable: Vec<String>,
    capture_group: CaptureGroup,
    cloud_devices: Vec<CloudDevice>,
    cloud_user: Option<String>,
    cloud_connected: bool,
    agent_current: bool,
    linked_devices: Vec<LinkDeviceInfo>,
}

impl Global for CaptureDispatch {}

impl CaptureDispatch {
    fn reoffer_pending(&mut self, ids: &[String]) {
        for id in ids {
            self.handed.remove(id);
        }
    }

    fn select_captures(
        &mut self,
        pending: &[PendingCaptureDto],
        has_form: bool,
    ) -> (Vec<PendingCaptureDto>, usize) {
        self.handed
            .retain(|id| pending.iter().any(|row| &row.transaction_id == id));
        for id in self.retryable.drain(..) {
            if pending
                .iter()
                .any(|row| row.transaction_id == id && row.retains_after_rejection())
            {
                self.handed.remove(&id);
            }
        }
        let next_group;
        let group = if has_form {
            &self.capture_group
        } else {
            next_group = pending
                .iter()
                .find(|row| !self.handed.contains(&row.transaction_id))
                .map(CaptureGroup::of)
                .unwrap_or_default();
            &next_group
        };
        let mut urls = pending
            .iter()
            .filter(|row| self.handed.contains(&row.transaction_id))
            .map(|row| row.url.as_str())
            .collect::<HashSet<_>>();
        let fresh = pending
            .iter()
            .filter(|row| {
                group.includes(row)
                    && !self.handed.contains(&row.transaction_id)
                    && urls.insert(row.url.as_str())
                    && self.handed.insert(row.transaction_id.clone())
            })
            .cloned()
            .collect();
        (fresh, capture_groups_remaining(pending, &self.handed))
    }

    fn set_cloud_user(&mut self, user: Option<&str>) {
        if self.cloud_user.as_deref() != user {
            self.cloud_devices.clear();
            self.cloud_connected = false;
            self.cloud_user = user.map(str::to_owned);
        }
    }

    fn set_cloud_connected(&mut self, connected: bool) {
        self.cloud_connected = self.cloud_user.is_some() && connected;
    }
}

/// 已有下载页时沿用当前选择；仅托盘驻留时直接从会话构造独立表单。
pub fn open_default(cx: &mut App) {
    let context = Desktop::global(cx)
        .main_downloads
        .as_ref()
        .and_then(WeakEntity::upgrade)
        .map(|downloads| downloads.read(cx).new_download_context())
        .unwrap_or_else(|| snapshot_context(cx));
    open(cx, context);
}

fn snapshot_context(cx: &App) -> NewDownloadContext {
    Desktop::global(cx)
        .session
        .read(cx)
        .agent_snapshot()
        .map(new_download_context_from_snapshot)
        .unwrap_or_default()
}

pub fn open(cx: &mut App, context: NewDownloadContext) {
    open_with(cx, context, Vec::new(), 0);
}

/// Show only failures the agent did not report, or results we could not confirm.
pub(crate) fn show_capture_failure(failure: CaptureSubmissionFailure, cx: &mut App) {
    let target = match failure {
        CaptureSubmissionFailure::Single | CaptureSubmissionFailure::SingleUnknown => None,
        _ => WindowRegistry::handle(cx, &WindowKey::NewDownload),
    }
    .or_else(|| WindowRegistry::handle(cx, &WindowKey::Main))
    .or_else(|| {
        crate::windows::main::open(cx);
        WindowRegistry::handle(cx, &WindowKey::Main)
    });
    if let Some(target) = target {
        let message = capture_failure_message(failure, Desktop::global(cx).translator.read(cx));
        post_capture_failure_toast(target, message, cx);
    }
}

fn capture_failure_message(failure: CaptureSubmissionFailure, translator: &Translator) -> String {
    let not_added =
        |count: usize| translator.text_with("quietBatchNotAdded", &[("count", &count.to_string())]);
    match failure {
        CaptureSubmissionFailure::Single => translator.text("localServiceActionFailed").to_owned(),
        CaptureSubmissionFailure::BatchNotAdded(count) => not_added(count),
        CaptureSubmissionFailure::SingleUnknown
        | CaptureSubmissionFailure::BatchUnknown { not_added: 0 } => {
            translator.text("captureBatchResultUnknown").to_owned()
        }
        CaptureSubmissionFailure::Routed {
            notice,
            not_added: count,
            unknown,
        } => {
            let mut message = translator.text(notice).to_owned();
            if count != 0 {
                message.push('\n');
                message.push_str(&not_added(count));
            }
            if unknown {
                message.push('\n');
                message.push_str(translator.text("captureBatchResultUnknown"));
            }
            message
        }
        CaptureSubmissionFailure::BatchUnknown { not_added: count } => {
            let unknown = translator.text("captureBatchResultUnknown");
            format!("{}\n{unknown}", not_added(count))
        }
    }
}

pub(super) fn post_capture_failure_toast(
    target: gpui::AnyWindowHandle,
    message: String,
    cx: &mut App,
) {
    if let Err(error) = target.update(cx, |_, window, cx| {
        let mut toast = toast::error(message);
        if !window.is_visible() {
            // Foreground requests can be denied by the window manager; don't expire
            // the only feedback before the user can see it.
            toast = toast.autohide(false);
        }
        super::bring_to_front(window, cx);
        window.push_notification(toast, cx);
    }) {
        log::error!("could not display capture failure: {error:#}");
    }
}

/// 订阅会话：待确认捕获出现 → 追加进新建下载表单（必要时打开）；启动时回放快照。
pub fn install_captures(cx: &mut App) {
    cx.set_global(CaptureDispatch::default());
    let mut interruptions = Desktop::global(cx)
        .client
        .submissions
        .interruption
        .subscribe();
    cx.spawn(async move |cx| {
        loop {
            let interruption = interruptions.borrow_and_update().clone();
            if let Some(interruption) = interruption {
                cx.update(|cx| {
                    crate::windows::main::reveal(cx);
                    let Some(main) = WindowRegistry::handle(cx, &WindowKey::Main) else {
                        return;
                    };
                    let translator = Desktop::global(cx).translator.read(cx);
                    let message = translator.text("downloadImportInterrupted");
                    let notification = if let Some(url) = interruption.url {
                        let copy_label = translator.text("copyUrl").to_owned();
                        toast::error(format!("{message}\n{url}")).action(move |_, _, _| {
                            let url = url.clone();
                            gpui_component::button::Button::new("copy-interrupted-download")
                                .label(copy_label.clone())
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        url.clone(),
                                    ));
                                })
                        })
                    } else {
                        toast::error(message.to_owned())
                    };
                    if let Err(error) = main.update(cx, |_, window, cx| {
                        window.push_notification(notification, cx);
                    }) {
                        log::error!("could not display download import interruption: {error:#}");
                    }
                });
            }
            if interruptions.changed().await.is_err() {
                log::debug!("download import notification channel closed");
                break;
            }
        }
    })
    .detach();
    let session = Desktop::global(cx).session.clone();
    let initial = session.read(cx).current_agent_snapshot().map(|body| {
        (
            body.cloud_devices.clone(),
            body.linked_devices.clone(),
            body.pending_captures.clone(),
            body.cloud_connection.state == fluxdown_protocol::CloudConnectionState::Connected,
            body.session.as_ref().map(|session| session.user.id.clone()),
        )
    });
    if let Some((cloud, linked, pending, connected, user)) = initial {
        cache_devices(cx, &cloud, &linked, connected, user.as_deref());
        sync_captures(cx, &pending);
    }
    cx.subscribe(&session, |_, receipts: &PendingCaptureReoffers, cx| {
        cx.global_mut::<CaptureDispatch>()
            .reoffer_pending(&receipts.0);
    })
    .detach();
    cx.subscribe(&session, |_, signal, cx| match signal {
        SessionSignal::Snapshot(snapshot) => {
            if let Some(body) = agent_body(snapshot) {
                cache_devices(
                    cx,
                    &body.cloud_devices,
                    &body.linked_devices,
                    body.cloud_connection.state
                        == fluxdown_protocol::CloudConnectionState::Connected,
                    body.session
                        .as_ref()
                        .map(|session| session.user.id.as_str()),
                );
                sync_targets(cx);
                sync_categories(cx, body);
                refresh_dialog_context(cx, body);
                sync_duplicate_hint(cx, None);
                sync_captures(cx, &body.pending_captures);
            }
        }
        SessionSignal::Event(frame) => match &frame.event {
            // agent 先替换 daemon 快照再发布已连接，此时会话快照已带 daemon 数据。
            ServiceEvent::Agent(AgentEvent::DaemonConnectionChanged(connected)) => {
                if *connected {
                    refresh_latest_dialog_context(cx);
                }
                sync_duplicate_hint(cx, None);
            }
            ServiceEvent::Agent(AgentEvent::CloudConnectionChanged(connection)) => {
                cx.global_mut::<CaptureDispatch>().set_cloud_connected(
                    connection.state == fluxdown_protocol::CloudConnectionState::Connected,
                );
                sync_targets(cx);
            }
            ServiceEvent::Agent(AgentEvent::PendingCapturesChanged(pending)) => {
                sync_captures(cx, pending);
            }
            ServiceEvent::Agent(AgentEvent::CloudDevicesChanged(devices)) => {
                let dispatch = cx.global_mut::<CaptureDispatch>();
                if dispatch.cloud_user.is_some() {
                    dispatch.cloud_devices.clone_from(devices);
                }
                sync_targets(cx);
            }
            ServiceEvent::Agent(AgentEvent::LinkedDevicesChanged(devices)) => {
                cx.global_mut::<CaptureDispatch>()
                    .linked_devices
                    .clone_from(devices);
                sync_targets(cx);
            }
            // 会话结束：账号设备名册随之失效（已配对设备与账号无关，保留）。
            ServiceEvent::Agent(AgentEvent::SessionChanged(session)) => {
                cx.global_mut::<CaptureDispatch>().set_cloud_user(
                    session
                        .as_ref()
                        .as_ref()
                        .map(|session| session.user.id.as_str()),
                );
                sync_targets(cx);
            }
            ServiceEvent::Agent(AgentEvent::DaemonSnapshotReplaced(_)) => {
                refresh_latest_dialog_context(cx);
                sync_duplicate_hint(cx, None);
            }
            ServiceEvent::Agent(AgentEvent::Daemon(event)) => {
                if matches!(
                    event,
                    DaemonEvent::ConfigChanged(_) | DaemonEvent::QueuesChanged(_)
                ) {
                    refresh_latest_dialog_context(cx);
                }
                sync_duplicate_hint(cx, Some(event));
            }
            _ => {}
        },
        SessionSignal::Stale
        | SessionSignal::Fatal(_)
        | SessionSignal::ServiceStopped
        | SessionSignal::ServiceFailed(_) => {
            cx.global_mut::<CaptureDispatch>().agent_current = false;
            sync_targets(cx);
            sync_duplicate_hint(cx, None);
        }
    })
    .detach();
}

fn cache_devices(
    cx: &mut App,
    cloud: &[CloudDevice],
    linked: &[LinkDeviceInfo],
    connected: bool,
    user: Option<&str>,
) {
    let dispatch = cx.global_mut::<CaptureDispatch>();
    dispatch.set_cloud_user(user);
    dispatch.set_cloud_connected(connected);
    dispatch.agent_current = true;
    dispatch.cloud_devices = if user.is_some() {
        cloud.to_vec()
    } else {
        Vec::new()
    };
    dispatch.linked_devices = linked.to_vec();
}

/// 把快照里最新的分类列表推给已打开的新建下载表单（快捷添加网址规则以它为写回基准）。
fn sync_categories(cx: &mut App, snapshot: &AgentSnapshot) {
    let form = cx
        .global::<CaptureDispatch>()
        .form
        .as_ref()
        .and_then(WeakEntity::upgrade);
    let (Some(form), Some(handle)) = (form, WindowRegistry::handle(cx, &WindowKey::NewDownload))
    else {
        return;
    };
    let categories = new_download_context_from_snapshot(snapshot).custom_categories;
    if let Err(error) = handle.update(cx, |_, window, cx| {
        form.update(cx, |form, cx| {
            form.set_custom_categories(categories, window, cx)
        });
    }) {
        log::debug!("view or window released before lifecycle update: {error:#}");
    }
}

fn duplicate_scope(cx: &App) -> Option<(&[TaskDto], &str)> {
    duplicate_scope_from_snapshot(
        Desktop::global(cx)
            .session
            .read(cx)
            .current_agent_snapshot()?,
    )
}

fn duplicate_scope_from_snapshot(snapshot: &AgentSnapshot) -> Option<(&[TaskDto], &str)> {
    let daemon = &snapshot.daemon;
    if !snapshot.daemon_connected || daemon.task_total.is_some() {
        return None;
    }
    let default_dir = daemon
        .config
        .values
        .get("default_save_dir")
        .map(String::as_str)
        .filter(|path| !path.trim().is_empty())
        .unwrap_or(&daemon.runtime_stats.save_dir);
    Some((&daemon.tasks, default_dir))
}

fn sync_duplicate_hint(cx: &mut App, event: Option<&DaemonEvent>) {
    let form = cx
        .global::<CaptureDispatch>()
        .form
        .as_ref()
        .and_then(WeakEntity::upgrade);
    let (Some(form), Some(handle)) = (form, WindowRegistry::handle(cx, &WindowKey::NewDownload))
    else {
        return;
    };
    if event.is_some_and(|event| !form.read(cx).duplicate_hint_needs_refresh(event)) {
        return;
    }
    if let Err(error) = handle.update(cx, |_, window, cx| {
        form.update(cx, |form, cx| match event {
            None
            | Some(
                DaemonEvent::SnapshotReplaced(_)
                | DaemonEvent::TablesReloading { tasks: Some(_), .. }
                | DaemonEvent::Engine(fluxdown_protocol::WsServerMsg::TasksSnapshot { .. }),
            ) => form.reset_duplicate_hint(window, cx),
            Some(_) => form.refresh_duplicate_hint(window, cx),
        });
    }) {
        log::debug!("view or window released before lifecycle update: {error:#}");
    }
}

/// 「下载到」可选云端离线下载：当前构建的离线下载入口已开放且已登录 FluxCloud。
fn offline_available(cx: &App) -> bool {
    Desktop::global(cx).offline_supported
        && cx
            .try_global::<CaptureDispatch>()
            .is_some_and(|dispatch| dispatch.agent_current && dispatch.cloud_user.is_some())
}

/// 把最新设备名册（在线状态 / 默认目录 / 设备增减）与离线下载可用性推给已打开的新建下载表单。
pub(crate) fn sync_targets(cx: &mut App) {
    let offline = offline_available(cx);
    let Some(dispatch) = cx.try_global::<CaptureDispatch>() else {
        return;
    };
    let form = dispatch.form.as_ref().and_then(WeakEntity::upgrade);
    let targets = new_download_targets(
        &dispatch.cloud_devices,
        &dispatch.linked_devices,
        dispatch.agent_current && dispatch.cloud_connected,
        dispatch.agent_current,
    );
    let (Some(form), Some(handle)) = (form, WindowRegistry::handle(cx, &WindowKey::NewDownload))
    else {
        return;
    };
    if let Err(error) = handle.update(cx, |_, window, cx| {
        form.update(cx, |form, cx| {
            form.set_targets(targets, window, cx);
            form.set_offline_available(offline, window, cx);
        });
    }) {
        log::debug!("view or window released before lifecycle update: {error:#}");
    }
}

fn refresh_latest_dialog_context(cx: &mut App) {
    let latest = Desktop::global(cx).session.read(cx).latest().cloned();
    if let Some(body) = latest.as_deref().and_then(agent_body) {
        refresh_dialog_context(cx, body);
    }
}

/// Fill all defaults once for a provisional form. After connecting, follow
/// only the queue and User-Agent settings needed to validate link probes.
fn refresh_dialog_context(cx: &mut App, snapshot: &AgentSnapshot) {
    if !snapshot.daemon_connected {
        return;
    }
    let dispatch = cx.global::<CaptureDispatch>();
    let provisional = dispatch.provisional;
    let form = dispatch.form.as_ref().and_then(WeakEntity::upgrade);
    let (Some(form), Some(handle)) = (form, WindowRegistry::handle(cx, &WindowKey::NewDownload))
    else {
        return;
    };
    let context = provisional.then(|| new_download_context_from_snapshot(snapshot));
    match handle.update(cx, |_, window, cx| {
        form.update(cx, |form, cx| {
            if let Some(context) = context {
                form.refresh_context(context, window, cx);
            } else {
                form.refresh_probe_settings(snapshot, window, cx);
            }
        });
    }) {
        Ok(()) if provisional => cx.global_mut::<CaptureDispatch>().provisional = false,
        Ok(()) => {}
        Err(error) => log::debug!("view or window released before lifecycle update: {error:#}"),
    }
}

/// 对齐 agent 的待确认列表：移除已消失的捕获，新事务追加进现有表单并置前；没有表单
/// 时以快照投影的环境开一个。
fn sync_captures(cx: &mut App, pending: &[PendingCaptureDto]) {
    // 窗口已请求但 GPUI 尚未建好：此时不认领事务，建好后由 `open_with` 的回调按最新列表补投。
    if WindowRegistry::is_opening(cx, &WindowKey::NewDownload) {
        return;
    }
    let form = cx
        .global::<CaptureDispatch>()
        .form
        .as_ref()
        .and_then(WeakEntity::upgrade);
    // Leave captures pending at the agent, not handed to a form that cannot confirm them.
    if form
        .as_ref()
        .is_some_and(|form| form.read(cx).is_recording_form())
    {
        return;
    }
    let (fresh, remaining) = cx
        .global_mut::<CaptureDispatch>()
        .select_captures(pending, form.is_some());
    let mut fresh = Some(fresh);
    if let (Some(form), Some(handle)) = (form, WindowRegistry::handle(cx, &WindowKey::NewDownload))
    {
        let delivered = handle.update(cx, |_, window, cx| {
            let fresh = fresh.take().unwrap_or_default();
            let arrived = !fresh.is_empty();
            form.update(cx, |form, cx| {
                form.reconcile_captures(pending, fresh, window, cx);
                form.set_capture_groups_remaining(remaining, cx);
            });
            if arrived {
                crate::windows::bring_to_front(window, cx);
            }
        });
        if delivered.is_ok() {
            return;
        }
    }
    let fresh = fresh.unwrap_or_default();
    if fresh.is_empty() {
        return;
    }
    open_with(cx, snapshot_context(cx), fresh, remaining);
}

fn open_with(
    cx: &mut App,
    mut context: NewDownloadContext,
    captures: Vec<PendingCaptureDto>,
    remaining: usize,
) {
    let capture_group = captures.first().map(CaptureGroup::of).unwrap_or_default();
    context.offline_available = offline_available(cx);
    let initial_urls = context.initial_urls.clone();
    let desktop = Desktop::global(cx);
    let translator = desktop.translator.clone();
    let client = desktop.client.clone();
    let provisional = !desktop
        .session
        .read(cx)
        .agent_snapshot()
        .is_some_and(|snapshot| snapshot.daemon_connected);
    let title = translator.read(cx).text(keys::NEW_DOWNLOAD).to_owned();
    let mut options = auxiliary_window_options(title);
    if cfg!(windows) {
        options.kind = gpui::WindowKind::Floating;
    }
    // 每次都在桌面正中打开（主窗口所在显示器，无主窗口时为主显示器），不记忆位置与尺寸：
    // 高度随后由表单贴合内容，宽度固定为默认值。
    let (display_id, bounds) = WindowRegistry::place_centered_on_display(
        NEW_DOWNLOAD_WINDOW_SIZE,
        Some(NEW_DOWNLOAD_WINDOW_MIN_SIZE),
        cx,
    );
    options.display_id = display_id;
    options.window_bounds = Some(WindowBounds::Windowed(bounds));
    options.window_min_size = Some(NEW_DOWNLOAD_WINDOW_MIN_SIZE);
    options.is_resizable = true;

    let opened = WindowRegistry::open_or_focus_then(
        cx,
        WindowKey::NewDownload,
        options,
        move |window, cx| {
            let port = Arc::new(AgentDownloadsPort::new(client.clone()));
            let submit_port = Arc::clone(&port);
            let offline_port = Arc::clone(&port);
            let on_submit = Rc::new(
                move |submission, _window: &mut gpui::Window, cx: &mut App| {
                    submit(submission, &submit_port, cx);
                },
            );
            let form_port: Arc<dyn DownloadsPort> = port.clone();
            let on_offline_submit = Rc::new(
                move |items: Vec<OfflineItem>, _window: &mut gpui::Window, cx: &mut App| {
                    submit_offline(items, &offline_port, cx);
                },
            );
            let form = cx.new(|cx| {
                NewDownloadView::new(
                    translator.clone(),
                    context,
                    form_port,
                    on_submit,
                    duplicate_scope,
                    window,
                    cx,
                )
                .with_offline_submit(on_offline_submit)
            });
            form.update(cx, |form, cx| {
                form.set_capture_groups_remaining(remaining, cx);
                if !captures.is_empty() {
                    form.add_captures(captures, window, cx);
                }
            });
            cx.observe_release(&form, move |form, cx| {
                ignore_captures(form.take_captures(), &port, cx);
                cx.defer(|cx| {
                    let urls =
                        std::mem::take(&mut cx.global_mut::<CaptureDispatch>().deferred_urls);
                    if !urls.is_empty() {
                        let mut context = snapshot_context(cx);
                        context.initial_urls = urls;
                        open(cx, context);
                    }
                    let pending = Desktop::global(cx)
                        .session
                        .read(cx)
                        .current_agent_snapshot()
                        .map(|snapshot| snapshot.pending_captures.clone());
                    if let Some(pending) = pending {
                        sync_captures(cx, &pending);
                    }
                });
            })
            .detach();
            let dispatch = cx.default_global::<CaptureDispatch>();
            dispatch.form = Some(form.downgrade());
            dispatch.provisional = provisional;
            dispatch.capture_group = capture_group;
            let window_view = cx.new(|cx| {
                AuxiliaryWindowView::new(translator, keys::NEW_DOWNLOAD, form.into(), cx)
                    .content_paints_panes()
            });
            cx.new(|cx| Root::new(window_view, window, cx))
        },
        |handle, cx| {
            // 菜单入口与外部捕获都是需要用户立即处理的操作：macOS 后台时也要将窗口及应用置前。
            if let Err(error) = handle.update(cx, |_, window, cx| {
                crate::windows::bring_to_front(window, cx)
            }) {
                log::debug!("view or window released before lifecycle update: {error:#}");
            }
            // 开窗期间到达的捕获未被认领（见 `sync_captures`），按最新列表补投进新表单。
            let pending = Desktop::global(cx)
                .session
                .read(cx)
                .current_agent_snapshot()
                .map(|snapshot| snapshot.pending_captures.clone());
            if let Some(pending) = pending {
                sync_captures(cx, &pending);
            }
        },
    );
    if opened {
        return;
    }
    if let Some(handle) = WindowRegistry::handle(cx, &WindowKey::NewDownload) {
        // 窗口已开：新建流程不会重建表单，拖入的链接追加进已有表单（去重、保留已输入内容）。
        let form = cx
            .global::<CaptureDispatch>()
            .form
            .as_ref()
            .and_then(WeakEntity::upgrade);
        if let Err(error) = handle.update(cx, |_, window, cx| {
            if let Some(form) = form
                && !initial_urls.is_empty()
            {
                if form.read(cx).is_recording_form() {
                    cx.global_mut::<CaptureDispatch>()
                        .deferred_urls
                        .extend(initial_urls);
                } else {
                    form.update(cx, |form, cx| form.append_urls(initial_urls, window, cx));
                }
            }
            crate::windows::bring_to_front(window, cx)
        }) {
            log::debug!("view or window released before lifecycle update: {error:#}");
        }
    }
}

/// 表单关闭时仍未确认的捕获：逐条忽略，界面退出前等它们送达 agent。
fn ignore_captures(captures: Vec<PendingCaptureDto>, port: &AgentDownloadsPort, cx: &mut App) {
    let transactions = captures
        .into_iter()
        .map(|capture| capture.transaction_id)
        .collect();
    ignore_transactions(transactions, false, port, cx);
}

/// 忽略一组捕获事务（`accepted: false`），界面退出前等它们送达 agent。`failed` = 没能接管
/// （扩展按失败回退），否则按用户拒绝记。
fn ignore_transactions(
    transactions: Vec<String>,
    failed: bool,
    port: &AgentDownloadsPort,
    cx: &mut App,
) {
    for transaction_id in transactions {
        let ignore = port.execute(DownloadsCommand::CaptureResolve(
            Box::new(CaptureResolveParams {
                transaction_id,
                accepted: false,
                file_name_explicit: false,
                failed,
                disable_category_route: true,
                route_target: None,
                request: None,
            }),
            None,
        ));
        let task = cx.spawn(async move |_| match ignore.await {
            Ok(_) => log::trace!("unconfirmed capture dismissed"),
            Err(error) if error.code == fluxdown_protocol::ApplicationErrorCode::NotFound => {
                log::debug!("unconfirmed capture already resolved");
            }
            Err(error) => log::warn!("failed to dismiss unconfirmed capture: {:?}", error.code),
        });
        lifecycle::keep_alive(cx, task).detach();
    }
}

/// 「下载到 → 云端离线下载」：交给主窗口离线下载页新建（结果与失败原因在主窗口提示）；
/// 没有主窗口时先打开它。主窗口始终打不开时，条目带的外部捕获不会再有人处理，这里忽略它们。
fn submit_offline(items: Vec<OfflineItem>, port: &AgentDownloadsPort, cx: &mut App) {
    if !offline_available(cx) {
        let captures = items.into_iter().filter_map(|item| item.capture_id);
        ignore_transactions(captures.collect(), true, port, cx);
        return;
    }
    let offline = |cx: &App| {
        Desktop::global(cx)
            .main_offline
            .as_ref()
            .and_then(WeakEntity::upgrade)
    };
    let view = match offline(cx) {
        Some(view) => Some(view),
        None => {
            crate::windows::main::reveal(cx);
            offline(cx)
        }
    };
    let Some(view) = view else {
        log::error!("offline download submission dropped: main window unavailable");
        let captures = items.into_iter().filter_map(|item| item.capture_id);
        ignore_transactions(captures.collect(), true, port, cx);
        return;
    };
    let links = items
        .into_iter()
        .map(|item| OfflineLink {
            url: item.url,
            name: item.file_name,
            request: item.request,
            capture_id: item.capture_id,
        })
        .collect();
    view.update(cx, |view, cx| view.create_links(links, cx));
}

/// 执行提交：有主窗口时经下载页（失败进横幅），否则直接走 agent 端口；完成后在主窗口
/// toast（成功 / 失败 / 下发汇总文案由下载能力按 `reason` 生成）。界面退出前等提交送达
///（外部捕获拉起的界面没有主窗口，关表单即最后一个窗口）。
fn submit(submission: NewDownloadSubmission, port: &Arc<AgentDownloadsPort>, cx: &mut App) {
    let mut main = Desktop::global(cx)
        .main_downloads
        .as_ref()
        .and_then(WeakEntity::upgrade);
    // 超过一块的导入有进度条与取消入口，只在主窗口下载页显示：没有主窗口时先打开它。
    if main.is_none() && submission.exceeds_one_chunk() {
        crate::windows::main::reveal(cx);
        main = Desktop::global(cx)
            .main_downloads
            .as_ref()
            .and_then(WeakEntity::upgrade);
    }
    let translator = Desktop::global(cx).translator.clone();
    let report = match main {
        Some(downloads) => downloads.update(cx, |downloads, cx| {
            downloads.create_download(submission, cx)
        }),
        None => {
            let starts_immediately = submission.starts_immediately();
            let port = Arc::clone(port);
            let timer = cx.background_executor().clone();
            cx.spawn(async move |cx| {
                let report = run_submission(
                    submission,
                    move |command| port.execute(command),
                    SubmissionHooks::new(move |delay| timer.timer(delay)),
                )
                .await;
                // 与主窗口下载页同一规则：恰好一个任务立即开始才弹进度窗口。
                if let ([task_id], true) = (report.created_task_ids(), starts_immediately) {
                    let task_id = task_id.clone();
                    cx.update(|cx| {
                        crate::progress_windows::user_started(
                            fluxdown_ui_downloads::UserStartIntent::Created(task_id),
                            cx,
                        );
                    });
                }
                report
            })
        }
    };
    let task = cx.spawn(async move |cx| {
        let report = report.await;
        cx.update(|cx| {
            let SubmitNotice { ok, message } = report.notice(translator.read(cx));
            // 全部新建成功不提示：任务已在列表中，toast 只会遮挡列表顶部（#884）。
            if ok && message.is_empty() {
                return;
            }
            if !report.retryable_captures().is_empty() {
                cx.global_mut::<CaptureDispatch>()
                    .retryable
                    .extend(report.retryable_captures().iter().cloned());
                let pending = Desktop::global(cx)
                    .session
                    .read(cx)
                    .current_agent_snapshot()
                    .map(|snapshot| snapshot.pending_captures.clone());
                if let Some(pending) = pending {
                    sync_captures(cx, &pending);
                }
            }
            let main = match WindowRegistry::handle(cx, &WindowKey::Main) {
                Some(main) => main,
                // 成功时静默结束；失败则打开主窗口承载错误提示，否则用户无从得知。
                None if ok => return,
                None => {
                    crate::windows::main::reveal(cx);
                    let Some(main) = WindowRegistry::handle(cx, &WindowKey::Main) else {
                        return;
                    };
                    main
                }
            };
            let message = if message.is_empty() {
                translator
                    .read(cx)
                    .text("localServiceActionFailed")
                    .to_owned()
            } else {
                message
            };
            let notification = if ok {
                toast::plain(message)
            } else {
                toast::error(message)
            };
            if let Err(error) = main.update(cx, |_, window, cx| {
                window.push_notification(notification, cx)
            }) {
                log::debug!("view or window released before lifecycle update: {error:#}");
            }
        });
    });
    lifecycle::keep_alive(cx, task).detach();
}

#[cfg(test)]
mod presence_tests {
    use fluxdown_protocol::{AgentSnapshot, PendingCaptureDto};

    use super::{
        CaptureDispatch, CaptureGroup, CaptureSubmissionFailure, capture_failure_message,
        capture_groups_remaining, duplicate_scope_from_snapshot,
    };

    #[test]
    fn receipt_text_distinguishes_not_added_from_an_unknown_outcome() {
        let catalog = fluxdown_ui_i18n::I18nCatalog::load_embedded().unwrap();
        let translator = catalog.translator("en");
        let text = |failure| capture_failure_message(failure, &translator);
        let unknown = "Could not confirm which downloads were added. Check the download list before sending again.";
        assert_eq!(
            text(CaptureSubmissionFailure::BatchNotAdded(2)),
            "Not added: 2"
        );
        assert_eq!(
            text(CaptureSubmissionFailure::BatchUnknown { not_added: 0 }),
            unknown
        );
        assert_eq!(
            text(CaptureSubmissionFailure::BatchUnknown { not_added: 2 }),
            format!("Not added: 2\n{unknown}"),
        );
    }

    fn capture(id: &str, save_dir: &str, explicit: bool) -> PendingCaptureDto {
        serde_json::from_value(serde_json::json!({
            "transactionId": id,
            "url": format!("https://example.com/{id}.zip"),
            "createdAtUnixMs": 0,
            "saveDir": save_dir,
            "saveDirExplicit": explicit,
        }))
        .unwrap()
    }

    #[test]
    fn capture_confirmation_groups_share_only_implicit_or_matching_explicit_directories() {
        let implicit = capture("video", "/Videos", false);
        let explicit = capture("manual-archive", "/Archives", true);
        let rows = [
            implicit.clone(),
            capture("archive", "/Archives", false),
            capture("default", "", false),
            explicit.clone(),
            capture("same-explicit", " /Archives ", true),
            capture("other-explicit", "/Videos", true),
        ];
        let implicit_group = CaptureGroup::of(&implicit);
        let explicit_group = CaptureGroup::of(&explicit);
        assert!(rows[..3].iter().all(|row| implicit_group.includes(row)));
        assert!(rows[3..].iter().all(|row| !implicit_group.includes(row)));
        assert!(!explicit_group.includes(&rows[1]));
        assert!(explicit_group.includes(&rows[4]));
        assert!(!explicit_group.includes(&rows[5]));

        assert_eq!(capture_groups_remaining(&rows, &Default::default()), 3);
        let handed = rows[..3]
            .iter()
            .map(|row| row.transaction_id.clone())
            .collect();
        assert_eq!(capture_groups_remaining(&rows, &handed), 2);
    }

    #[test]
    fn explicit_refusal_reoffers_a_pending_route_once_without_reconnecting() {
        let mut row = capture("not-sent", "", false);
        row.suggested_target = Some("cloud:phone".to_owned());
        let pending = [row];
        let mut dispatch = CaptureDispatch::default();
        assert_eq!(dispatch.select_captures(&pending, false).0, pending);
        dispatch.retryable.push("not-sent".to_owned());
        assert_eq!(dispatch.select_captures(&pending, false).0, pending);
        assert!(dispatch.select_captures(&pending, false).0.is_empty());
    }

    #[test]
    fn reconnect_reoffers_only_the_still_pending_capture_with_its_original_binding() {
        let mut retained = capture("retained", "/Videos", false);
        retained.has_cookies = true;
        retained.header_names.push("Authorization".to_owned());
        let consumed = capture("consumed", "/Archives", false);
        let mut dispatch = CaptureDispatch::default();
        let prior = [retained.clone(), consumed];
        assert_eq!(dispatch.select_captures(&prior, false).0, prior);
        assert!(dispatch.select_captures(&prior, false).0.is_empty());

        dispatch.reoffer_pending(std::slice::from_ref(&retained.transaction_id));
        let current = [retained];
        assert_eq!(dispatch.select_captures(&current, false).0, current);
        assert!(dispatch.select_captures(&current, false).0.is_empty());
    }

    #[test]
    fn duplicate_scope_requires_a_connected_host_and_complete_task_table() {
        let mut snapshot = AgentSnapshot::default();
        assert!(duplicate_scope_from_snapshot(&snapshot).is_none());
        snapshot.daemon_connected = true;
        snapshot.daemon.task_total = Some(33);
        assert!(duplicate_scope_from_snapshot(&snapshot).is_none());
        snapshot.daemon.task_total = None;
        snapshot.daemon.queue_total = Some(7);
        assert!(duplicate_scope_from_snapshot(&snapshot).is_some());
    }

    #[test]
    fn duplicate_scope_preserves_the_daemon_default_directory_setting() {
        let mut snapshot = AgentSnapshot {
            daemon_connected: true,
            ..AgentSnapshot::default()
        };
        snapshot.daemon.runtime_stats.save_dir = "old runtime sample".to_owned();
        assert_eq!(
            duplicate_scope_from_snapshot(&snapshot).map(|(_, dir)| dir),
            Some("old runtime sample")
        );
        snapshot.daemon.config.values.insert(
            "default_save_dir".to_owned(),
            r"D:\下载  2026\📦".to_owned(),
        );
        assert_eq!(
            duplicate_scope_from_snapshot(&snapshot).map(|(_, dir)| dir),
            Some(r"D:\下载  2026\📦")
        );
    }

    #[test]
    fn logout_and_account_switch_invalidate_presence_before_next_roster() {
        let mut dispatch = CaptureDispatch::default();
        dispatch.set_cloud_user(Some("account-a"));
        dispatch.set_cloud_connected(true);
        assert!(dispatch.cloud_connected);
        dispatch.set_cloud_user(None);
        assert!(!dispatch.cloud_connected);
        dispatch.set_cloud_connected(true);
        assert!(!dispatch.cloud_connected);
        dispatch.set_cloud_user(Some("account-b"));
        assert!(!dispatch.cloud_connected);
        dispatch.set_cloud_connected(true);
        dispatch.set_cloud_user(Some("account-c"));
        assert!(!dispatch.cloud_connected);
    }
}
