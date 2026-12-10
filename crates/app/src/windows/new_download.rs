//! 「新建下载」窗口：菜单 / 快捷键 / 拖放入口，以及外部捕获（浏览器扩展 / NMH）确认。
//!
//! 外部捕获不单独开确认弹窗：待确认队列里新出现的事务追加进同一个新建下载表单（没有就开
//! 一个，无主窗口时也可以）。提交时普通链接经主窗口下载页建任务（无主窗口时直接走 agent
//! 端口），捕获条目经 `agent.capture.resolve` 确认；表单释放时未确认的捕获一并忽略。
//! 常规提交后关窗；规则捕获仅在确认未送达时原样留在表单中，供用户重新选择或提交。

use std::{collections::HashSet, rc::Rc, sync::Arc, time::Duration};

use fluxdown_protocol::{
    AgentEvent, AgentSnapshot, ApplicationErrorCode, CaptureResolveParams, CloudDevice,
    DaemonEvent, LinkDeviceInfo, PendingCaptureDto, RpcErrorData, ServiceEvent, TaskDto, method,
};
use fluxdown_ui_components::toast;
use fluxdown_ui_downloads::{
    CaptureQueueWakeup, DownloadsCommand, DownloadsPort, NewDownloadContext, NewDownloadSubmission,
    NewDownloadView, OfflineItem, SubmissionHooks, SubmitNotice,
    new_download_context_from_snapshot, new_download_targets, run_submission,
};
use fluxdown_ui_i18n::keys;
use fluxdown_ui_offline::OfflineLink;
use fluxdown_ui_shell::{AuxiliaryWindowView, auxiliary_window_options};
use gpui::{App, AppContext as _, Global, WeakEntity, WindowBounds, px, size};
use gpui_component::{Root, WindowExt as _};

use crate::{
    app::Desktop,
    downloads_port::AgentDownloadsPort,
    lifecycle,
    session::{SessionSignal, SnapshotSource, agent_body},
    windows::{WindowKey, WindowRegistry},
};

/// 初始尺寸；打开后高度由表单按内容贴合（`new_download/window_fit.rs`）。
const NEW_DOWNLOAD_WINDOW_SIZE: gpui::Size<gpui::Pixels> = size(px(620.), px(380.));
/// 最小高度只需容纳标题栏 + 链接框 + 保存目录 + 页脚，留给贴合收缩的空间。
const NEW_DOWNLOAD_WINDOW_MIN_SIZE: gpui::Size<gpui::Pixels> = size(px(540.), px(300.));

/// 外部捕获派发状态：当前表单 + 已交给表单的事务（agent 移除前不重复追加，
/// 关窗忽略后也不会因列表尚未刷新而重开）；另缓存设备名册，随事件推给已打开的表单。
#[derive(Default)]
struct CaptureDispatch {
    form: Option<WeakEntity<NewDownloadView>>,
    /// 当前表单按 daemon 未连上时的空环境打开（冷启动：agent 首个快照先于 daemon 就绪，
    /// 不带配置 / 队列 / 运行时目录），daemon 连上后需补投影一次。
    provisional: bool,
    handed: HashSet<String>,
    resolving_captures: HashSet<String>,
    awaiting_capture_list: HashSet<String>,
    /// A fresh list hid these IDs; the cached projection cannot reoffer them.
    read_unoffered: HashSet<String>,
    checking_capture_list: bool,
    capture_projection_generation: u64,
    cloud_devices: Vec<CloudDevice>,
    cloud_user: Option<String>,
    cloud_connected: bool,
    agent_current: bool,
    linked_devices: Vec<LinkDeviceInfo>,
}

impl Global for CaptureDispatch {}

impl CaptureDispatch {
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

    fn note_capture_snapshot(&mut self, source: SnapshotSource) -> bool {
        match source {
            SnapshotSource::Agent => {
                self.note_capture_projection();
                true
            }
            // Only the task/queue tables changed. The pending captures in this
            // projection can predate an authoritative capture.list response.
            SnapshotSource::TablesLoaded => false,
        }
    }

    fn note_capture_projection(&mut self) {
        self.capture_projection_generation = self.capture_projection_generation.wrapping_add(1);
        for id in self.read_unoffered.drain() {
            self.handed.remove(&id);
        }
    }

    fn sync_handoffs(&mut self, pending: &[PendingCaptureDto]) {
        self.handed.retain(|id| {
            self.resolving_captures.contains(id)
                || self.awaiting_capture_list.contains(id)
                || self.read_unoffered.contains(id)
                || pending.iter().any(|capture| &capture.transaction_id == id)
        });
    }

    fn begin_route_handoffs(&mut self, ids: &[String]) {
        // The Agent hides claimed captures. Keep this handoff until the resolve
        // outcome is applied, even if a refusal is published first.
        self.handed.extend(ids.iter().cloned());
        self.resolving_captures.extend(ids.iter().cloned());
    }

    fn finish_route_handoffs(
        &mut self,
        ids: &[String],
        refused: &[String],
        unconfirmed: &[String],
        original_form_gone: bool,
    ) {
        for id in ids {
            self.resolving_captures.remove(id);
        }
        self.awaiting_capture_list
            .extend(unconfirmed.iter().cloned());
        if original_form_gone {
            for id in refused {
                self.handed.remove(id);
            }
        }
    }

    fn apply_reconciled_capture_list(
        &mut self,
        ids: HashSet<String>,
        pending: &[PendingCaptureDto],
    ) {
        for id in ids {
            self.awaiting_capture_list.remove(&id);
            if pending.iter().any(|capture| capture.transaction_id == id) {
                self.handed.remove(&id);
            } else {
                self.read_unoffered.insert(id);
            }
        }
    }
}

/// 菜单 / 快捷键入口：上下文取自主窗口下载页；主窗口不存在时先重建主窗口。
pub fn open_default(cx: &mut App) {
    let downloads = main_downloads(cx);
    let Some(downloads) = downloads else {
        return;
    };
    let context = downloads.read(cx).new_download_context();
    open(cx, context);
}

fn main_downloads(cx: &mut App) -> Option<gpui::Entity<fluxdown_ui_downloads::DownloadView>> {
    if let Some(downloads) = Desktop::global(cx)
        .main_downloads
        .as_ref()
        .and_then(|weak| weak.upgrade())
    {
        return Some(downloads);
    }
    crate::windows::main::open(cx);
    Desktop::global(cx)
        .main_downloads
        .as_ref()
        .and_then(|weak| weak.upgrade())
}

pub fn open(cx: &mut App, context: NewDownloadContext) {
    open_with(cx, context, Vec::new());
}

/// 系统打开的链接被 agent 拒绝时在主窗口 toast（含启动时已发生的失败）；文案按错误原因取，
/// 分享链接的原因（本机分享、分享方离线、已过期……）与接收窗口一致。
fn install_capture_failure_notices(cx: &mut App) {
    let mut failures = Desktop::global(cx)
        .client
        .submissions
        .capture_failure
        .subscribe();
    cx.spawn(async move |cx| {
        let mut pending = failures.borrow_and_update().clone();
        loop {
            if pending.take().is_some() {
                cx.update(|cx| {
                    crate::windows::main::reveal(cx);
                    let Some(main) = WindowRegistry::handle(cx, &WindowKey::Main) else {
                        return;
                    };
                    let message = Desktop::global(cx)
                        .translator
                        .read(cx)
                        .text("localServiceActionFailed")
                        .to_owned();
                    if let Err(error) = main.update(cx, |_, window, cx| {
                        window.push_notification(toast::error(message), cx);
                    }) {
                        log::error!("could not display capture failure: {error:#}");
                    }
                });
            }
            if failures.changed().await.is_err() {
                log::debug!("capture failure notification channel closed");
                break;
            }
            pending = failures.borrow_and_update().clone();
        }
    })
    .detach();
}

/// 订阅会话：待确认捕获出现 → 追加进新建下载表单（必要时打开）；启动时回放快照。
pub fn install_captures(cx: &mut App) {
    install_capture_failure_notices(cx);
    cx.set_global(CaptureDispatch::default());
    let mut interruptions = Desktop::global(cx)
        .client
        .submissions
        .interruption
        .subscribe();
    cx.spawn(async move |cx| {
        loop {
            if interruptions.changed().await.is_err() {
                log::debug!("download import notification channel closed");
                break;
            }
            let Some(source) = interruptions.borrow_and_update().clone() else {
                continue;
            };
            cx.update(|cx| {
                crate::windows::main::reveal(cx);
                let Some(main) = WindowRegistry::handle(cx, &WindowKey::Main) else {
                    return;
                };
                let translator = Desktop::global(cx).translator.read(cx);
                let message = format!("{}\n{source}", translator.text("downloadImportInterrupted"));
                let copy_label = translator.text("copyUrl").to_owned();
                let notification = toast::error(message).action(move |_, _, _| {
                    let source = source.clone();
                    gpui_component::button::Button::new("copy-interrupted-download")
                        .label(copy_label.clone())
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(source.clone()));
                        })
                });
                if let Err(error) = main.update(cx, |_, window, cx| {
                    window.push_notification(notification, cx);
                }) {
                    log::error!("could not display download import interruption: {error:#}");
                }
            });
        }
    })
    .detach();
    let session = Desktop::global(cx).session.clone();
    let initial = session.read(cx).agent_snapshot().map(|body| {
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
    cx.subscribe(&session, |_, signal, cx| match signal {
        SessionSignal::Snapshot(snapshot, source) => {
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
                refresh_provisional_context(cx, body);
                sync_duplicate_hint(cx, None);
                if cx
                    .global_mut::<CaptureDispatch>()
                    .note_capture_snapshot(*source)
                {
                    sync_captures(cx, &body.pending_captures);
                    reconcile_lost_capture_replies(cx);
                }
            }
        }
        SessionSignal::Event(frame) => match &frame.event {
            // agent 先替换 daemon 快照再发布已连接，此时会话快照已带 daemon 数据。
            ServiceEvent::Agent(AgentEvent::DaemonConnectionChanged(connected)) => {
                if *connected {
                    let latest = Desktop::global(cx).session.read(cx).latest().cloned();
                    if let Some(body) = latest.as_deref().and_then(agent_body) {
                        refresh_provisional_context(cx, body);
                    }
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
                cx.global_mut::<CaptureDispatch>().note_capture_projection();
                sync_captures(cx, pending);
                reconcile_lost_capture_replies(cx);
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
                sync_duplicate_hint(cx, None);
            }
            ServiceEvent::Agent(AgentEvent::Daemon(event)) => {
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
        .unwrap_or_default();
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

/// 表单按空环境打开后 daemon 已连上：以最新快照补投影保存目录 / 队列 / 线程数 / 代理等
/// 默认值（只覆盖用户未改动的初值），之后不再跟随。
fn refresh_provisional_context(cx: &mut App, snapshot: &AgentSnapshot) {
    if !snapshot.daemon_connected {
        return;
    }
    let form = {
        let dispatch = cx.global::<CaptureDispatch>();
        if !dispatch.provisional {
            return;
        }
        dispatch.form.as_ref().and_then(WeakEntity::upgrade)
    };
    let (Some(form), Some(handle)) = (form, WindowRegistry::handle(cx, &WindowKey::NewDownload))
    else {
        return;
    };
    let context = new_download_context_from_snapshot(snapshot);
    match handle.update(cx, |_, window, cx| {
        form.update(cx, |form, cx| form.refresh_context(context, window, cx));
    }) {
        Ok(()) => cx.global_mut::<CaptureDispatch>().provisional = false,
        Err(error) => log::debug!("view or window released before lifecycle update: {error:#}"),
    }
}

/// 对齐 agent 的待确认列表：保留已失效事务的链接行与原绑定；新事务追加进现有表单并置前，
/// 没有表单时以快照投影的环境开一个。
fn sync_captures(cx: &mut App, pending: &[PendingCaptureDto]) {
    let form = {
        let dispatch = cx.global_mut::<CaptureDispatch>();
        dispatch.sync_handoffs(pending);
        dispatch.form.as_ref().and_then(WeakEntity::upgrade)
    };
    if let (Some(form), Some(handle)) = (form, WindowRegistry::handle(cx, &WindowKey::NewDownload))
    {
        let delivered = handle.update(cx, |_, window, cx| {
            let arrived = form.update(cx, |form, cx| {
                form.retain_captures(pending, window, cx);
                let fresh =
                    form.fresh_captures(pending, &cx.global::<CaptureDispatch>().handed, cx);
                if fresh.is_empty() {
                    return false;
                }
                cx.global_mut::<CaptureDispatch>()
                    .handed
                    .extend(fresh.iter().map(|capture| capture.transaction_id.clone()));
                form.add_captures(fresh, window, cx);
                true
            });
            if arrived {
                crate::windows::bring_to_front(window, cx);
            }
        });
        if delivered.is_ok() {
            return;
        }
    }
    let handed = &cx.global::<CaptureDispatch>().handed;
    let mut pending = pending
        .iter()
        .filter(|capture| !handed.contains(&capture.transaction_id));
    let Some(first) = pending.next() else {
        return;
    };
    let mut urls = HashSet::from([first.url.as_str()]);
    let fresh = std::iter::once(first)
        .chain(pending.filter(|capture| {
            capture.suggested_target == first.suggested_target
                && capture.routing_error == first.routing_error
                && urls.insert(capture.url.as_str())
        }))
        .cloned()
        .collect();
    let context = Desktop::global(cx)
        .session
        .read(cx)
        .agent_snapshot()
        .map(new_download_context_from_snapshot)
        .unwrap_or_default();
    open_with(cx, context, fresh);
}

fn sync_latest_captures(cx: &mut App) {
    let pending = Desktop::global(cx)
        .session
        .read(cx)
        .current_agent_snapshot()
        .map(|snapshot| snapshot.pending_captures.clone());
    if let Some(pending) = pending {
        sync_captures(cx, &pending);
    }
}

async fn read_capture_list<F, W>(
    mut read: impl FnMut() -> F,
    mut wait: impl FnMut(Duration) -> W,
) -> Result<Vec<PendingCaptureDto>, RpcErrorData>
where
    F: Future<Output = Result<Vec<PendingCaptureDto>, RpcErrorData>>,
    W: Future<Output = ()>,
{
    let mut result = read().await;
    // A busy control lane may reject the read without dropping the connection.
    for delay in [Duration::from_millis(100), Duration::from_millis(250)] {
        if !result
            .as_ref()
            .is_err_and(|error| error.retryable && error.code == ApplicationErrorCode::Unavailable)
        {
            break;
        }
        wait(delay).await;
        result = read().await;
    }
    result
}

/// Read only; a dropped resolve reply must never resend the mutation. The Agent
/// omits claimed and settled captures and publishes a new offer after a refusal.
fn reconcile_lost_capture_replies(cx: &mut App) {
    let (ids, generation) = {
        let dispatch = cx.global_mut::<CaptureDispatch>();
        if dispatch.checking_capture_list || dispatch.awaiting_capture_list.is_empty() {
            return;
        }
        dispatch.checking_capture_list = true;
        (
            dispatch.awaiting_capture_list.clone(),
            dispatch.capture_projection_generation,
        )
    };
    let client = Desktop::global(cx).client.clone();
    let timer = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let result = read_capture_list(
            || client.call::<(), Vec<PendingCaptureDto>>(method::AGENT_CAPTURE_LIST, None),
            |delay| timer.timer(delay),
        )
        .await;
        cx.update(|cx| {
            let dispatch = cx.global_mut::<CaptureDispatch>();
            dispatch.checking_capture_list = false;
            // The new projection could contain a refusal that occurred after the
            // list was read. Don't discard it in favor of an older reply.
            if dispatch.capture_projection_generation != generation {
                reconcile_lost_capture_replies(cx);
                return;
            }
            match result {
                Ok(pending) => {
                    dispatch.apply_reconciled_capture_list(ids, &pending);
                    sync_captures(cx, &pending);
                    reconcile_lost_capture_replies(cx);
                }
                Err(error) => {
                    log::debug!("could not refresh pending captures: {:?}", error.code);
                    // A fresh pending event or reconnect snapshot can try again.
                }
            }
        });
    })
    .detach();
}

fn open_with(cx: &mut App, mut context: NewDownloadContext, captures: Vec<PendingCaptureDto>) {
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

    let handle =
        WindowRegistry::open_or_focus(cx, WindowKey::NewDownload, options, move |window, cx| {
            let port = Arc::new(AgentDownloadsPort::new(client.clone()));
            let submit_port = Arc::clone(&port);
            let offline_port = Arc::clone(&port);
            let on_submit = Rc::new(move |submission, window: &mut gpui::Window, cx: &mut App| {
                submit(submission, &submit_port, window, cx);
            });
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
            if !captures.is_empty() {
                cx.global_mut::<CaptureDispatch>().handed.extend(
                    captures
                        .iter()
                        .map(|capture| capture.transaction_id.clone()),
                );
                form.update(cx, |form, cx| form.add_captures(captures, window, cx));
            }
            cx.subscribe(&form, |_, _: &CaptureQueueWakeup, cx| {
                sync_latest_captures(cx);
            })
            .detach();
            cx.observe_release(&form, move |form, cx| {
                ignore_captures(form.take_captures(), &port, cx);
                cx.defer(sync_latest_captures);
            })
            .detach();
            let dispatch = cx.default_global::<CaptureDispatch>();
            dispatch.form = Some(form.downgrade());
            dispatch.provisional = provisional;
            let window_view = cx.new(|cx| {
                AuxiliaryWindowView::new(translator, keys::NEW_DOWNLOAD, form.into(), cx)
                    .content_paints_panes()
            });
            cx.new(|cx| Root::new(window_view, window, cx))
        });
    // 菜单入口与外部捕获都是需要用户立即处理的操作：macOS 后台时也要将窗口及应用置前。
    if let Some(handle) = handle {
        if let Err(error) = handle.update(cx, |_, window, cx| {
            crate::windows::bring_to_front(window, cx)
        }) {
            log::debug!("view or window released before lifecycle update: {error:#}");
        }
    } else if let Some(handle) = WindowRegistry::handle(cx, &WindowKey::NewDownload) {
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
                form.update(cx, |form, cx| form.append_urls(initial_urls, window, cx));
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
        let ignore = port.execute(DownloadsCommand::CaptureResolve(Box::new(
            CaptureResolveParams {
                transaction_id,
                accepted: false,
                failed,
                disable_category_route: true,
                route_target: None,
                request: None,
            },
        )));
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
fn submit(
    submission: NewDownloadSubmission,
    port: &Arc<AgentDownloadsPort>,
    window: &mut gpui::Window,
    cx: &mut App,
) {
    let routed_ids = submission
        .routed_capture_ids()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let routed_form = (!routed_ids.is_empty()).then(|| {
        let dispatch = cx.global_mut::<CaptureDispatch>();
        dispatch.begin_route_handoffs(&routed_ids);
        (window.window_handle(), dispatch.form.clone(), routed_ids)
    });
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
    let notice = match main {
        Some(downloads) => downloads.update(cx, |downloads, cx| {
            downloads.create_download(submission, cx)
        }),
        None => {
            let starts_immediately = submission.starts_immediately();
            let port = Arc::clone(port);
            let translator = translator.clone();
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
                let notice = cx.update(|cx| report.notice(translator.read(cx)));
                (notice, report)
            })
        }
    };
    let task = cx.spawn(async move |cx| {
        let (notice, report) = notice.await;
        cx.update(|cx| {
            if let Some((handle, form, routed_ids)) = routed_form {
                let refused = report.refused_routed_captures();
                let unconfirmed = report.unconfirmed_routed_captures();
                let active = form.and_then(|form| form.upgrade()).and_then(|form| {
                    handle
                        .update(cx, |_, window, cx| {
                            let retained = form.update(cx, |form, cx| {
                                form.finish_routed_remote(refused, window, cx)
                            });
                            if retained {
                                show_submit_notice(&notice, window, cx);
                            }
                            retained
                        })
                        .ok()
                });
                cx.global_mut::<CaptureDispatch>().finish_route_handoffs(
                    &routed_ids,
                    refused,
                    unconfirmed,
                    active.is_none(),
                );
                if !unconfirmed.is_empty() {
                    reconcile_lost_capture_replies(cx);
                }
                if active == Some(true) {
                    cx.defer(sync_latest_captures);
                    return;
                }
                // If the original form was closed during dispatch, immediately return
                // proven pre-send failures to the normal pending-capture flow.
                if active.is_none() && !refused.is_empty() {
                    sync_latest_captures(cx);
                }
            }
            // 全部新建成功不提示：任务已在列表中，toast 只会遮挡列表顶部（#884）。
            if notice.ok && notice.message.is_empty() {
                return;
            }
            let ok = notice.ok;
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
            if let Err(error) = main.update(cx, |_, window, cx| {
                show_submit_notice(&notice, window, cx);
            }) {
                log::debug!("view or window released before lifecycle update: {error:#}");
            }
        });
    });
    lifecycle::keep_alive(cx, task).detach();
}

fn show_submit_notice(notice: &SubmitNotice, window: &mut gpui::Window, cx: &mut App) {
    let message = if notice.message.is_empty() {
        Desktop::global(cx)
            .translator
            .read(cx)
            .text("localServiceActionFailed")
            .to_owned()
    } else {
        notice.message.clone()
    };
    let notification = if notice.ok {
        toast::plain(message)
    } else {
        toast::error(message)
    };
    window.push_notification(notification, cx);
}

#[cfg(test)]
mod capture_tests {
    use std::future::ready;

    use super::{
        ApplicationErrorCode, CaptureDispatch, PendingCaptureDto, RpcErrorData, SnapshotSource,
        read_capture_list,
    };

    fn pending_capture() -> PendingCaptureDto {
        PendingCaptureDto {
            transaction_id: "routed".to_owned(),
            url: "https://example.test/patch.zip".to_owned(),
            file_name: "patch.zip".to_owned(),
            created_at_unix_ms: 0,
            file_size: 0,
            referrer: String::new(),
            save_dir: String::new(),
            save_dir_is_category: None,
            has_cookies: false,
            header_names: Vec::new(),
            suggested_target: Some("cloud:phone".to_owned()),
            routing_error: None,
        }
    }

    #[test]
    fn refusal_does_not_reoffer_before_the_closed_forms_result() {
        let mut dispatch = CaptureDispatch::default();
        let pending = [pending_capture()];
        let ids = [pending[0].transaction_id.clone()];
        dispatch.begin_route_handoffs(&ids);

        // The original form closes, then the Agent publishes the refusal
        // before completing the resolve RPC.
        dispatch.sync_handoffs(&[]);
        dispatch.sync_handoffs(&pending);
        assert!(dispatch.handed.contains(&ids[0]));

        dispatch.finish_route_handoffs(&ids, &ids, &[], true);
        assert!(!dispatch.handed.contains(&ids[0]));
        dispatch.handed.insert(ids[0].clone());

        // Once the replacement has been offered, a cached pending snapshot
        // cannot reopen it while its dismissal is being sent.
        dispatch.sync_handoffs(&pending);
        assert!(dispatch.handed.contains(&ids[0]));
    }

    #[test]
    fn task_pagination_cannot_reoffer_a_claim_omitted_by_a_fresh_capture_list() {
        let mut dispatch = CaptureDispatch::default();
        let pending = [pending_capture()];
        let ids = [pending[0].transaction_id.clone()];
        dispatch.begin_route_handoffs(&ids);
        dispatch.finish_route_handoffs(&ids, &[], &ids, true);
        dispatch.apply_reconciled_capture_list(ids.iter().cloned().collect(), &[]);
        dispatch.sync_handoffs(&[]);
        // The task-table refresh re-emits the old pending capture before the
        // buffered capture events arrive.
        if dispatch.note_capture_snapshot(SnapshotSource::TablesLoaded) {
            dispatch.sync_handoffs(&pending);
        }
        dispatch.sync_handoffs(&pending);
        assert!(dispatch.handed.contains(&ids[0]));

        // A refusal may be the first live projection after the read.
        dispatch.note_capture_projection();
        dispatch.sync_handoffs(&pending);
        assert!(!dispatch.handed.contains(&ids[0]));
    }

    #[tokio::test]
    async fn capture_list_recovers_after_a_transient_lane_rejection() {
        let pending = pending_capture();
        let mut replies = [
            Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true)),
            Ok(vec![pending.clone()]),
        ]
        .into_iter();
        let offered = read_capture_list(
            || ready(replies.next().expect("no extra read after success")),
            |_| ready(()),
        )
        .await
        .expect("transient rejection should be retried");
        assert_eq!(offered, [pending]);
    }

    #[tokio::test]
    async fn capture_list_yields_when_the_lane_stays_full() {
        let busy = RpcErrorData::new(ApplicationErrorCode::Unavailable, true);
        let mut remaining_reads = 3;
        let result = read_capture_list(
            || {
                assert!(
                    remaining_reads > 0,
                    "reconciliation must yield after retries"
                );
                remaining_reads -= 1;
                ready(Err(busy.clone()))
            },
            |_| ready(()),
        )
        .await;
        assert_eq!(result, Err(busy));
    }
}

#[cfg(test)]
mod presence_tests {
    use fluxdown_protocol::AgentSnapshot;

    use super::{CaptureDispatch, duplicate_scope_from_snapshot};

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
