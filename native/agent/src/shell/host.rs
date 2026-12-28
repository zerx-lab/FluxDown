//! 托盘宿主：主线程运行 tao 事件循环并持有托盘图标，agent runtime 在工作线程运行。
//!
//! - macOS 的状态栏图标必须在主线程、随 NSApp 事件循环运行；Windows / Linux 同样放主线程，
//!   三个平台只有一套线程模型。进程以 Accessory 策略运行（无 Dock 图标）。
//! - 托盘菜单 / 点击事件直接经 [`TrayAction`] 通道交给 runtime；runtime 经 [`TrayPort`]
//!   把展示状态投递回事件循环。
//! - 系统注销 / 关机（Windows `WM_ENDSESSION`、macOS `applicationWillTerminate`）时 tao 发出
//!   `LoopDestroyed` 后随即结束进程：在这里同步执行有时限的完全退出。
//! - Linux 需要图形会话；通过会话总线名称变化跟随 StatusNotifier 宿主出现 / 重启，缺失时
//!   不建托盘，后台按非驻留规则退出（登录阶段有短暂宽限，见 `tray_startup`）。

use std::panic::AssertUnwindSafe;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(any(windows, target_os = "macos"))]
use std::time::Instant;

use fluxdown_protocol::TrayUnavailableReason;
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tao::platform::run_return::EventLoopExtRunReturn;
use tokio::sync::mpsc;
#[cfg(not(target_os = "macos"))]
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[cfg(windows)]
use super::DownloadDot;
#[cfg(not(target_os = "macos"))]
use super::TrayIconSource;
use super::{ShellHost, TrayAction, TrayAvailability, TrayModel, TrayPort};
#[cfg(target_os = "macos")]
use crate::hotkey::{HotkeyBinding, HotkeyPort, HotkeySink, MainThreadHost};
use crate::runtime::AgentResult;

#[cfg(target_os = "macos")]
mod panel;

/// 系统注销时等待完全退出（daemon 优雅关停）的上限；Windows 约 5s 后强制结束进程。
const SESSION_END_BUDGET: Duration = Duration::from_millis(4500);
#[cfg(not(target_os = "macos"))]
const DEFAULT_TOOLTIP: &str = "FluxDown";
/// 托盘固定标识。Linux 上 tray-icon 把它拼成 SNI `Id`（`tray-icon tray app fluxdown`），
/// GNOME 顶栏整理类扩展按 `Id` 记住托盘项位置；缺省的 `<pid>-<序号>` 每次启动都会变（#269）。
const TRAY_ID: &str = "fluxdown";

#[cfg(target_os = "macos")]
const ICON_BYTES: &[u8] = include_bytes!("../../../../assets/logo/tray_iconTemplate.png");
#[cfg(target_os = "linux")]
const ICON_BYTES: &[u8] = include_bytes!("../../../../assets/logo/fluxdown_logo.png");
/// Windows 没有模板图标机制：深色任务栏用浅色图标，浅色任务栏用原色图标。
#[cfg(windows)]
const DARK_TASKBAR_ICON_BYTES: &[u8] = include_bytes!("../../../../assets/logo/logo_on_dark.png");
#[cfg(windows)]
const LIGHT_TASKBAR_ICON_BYTES: &[u8] = include_bytes!("../../../../assets/logo/fluxdown_logo.png");
#[cfg(windows)]
const THEME_POLL_INTERVAL: Duration = Duration::from_secs(5);

enum HostEvent {
    Apply(Box<TrayModel>),
    RuntimeFinished,
    /// Linux 会话总线 watcher 代理异步创建完成。
    #[cfg(target_os = "linux")]
    WatcherReady(Result<gtk::gio::DBusProxy, gtk::glib::Error>),
    /// Linux 会话总线 watcher 名称所有者变化（事件循环重读当前 owner）。
    #[cfg(target_os = "linux")]
    WatcherChanged,
    /// 在主线程创建全局热键后端（仅 macOS）。
    #[cfg(target_os = "macos")]
    HotkeySpawn(Arc<dyn HotkeySink>),
    /// 向主线程的全局热键后端整表下发绑定（仅 macOS）。
    #[cfg(target_os = "macos")]
    HotkeyApply(Vec<HotkeyBinding>),
    #[cfg(target_os = "macos")]
    ShowPanel,
}

struct ProxyPort(Mutex<EventLoopProxy<HostEvent>>);

impl TrayPort for ProxyPort {
    fn apply(&self, model: &TrayModel) {
        let proxy = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if proxy
            .send_event(HostEvent::Apply(Box::new(model.clone())))
            .is_err()
        {
            tracing::trace!("tray event loop closed before model update");
        }
    }
}

/// 把全局热键后端放进主线程事件循环（macOS）：后端对象留在循环闭包里，这里只投递消息。
/// 同一通道 FIFO，保证创建先于其后的 `apply`。
#[cfg(target_os = "macos")]
#[derive(Clone)]
struct HotkeyLink(Arc<Mutex<EventLoopProxy<HostEvent>>>);

#[cfg(target_os = "macos")]
impl HotkeyLink {
    fn send(&self, event: HostEvent) {
        let proxy = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if proxy.send_event(event).is_err() {
            tracing::debug!("tray event loop closed before hotkey message");
        }
    }
}

#[cfg(target_os = "macos")]
impl MainThreadHost for HotkeyLink {
    fn spawn(&self, sink: Arc<dyn HotkeySink>) -> Box<dyn HotkeyPort> {
        self.send(HostEvent::HotkeySpawn(sink));
        Box::new(self.clone())
    }
}

#[cfg(target_os = "macos")]
impl HotkeyPort for HotkeyLink {
    fn apply(&self, bindings: Vec<HotkeyBinding>) {
        self.send(HostEvent::HotkeyApply(bindings));
    }
}

/// 在主线程运行托盘宿主；`run_runtime` 在工作线程阻塞运行 agent 并返回其结果。
pub fn run<F>(autostart: bool, run_runtime: F) -> AgentResult
where
    F: FnOnce(ShellHost) -> AgentResult + Send + 'static,
{
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return run_runtime(ShellHost::without_tray(
            TrayUnavailableReason::NoDisplay,
            autostart,
        ));
    }
    #[cfg(target_os = "macos")]
    crate::notification::initialize();

    // Linux 下 GTK 初始化失败时 tao 直接 panic；降级为无托盘运行而不是让 agent 起不来。
    let built =
        std::panic::catch_unwind(|| EventLoopBuilder::<HostEvent>::with_user_event().build());
    let Ok(mut event_loop) = built else {
        tracing::warn!("tray event loop unavailable; running without tray");
        return run_runtime(ShellHost::without_tray(
            TrayUnavailableReason::InitFailed,
            autostart,
        ));
    };
    configure_platform(&mut event_loop);

    let proxy = event_loop.create_proxy();
    let (actions_tx, actions_rx) = mpsc::unbounded_channel();
    let mut pending = Some((run_runtime, actions_rx));
    let mut ui: Option<TrayUi> = None;
    #[cfg(target_os = "linux")]
    let mut watcher: Option<linux::Watcher> = None;
    #[cfg(not(target_os = "linux"))]
    let mut watcher = ();
    let mut runtime: Option<std::thread::JoinHandle<AgentResult>> = None;
    let mut done_rx: Option<std_mpsc::Receiver<()>> = None;
    let mut finished = false;
    let mut spawn_error: Option<std::io::Error> = None;
    #[cfg(windows)]
    let mut theme_deadline = Instant::now() + THEME_POLL_INTERVAL;
    // 全局热键后端（Carbon / NSEvent，只能在主线程）；宿主要求时在这里创建，随循环结束释放。
    #[cfg(target_os = "macos")]
    let mut hotkeys: Option<crate::platform::hotkey::macos::Backend> = None;

    event_loop.run_return(|event, _, control_flow| {
        if !matches!(
            *control_flow,
            ControlFlow::Exit | ControlFlow::ExitWithCode(_)
        ) {
            #[cfg(windows)]
            {
                *control_flow = ControlFlow::WaitUntil(theme_deadline);
            }
            #[cfg(not(windows))]
            {
                *control_flow = ControlFlow::Wait;
            }
        }
        match event {
            Event::NewEvents(StartCause::Init) => {
                let Some((run_runtime, actions_rx)) = pending.take() else {
                    return;
                };
                #[cfg(target_os = "linux")]
                let (availability, port, tray_changes) = {
                    let (changes_tx, changes_rx) = tokio::sync::watch::channel(
                        TrayAvailability::Unavailable(TrayUnavailableReason::NoHost),
                    );
                    let events = Arc::new(Mutex::new(proxy.clone()));
                    let mut started = linux::Watcher::new(events, changes_tx);
                    let watched = gtk::glib::MainContext::default().with_thread_default(|| {
                        if autostart {
                            started.start_async();
                            Ok(())
                        } else {
                            match linux::watch_proxy_sync(&started.cancellable()) {
                                Ok(dbus_proxy) => {
                                    started.attach(dbus_proxy);
                                    Ok(())
                                }
                                Err(error) => Err(error),
                            }
                        }
                    });
                    match watched {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(%error, "could not watch StatusNotifier watcher; tray disabled");
                            started.publish(TrayAvailability::Unavailable(
                                TrayUnavailableReason::InitFailed,
                            ));
                        }
                        Err(error) => {
                            tracing::warn!(%error, "GLib main context unavailable for tray watcher");
                            started.publish(TrayAvailability::Unavailable(
                                TrayUnavailableReason::InitFailed,
                            ));
                        }
                    }
                    started.process_owner(&mut ui, &actions_tx, &proxy, false);
                    let availability = *changes_rx.borrow();
                    let port = Some(
                        Arc::new(ProxyPort(Mutex::new(proxy.clone()))) as Arc<dyn TrayPort>,
                    );
                    watcher = Some(started);
                    (availability, port, Some(changes_rx))
                };
                #[cfg(not(target_os = "linux"))]
                let (availability, port) = {
                    let availability = match TrayUi::create(&actions_tx, &proxy) {
                        Ok(created) => {
                            ui = Some(created);
                            TrayAvailability::Available
                        }
                        Err(reason) => TrayAvailability::Unavailable(reason),
                    };
                    let port = (availability == TrayAvailability::Available).then(|| {
                        Arc::new(ProxyPort(Mutex::new(proxy.clone()))) as Arc<dyn TrayPort>
                    });
                    (availability, port)
                };
                #[cfg(target_os = "macos")]
                let hotkey_host: Option<Arc<dyn MainThreadHost>> =
                    Some(Arc::new(HotkeyLink(Arc::new(Mutex::new(proxy.clone())))));
                #[cfg(not(target_os = "macos"))]
                let hotkey_host: Option<Arc<dyn crate::hotkey::MainThreadHost>> = None;
                let host = ShellHost {
                    availability,
                    port,
                    actions: Some(actions_rx),
                    autostart,
                    hotkey_host,
                    #[cfg(all(feature = "desktop", target_os = "linux"))]
                    tray_changes,
                };
                let (done_tx, rx) = std_mpsc::channel();
                let finished_proxy = proxy.clone();
                let spawned = std::thread::Builder::new()
                    .name("fluxdown-agent-runtime".to_owned())
                    .spawn(move || {
                        let result = run_runtime(host);
                        if done_tx.send(()).is_err() {
                            tracing::debug!("tray host dropped its runtime completion receiver");
                        }
                        if finished_proxy.send_event(HostEvent::RuntimeFinished).is_err() {
                            tracing::debug!("tray event loop closed before runtime completion");
                        }
                        result
                    });
                match spawned {
                    Ok(handle) => {
                        runtime = Some(handle);
                        done_rx = Some(rx);
                    }
                    Err(error) => {
                        spawn_error = Some(error);
                        finished = true;
                        stop_watcher(&mut watcher);
                        release_tray(&mut ui);
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            #[cfg(windows)]
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                theme_deadline = Instant::now() + THEME_POLL_INTERVAL;
                *control_flow = ControlFlow::WaitUntil(theme_deadline);
                if let Some(ui) = ui.as_mut() {
                    ui.sync_taskbar_theme();
                }
            }
            #[cfg(target_os = "macos")]
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                if let Some(backend) = hotkeys.as_mut() {
                    backend.on_timer(Instant::now());
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(HostEvent::HotkeySpawn(sink)) => {
                if hotkeys.is_some() {
                    tracing::debug!("global hotkey backend already running; spawn ignored");
                } else if let Some(main_thread) = objc2::MainThreadMarker::new() {
                    hotkeys = Some(crate::platform::hotkey::macos::Backend::new(
                        main_thread,
                        sink,
                    ));
                } else {
                    tracing::error!("global hotkey backend requested off the main thread");
                    sink.report(
                        fluxdown_protocol::shortcuts::GlobalShortcutBackend::Unavailable,
                        Vec::new(),
                    );
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(HostEvent::HotkeyApply(bindings)) => match hotkeys.as_mut() {
                Some(backend) => backend.apply(bindings),
                None => tracing::debug!("global hotkey table dropped: backend not running"),
            },
            #[cfg(target_os = "macos")]
            Event::UserEvent(HostEvent::ShowPanel) => {
                if let Some(ui) = ui.as_mut()
                    && let Some(model) = ui.applied.as_deref().filter(|m| m.visible)
                {
                    panel::toggle(&mut ui.panel, &ui.icon, model, &actions_tx);
                }
            }
            Event::UserEvent(HostEvent::Apply(model)) => {
                if let Some(ui) = ui.as_mut() {
                    ui.apply(model);
                }
            }
            #[cfg(target_os = "linux")]
            Event::UserEvent(HostEvent::WatcherReady(result)) => {
                if let Some(watcher) = watcher.as_mut()
                    && !finished
                    && watcher.install(result)
                {
                    watcher.process_owner(&mut ui, &actions_tx, &proxy, finished);
                }
            }
            #[cfg(target_os = "linux")]
            Event::UserEvent(HostEvent::WatcherChanged) => {
                if let Some(watcher) = watcher.as_mut() {
                    watcher.process_owner(&mut ui, &actions_tx, &proxy, finished);
                }
            }
            Event::UserEvent(HostEvent::RuntimeFinished) => {
                finished = true;
                // 先停止总线监听再销毁托盘图标（Windows 需要 NIM_DELETE，否则任务栏残留幽灵图标）再结束循环。
                stop_watcher(&mut watcher);
                release_tray(&mut ui);
                *control_flow = ControlFlow::Exit;
            }
            Event::Opened { urls } => {
                let urls = urls.iter().map(ToString::to_string).collect::<Vec<_>>();
                if actions_tx.send(TrayAction::OpenUrls(urls)).is_err() {
                    tracing::debug!("agent runtime closed before URL-open tray action");
                }
            }
            Event::Reopen { .. } => {
                if actions_tx.send(TrayAction::ShowWindow).is_err() {
                    tracing::debug!("agent runtime closed before window-reopen tray action");
                }
            }
            Event::LoopDestroyed => {
                stop_watcher(&mut watcher);
                if !finished {
                    // 系统结束会话：tao 在本回调返回后即结束进程，这里同步等完全退出。
                    if actions_tx.send(TrayAction::SessionEnd).is_err() {
                        tracing::debug!("agent runtime closed before session-end tray action");
                    }
                    if let Some(rx) = done_rx.as_ref() {
                        match rx.recv_timeout(SESSION_END_BUDGET) {
                            Ok(()) => tracing::debug!("agent runtime finished during session end"),
                            Err(std_mpsc::RecvTimeoutError::Timeout) => tracing::warn!(
                                budget_ms = SESSION_END_BUDGET.as_millis(),
                                "agent runtime exceeded session-end shutdown budget; daemon cleanup may be interrupted"
                            ),
                            Err(std_mpsc::RecvTimeoutError::Disconnected) => tracing::warn!(
                                "agent runtime completion channel closed without a session-end completion signal"
                            ),
                        }
                    }
                }
                release_tray(&mut ui);
            }
            _ => {}
        }
        #[cfg(target_os = "macos")]
        if !matches!(
            *control_flow,
            ControlFlow::Exit | ControlFlow::ExitWithCode(_)
        ) && let Some(deadline) = hotkeys
            .as_ref()
            .and_then(crate::platform::hotkey::macos::Backend::next_deadline)
        {
            // 仅在有待授权的双击条目时才设定时器；否则保持纯事件驱动。
            *control_flow = ControlFlow::WaitUntil(deadline);
        }
    });

    stop_watcher(&mut watcher);
    if let Some(error) = spawn_error {
        return Err(Box::new(error));
    }
    match runtime.map(std::thread::JoinHandle::join) {
        Some(Ok(result)) => result,
        Some(Err(_)) => Err("fluxdown-agent runtime thread panicked".into()),
        None => Ok(()),
    }
}

#[cfg(target_os = "macos")]
fn configure_platform(event_loop: &mut EventLoop<HostEvent>) {
    use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
    event_loop.set_activation_policy(ActivationPolicy::Accessory);
}

#[cfg(not(target_os = "macos"))]
fn configure_platform(_event_loop: &mut EventLoop<HostEvent>) {}

#[cfg(not(target_os = "macos"))]
struct MenuIds {
    show: MenuId,
    new_download: MenuId,
    settings: MenuId,
    pause: MenuId,
    resume: MenuId,
    game_mode: MenuId,
    cancel_shutdown: MenuId,
    restart: MenuId,
    quit: MenuId,
}

#[cfg(not(target_os = "macos"))]
impl MenuIds {
    fn action(&self, id: &MenuId) -> Option<TrayAction> {
        if *id == self.show {
            Some(TrayAction::ShowWindow)
        } else if *id == self.new_download {
            Some(TrayAction::NewDownload)
        } else if *id == self.settings {
            Some(TrayAction::ShowSettings)
        } else if *id == self.pause {
            Some(TrayAction::PauseAll)
        } else if *id == self.resume {
            Some(TrayAction::ResumeAll)
        } else if *id == self.game_mode {
            Some(TrayAction::ToggleGameMode)
        } else if *id == self.cancel_shutdown {
            Some(TrayAction::CancelShutdown)
        } else if *id == self.restart {
            Some(TrayAction::Restart)
        } else if *id == self.quit {
            Some(TrayAction::Quit)
        } else {
            None
        }
    }
}

/// 先停止 Linux 会话总线监听，再允许释放托盘。
#[cfg(target_os = "linux")]
fn stop_watcher(watcher: &mut Option<linux::Watcher>) {
    if let Some(mut active) = watcher.take() {
        active.stop();
    }
}

#[cfg(not(target_os = "linux"))]
fn stop_watcher(_watcher: &mut ()) {}

/// 退出时释放托盘。
///
/// macOS：`TrayIcon::drop` 调用 `NSStatusBar.removeStatusItem`，与 `set_visible(false)` 同一操作，
/// 系统记住的位置（`NSStatusItem Preferred Position`）随之被清除，下次启动图标回到最左侧。
/// 进程退出时系统会自行移除状态栏项，因此这里泄漏而不析构。其他平台照常析构
/// （Windows 需要 NIM_DELETE，否则任务栏残留幽灵图标）。
fn release_tray(ui: &mut Option<TrayUi>) {
    #[cfg(target_os = "macos")]
    if let Some(tray) = ui.take() {
        std::mem::forget(tray);
    }
    #[cfg(not(target_os = "macos"))]
    {
        *ui = None;
    }
}

struct TrayUi {
    /// 字段按声明顺序析构：托盘（删除图标文件）必须先于 `_icon_dir`（删除目录）释放。
    icon: TrayIcon,
    #[cfg(target_os = "linux")]
    _icon_dir: linux::IconDir,
    #[cfg(target_os = "macos")]
    panel: Option<panel::Panel>,
    #[cfg(not(target_os = "macos"))]
    menu: TrayMenu,
    applied: Option<Box<TrayModel>>,
    #[cfg(windows)]
    dark_taskbar: bool,
    /// 托盘正在显示用户选择的应用图标：此时不再按任务栏明暗换图。
    #[cfg(windows)]
    custom_icon: bool,
}

impl TrayUi {
    fn create(
        actions: &mpsc::UnboundedSender<TrayAction>,
        proxy: &EventLoopProxy<HostEvent>,
    ) -> Result<Self, TrayUnavailableReason> {
        // Linux 缺少 (ayatana-)appindicator 运行库时 tray-icon 直接 panic。
        let created = std::panic::catch_unwind(AssertUnwindSafe(Self::build));
        let ui = match created {
            Ok(Ok(ui)) => ui,
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "could not create tray icon");
                return Err(TrayUnavailableReason::InitFailed);
            }
            Err(_) => {
                tracing::warn!("tray icon backend panicked during initialisation");
                return Err(TrayUnavailableReason::InitFailed);
            }
        };
        #[cfg(not(target_os = "macos"))]
        ui.menu.listen(actions.clone());
        let click_actions = actions.clone();
        #[cfg(target_os = "macos")]
        let click_proxy = Mutex::new(proxy.clone());
        #[cfg(not(target_os = "macos"))]
        let _ = proxy;
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            let TrayIconEvent::Click {
                button,
                button_state,
                ..
            } = event
            else {
                return;
            };
            match (button, button_state) {
                (MouseButton::Left, MouseButtonState::Up) => click_actions
                    .send(TrayAction::ShowWindow)
                    .unwrap_or_else(|_| {
                        tracing::trace!("agent runtime closed before tray click action");
                    }),
                #[cfg(target_os = "macos")]
                (MouseButton::Right, MouseButtonState::Up) => {
                    let proxy = click_proxy
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if proxy.send_event(HostEvent::ShowPanel).is_err() {
                        tracing::trace!("tray event loop closed before panel request");
                    }
                }
                _ => {}
            }
        }));
        Ok(ui)
    }

    fn build() -> Result<Self, String> {
        #[cfg(not(target_os = "macos"))]
        let menu = TrayMenu::new()?;
        #[cfg(windows)]
        let dark_taskbar = windows_theme::taskbar_is_dark();
        #[cfg(windows)]
        let bytes = if dark_taskbar {
            DARK_TASKBAR_ICON_BYTES
        } else {
            LIGHT_TASKBAR_ICON_BYTES
        };
        #[cfg(not(windows))]
        let bytes = ICON_BYTES;
        let builder = TrayIconBuilder::new().with_id(TRAY_ID);
        #[cfg(target_os = "linux")]
        let icon_dir = linux::IconDir::for_process();
        #[cfg(target_os = "linux")]
        let builder = builder.with_temp_dir_path(icon_dir.path());
        // macOS 挂菜单会拦截左键「显示主窗口」，右键改由事件循环打开非阻塞浮层。
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_menu(Box::new(menu.root.clone()));
        // macOS 不设 tooltip：macOS 27 上状态栏 tooltip 收不到移出事件会常驻（#953），
        // 倒计时改由菜单项展示（见 `tray_model::COUNTDOWN_IN_MENU`）。
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_tooltip(DEFAULT_TOOLTIP);
        let icon = builder
            .with_menu_on_left_click(false)
            .with_icon(decode_icon(bytes)?)
            .with_icon_as_template(cfg!(target_os = "macos"))
            .build()
            .map_err(|error| error.to_string())?;
        // 首个展示状态到达前保持隐藏：偏好关闭托盘时不应闪现。
        // macOS 例外：tray-icon 的 `set_visible(false)` 会移除状态栏项，之后重新显示是一个
        // 全新的无名项，系统记住的位置（`NSStatusItem Preferred Position`）随之丢失，
        // 图标每次启动都回到最左侧。保持可见，由首个展示状态决定是否隐藏。
        #[cfg(not(target_os = "macos"))]
        icon.set_visible(false).map_err(|error| error.to_string())?;
        Ok(Self {
            icon,
            #[cfg(target_os = "linux")]
            _icon_dir: icon_dir,
            #[cfg(not(target_os = "macos"))]
            menu,
            #[cfg(target_os = "macos")]
            panel: None,
            applied: None,
            #[cfg(windows)]
            dark_taskbar,
            #[cfg(windows)]
            custom_icon: false,
        })
    }

    fn apply(&mut self, model: Box<TrayModel>) {
        if self.applied.as_ref() == Some(&model) {
            return;
        }
        #[cfg(not(target_os = "macos"))]
        {
            let previous = self.applied.as_ref().map(|applied| &applied.icon);
            let icon_changed = previous.unwrap_or(&TrayIconSource::Default) != &model.icon;
            #[cfg(windows)]
            let icon_changed = icon_changed
                || self
                    .applied
                    .as_ref()
                    .and_then(|applied| applied.download_dot)
                    != model.download_dot;
            if icon_changed {
                #[cfg(windows)]
                self.apply_icon(&model.icon, model.download_dot);
                #[cfg(not(windows))]
                self.apply_icon(&model.icon);
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.panel {
            panel.refresh(&model, self.applied.as_deref());
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.menu.apply(&model, self.applied.as_deref());
            if self
                .applied
                .as_ref()
                .is_none_or(|old| old.tooltip != model.tooltip)
                && let Err(error) = self.icon.set_tooltip(Some(&model.tooltip))
            {
                tracing::debug!(error = %error, "tray tooltip unsupported");
            }
        }
        if self
            .applied
            .as_ref()
            .is_none_or(|old| old.visible != model.visible)
            && let Err(error) = self.icon.set_visible(model.visible)
        {
            tracing::warn!(error = %error, "could not change tray visibility");
        }
        self.applied = Some(model);
    }

    /// 切换托盘图标：自选图标直接换图；回到默认时按当前任务栏明暗（Windows）/ 内置图（Linux）还原。
    #[cfg(not(target_os = "macos"))]
    fn apply_icon(&mut self, source: &TrayIconSource, #[cfg(windows)] dot: Option<DownloadDot>) {
        #[cfg(windows)]
        let dark = windows_theme::taskbar_is_dark();
        let bytes: &[u8] = match source {
            TrayIconSource::Image { png, .. } => png,
            #[cfg(windows)]
            TrayIconSource::Default => {
                if dark {
                    DARK_TASKBAR_ICON_BYTES
                } else {
                    LIGHT_TASKBAR_ICON_BYTES
                }
            }
            #[cfg(not(windows))]
            TrayIconSource::Default => ICON_BYTES,
        };
        #[cfg(windows)]
        let decoded = decode_icon_with_dot(bytes, dot);
        #[cfg(not(windows))]
        let decoded = decode_icon(bytes);
        match decoded {
            Ok(icon) => match self.icon.set_icon(Some(icon)) {
                Ok(()) => {
                    #[cfg(windows)]
                    {
                        self.custom_icon = matches!(source, TrayIconSource::Image { .. });
                        self.dark_taskbar = dark;
                    }
                }
                Err(error) => tracing::warn!(%error, "could not change tray icon"),
            },
            Err(error) => tracing::warn!(%error, "could not decode tray icon"),
        }
    }

    #[cfg(windows)]
    fn sync_taskbar_theme(&mut self) {
        if self.custom_icon {
            return;
        }
        let dark = windows_theme::taskbar_is_dark();
        if dark == self.dark_taskbar {
            return;
        }
        let dot = self.applied.as_ref().and_then(|model| model.download_dot);
        self.apply_icon(&TrayIconSource::Default, dot);
    }
}

#[cfg(not(target_os = "macos"))]
struct TrayMenu {
    root: Menu,
    show: MenuItem,
    new_download: MenuItem,
    status: MenuItem,
    rates: MenuItem,
    free: MenuItem,
    settings: MenuItem,
    pause: MenuItem,
    resume: MenuItem,
    game_mode: CheckMenuItem,
    cancel_shutdown: MenuItem,
    cancel_inserted: bool,
    restart: MenuItem,
    quit: MenuItem,
}

#[cfg(not(target_os = "macos"))]
impl TrayMenu {
    fn new() -> Result<Self, String> {
        let item = || MenuItem::new("", true, None);
        let menu = Self {
            root: Menu::new(),
            show: item(),
            new_download: item(),
            status: MenuItem::new("", false, None),
            rates: MenuItem::new("", false, None),
            free: MenuItem::new("", false, None),
            settings: item(),
            pause: item(),
            resume: item(),
            game_mode: CheckMenuItem::new("", true, false, None),
            cancel_shutdown: item(),
            cancel_inserted: false,
            restart: item(),
            quit: item(),
        };
        menu.root
            .append_items(&[
                &menu.show,
                &menu.new_download,
                &PredefinedMenuItem::separator(),
                &menu.rates,
                &menu.status,
                &menu.free,
                &PredefinedMenuItem::separator(),
                &menu.pause,
                &menu.resume,
                &menu.game_mode,
                &PredefinedMenuItem::separator(),
                &menu.settings,
                &menu.restart,
                &menu.quit,
            ])
            .map_err(|error| error.to_string())?;
        Ok(menu)
    }

    fn listen(&self, actions: mpsc::UnboundedSender<TrayAction>) {
        let ids = MenuIds {
            show: self.show.id().clone(),
            new_download: self.new_download.id().clone(),
            settings: self.settings.id().clone(),
            pause: self.pause.id().clone(),
            resume: self.resume.id().clone(),
            game_mode: self.game_mode.id().clone(),
            cancel_shutdown: self.cancel_shutdown.id().clone(),
            restart: self.restart.id().clone(),
            quit: self.quit.id().clone(),
        };
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if let Some(action) = ids.action(&event.id)
                && actions.send(action).is_err()
            {
                tracing::debug!("agent runtime closed before tray menu action");
            }
        }));
    }

    fn apply(&mut self, model: &TrayModel, old: Option<&TrayModel>) {
        if old.is_none_or(|m| m.show_window != model.show_window || m.settings != model.settings) {
            self.show.set_text(&model.show_window);
            self.new_download.set_text(&model.new_download);
            self.settings.set_text(&model.settings);
            self.pause.set_text(&model.pause_all);
            self.resume.set_text(&model.resume_all);
            self.game_mode.set_text(&model.game_mode);
            self.restart.set_text(&model.restart);
            self.quit.set_text(&model.quit);
        }
        let stats = &model.transfers;
        if old.is_none_or(|m| m.transfers.down != stats.down || m.transfers.up != stats.up) {
            self.rates
                .set_text(format!("↓ {}    ↑ {}", stats.down, stats.up));
        }
        if old.is_none_or(|m| m.transfers.free != stats.free) {
            self.free.set_text(&stats.free);
        }
        if old.is_none_or(|m| m.transfers.connected != stats.connected) {
            self.pause.set_enabled(stats.connected);
            self.resume.set_enabled(stats.connected);
        }
        if old.is_none_or(|m| {
            m.downloads_status != model.downloads_status || m.receipt != model.receipt
        }) {
            let status = &model.downloads_status;
            match &model.receipt {
                Some(receipt) => self.status.set_text(format!("{status} · {receipt}")),
                None => self.status.set_text(status),
            }
        }
        if old.is_none_or(|m| m.game_mode_checked != model.game_mode_checked) {
            self.game_mode.set_checked(model.game_mode_checked);
        }
        match (&model.cancel_shutdown, self.cancel_inserted) {
            (Some(label), inserted) => {
                self.cancel_shutdown.set_text(label);
                if !inserted {
                    // 在游戏模式之后、分隔线之前。
                    match self.root.insert(&self.cancel_shutdown, 10) {
                        Ok(()) => self.cancel_inserted = true,
                        Err(error) => tracing::warn!(error = %error, "tray menu insert failed"),
                    }
                }
            }
            (None, true) => match self.root.remove(&self.cancel_shutdown) {
                Ok(()) => self.cancel_inserted = false,
                Err(error) => tracing::warn!(error = %error, "tray menu remove failed"),
            },
            (None, false) => {}
        }
    }
}

fn decode_icon(bytes: &[u8]) -> Result<Icon, String> {
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?
        .into_rgba8();
    let (width, height) = image.dimensions();
    Icon::from_rgba(image.into_raw(), width, height).map_err(|error| error.to_string())
}

#[cfg(windows)]
fn decode_icon_with_dot(bytes: &[u8], dot: Option<DownloadDot>) -> Result<Icon, String> {
    let Some(dot) = dot else {
        return decode_icon(bytes);
    };
    let mut image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?
        .into_rgba8();
    let color = match dot {
        DownloadDot::Downloading => [250, 204, 21, 255],
        DownloadDot::Completed => [34, 197, 94, 255],
        DownloadDot::Failed => [239, 68, 68, 255],
    };
    let (width, height) = image.dimensions();
    let radius = f64::from(width.min(height)) * 0.20;
    let center_x = f64::from(width) - radius;
    let center_y = f64::from(height) - radius;
    let inner_radius = radius * 0.78;
    let first_x = (center_x - radius - 1.0).max(0.0) as u32;
    let first_y = (center_y - radius - 1.0).max(0.0) as u32;
    for y in first_y..height {
        for x in first_x..width {
            let distance = (f64::from(x) + 0.5 - center_x).hypot(f64::from(y) + 0.5 - center_y);
            let outer = (radius + 0.5 - distance).clamp(0.0, 1.0);
            if outer == 0.0 {
                continue;
            }
            let fill = (inner_radius + 0.5 - distance).clamp(0.0, outer);
            let pixel = image.get_pixel_mut(x, y);
            let base = (1.0 - outer) * f64::from(pixel[3]) / 255.0;
            let alpha = base + outer;
            for channel in 0..3 {
                pixel[channel] = ((base * f64::from(pixel[channel])
                    + (outer - fill) * 32.0
                    + fill * f64::from(color[channel]))
                    / alpha)
                    .round() as u8;
            }
            pixel[3] = (alpha * 255.0).round() as u8;
        }
    }
    // The tray-icon CreateIcon path accepts straight RGBA. Premultiplying here
    // would darken translucent pixels when Windows draws the HICON.
    Icon::from_rgba(image.into_raw(), width, height).map_err(|error| error.to_string())
}

#[cfg(windows)]
mod windows_theme {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};

    const PERSONALIZE_KEY: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

    /// 任务栏（系统界面）是否深色；读不到时按 Windows 默认深色任务栏处理。
    pub fn taskbar_is_dark() -> bool {
        RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(PERSONALIZE_KEY, KEY_READ)
            .and_then(|key| key.get_value::<u32, _>("SystemUsesLightTheme"))
            .map_or(true, |light| light == 0)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use gtk::gio;
    use gtk::glib;
    use gtk::prelude::{CancellableExt, DBusProxyExt, ObjectExt};

    use super::{EventLoopProxy, HostEvent, TrayAction, TrayUi, TrayUnavailableReason};
    use crate::shell::TrayAvailability;

    const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
    const WATCHER_PATH: &str = "/StatusNotifierWatcher";
    const WATCHER_INTERFACE: &str = "org.kde.StatusNotifierWatcher";
    const PROXY_FLAGS: gio::DBusProxyFlags = gio::DBusProxyFlags::DO_NOT_AUTO_START
        .union(gio::DBusProxyFlags::DO_NOT_LOAD_PROPERTIES)
        .union(gio::DBusProxyFlags::DO_NOT_CONNECT_SIGNALS);

    /// 托盘图标宿主名称在会话总线上的出现 / 消失 / 重新出现。
    pub(super) struct Watcher {
        cancellable: gio::Cancellable,
        proxy: Option<(gio::DBusProxy, glib::SignalHandlerId)>,
        last_owner: Option<glib::GString>,
        sender: tokio::sync::watch::Sender<TrayAvailability>,
        events: Arc<Mutex<EventLoopProxy<HostEvent>>>,
        stopped: bool,
    }

    impl Watcher {
        pub(super) fn new(
            events: Arc<Mutex<EventLoopProxy<HostEvent>>>,
            sender: tokio::sync::watch::Sender<TrayAvailability>,
        ) -> Self {
            Self {
                cancellable: gio::Cancellable::new(),
                proxy: None,
                last_owner: None,
                sender,
                events,
                stopped: false,
            }
        }

        pub(super) fn cancellable(&self) -> gio::Cancellable {
            self.cancellable.clone()
        }

        /// 自启动：异步创建代理，不等待 watcher 出现，也不阻塞 runtime 线程启动。
        pub(super) fn start_async(&self) {
            let cancelled = self.cancellable.clone();
            let events = Arc::clone(&self.events);
            watch_proxy_async(&self.cancellable, move |result| {
                if cancelled.is_cancelled() {
                    return;
                }
                send_event(&events, HostEvent::WatcherReady(result));
            });
        }

        /// 安装事件循环通知与当前 owner 读取；调用方随后立即 `process_owner` 应用初值。
        pub(super) fn attach(&mut self, proxy: gio::DBusProxy) {
            let events = Arc::clone(&self.events);
            let handler = observe_owner(&proxy, move || {
                send_event(&events, HostEvent::WatcherChanged);
            });
            self.proxy = Some((proxy, handler));
            self.last_owner = None;
        }

        /// 应用异步代理创建结果；失败时告警并发布 `InitFailed`，不等待。
        pub(super) fn install(&mut self, result: Result<gio::DBusProxy, glib::Error>) -> bool {
            if self.stopped {
                return false;
            }
            match result {
                Ok(proxy) => {
                    self.attach(proxy);
                    true
                }
                Err(error) => {
                    tracing::warn!(%error, "could not watch StatusNotifier watcher; tray disabled");
                    self.publish(TrayAvailability::Unavailable(
                        TrayUnavailableReason::InitFailed,
                    ));
                    false
                }
            }
        }

        /// 事件循环处理名称变化通知时重读当前 owner，避免执行陈旧的出现事件。
        pub(super) fn process_owner(
            &mut self,
            ui: &mut Option<TrayUi>,
            actions: &tokio::sync::mpsc::UnboundedSender<TrayAction>,
            events: &EventLoopProxy<HostEvent>,
            finished: bool,
        ) {
            if self.stopped || finished {
                return;
            }
            let current = {
                let Some((proxy, _)) = self.proxy.as_ref() else {
                    return;
                };
                current_owner(proxy)
            };
            let transition = owner_transition(
                self.stopped,
                self.last_owner.as_deref(),
                current.as_deref(),
                ui.is_some(),
            );
            self.last_owner = current;
            match transition {
                OwnerTransition::Ignore => {}
                OwnerTransition::Gone => {
                    self.publish(TrayAvailability::Unavailable(TrayUnavailableReason::NoHost));
                }
                OwnerTransition::KeepUi => {
                    self.publish(TrayAvailability::Available);
                }
                OwnerTransition::CreateUi => {
                    if self.sender.is_closed() {
                        return;
                    }
                    match TrayUi::create(actions, events) {
                        Ok(created) => {
                            *ui = Some(created);
                            self.publish(TrayAvailability::Available);
                        }
                        Err(reason) => {
                            tracing::warn!(
                                ?reason,
                                "tray host present but tray icon could not be created"
                            );
                            self.publish(TrayAvailability::Unavailable(
                                TrayUnavailableReason::InitFailed,
                            ));
                        }
                    }
                }
            }
        }

        pub(super) fn publish(&self, next: TrayAvailability) {
            if self.sender.is_closed() {
                return;
            }
            self.sender.send_if_modified(|current| {
                if *current == next {
                    false
                } else {
                    *current = next;
                    true
                }
            });
        }

        pub(super) fn stop(&mut self) {
            if self.stopped {
                return;
            }
            self.stopped = true;
            self.cancellable.cancel();
            if let Some((proxy, handler)) = self.proxy.take() {
                proxy.disconnect(handler);
                drop(proxy);
            }
            self.last_owner = None;
        }
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            self.stop();
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum OwnerTransition {
        Ignore,
        Gone,
        KeepUi,
        CreateUi,
    }

    fn owner_transition(
        stopped: bool,
        previous: Option<&str>,
        current: Option<&str>,
        ui_present: bool,
    ) -> OwnerTransition {
        if stopped || previous == current {
            return OwnerTransition::Ignore;
        }
        match current {
            None => OwnerTransition::Gone,
            Some(_) if ui_present => OwnerTransition::KeepUi,
            Some(_) => OwnerTransition::CreateUi,
        }
    }

    fn send_event(events: &Arc<Mutex<EventLoopProxy<HostEvent>>>, event: HostEvent) {
        let proxy = events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if proxy.send_event(event).is_err() {
            tracing::trace!("tray event loop closed before watcher notification");
        }
    }

    pub(super) fn watch_proxy_async(
        cancellable: &gio::Cancellable,
        callback: impl FnOnce(Result<gio::DBusProxy, glib::Error>) + 'static,
    ) {
        gio::DBusProxy::for_bus(
            gio::BusType::Session,
            PROXY_FLAGS,
            None,
            WATCHER_NAME,
            WATCHER_PATH,
            WATCHER_INTERFACE,
            Some(cancellable),
            callback,
        );
    }

    pub(super) fn watch_proxy_sync(
        cancellable: &gio::Cancellable,
    ) -> Result<gio::DBusProxy, glib::Error> {
        gio::DBusProxy::for_bus_sync(
            gio::BusType::Session,
            PROXY_FLAGS,
            None,
            WATCHER_NAME,
            WATCHER_PATH,
            WATCHER_INTERFACE,
            Some(cancellable),
        )
    }

    pub(super) fn observe_owner(
        proxy: &gio::DBusProxy,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> glib::SignalHandlerId {
        proxy.connect_g_name_owner_notify(move |_| changed())
    }

    pub(super) fn current_owner(proxy: &gio::DBusProxy) -> Option<glib::GString> {
        proxy.name_owner()
    }

    /// 本进程托盘图标的临时目录，随托盘释放删除。
    ///
    /// tray-icon 按托盘 id 给图标文件命名并在析构时删除；id 固定后，并存的另一个 agent
    /// （拿 `agent.lock` 失败退出前已建过托盘的重复启动、开发版与正式版并行）会写同一个
    /// 文件，先退出的一方删掉另一方仍在引用的图标。按 PID 分目录让文件只归本进程。
    pub struct IconDir(PathBuf);

    impl IconDir {
        /// `$XDG_RUNTIME_DIR/fluxdown-tray-<pid>`，无运行时目录时落在系统临时目录（同 tray-icon）。
        pub fn for_process() -> Self {
            let base = directories::BaseDirs::new()
                .and_then(|dirs| dirs.runtime_dir().map(Path::to_path_buf))
                .unwrap_or_else(std::env::temp_dir);
            Self(base.join(format!("fluxdown-tray-{}", std::process::id())))
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for IconDir {
        fn drop(&mut self) {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => tracing::warn!(
                    path = %self.0.display(),
                    %error,
                    "could not remove tray icon directory"
                ),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn owner_changes_reacquire_without_recreating_ui() {
            // 重复出现（包括创建失败后的同 owner 通知）不会再次创建。
            assert_eq!(
                owner_transition(false, Some(":1.1"), Some(":1.1"), false),
                OwnerTransition::Ignore
            );
            assert_eq!(
                owner_transition(false, None, Some(":1.1"), false),
                OwnerTransition::CreateUi
            );
            // 直接换 owner 且已有托盘：只恢复可用，不重建图标。
            assert_eq!(
                owner_transition(false, Some(":1.1"), Some(":1.2"), true),
                OwnerTransition::KeepUi
            );
            // 创建失败后换到新 owner 可重试。
            assert_eq!(
                owner_transition(false, Some(":1.1"), Some(":1.2"), false),
                OwnerTransition::CreateUi
            );
            // 消失后保留托盘，重新出现不重建。
            assert_eq!(
                owner_transition(false, Some(":1.1"), None, true),
                OwnerTransition::Gone
            );
            assert_eq!(
                owner_transition(false, None, Some(":1.1"), true),
                OwnerTransition::KeepUi
            );
            // 停止监听后的迟到事件一律忽略。
            assert_eq!(
                owner_transition(true, None, Some(":1.1"), false),
                OwnerTransition::Ignore
            );
        }

        fn wait_channel(
            context: &glib::MainContext,
            receiver: &std::sync::mpsc::Receiver<()>,
            timeout: std::time::Duration,
        ) -> bool {
            let deadline = std::time::Instant::now() + timeout;
            while std::time::Instant::now() < deadline {
                while context.pending() {
                    let _ = context.iteration(false);
                }
                if receiver.try_recv().is_ok() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        }

        fn pump_for(context: &glib::MainContext, duration: std::time::Duration) {
            let deadline = std::time::Instant::now() + duration;
            while std::time::Instant::now() < deadline {
                while context.pending() {
                    let _ = context.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }

        #[test]
        #[ignore = "requires private dbus-run-session"]
        fn linux_tray_watcher_reacquires_name() {
            let context = glib::MainContext::new();
            let result = context.with_thread_default(|| {
                let cancellable = gio::Cancellable::new();
                let (proxy_tx, proxy_rx) = std::sync::mpsc::channel();
                watch_proxy_async(&cancellable, move |result| {
                    proxy_tx.send(result).unwrap_or_default();
                });
                let proxy = {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    loop {
                        while context.pending() {
                            let _ = context.iteration(false);
                        }
                        match proxy_rx.try_recv() {
                            Ok(result) => break result.expect("watcher proxy"),
                            Err(_) if std::time::Instant::now() < deadline => {
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            Err(_) => panic!("watcher proxy creation timed out"),
                        }
                    }
                };
                let (notify_tx, notify_rx) = std::sync::mpsc::channel();
                let notify = std::sync::Arc::new(std::sync::Mutex::new(notify_tx));
                let handler = observe_owner(&proxy, move || {
                    notify
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .send(())
                        .unwrap_or_default();
                });
                assert_eq!(current_owner(&proxy).as_deref(), None);

                let own = |context: &glib::MainContext| {
                    let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
                    let (lost_tx, lost_rx) = std::sync::mpsc::channel();
                    let id = gio::bus_own_name(
                        gio::BusType::Session,
                        WATCHER_NAME,
                        gio::BusNameOwnerFlags::NONE,
                        |_connection, _name| {},
                        move |_connection: gio::DBusConnection, _name: &str| {
                            acquired_tx.send(()).unwrap_or_default();
                        },
                        move |_connection: Option<gio::DBusConnection>, _name: &str| {
                            lost_tx.send(()).unwrap_or_default();
                        },
                    );
                    if !wait_channel(context, &acquired_rx, std::time::Duration::from_secs(2)) {
                        assert!(
                            lost_rx.try_recv().is_ok(),
                            "owning watcher name neither acquired nor lost"
                        );
                    }
                    id
                };

                let first = own(&context);
                assert!(wait_channel(
                    &context,
                    &notify_rx,
                    std::time::Duration::from_secs(2)
                ));
                let owner_before = current_owner(&proxy);
                assert!(owner_before.is_some());

                gio::bus_unown_name(first);
                assert!(wait_channel(
                    &context,
                    &notify_rx,
                    std::time::Duration::from_secs(2)
                ));
                assert_eq!(current_owner(&proxy), None);

                let second = own(&context);
                assert!(wait_channel(
                    &context,
                    &notify_rx,
                    std::time::Duration::from_secs(2)
                ));
                let owner_after = current_owner(&proxy);
                assert!(owner_after.is_some());
                assert_eq!(owner_after, owner_before);
                gio::bus_unown_name(second);

                // 停止监听后不再通知。
                proxy.disconnect(handler);
                pump_for(&context, std::time::Duration::from_millis(200));
                while notify_rx.try_recv().is_ok() {}
                let third = own(&context);
                pump_for(&context, std::time::Duration::from_millis(400));
                assert!(
                    notify_rx.try_recv().is_err(),
                    "disconnected observer still notified"
                );
                gio::bus_unown_name(third);
                cancellable.cancel();
            });
            if let Err(error) = result {
                panic!("main context unavailable: {error}");
            }
        }
    }
}
